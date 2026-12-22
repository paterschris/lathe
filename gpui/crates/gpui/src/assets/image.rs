use crate::{ImageFormat, RenderImage, SvgRenderer, hash};
use anyhow::Result;
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

/// An image, with a format and certain bytes
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The image format the bytes represent (e.g. PNG)
    pub format: ImageFormat,
    /// The raw image bytes
    pub bytes: Vec<u8>,
    /// The unique ID for the image
    pub id: u64,
}

impl Hash for Image {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let Self {
            format: _,
            bytes: _,
            id,
        } = self;
        state.write_u64(*id);
    }
}

impl Image {
    /// An empty image containing no data
    pub fn empty() -> Self {
        Self::from_bytes(ImageFormat::PNG, Vec::new())
    }

    /// Create an image from a format and bytes
    pub fn from_bytes(format: ImageFormat, bytes: Vec<u8>) -> Self {
        Self {
            id: hash(&(&format, &bytes)),
            format,
            bytes,
        }
    }

    /// Get this image's ID
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Decode with the default decoder. Use [`Self::to_image_data_with`] for a custom decoder.
    pub fn to_image_data(&self, svg_renderer: SvgRenderer) -> Result<Arc<RenderImage>> {
        self.to_image_data_with(svg_renderer, &crate::DefaultImageDecoder)
    }

    /// Decode an image with its declared format, bypassing raster decoding for SVG.
    pub fn to_image_data_with(
        &self,
        svg_renderer: SvgRenderer,
        decoder: &dyn crate::ImageDecoder,
    ) -> Result<Arc<RenderImage>> {
        if self.format == ImageFormat::SVG {
            return Ok(svg_renderer.render_single_frame(&self.bytes, 1.0)?);
        }
        decoder
            .decode(
                &self.bytes,
                Some(&self.format),
                crate::ImageDecodeLimits::default(),
            )?
            .map(Arc::new)
            .ok_or_else(|| anyhow::anyhow!("unsupported image format: {:?}", self.format))
    }

    /// Get the format of the clipboard image
    pub fn format(&self) -> ImageFormat {
        self.format.clone()
    }

    /// Get the raw bytes of the clipboard image
    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

#[cfg(all(test, feature = "image"))]
mod image_tests {
    use super::*;
    use crate::{DefaultImageDecoder, ImageDecodeLimits, ImageDecoder};
    use crate::{NoopTextSystem, size};
    use anyhow::Context as _;
    use image::{DynamicImage, RgbaImage};
    use std::io::Cursor;
    use std::sync::Arc;
    use std::time::Duration;

    fn svg_renderer() -> SvgRenderer {
        SvgRenderer::new(
            Arc::new(()),
            Arc::new(crate::TextSystem::new(Arc::new(NoopTextSystem))),
        )
    }

    #[test]
    fn test_image_to_image_data_applies_exif_orientation() {
        let image = Image::from_bytes(
            ImageFormat::JPEG,
            include_bytes!("../../examples/image/exif-orientation-rotate-180.jpg").to_vec(),
        );

        let render_image = image.to_image_data(svg_renderer()).unwrap();

        assert_eq!(render_image.size(0), size(16.into(), 32.into()));

        let bytes = render_image.as_bytes(0).unwrap();
        assert_eq!(&bytes[..4], &[255, 255, 255, 255]);
        assert_eq!(&bytes[(16 * 32 - 1) * 4..], &[0, 0, 0, 255]);
    }

    #[test]
    fn test_svg_image_to_image_data_converts_to_bgra() {
        let image = Image::from_bytes(
            ImageFormat::SVG,
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1">
<rect width="1" height="1" fill="#38BDF8"/>
</svg>"##
                .to_vec(),
        );

        let render_image = image.to_image_data(svg_renderer()).unwrap();
        let bytes = render_image.as_bytes(0).unwrap();

        for pixel in bytes.chunks_exact(4) {
            assert_eq!(pixel, &[0xF8, 0xBD, 0x38, 0xFF]);
        }
    }

    /// 1x1 2-frame animated WebP (frame 0: red, frame 1: blue, 100ms delay each).
    const ANIMATED_WEBP: &[u8] = &[
        82, 73, 70, 70, 192, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 88, 10, 0, 0, 0, 2, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 65, 78, 73, 77, 6, 0, 0, 0, 255, 255, 255, 255, 0, 0, 65, 78, 77, 70, 72, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0, 2, 86, 80, 56, 32, 48, 0, 0, 0, 208,
        1, 0, 157, 1, 42, 1, 0, 1, 0, 2, 0, 52, 37, 160, 2, 116, 186, 1, 248, 0, 3, 176, 0, 254,
        240, 196, 11, 255, 32, 185, 97, 117, 200, 215, 255, 32, 63, 228, 7, 252, 128, 255, 248,
        242, 0, 0, 0, 65, 78, 77, 70, 68, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0,
        0, 86, 80, 56, 32, 44, 0, 0, 0, 148, 1, 0, 157, 1, 42, 1, 0, 1, 0, 0, 0, 52, 37, 160, 2,
        116, 186, 0, 3, 152, 0, 254, 249, 147, 111, 255, 144, 31, 255, 144, 31, 255, 144, 31, 255,
        32, 63, 226, 23, 123, 32, 48, 0,
    ];

