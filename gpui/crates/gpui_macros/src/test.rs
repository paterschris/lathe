use proc_macro::TokenStream;
use proc_macro2::{Ident, TokenStream as Tokens};
use quote::{format_ident, quote};
use std::mem;
use syn::{
    self, Expr, ExprLit, FnArg, ItemFn, Lit, Meta, MetaList, PathSegment, Token, Type,
    parse::{Parse, ParseStream},
    parse_quote,
    punctuated::Punctuated,
    spanned::Spanned,
};

struct Args {
    seeds: Vec<u64>,
    max_retries: usize,
    max_iterations: usize,
    on_failure_fn_name: proc_macro2::TokenStream,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> Result<Self, syn::Error> {
        let mut seeds = Vec::<u64>::new();
        let mut max_retries = 0;
        let mut max_iterations = 1;
        let mut on_failure_fn_name = quote!(None);

        let metas = Punctuated::<Meta, Token![,]>::parse_terminated(input)?;

        for meta in metas {
            let ident = {
                let meta_path = match &meta {
                    Meta::NameValue(meta) => &meta.path,
                    Meta::List(list) => &list.path,
                    Meta::Path(path) => {
                        return Err(syn::Error::new(path.span(), "invalid path argument"));
                    }
                };
                let Some(ident) = meta_path.get_ident() else {
                    return Err(syn::Error::new(meta_path.span(), "unexpected path"));
                };
                ident.to_string()
            };

            match (&meta, ident.as_str()) {
                (Meta::NameValue(meta), "retries") => {
                    max_retries = parse_usize_from_expr(&meta.value)?
                }
                (Meta::NameValue(meta), "iterations") => {
                    max_iterations = parse_usize_from_expr(&meta.value)?
                }
                (Meta::NameValue(meta), "on_failure") => {
                    let Expr::Lit(ExprLit {
                        lit: Lit::Str(name),
                        ..
                    }) = &meta.value
                    else {
                        return Err(syn::Error::new(
                            meta.value.span(),
                            "on_failure argument must be a string",
                        ));
                    };
                    let segments = name
                        .value()
                        .split("::")
                        .map(|part| PathSegment::from(Ident::new(part, name.span())))
                        .collect();
                    let path = syn::Path {
                        leading_colon: None,
                        segments,
                    };
                    on_failure_fn_name = quote!(Some(#path));
                }
                (Meta::NameValue(meta), "seed") => {
                    seeds = vec![parse_usize_from_expr(&meta.value)? as u64]
                }
                (Meta::List(list), "seeds") => seeds = parse_u64_array(list)?,
                (Meta::Path(_), _) => {
                    return Err(syn::Error::new(meta.span(), "invalid path argument"));
                }
                (_, _) => {
                    return Err(syn::Error::new(meta.span(), "invalid argument name"));
                }
            }
        }

        Ok(Args {
            seeds,
            max_retries,
            max_iterations,
            on_failure_fn_name,
        })
    }
}

pub(crate) fn test(args: TokenStream, function: TokenStream) -> TokenStream {
    let args = syn::parse_macro_input!(args as Args);
    let mut inner_fn = match syn::parse::<ItemFn>(function) {
        Ok(f) => f,
        Err(err) => return error_to_stream(err),
    };

    let inner_fn_attributes = mem::take(&mut inner_fn.attrs);
    let inner_fn_name = format_ident!("__{}", inner_fn.sig.ident);
    let outer_fn_name = mem::replace(&mut inner_fn.sig.ident, inner_fn_name.clone());

    let result = generate_test_function(
        args,
        inner_fn,
        inner_fn_attributes,
        inner_fn_name,
        outer_fn_name,
    );
    match result {
        Ok(tokens) => tokens,
        Err(tokens) => tokens,
    }
}

#[derive(Default)]
pub(crate) struct TestHarness {
    setup: Tokens,
    teardown: Tokens,
    needs_executor: bool,
}

pub(crate) enum ContextKind {
    App,
    TestApp,
}

impl TestHarness {
    pub(crate) fn context(&mut self, test_name: &Ident, ix: usize, kind: ContextKind) -> Tokens {
        let cx = format_ident!("cx_{ix}");
        self.setup.extend(quote! {
            let mut #cx = ::gpui::TestAppContext::build(
                dispatcher.clone(),
                Some(stringify!(#test_name)),
            );
            let _entity_refcounts = #cx.app.borrow().ref_counts_drop_handle();
        });
        let argument = match kind {
            ContextKind::App => {
                let lock = format_ident!("cx_{ix}_lock");
                self.setup
                    .extend(quote!(let mut #lock = #cx.app.borrow_mut();));
                self.teardown.extend(quote!(drop(#lock);));
                quote!(&mut #lock)
            }
            ContextKind::TestApp => quote!(&mut #cx),
        };
        self.teardown.extend(quote! {
            #cx.run_until_parked();
            #cx.executor().forbid_parking();
            #cx.quit();
            #cx.run_until_parked();
            drop(#cx);
        });
        argument
    }

    pub(crate) fn background_executor(&mut self) -> Tokens {
        self.needs_executor = true;
        quote!(foreground_executor.background_executor())
    }

    pub(crate) fn run(
        self,
        asyncness: Option<Token![async]>,
        call: Tokens,
        result: Option<Ident>,
    ) -> Tokens {
        let Self {
            setup,
            teardown,
            needs_executor,
        } = self;
        let needs_executor = needs_executor || asyncness.is_some();
        let executor = needs_executor.then(|| quote! {
            let foreground_executor = ::gpui::ForegroundExecutor::new(std::sync::Arc::new(dispatcher.clone()));
        });
        let call = match asyncness {
            Some(_) => quote!(foreground_executor.block_test(#call)),
            None => call,
        };
        let binding = result.as_ref().map(|name| quote!(let #name =));
        let drop_executor = needs_executor.then(|| quote!(drop(foreground_executor);));

        // Keep every context's refcounts alive through the final drain: pending
        // tasks can hold entity handles even after all runnable work has stopped.
        quote! {
            #executor
            #setup
            #binding #call;
            #drop_executor
            #teardown
            dispatcher.drain_tasks();
            drop(dispatcher);
            #result
        }
    }
}

fn generate_test_function(
    args: Args,
    inner_fn: ItemFn,
    inner_fn_attributes: Vec<syn::Attribute>,
    inner_fn_name: Ident,
    outer_fn_name: Ident,
) -> Result<TokenStream, TokenStream> {
    let seeds = &args.seeds;
    let max_retries = args.max_retries;
    let num_iterations = args.max_iterations;
    let on_failure_fn_name = &args.on_failure_fn_name;
    let seeds = quote!( #(#seeds),* );

    let asyncness = inner_fn.sig.asyncness;
    let mut harness = TestHarness::default();
    let mut inner_fn_args = Tokens::new();
    for (ix, arg) in inner_fn.sig.inputs.iter().enumerate() {
        if let FnArg::Typed(arg) = arg {
            if let Type::Path(ty) = &*arg.ty {
                let last_segment = ty.path.segments.last();
                match last_segment.map(|s| s.ident.to_string()).as_deref() {
                    Some("StdRng") => {
                        inner_fn_args.extend(quote!(::rand::SeedableRng::seed_from_u64(_seed),));
                        continue;
                    }
                    Some("BackgroundExecutor") if asyncness.is_some() => {
                        let executor = harness.background_executor();
                        inner_fn_args.extend(quote!(#executor,));
                        continue;
                    }
                    _ => {}
                }
            } else if let Type::Reference(ty) = &*arg.ty
                && let Type::Path(ty) = &*ty.elem
            {
                let last_segment = ty.path.segments.last();
                let kind = match last_segment.map(|s| s.ident.to_string()).as_deref() {
                    Some("App") if asyncness.is_none() => ContextKind::App,
                    Some("TestAppContext") => ContextKind::TestApp,
                    _ => return Err(error_with_message("invalid function signature", arg)),
                };
                let context = harness.context(&outer_fn_name, ix, kind);
                inner_fn_args.extend(quote!(#context,));
                continue;
            }
        }

        return Err(error_with_message("invalid function signature", arg));
    }

    let body = harness.run(asyncness, quote!(#inner_fn_name(#inner_fn_args)), None);
    let mut outer_fn: ItemFn = parse_quote! {
        #[test]
        fn #outer_fn_name() {
            #inner_fn

            ::gpui::run_test(
                #num_iterations,
                &[#seeds],
                #max_retries,
                &mut |dispatcher, _seed| { #body },
                #on_failure_fn_name,
            );
        }
    };
    outer_fn.attrs.extend(inner_fn_attributes);

    Ok(TokenStream::from(quote!(#outer_fn)))
}

fn parse_usize_from_expr(expr: &Expr) -> Result<usize, syn::Error> {
    let Expr::Lit(ExprLit {
        lit: Lit::Int(int), ..
    }) = expr
    else {
        return Err(syn::Error::new(expr.span(), "expected an integer"));
    };
    int.base10_parse()
        .map_err(|_| syn::Error::new(int.span(), "failed to parse integer"))
}

fn parse_u64_array(meta_list: &MetaList) -> Result<Vec<u64>, syn::Error> {
    let mut result = Vec::new();
    let tokens = &meta_list.tokens;
    let parser = |input: ParseStream| {
        let exprs = Punctuated::<Expr, Token![,]>::parse_terminated(input)?;
        for expr in exprs {
            if let Expr::Lit(ExprLit {
                lit: Lit::Int(int), ..
            }) = expr
            {
                let value: usize = int.base10_parse()?;
                result.push(value as u64);
            } else {
                return Err(syn::Error::new(expr.span(), "expected an integer"));
            }
        }
        Ok(())
    };
    syn::parse::Parser::parse2(parser, tokens.clone())?;
    Ok(result)
}

fn error_with_message(message: &str, spanned: impl Spanned) -> TokenStream {
    error_to_stream(syn::Error::new(spanned.span(), message))
}

fn error_to_stream(err: syn::Error) -> TokenStream {
    TokenStream::from(err.into_compile_error())
}
