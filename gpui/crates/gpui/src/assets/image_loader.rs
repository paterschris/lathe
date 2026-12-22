use crate::{
    App, Asset, AssetLogger, Image, ImageDecodeLimits, RenderImage, Resource, SharedString,
    SharedUri, file_system::ReadLimit,
};
use anyhow::{Result, anyhow};
use futures::{AsyncReadExt as _, Future};
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request,
    http::header::CONTENT_LENGTH,
};
use std::{io, sync::Arc, time::Duration};
use thiserror::Error;

const MAX_REMOTE_IMAGE_BYTES: u64 = 32 * 1024 * 1024; // 32 MiB

/// Covers the whole request, from sending it to reading the last byte of the body.
/// The app's `HttpClient` enforces it.
const REMOTE_IMAGE_TIMEOUT: Duration = Duration::from_secs(60);

const MAX_LOCAL_IMAGE_BYTES: u64 = 128 * 1024 * 1024; // 128 MiB

/// The error only keeps the first line of a failure response body.
const MAX_ERROR_BODY_BYTES: u64 = 1024; // 1 KiB

/// A type alias to the resource loader that the `img()` element uses.
///
/// Note: that this is only for Resources, like URLs or file paths.
/// Custom loaders, or external images will not use this asset loader
pub type ImgResourceLoader = AssetLogger<ImageAssetLoader>;

#[derive(Clone)]
pub(super) enum MemoryImageLoader {}

impl Asset for MemoryImageLoader {
    type Source = Arc<Image>;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        let decoder = cx.image_decoder().clone();
        async move {
            source
                .to_image_data_with(renderer, &*decoder)
                .map_err(Into::into)
        }
    }
}

/// An image loader for the GPUI asset system
#[derive(Clone)]
pub enum ImageAssetLoader {}

impl Asset for ImageAssetLoader {
    type Source = Resource;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let client = cx.http_client();
        // TODO: Can we make SVGs always rescale?
        // let scale_factor = cx.scale_factor();
        let svg_renderer = cx.svg_renderer();
        let asset_source = cx.asset_source().clone();
        let file_system = cx.file_system().clone();
        let decoder = cx.image_decoder().clone();
        async move {
            let bytes = match &source {
                Resource::Path(path) => {
                    let bytes = file_system
                        .read(path, ReadLimit::Bytes(MAX_LOCAL_IMAGE_BYTES))
                        .await?;
                    if bytes.len() as u64 > MAX_LOCAL_IMAGE_BYTES {
                        return Err(io::Error::from(io::ErrorKind::FileTooLarge).into());
                    }
                    bytes
                }
                Resource::Uri(uri) => {
                    fetch_remote_image(client, uri, MAX_REMOTE_IMAGE_BYTES).await?
                }
                Resource::Embedded(path) => {
                    let data = asset_source.load(path).ok().flatten();
                    if let Some(data) = data {
                        data.to_vec()
                    } else {
                        return Err(ImageCacheError::Asset(
                            format!("Embedded resource not found: {}", path).into(),
                        ));
                    }
                }
            };

            if let Some(image) = decoder.decode(&bytes, None, ImageDecodeLimits::default())? {
                Ok(Arc::new(image))
            } else if let Resource::Path(path) = source {
                let svg = svg_renderer
                    .prepare_svg(&bytes, &path, &*file_system)
                    .await?;
                svg_renderer.render_parsed(&svg, 1.0).map_err(Into::into)
            } else {
                svg_renderer
                    .render_single_frame(&bytes, 1.0)
                    .map_err(Into::into)
            }
        }
    }
}

