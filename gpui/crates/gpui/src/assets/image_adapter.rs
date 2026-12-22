use crate::{
    BgraImage, DefaultImageDecoder, ImageCacheError, ImageDecodeLimits, ImageDecoder, ImageFormat,
    ImageFrame, RenderImage, size,
};
use anyhow::{Context as _, Result};
use image::codecs::{gif::GifDecoder, webp::WebPDecoder};
use image::error::UnsupportedErrorKind;
use image::{DynamicImage, Frame, Rgba, RgbaImage};
use smallvec::SmallVec;
use std::io::Cursor;
use std::sync::LazyLock;
use std::time::Duration;

impl BgraImage {
    /// Converts an owned RGBA image to BGRA in place.
    pub fn from_rgba(buffer: RgbaImage) -> Result<Self> {
        let (width, height) = buffer.dimensions();
        let mut pixels = buffer.into_raw_bgra();
        pixels.truncate(width as usize * height as usize * 4);
        Self::from_bgra(width, height, pixels)
    }
}

impl ImageFrame {
    /// Converts an owned RGBA image to a frame in place.
    pub fn from_rgba(buffer: RgbaImage, delay: Duration) -> Result<Self> {
        Ok(Self {
            image: BgraImage::from_rgba(buffer)?,
            delay,
        })
    }
}

impl RenderImage {
    /// Create an image from `image` frames whose channels are already in BGRA order.
    pub fn new(data: impl Into<SmallVec<[Frame; 1]>>) -> Self {
        Self::from_frames(data.into().into_iter().map(|frame| {
            let delay = frame.delay().into();
            let buffer = frame.into_buffer();
            let (width, height) = buffer.dimensions();
            let mut pixels = buffer.into_raw();
            pixels.truncate(width as usize * height as usize * 4);
            ImageFrame {
                image: BgraImage {
                    size: size(width.into(), height.into()),
                    pixels,
                },
                delay,
            }
        }))
    }

    /// Get the delay in `image` units.
    #[deprecated(since = "0.4.0", note = "use frame_duration instead")]
    pub fn delay(&self, frame_index: usize) -> image::Delay {
        image::Delay::from_saturating_duration(self.frame_duration(frame_index))
    }
}

impl From<image::ImageError> for ImageCacheError {
    fn from(value: image::ImageError) -> Self {
        Self::from(anyhow::Error::new(value))
    }
}

/// Distinguishes a missing reader from an error inside a supported format.
fn static_decoder(
    bytes: &[u8],
    format: image::ImageFormat,
) -> Result<Option<impl image::ImageDecoder + '_>> {
    match image::ImageReader::with_format(Cursor::new(bytes), format).into_decoder() {
        Ok(decoder) => Ok(Some(decoder)),
        Err(image::ImageError::Unsupported(error))
            if matches!(error.kind(), UnsupportedErrorKind::Format(_)) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).context("creating image decoder"),
    }
}

/// `image` 0.25 misreports [DDS](https://github.com/image-rs/image/pull/2784)
/// and [AVIF](https://github.com/image-rs/image/pull/2791). A linked reader
/// rejects empty input as malformed rather than reporting a missing format.
fn readable_formats() -> impl Iterator<Item = image::ImageFormat> {
    static FORMATS: LazyLock<Vec<image::ImageFormat>> = LazyLock::new(|| {
        image::ImageFormat::all()
            .filter(|format| match format {
                image::ImageFormat::Dds | image::ImageFormat::Avif => {
                    !matches!(static_decoder(&[], *format), Ok(None))
                }
                other => other.reading_enabled(),
            })
            .collect()
    });
    FORMATS.iter().copied()
}

impl ImageDecoder for DefaultImageDecoder {
    fn formats(&self) -> &[ImageFormat] {
        static FORMATS: LazyLock<Vec<ImageFormat>> = LazyLock::new(|| {
            let mut formats = readable_formats()
                .filter_map(|format| {
                    let mime = if format == image::ImageFormat::Farbfeld {
                        "image/x-farbfeld"
                    } else {
                        format.to_mime_type()
                    };
                    ImageFormat::from_mime_type(mime)
                })
                .collect::<Vec<_>>();
            let preferred = [
                ImageFormat::PNG,
                ImageFormat::JPEG,
                ImageFormat::WEBP,
                ImageFormat::GIF,
            ];
            formats.sort_by_key(|format| {
                preferred
                    .iter()
                    .position(|f| f == format)
                    .unwrap_or(preferred.len())
            });
            formats
        });
        &FORMATS
    }

