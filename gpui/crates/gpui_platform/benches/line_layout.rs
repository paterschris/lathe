//! Text layout cache hits, paragraph reflow, warm text frames and coordinate queries.
use gpui::{
    BenchAppContext, Context, IntoElement, Render, SharedString, Styled, TextAlign, TextRun,
    UnderlineStyle, Window, WindowTextSystem, WrappedLine, canvas, font, point, px, rgb, size,
};
use std::{fmt, hint::black_box, rc::Rc, sync::Arc};

#[gpui::bench(inputs = ["plain", "wrapped"], input_name = "hits", group = "LineLayout")]
fn cache_hits(case: &&str, cx: &mut BenchAppContext) {
    let system = cx.read(|app| app.text_system().clone());
    let text = SharedString::new("Repeated label");
    let runs = [TextRun {
        len: text.len(),
        font: font("Menlo"),
        ..Default::default()
    }];
    let wrapped = *case == "wrapped";
    let batch = || {
        // Bound the lifetime of the per-frame use lists, including their teardown.
        let window = WindowTextSystem::new(system.clone());
        let line = window.layout_line(&text, px(12.), &runs, None);
        if wrapped {
            let shape = || {
                window
                    .shape_text(text.clone(), px(12.), &runs, Some(px(60.)), None)
                    .unwrap()
            };
            let first = shape();
            for _ in 0..1024 {
                black_box(shape());
            }
            assert!(!first[0].wrap_boundaries().is_empty());
            assert!(Arc::ptr_eq(&line, &first[0].unwrapped_layout));
        } else {
            for _ in 0..1024 {
                black_box(window.layout_line(&text, px(12.), &runs, None));
            }
            assert!(Arc::ptr_eq(
                &line,
                &window.layout_line(&text, px(12.), &runs, None)
            ));
        }
    };
    batch();
    cx.bench_iter(|_| batch());
}

#[gpui::bench(inputs = ["ascii", "accented", "combining", "cjk", "cold-ascii", "cold-accented", "cold-combining", "cold-cjk", "cold-label"], input_name = "reflow", group = "LineLayout")]
fn reflow(case: &&str, cx: &mut BenchAppContext) {
    let system = cx.read(|app| app.text_system().clone());
    let cold = case.starts_with("cold-");
    let word = match case.trim_start_matches("cold-") {
        "label" => "Repeated label",
        "ascii" => "cafe au lait ",
        "accented" => "café au lait ",
        "combining" => "cafe\u{301} au lait ",
        "cjk" => "春眠不覺曉處處聞啼鳥夜來風",
        _ => unreachable!(),
    };
    let text = SharedString::from(word.repeat(if *case == "cold-label" { 1 } else { 256 }));
    let runs = [TextRun {
        len: text.len(),
        font: font("Menlo"),
        ..Default::default()
    }];
    let batch = || {
        let window = WindowTextSystem::new(system.clone());
        if cold {
            let lines = window
                .shape_text(text.clone(), px(12.), &runs, Some(px(320.)), None)
                .unwrap();
            assert_eq!(lines[0].len(), text.len());
            assert_eq!(lines[0].wrap_boundaries().is_empty(), *case == "cold-label");
            black_box(lines);
            return;
        }
        let line = window.layout_line(&text, px(12.), &runs, None);
        let mut previous = usize::MAX;
        for i in 0..32 {
            let width = px(320. + i as f32 * 16.);
            let lines = window
                .shape_text(text.clone(), px(12.), &runs, Some(width), None)
                .unwrap();
            assert_eq!(lines.len(), 1);
            assert!(Arc::ptr_eq(&line, &lines[0].unwrapped_layout));
            let breaks = lines[0].wrap_boundaries().len();
            assert!(breaks > 0 && breaks <= previous);
            previous = breaks;
            black_box(lines);
        }
    };
    batch();
    cx.bench_iter(|_| batch());
}

fn shape(window: &Window, len: usize, decorated: bool) -> WrappedLine {
    let text = "abcdefgh".repeat(len / 8);
    let run = TextRun {
        len: if decorated { 8 } else { len },
        font: font("Menlo"),
        color: rgb(0x444444).into(),
        ..Default::default()
    };
    let runs = if decorated {
        (0..len / 8)
            .map(|i| {
                if i % 2 == 0 {
                    TextRun {
                        color: rgb(0x2244aa).into(),
                        background_color: Some(rgb(0xeeeeff).into()),
                        underline: Some(UnderlineStyle {
                            thickness: px(1.),
                            ..Default::default()
                        }),
                        ..run.clone()
                    }
                } else {
                    run.clone()
                }
            })
            .collect()
    } else {
        vec![run]
    };
    let line = window
        .text_system()
        .shape_text(
            text.into(),
            px(12.),
            &runs,
            (len > 16).then_some(px(600.)),
            None,
        )
        .unwrap()
        .remove(0);
    assert_eq!(
        line.runs().iter().map(|r| r.glyphs.len()).sum::<usize>(),
        len
    );
    assert_eq!(line.wrap_boundaries().is_empty(), len == 16);
    line
}