async fn fetch_remote_image(
    client: Arc<dyn HttpClient>,
    uri: &SharedUri,
    max_bytes: u64,
) -> Result<Vec<u8>, ImageCacheError> {
    use anyhow::Context as _;

    let too_large = || {
        ImageCacheError::from(anyhow!(
            "image at {uri} exceeds the limit of {max_bytes} bytes"
        ))
    };

    let request = Request::get(uri.as_ref())
        .follow_redirects(RedirectPolicy::FollowAll)
        .timeout(REMOTE_IMAGE_TIMEOUT)
        .body(AsyncBody::default())
        .with_context(|| format!("building image request for {uri:?}"))?;
    let mut response = client
        .send(request)
        .await
        .with_context(|| format!("loading image asset from {uri:?}"))?;

    if !response.status().is_success() {
        let mut body = Vec::new();
        response
            .body_mut()
            .take(MAX_ERROR_BODY_BYTES)
            .read_to_end(&mut body)
            .await?;
        let mut body = String::from_utf8_lossy(&body).into_owned();
        let first_line = body.lines().next().unwrap_or("").trim_end();
        body.truncate(first_line.len());
        return Err(ImageCacheError::BadStatus {
            uri: uri.clone(),
            status: response.status(),
            body,
        });
    }

    // The header can be missing or wrong, so the capped read below still enforces the limit.
    let content_length = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if content_length.is_some_and(|length| length > max_bytes) {
        return Err(too_large());
    }

    let mut body = Vec::new();
    response
        .body_mut()
        .take(max_bytes + 1)
        .read_to_end(&mut body)
        .await?;
    if body.len() as u64 > max_bytes {
        return Err(too_large());
    }
    Ok(body)
}