    fn extensions(&self) -> &'static [&'static str] {
        static EXTENSIONS: LazyLock<Vec<&str>> = LazyLock::new(|| {
            readable_formats()
                .filter(|format| *format != image::ImageFormat::Tga)
                .flat_map(image::ImageFormat::extensions_str)
                .copied()
                .collect()
        });
        &EXTENSIONS
    }

    fn decode(
        &self,
        bytes: &[u8],
        format: Option<&ImageFormat>,
        limits: ImageDecodeLimits,
    ) -> Result<Option<RenderImage>> {
        let format = match format.map(ImageFormat::mime_type) {
            None => image::guess_format(bytes).ok(),
            Some("image/ico") => Some(image::ImageFormat::Ico),
            Some("image/x-farbfeld") => Some(image::ImageFormat::Farbfeld),
            Some(mime) => image::ImageFormat::from_mime_type(mime),
        };
        let Some(format) = format else {
            return Ok(None);
        };
        let ImageDecodeLimits {
            max_image_bytes,
            max_frame_bytes,
        } = limits;
        let image = match format {
            image::ImageFormat::Gif => decode_gif_image(bytes, max_frame_bytes)?,
            image::ImageFormat::WebP => {
                let mut decoder = WebPDecoder::new(Cursor::new(bytes))?;
                if decoder.has_animation() {
                    let _ = decoder.set_background_color(Rgba([0, 0, 0, 0]));
                    decode_animated_frames(decoder, "WebP", max_frame_bytes)?
                } else {
                    decode_static_image(decoder, max_image_bytes)?
                }
            }
            format => {
                let Some(decoder) = static_decoder(bytes, format)? else {
                    return Ok(None);
                };
                decode_static_image(decoder, max_image_bytes)?
            }
        };
        Ok(Some(image))
    }
}

fn rgba_bytes(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(4)
}

fn check_decoded_size(decoder: &impl image::ImageDecoder, max_decoded_bytes: u64) -> Result<()> {
    // `image` only enforces its own limit in `ImageReader::decode`, which we don't use.
    let (width, height) = decoder.dimensions();
    let required_bytes = decoder.total_bytes().max(rgba_bytes(width, height));
    if required_bytes > max_decoded_bytes {
        anyhow::bail!(
            "image of {width}x{height} pixels needs {required_bytes} bytes to decode, \
             which exceeds the limit of {max_decoded_bytes} bytes"
        );
    }
    Ok(())
}

fn decode_static_image(
    mut decoder: impl image::ImageDecoder,
    max_decoded_bytes: u64,
) -> Result<RenderImage> {
    check_decoded_size(&decoder, max_decoded_bytes)?;
    let orientation = decoder
        .orientation()
        .context("reading decoder's orientation")?;
    let mut image = DynamicImage::from_decoder(decoder).context("decoding image")?;
    image.apply_orientation(orientation);

    let frame = ImageFrame::from_rgba(image.into_rgba8(), Duration::ZERO)?;
    Ok(RenderImage::from_frames([frame]))
}

fn decode_animated_frames<'a>(
    decoder: impl image::AnimationDecoder<'a> + image::ImageDecoder,
    format_name: &str,
    max_frame_bytes: u64,
) -> Result<RenderImage> {
    check_decoded_size(&decoder, max_frame_bytes)?;
    let mut frames = SmallVec::new();

    for frame in decoder.into_frames() {
        match frame {
            Ok(frame) => {
                let delay = frame.delay().into();
                frames.push(ImageFrame::from_rgba(frame.into_buffer(), delay)?);
            }
            // Fail the whole image instead of showing an animation with frames missing.
            Err(image::ImageError::Limits(error)) => {
                anyhow::bail!("{format_name} frame exceeds the limit: {error}");
            }
            Err(err) => {
                log::debug!("Skipping {format_name} frame due to decode error: {err}");
            }
        }
    }

    if frames.is_empty() {
        anyhow::bail!("{format_name} could not be decoded: all frames failed");
    }

    Ok(RenderImage::from_frame_data(frames))
}