    /// A GIF whose canvas has the given size and whose single frame is 1x1.
    fn gif_with_canvas(width: u16, height: u16) -> Vec<u8> {
        let [width_low, width_high] = width.to_le_bytes();
        let [height_low, height_high] = height.to_le_bytes();
        let mut bytes = b"GIF89a".to_vec();
        // Logical screen descriptor, with a global color table of two entries.
        bytes.extend_from_slice(&[width_low, width_high, height_low, height_high, 0x80, 0, 0]);
        // Global color table: black and white.
        bytes.extend_from_slice(&[0, 0, 0, 0xFF, 0xFF, 0xFF]);
        // Image descriptor of a 1x1 frame at the origin.
        bytes.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        // LZW-compressed pixel data, then the trailer.
        bytes.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00, 0x3B]);
        bytes
    }

    fn encode_image(image: DynamicImage, format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), format)
            .expect("image should encode");
        bytes
    }

    fn assert_too_large<T>(result: Result<T>) {
        match result {
            Err(error) => assert!(error.to_string().contains("exceeds the limit"), "{error}"),
            Ok(_) => panic!("expected a size limit error"),
        }
    }

    fn decode(bytes: &[u8], max_image_bytes: u64, max_frame_bytes: u64) -> Result<RenderImage> {
        let limits = ImageDecodeLimits {
            max_image_bytes,
            max_frame_bytes,
        };
        DefaultImageDecoder
            .decode(bytes, None, limits)?
            .context("unrecognized test image")
    }

    #[test]
    fn test_static_image_over_limit_is_rejected() {
        // 16x32 grayscale, so the RGBA copy needs 2048 bytes.
        let bytes = include_bytes!("../../examples/image/exif-orientation-rotate-180.jpg");

        let image = decode(bytes, 2048, 0).expect("image at the limit should decode");
        assert_eq!(image.frame_count(), 1);
        assert_too_large(decode(bytes, 2047, 0));
    }

    #[test]
    fn test_limit_applies_to_decoder_output() {
        // 2x2 16-bit RGBA: the decoder's output needs 32 bytes and the RGBA copy 16.
        let bytes = encode_image(
            DynamicImage::ImageRgba16(image::ImageBuffer::new(2, 2)),
            image::ImageFormat::Png,
        );

        decode(&bytes, 32, 0).expect("image at the limit should decode");
        assert_too_large(decode(&bytes, 31, 0));
    }

    #[test]
    fn test_static_webp_over_limit_is_rejected() {
        let bytes = encode_image(
            DynamicImage::ImageRgba8(RgbaImage::new(2, 2)),
            image::ImageFormat::WebP,
        );

        // A still image ignores the frame limit, whatever its value.
        let image = decode(&bytes, 16, 0).expect("image at the limit should decode");
        assert_eq!(image.frame_count(), 1);
        assert_too_large(decode(&bytes, 15, u64::MAX));
    }

    #[test]
    fn test_animated_webp_over_limit_is_rejected() {
        // The limit applies to one 1x1 frame, not to the two frames together. An animation
        // ignores the limit for still images, whatever its value.
        let image = decode(ANIMATED_WEBP, 0, 4).expect("frames at the limit should decode");
        assert_eq!(image.frame_count(), 2);
        assert_too_large(decode(ANIMATED_WEBP, u64::MAX, 3));
    }

    #[test]
    fn test_gif_over_limit_is_rejected() {
        let full_frame = gif_with_canvas(1, 1);
        let image = decode(&full_frame, 0, 4).expect("frame at the limit should decode");
        assert_eq!(image.frame_count(), 1);
        assert_too_large(decode(&full_frame, 0, 3));

        // The decoder composites a frame that is smaller than the canvas into a third buffer.
        let partial_frame = gif_with_canvas(2, 2);
        let image = decode(&partial_frame, 0, 16).expect("canvas at the limit should decode");
        assert_eq!(image.frame_count(), 1);
        assert_too_large(decode(&partial_frame, 0, 15));
    }

    #[test]
    fn test_gif_frame_larger_than_canvas_is_limited() {
        let mut bytes = encode_image(
            DynamicImage::ImageRgba8(RgbaImage::new(3, 3)),
            image::ImageFormat::Gif,
        );
        // Shrink the canvas in the header to 1x1 and leave the 3x3 frame as it is.
        bytes[6..10].copy_from_slice(&[1, 0, 1, 0]);

        // The 1x1 canvas always fits, so the limit applies to the 36-byte frame.
        let image = decode(&bytes, 0, 36).expect("frame at the limit should decode");
        assert_eq!(image.frame_count(), 1);
        assert_too_large(decode(&bytes, 0, 35));
    }

    #[test]
    fn test_oversized_header_is_rejected_before_decoding() {
        // The PNM has no pixel data and the GIF has one 1x1 frame, so only the check of the
        // header against the real limits can produce this error.

        // 12000x12000 needs 576 MB as RGBA, which is over the limit for still images.
        let pnm = Image::from_bytes(ImageFormat::PNM, b"P5\n12000 12000\n255\n".to_vec());
        assert_too_large(pnm.to_image_data(svg_renderer()));

        // 6000x6000 needs 144 MB, which is over the limit for animation frames.
        let gif = Image::from_bytes(ImageFormat::GIF, gif_with_canvas(6000, 6000));
        assert_too_large(gif.to_image_data(svg_renderer()));
    }

    #[test]
    fn test_animated_webp_image_to_image_data_decodes_frames() {
        let image = Image::from_bytes(ImageFormat::WEBP, ANIMATED_WEBP.to_vec());
        let render_image = image.to_image_data(svg_renderer()).unwrap();

        assert_eq!(render_image.frame_count(), 2);
        assert_eq!(render_image.size(0), size(1.into(), 1.into()));
        let [blue, _, red, _] = render_image.as_bytes(0).unwrap() else {
            panic!("expected one pixel")
        };
        assert!(red > blue);
        let [blue, _, red, _] = render_image.as_bytes(1).unwrap() else {
            panic!("expected one pixel")
        };
        assert!(blue > red);
        assert_eq!(render_image.frame_duration(0), Duration::from_millis(100));
        assert_eq!(render_image.frame_duration(1), Duration::from_millis(100));
    }
}