/// An error that can occur when interacting with the image cache.
#[derive(Debug, Error, Clone)]
pub enum ImageCacheError {
    /// A raster decoder error or another error without a dedicated variant.
    #[error("error: {0}")]
    Other(#[from] Arc<anyhow::Error>),
    /// An error that occurred while reading the image from disk.
    #[error("IO error: {0}")]
    Io(Arc<std::io::Error>),
    /// An error that occurred while processing an image.
    #[error("unexpected http status for {uri}: {status}, body: {body}")]
    BadStatus {
        /// The URI of the image.
        uri: SharedUri,
        /// The HTTP status code.
        status: http_client::StatusCode,
        /// The HTTP response body.
        body: String,
    },
    /// An error that occurred while processing an asset.
    #[error("asset error: {0}")]
    Asset(SharedString),
    /// Legacy error variant. Raster decoder errors are returned as [`Self::Other`].
    #[cfg(feature = "image")]
    #[deprecated(since = "0.4.0", note = "use ImageCacheError::Other instead")]
    #[error("image error: {0}")]
    Image(Arc<image::ImageError>),
    /// An error that occurred while processing an SVG.
    #[error("svg error: {0}")]
    Usvg(Arc<usvg::Error>),
}

impl From<anyhow::Error> for ImageCacheError {
    fn from(value: anyhow::Error) -> Self {
        Self::Other(Arc::new(value))
    }
}

impl From<io::Error> for ImageCacheError {
    fn from(value: io::Error) -> Self {
        Self::Io(Arc::new(value))
    }
}

impl From<usvg::Error> for ImageCacheError {
    fn from(value: usvg::Error) -> Self {
        Self::Usvg(Arc::new(value))
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod remote {
    use super::*;
    use crate::{Img, TestAppContext};
    use futures::{AsyncRead, executor::block_on};
    use http_client::{FakeHttpClient, RequestTimeout, Response};
    use std::path::Path;
    use std::{pin::Pin, task::Poll};

    fn test_uri() -> SharedUri {
        SharedUri::from("https://example.com/image.png")
    }

    fn client_with_response(
        status: u16,
        content_length: Option<u64>,
        body: impl Fn() -> AsyncBody + Send + Sync + 'static,
    ) -> Arc<dyn HttpClient> {
        let body = Arc::new(body);
        FakeHttpClient::create(move |_| {
            let body = body.clone();
            async move {
                let mut response = Response::builder().status(status);
                if let Some(content_length) = content_length {
                    response = response.header(CONTENT_LENGTH, content_length);
                }
                Ok(response.body(body())?)
            }
        })
    }

    fn assert_too_large(result: Result<Vec<u8>, ImageCacheError>) {
        match result {
            Err(ImageCacheError::Other(error)) => {
                assert!(error.to_string().contains("exceeds the limit"), "{error}")
            }
            other => panic!("expected a size limit error, got {other:?}"),
        }
    }

    #[test]
    fn headless_decoder_handles_resources_and_declared_formats() {
        use crate::{ImageDecoder, ImageFormat, ImageFrame};

        struct Decoder([ImageFormat; 1]);

        impl ImageDecoder for Decoder {
            fn formats(&self) -> &[ImageFormat] {
                &self.0
            }

            fn extensions(&self) -> &'static [&'static str] {
                &["custom"]
            }

            fn decode(
                &self,
                bytes: &[u8],
                format: Option<&ImageFormat>,
                limits: ImageDecodeLimits,
            ) -> Result<Option<RenderImage>> {
                assert_eq!(limits.max_image_bytes, 512 * 1024 * 1024);
                assert_eq!(limits.max_frame_bytes, 128 * 1024 * 1024);
                assert_eq!(bytes, b"custom");
                let pixel = match format {
                    None => vec![1, 2, 3, 255],
                    Some(format) if self.formats().contains(format) => vec![4, 5, 6, 255],
                    Some(other) => panic!("unexpected format: {other:?}"),
                };
                Ok(Some(RenderImage::from_frames([ImageFrame::from_bgra(
                    1,
                    1,
                    pixel,
                    Duration::ZERO,
                )?])))
            }
        }

        let mut cx = crate::HeadlessAppContext::new(Arc::new(crate::NoopTextSystem::new()));
        let resource = Resource::Uri(test_uri());
        let format = ImageFormat::from_mime_type("image/x-custom").unwrap();
        let image = Arc::new(Image::from_bytes(format.clone(), b"custom".to_vec()));
        cx.update(|cx| {
            cx.set_image_decoder(Arc::new(Decoder([format])));
            assert!(Img::extensions_for(cx).eq(["custom", "svg"]));
            cx.set_http_client(client_with_response(200, None, || {
                AsyncBody::from("custom")
            }));
            assert!(cx.fetch_asset::<ImageAssetLoader>(&resource).is_none());
            assert!(cx.fetch_asset::<MemoryImageLoader>(&image).is_none());
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let resource = cx
                .fetch_asset::<ImageAssetLoader>(&resource)
                .unwrap()
                .unwrap();
            let image = cx
                .fetch_asset::<MemoryImageLoader>(&image)
                .unwrap()
                .unwrap();
            assert_eq!(resource.as_bytes(0).unwrap(), [1, 2, 3, 255]);
            assert_eq!(image.as_bytes(0).unwrap(), [4, 5, 6, 255]);
        });
    }

    #[crate::test]
    fn decoder_error_does_not_fall_back_to_svg(cx: &mut TestAppContext) {
        struct Reject;
        impl crate::ImageDecoder for Reject {
            fn decode(
                &self,
                _: &[u8],
                _: Option<&crate::ImageFormat>,
                _: ImageDecodeLimits,
            ) -> Result<Option<RenderImage>> {
                anyhow::bail!("rejected")
            }
        }

        cx.set_image_decoder(Arc::new(Reject));
        let source = Resource::Uri(test_uri());
        cx.update(|cx| {
            cx.set_http_client(client_with_response(200, None, || {
                AsyncBody::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#)
            }));
            assert!(cx.fetch_asset::<ImageAssetLoader>(&source).is_none());
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let result = cx.fetch_asset::<ImageAssetLoader>(&source).unwrap();
            assert!(
                matches!(result, Err(ImageCacheError::Other(err)) if err.to_string() == "rejected")
            );
        });
    }

    #[crate::test]
    fn downloaded_svg_cannot_request_local_files(cx: &mut TestAppContext) {
        struct NoReads;

        impl crate::file_system::FileSystem for NoReads {
            fn read<'a>(
                &'a self,
                path: &'a Path,
                _: ReadLimit,
            ) -> futures::future::BoxFuture<'a, io::Result<Vec<u8>>> {
                panic!("unexpected local read: {}", path.display())
            }
        }