fn decode_gif_image(bytes: &[u8], max_frame_bytes: u64) -> Result<RenderImage> {
    use image::ImageDecoder as _;

    let mut decoder = GifDecoder::new(Cursor::new(bytes))?;
    // A GIF frame can be larger than the canvas, and the decoder has no limits by default.
    // It holds the frame and up to two canvases at once.
    let (width, height) = decoder.dimensions();
    let canvas_bytes = rgba_bytes(width, height);
    let decoder_budget = canvas_bytes
        .saturating_mul(2)
        .saturating_add(max_frame_bytes);
    let mut limits = image::Limits::no_limits();
    limits.max_alloc = Some(decoder_budget);
    decoder.set_limits(limits)?;
    decode_animated_frames(decoder, "GIF", max_frame_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dds_decodes_with_and_without_a_declared_format() {
        let mut dds = [0u8; 128 + 8];
        dds[..4].copy_from_slice(b"DDS ");
        dds[4..8].copy_from_slice(&124_u32.to_le_bytes());
        dds[8..12].copy_from_slice(&0x81007_u32.to_le_bytes());
        dds[12..16].copy_from_slice(&4_u32.to_le_bytes());
        dds[16..20].copy_from_slice(&4_u32.to_le_bytes());
        dds[20..24].copy_from_slice(&8_u32.to_le_bytes());
        dds[76..80].copy_from_slice(&32_u32.to_le_bytes());
        dds[80..84].copy_from_slice(&4_u32.to_le_bytes());
        dds[84..88].copy_from_slice(b"DXT1");
        dds[108..112].copy_from_slice(&0x1000_u32.to_le_bytes());
        dds[128..130].copy_from_slice(&0xf800_u16.to_le_bytes());

        let format = ImageFormat::from_mime_type("image/vnd-ms.dds").unwrap();
        for declared in [None, Some(&format)] {
            let image = DefaultImageDecoder
                .decode(&dds, declared, ImageDecodeLimits::default())
                .unwrap()
                .unwrap();
            assert_eq!(image.as_bytes(0).unwrap(), [0, 0, 255, 255].repeat(16));
        }
        assert!(DefaultImageDecoder.formats().contains(&format));
        assert!(DefaultImageDecoder.extensions().contains(&"dds"));
    }

    #[test]
    fn avif_support_matches_the_linked_decoder() {
        let bytes = include_bytes!("red.avif");
        let format = ImageFormat::from_mime_type("image/avif").unwrap();
        let available =
            image::load_from_memory_with_format(bytes, image::ImageFormat::Avif).is_ok();
        assert_eq!(DefaultImageDecoder.formats().contains(&format), available);
        assert_eq!(
            DefaultImageDecoder.extensions().contains(&"avif"),
            available
        );
        for declared in [None, Some(&format)] {
            let image = DefaultImageDecoder
                .decode(bytes, declared, ImageDecodeLimits::default())
                .unwrap();
            assert_eq!(image.is_some(), available);
        }
    }

    #[test]
    fn declared_formats_include_codecs_beyond_the_builtin_constants() {
        let decoder = DefaultImageDecoder;
        let qoi = ImageFormat::from_mime_type("image/x-qoi").unwrap();
        assert_eq!(decoder.formats().first(), Some(&ImageFormat::PNG));
        assert!(decoder.formats().contains(&qoi));
        assert!(!decoder.formats().contains(&ImageFormat::SVG));
        let mut bytes = Cursor::new(Vec::new());
        RgbaImage::from_pixel(1, 1, Rgba([1, 2, 3, 255]))
            .write_to(&mut bytes, image::ImageFormat::Qoi)
            .unwrap();
        let decoded = decoder
            .decode(bytes.get_ref(), Some(&qoi), ImageDecodeLimits::default())
            .unwrap()
            .unwrap();
        assert_eq!(decoded.as_bytes(0).unwrap(), [3, 2, 1, 255]);
        let unknown = ImageFormat::from_mime_type("image/x-unknown").unwrap();
        assert!(
            decoder
                .decode(
                    bytes.get_ref(),
                    Some(&unknown),
                    ImageDecodeLimits::default()
                )
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn resource_extensions_exclude_undetectable_formats() {
        let extensions = DefaultImageDecoder.extensions();
        assert!(extensions.contains(&"png"));
        assert!(!extensions.contains(&"tga"));
    }

    #[test]
    fn image_errors_preserve_the_cause_in_other() {
        let error = image::load_from_memory(b"not an image").unwrap_err();
        let ImageCacheError::Other(error) = ImageCacheError::from(error) else {
            panic!("expected a decoder-independent cache error");
        };
        assert!(error.is::<image::ImageError>());
    }

    #[test]
    fn legacy_frames_are_already_bgra() {
        let buffer = RgbaImage::from_pixel(1, 1, Rgba([1, 2, 3, 255]));
        let image = RenderImage::new([Frame::new(buffer)]);
        assert_eq!(image.as_bytes(0).unwrap(), [1, 2, 3, 255]);
    }

    #[test]
    fn decoded_frames_swap_red_and_blue_in_place() {
        let buffer = RgbaImage::from_raw(1, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
        let pixels = buffer.as_ptr();
        let frame = ImageFrame::from_rgba(buffer, Duration::ZERO).unwrap();
        assert_eq!(frame.as_bytes().as_ptr(), pixels);
        assert_eq!(frame.as_bytes(), [3, 2, 1, 255]);
    }
}
