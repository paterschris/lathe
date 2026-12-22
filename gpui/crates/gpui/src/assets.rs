use crate::{DevicePixels, ImageFormat, Pixels, Result, SharedString, Size, size};
use smallvec::SmallVec;

use std::{
    borrow::Cow,
    fmt,
    hash::Hash,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
    time::Duration,
};

mod image;
#[cfg(feature = "image")]
mod image_adapter;
mod image_cache;
mod image_loader;
mod image_source;

pub use image::Image;
pub use image_cache::{
    AnyImageCache, ImageCache, ImageCacheItem, ImageCacheProvider, RetainAllImageCache,
    RetainAllImageCacheProvider, retain_all,
};
pub use image_loader::{ImageAssetLoader, ImageCacheError, ImgResourceLoader};
pub use image_source::ImageSource;

/// Allocation limits a decoder must enforce before allocating pixel buffers.
#[derive(Clone, Copy, Debug)]
pub struct ImageDecodeLimits {
    /// Maximum bytes for either the decoder output or the BGRA copy of a still image.
    pub max_image_bytes: u64,
    /// Maximum bytes per animation frame, since all frames are retained.
    pub max_frame_bytes: u64,
}

impl Default for ImageDecodeLimits {
    fn default() -> Self {
        Self {
            max_image_bytes: 512 * 1024 * 1024,
            max_frame_bytes: 128 * 1024 * 1024,
        }
    }
}

/// Decodes raster images on the asset loader's background task.
pub trait ImageDecoder: Send + Sync + 'static {
    /// Use the supplied format for clipboard images and detect it for other resources.
    /// Return `Ok(None)` for unrecognized bytes so GPUI can try SVG. Return an error
    /// for recognized but invalid data. Enforce `limits` before allocating frames.
    fn decode(
        &self,
        bytes: &[u8],
        format: Option<&ImageFormat>,
        limits: ImageDecodeLimits,
    ) -> Result<Option<RenderImage>>;

    /// Declared raster formats this decoder accepts, most preferred first.
    /// This does not restrict which encoded images the clipboard can carry.
    fn formats(&self) -> &[ImageFormat] {
        &[]
    }

    /// Raster extensions without leading dots, excluding SVG.
    fn extensions(&self) -> &'static [&'static str] {
        &[]
    }
}

/// GPUI's built-in decoder. Without the `image` feature it recognizes no raster formats.
pub struct DefaultImageDecoder;

#[cfg(not(feature = "image"))]
impl ImageDecoder for DefaultImageDecoder {
    fn decode(
        &self,
        _: &[u8],
        _: Option<&ImageFormat>,
        _: ImageDecodeLimits,
    ) -> Result<Option<RenderImage>> {
        Ok(None)
    }
}

/// A source of assets for this app to use.
pub trait AssetSource: 'static + Send + Sync {
    /// Load the given asset from the source path.
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>>;

    /// List the assets at the given path.
    fn list(&self, path: &str) -> Result<Vec<SharedString>>;
}

impl AssetSource for () {
    fn load(&self, _path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

/// A unique identifier for the image cache
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ImageId(pub usize);

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
#[expect(missing_docs)]
pub struct RenderImageParams {
    pub image_id: ImageId,
    pub frame_index: usize,
}

/// Tightly packed, straight-alpha BGRA8 pixels in top-to-bottom row order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BgraImage {
    size: Size<DevicePixels>,
    pixels: Vec<u8>,
}

impl BgraImage {
    /// Dimensions in device pixels.
    pub fn size(&self) -> Size<DevicePixels> {
        self.size
    }

    /// Tightly packed BGRA8 pixels in row-major order.
    pub fn as_bytes(&self) -> &[u8] {
        &self.pixels
    }

    /// Returns the pixels as `[blue, green, red, alpha]` arrays in row-major order.
    pub fn pixels(&self) -> &[[u8; 4]] {
        self.pixels.as_chunks().0
    }

    /// Returns the backing BGRA8 buffer without copying.
    pub fn into_bytes(self) -> Vec<u8> {
        self.pixels
    }