        cx.set_file_system(Arc::new(NoReads));
        let source = Resource::Uri(test_uri());
        cx.update(|cx| {
            cx.set_http_client(client_with_response(200, None, || {
                AsyncBody::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image href="local.png" width="10" height="10"/></svg>"#)
            }));
            assert!(cx.fetch_asset::<ImageAssetLoader>(&source).is_none());
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let image = cx
                .fetch_asset::<ImageAssetLoader>(&source)
                .unwrap()
                .unwrap();
            assert!(image.as_bytes(0).unwrap().iter().all(|byte| *byte == 0));
        });
    }

    struct UnreadableBody;

    impl AsyncRead for UnreadableBody {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            panic!("body should not be read")
        }
    }

    /// A body that panics if read past `prefix`. A broken read cap then fails the test
    /// instead of exhausting memory.
    fn prefix_then_unreadable(prefix: Vec<u8>) -> AsyncBody {
        AsyncBody::from_reader(futures::AsyncReadExt::chain(
            futures::io::Cursor::new(prefix),
            UnreadableBody,
        ))
    }

    #[test]
    fn reading_stops_one_byte_past_the_limit() {
        let client = client_with_response(200, None, || prefix_then_unreadable(vec![0; 1025]));
        assert_too_large(block_on(fetch_remote_image(client, &test_uri(), 1024)));
    }

    #[test]
    fn body_at_limit_is_accepted() {
        let limit = 16;
        let client = client_with_response(200, None, move || {
            AsyncBody::from_reader(futures::io::Cursor::new(vec![0; limit]))
        });
        let body = block_on(fetch_remote_image(client, &test_uri(), limit as u64))
            .expect("body at the limit should be accepted");
        assert_eq!(body.len(), limit);
    }

    #[test]
    fn oversized_content_length_is_rejected_before_reading() {
        let client =
            client_with_response(200, Some(1025), || AsyncBody::from_reader(UnreadableBody));
        assert_too_large(block_on(fetch_remote_image(client, &test_uri(), 1024)));
    }

    #[test]
    fn failure_status_reports_first_line_of_body() {
        let client = client_with_response(404, None, || {
            AsyncBody::from(b"not found\nmore details".as_slice())
        });
        match block_on(fetch_remote_image(client, &test_uri(), 1024)) {
            Err(ImageCacheError::BadStatus { uri, status, body }) => {
                assert_eq!(uri, test_uri());
                assert_eq!(status.as_u16(), 404);
                assert_eq!(body, "not found");
            }
            other => panic!("expected a bad status error, got {other:?}"),
        }

        let client = client_with_response(500, None, || {
            prefix_then_unreadable(vec![b'a'; MAX_ERROR_BODY_BYTES as usize])
        });
        match block_on(fetch_remote_image(client, &test_uri(), 1024)) {
            Err(ImageCacheError::BadStatus { status, body, .. }) => {
                assert_eq!(status.as_u16(), 500);
                assert_eq!(body.len() as u64, MAX_ERROR_BODY_BYTES);
            }
            other => panic!("expected a bad status error, got {other:?}"),
        }
    }

    #[test]
    fn remote_image_request_has_timeout() {
        let timeout = Arc::new(std::sync::Mutex::new(None));
        let client = FakeHttpClient::create({
            let timeout = timeout.clone();
            move |request| {
                *timeout.lock().unwrap() = request.extensions().get::<RequestTimeout>().cloned();
                async {
                    Ok(Response::builder()
                        .status(200)
                        .body(AsyncBody::from(vec![0]))?)
                }
            }
        });
        block_on(fetch_remote_image(client, &test_uri(), 1024)).unwrap();
        assert_eq!(
            *timeout.lock().unwrap(),
            Some(RequestTimeout(REMOTE_IMAGE_TIMEOUT))
        );
    }
}