struct TextFrame {
    line: Rc<WrappedLine>,
    renders: usize,
}

impl Render for TextFrame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let line = self.line.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                for i in 0..if line.len() == 16 { 400 } else { 1 } {
                    let origin = point(px((i % 10) as f32 * 128.), px((i / 10) as f32 * 18.));
                    line.paint_background(origin, px(18.), TextAlign::Left, None, window, cx)
                        .unwrap();
                    line.paint(origin, px(18.), TextAlign::Left, None, window, cx)
                        .unwrap();
                }
            },
        )
        .size_full()
    }
}

fn frames() -> Vec<&'static str> {
    vec!["labels", "wrapped", "decorated"]
}

#[gpui::bench(inputs = frames(), input_name = "frame", group = "LineLayout", fps = 120)]
fn paint(case: &&str, cx: &mut BenchAppContext) {
    let mut window = cx.add_empty_window();
    window.simulate_resize(size(px(1280.), px(800.)));
    let len = if *case == "labels" { 16 } else { 3200 };
    let view = window.update(|window, cx| {
        let line = Rc::new(shape(window, len, *case == "decorated"));
        window.replace_root(cx, |_, _| TextFrame { line, renders: 0 })
    });
    cx.run_until_idle();
    window.update(|window, _| window.refresh());
    cx.run_until_idle();
    let before = window.update(|_, cx| view.read(cx).renders);
    cx.bench_renderer(view.clone(), |_, window, cx| {
        window.refresh();
        cx.notify();
    });
    window.update(|window, cx| {
        assert!(view.read(cx).renders > before);
        let scene = window.rendered_scene();
        let glyphs = scene.monochrome_sprites.len() + scene.subpixel_sprites.len();
        assert_eq!(glyphs, if len == 16 { 6400 } else { len });
        if *case == "decorated" {
            assert!(scene.quads.len() >= 200 && scene.underlines.len() >= 200);
            let blue = gpui::Hsla::from(rgb(0x2244aa));
            let blue_glyphs = scene
                .monochrome_sprites
                .iter()
                .map(|glyph| glyph.color)
                .chain(scene.subpixel_sprites.iter().map(|glyph| glyph.color))
                .filter(|&color| color == blue)
                .count();
            assert_eq!(blue_glyphs, len / 2);
        }
        window.remove_window();
    });
}

#[derive(Clone, Copy)]
enum Query {
    Position,
    Hit,
    Closest,
    Combined,
}

struct Case(Query, usize);

impl fmt::Display for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.0 {
            Query::Position => "position",
            Query::Hit => "hit",
            Query::Closest => "closest",
            Query::Combined => "combined",
        };
        write!(f, "{name}-{}", self.1)
    }
}

fn cases() -> Vec<Case> {
    [16, 1024, 10240]
        .into_iter()
        .flat_map(|len| {
            [Query::Position, Query::Hit, Query::Closest, Query::Combined]
                .map(|kind| Case(kind, len))
        })
        .collect()
}

#[gpui::bench(inputs = cases(), input_name = "case", group = "LineLayout/query")]
fn query(case: &Case, cx: &mut BenchAppContext) {
    let Case(kind, len) = *case;
    let mut window = cx.add_empty_window();
    let line = window.update(|window, _| shape(window, len, false));
    let height = px(18.);
    let queries = (0..256)
        .map(|i| {
            // Both revisions agree on caret stops before the final glyph.
            let index = (i * 7937 + 7) % (len - 1);
            let mut position = line.position_for_index(index, height).unwrap();
            position.x += px(1.);
            if line.index_for_position(position, height).is_err() {
                position.x = px(1.);
                position.y += height;
            }
            assert_eq!(line.index_for_position(position, height), Ok(index));
            assert_eq!(line.closest_index_for_position(position, height), Ok(index));
            (index, position)
        })
        .collect::<Vec<_>>();
    cx.bench_iter(|_| {
        for &(index, position) in &queries {
            match kind {
                Query::Position => {
                    black_box(line.position_for_index(index, height));
                }
                Query::Hit => {
                    let _ = black_box(line.index_for_position(position, height));
                }
                Query::Closest => {
                    let _ = black_box(line.closest_index_for_position(position, height));
                }
                Query::Combined => {
                    black_box(line.position_for_index(index, height));
                    let _ = black_box(line.index_for_position(position, height));
                    let _ = black_box(line.closest_index_for_position(position, height));
                }
            }
        }
    });
    window.update(|window, _| window.remove_window());
}

gpui::bench_group!(benches, cache_hits, reflow, paint, query);
gpui::bench_main!(benches);