    /// Converts the premultiplied BGRA8 output of a transparent render target in place.
    pub fn from_premultiplied_bgra(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self> {
        let mut image = Self::from_bgra(width, height, pixels)?;
        for pixel in image.pixels.chunks_exact_mut(4) {
            crate::color::unpremultiply(pixel);
        }
        Ok(image)
    }

    /// Takes ownership of exactly `width * height * 4` bytes without copying.
    pub fn from_bgra(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self> {
        anyhow::ensure!(
            width > 0
                && height > 0
                && (u64::from(width) * u64::from(height)).checked_mul(4)
                    == Some(pixels.len() as u64),
            "invalid BGRA buffer for {width}x{height} frame"
        );
        Ok(Self {
            size: size(
                DevicePixels(width.try_into()?),
                DevicePixels(height.try_into()?),
            ),
            pixels,
        })
    }
}

/// One full image and its playback duration.
#[derive(Clone, Debug)]
pub struct ImageFrame {
    /// The frame's pixels.
    pub image: BgraImage,
    /// Time to display this frame.
    pub delay: Duration,
}

impl ImageFrame {
    /// Takes ownership of a tightly packed BGRA8 frame.
    pub fn from_bgra(width: u32, height: u32, pixels: Vec<u8>, delay: Duration) -> Result<Self> {
        Ok(Self {
            image: BgraImage::from_bgra(width, height, pixels)?,
            delay,
        })
    }

    /// Dimensions in device pixels.
    pub fn size(&self) -> Size<DevicePixels> {
        self.image.size()
    }

    /// Tightly packed BGRA8 pixels in row-major order.
    pub fn as_bytes(&self) -> &[u8] {
        self.image.as_bytes()
    }
}

/// A cached and processed image, in BGRA format
pub struct RenderImage {
    /// The ID associated with this image
    pub id: ImageId,
    /// The scale factor of this image on render.
    pub(crate) scale_factor: f32,
    data: SmallVec<[ImageFrame; 1]>,
}

impl PartialEq for RenderImage {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            id,
            scale_factor: _,
            data: _,
        } = self;
        *id == other.id
    }
}

impl Eq for RenderImage {}

impl RenderImage {
    /// Create a still image or animation in playback order.
    pub fn from_frames(data: impl IntoIterator<Item = ImageFrame>) -> Self {
        Self::from_frame_data(data.into_iter().collect())
    }

    fn from_frame_data(data: SmallVec<[ImageFrame; 1]>) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

        Self {
            id: ImageId(NEXT_ID.fetch_add(1, SeqCst)),
            scale_factor: 1.0,
            data,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(frame_count: usize, width: u32, height: u32) -> Self {
        let pixels = vec![0; (width * height * 4) as usize];
        let frame = ImageFrame::from_bgra(width, height, pixels, Duration::ZERO).unwrap();
        Self::from_frames(std::iter::repeat_n(frame, frame_count))
    }

    /// Convert this image into a byte slice.
    pub fn as_bytes(&self, frame_index: usize) -> Option<&[u8]> {
        self.data.get(frame_index).map(ImageFrame::as_bytes)
    }

    /// Get the size of this image, in pixels.
    pub fn size(&self, frame_index: usize) -> Size<DevicePixels> {
        self.data
            .get(frame_index)
            .map(ImageFrame::size)
            .unwrap_or_default()
    }

    /// Get the size of this image, in pixels for display, adjusted for the scale factor.
    pub(crate) fn render_size(&self, frame_index: usize) -> Size<Pixels> {
        self.size(frame_index)
            .map(|v| (v.0 as f32 / self.scale_factor).into())
    }

    /// Get the delay of this frame from the previous
    pub fn frame_duration(&self, frame_index: usize) -> Duration {
        self.data
            .get(frame_index)
            .map(|frame| frame.delay)
            .unwrap_or(Duration::from_millis(100))
    }

    /// Get the number of frames for this image.
    pub fn frame_count(&self) -> usize {
        self.data.len()
    }
}

impl fmt::Debug for RenderImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageData")
            .field("id", &self.id)
            .field("size", &self.data.first().map(ImageFrame::size))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_readback_preserves_bgra_order_and_reuses_the_buffer() {
        let pixels = vec![16, 32, 85, 85, 0, 0, 0, 0, 1, 2, 3, 255];
        let ptr = pixels.as_ptr();
        let image = BgraImage::from_premultiplied_bgra(3, 1, pixels).unwrap();
        assert_eq!(image.pixels(), &[[48, 96, 255, 85], [0; 4], [1, 2, 3, 255]]);
        let pixels = image.into_bytes();
        assert_eq!(pixels.as_ptr(), ptr);
    }

    #[test]
    fn frames_require_exactly_four_bytes_per_pixel() {
        for (width, height, len) in [(0, 1, 0), (1, 1, 3), (1, 1, 5), (u32::MAX, u32::MAX, 4)] {
            assert!(ImageFrame::from_bgra(width, height, vec![0; len], Duration::ZERO).is_err());
        }
    }

    #[test]
    fn empty_render_image_does_not_panic() {
        let image = RenderImage::from_frames([]);
        assert_eq!(image.frame_count(), 0);
        assert_eq!(image.size(0), Size::default());
        assert_eq!(image.as_bytes(0), None);
        assert_eq!(image.render_size(0), Size::default());
        assert_eq!(image.frame_duration(0), Duration::from_millis(100));
        let _ = format!("{image:?}");
    }
}
