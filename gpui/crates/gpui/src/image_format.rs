use crate::SharedString;
use std::sync::Arc;

/// The MIME type of an encoded image, independent of the installed decoder.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ImageFormat(SharedString);

impl ImageFormat {
    /// Portable Network Graphics.
    pub const PNG: Self = Self(SharedString::new_static("image/png"));
    /// JPEG.
    pub const JPEG: Self = Self(SharedString::new_static("image/jpeg"));
    /// WebP.
    pub const WEBP: Self = Self(SharedString::new_static("image/webp"));
    /// Graphics Interchange Format.
    pub const GIF: Self = Self(SharedString::new_static("image/gif"));
    /// Scalable Vector Graphics.
    pub const SVG: Self = Self(SharedString::new_static("image/svg+xml"));
    /// Windows bitmap.
    pub const BMP: Self = Self(SharedString::new_static("image/bmp"));
    /// Tagged Image File Format.
    pub const TIFF: Self = Self(SharedString::new_static("image/tiff"));
    /// Windows icon.
    pub const ICO: Self = Self(SharedString::new_static("image/ico"));
    /// Netpbm portable anymap.
    pub const PNM: Self = Self(SharedString::new_static("image/x-portable-anymap"));

    /// Parses an image media type, ignoring parameters and normalizing case and aliases.
    /// The subtype must be a concrete [RFC 6838 restricted name](https://www.rfc-editor.org/rfc/rfc6838#section-4.2).
    pub fn from_mime_type(value: &str) -> Option<Self> {
        let essence = value.split(';').next()?.trim();
        let (kind, subtype) = essence.split_once('/')?;
        if !kind.eq_ignore_ascii_case("image")
            || subtype.len() > 127
            || !subtype.as_bytes().first()?.is_ascii_alphanumeric()
            || !subtype
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&byte))
        {
            return None;
        }
        let mime = essence.to_ascii_lowercase();
        Some(match mime.as_str() {
            "image/jpg" => Self::JPEG,
            "image/tif" => Self::TIFF,
            "image/x-icon" | "image/vnd.microsoft.icon" => Self::ICO,
            _ => Self(mime.into()),
        })
    }

    /// The canonical MIME type without parameters.
    pub fn mime_type(&self) -> &str {
        &self.0
    }

    /// The conventional file extension for a built-in format, or `bin` if unknown.
    #[deprecated(
        since = "0.4.0",
        note = "use ImageFormat::mime_type() and choose a file extension in your application instead"
    )]
    pub fn extension(&self) -> &'static str {
        match self.mime_type() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "image/svg+xml" => "svg",
            "image/bmp" => "bmp",
            "image/tiff" => "tiff",
            "image/ico" => "ico",
            "image/x-portable-anymap" => "pnm",
            _ => "bin",
        }
    }
}

#[allow(non_upper_case_globals)]
impl ImageFormat {
    /// Alias for [`Self::PNG`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::PNG instead")]
    pub const Png: Self = Self::PNG;
    /// Alias for [`Self::JPEG`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::JPEG instead")]
    pub const Jpeg: Self = Self::JPEG;
    /// Alias for [`Self::WEBP`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::WEBP instead")]
    pub const Webp: Self = Self::WEBP;
    /// Alias for [`Self::GIF`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::GIF instead")]
    pub const Gif: Self = Self::GIF;
    /// Alias for [`Self::SVG`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::SVG instead")]
    pub const Svg: Self = Self::SVG;
    /// Alias for [`Self::BMP`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::BMP instead")]
    pub const Bmp: Self = Self::BMP;
    /// Alias for [`Self::TIFF`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::TIFF instead")]
    pub const Tiff: Self = Self::TIFF;
    /// Alias for [`Self::ICO`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::ICO instead")]
    pub const Ico: Self = Self::ICO;
    /// Alias for [`Self::PNM`].
    #[deprecated(since = "0.4.0", note = "use ImageFormat::PNM instead")]
    pub const Pnm: Self = Self::PNM;
}

static BUILT_INS: [ImageFormat; 9] = [
    ImageFormat::PNG,
    ImageFormat::JPEG,
    ImageFormat::WEBP,
    ImageFormat::GIF,
    ImageFormat::SVG,
    ImageFormat::BMP,
    ImageFormat::TIFF,
    ImageFormat::ICO,
    ImageFormat::PNM,
];

/// Iterator over the built-in formats.
pub type ImageFormatIter = std::array::IntoIter<ImageFormat, { BUILT_INS.len() }>;

/// Iterates GPUI's built-in formats, not the capabilities of a particular decoder.
impl strum::IntoEnumIterator for ImageFormat {
    type Iterator = ImageFormatIter;

    fn iter() -> Self::Iterator {
        BUILT_INS.clone().into_iter()
    }
}

/// Preference order when the clipboard offers multiple representations of an image.
/// Formats outside this list are still eligible, in the order offered by the source.
#[derive(Clone, Debug)]
pub struct ClipboardImagePreferences(Arc<[ImageFormat]>);

impl ClipboardImagePreferences {
    /// Prioritizes `formats`, retaining the built-in formats as fallbacks.
    pub fn new(formats: &[ImageFormat]) -> Self {
        let mut ordered = Vec::new();
        for format in formats.iter().chain(&BUILT_INS) {
            if !ordered.contains(format) {
                ordered.push(format.clone());
            }
        }
        Self(ordered.into())
    }

    /// Preferred formats followed by the built-in fallbacks.
    pub fn formats(&self) -> &[ImageFormat] {
        &self.0
    }

    /// Lower ranks are preferred. Unlisted formats share the last rank.
    pub fn rank(&self, format: &ImageFormat) -> usize {
        self.0
            .iter()
            .position(|candidate| candidate == format)
            .unwrap_or(self.0.len())
    }
}

impl Default for ClipboardImagePreferences {
    fn default() -> Self {
        Self(Arc::from(BUILT_INS.as_slice()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Image;

    #[test]
    fn image_mime_types_are_canonical_and_open_ended() {
        let format = ImageFormat::from_mime_type("IMAGE/vnd.Example+Raster; version=1").unwrap();
        assert_eq!(format.mime_type(), "image/vnd.example+raster");
        assert_eq!(
            ImageFormat::from_mime_type("image/JPG"),
            Some(ImageFormat::JPEG)
        );
        assert_eq!(
            ImageFormat::from_mime_type("image/tif"),
            Some(ImageFormat::TIFF)
        );
        assert_eq!(
            ImageFormat::from_mime_type("image/x-icon"),
            Some(ImageFormat::ICO)
        );
        assert_eq!(
            ImageFormat::from_mime_type("image/svg+xml;charset=utf-8"),
            Some(ImageFormat::SVG)
        );
        for invalid in [
            "text/plain",
            "image/*",
            "image/",
            "image/.bad",
            "image/a/b",
            "image/a b",
            "image/a\0b",
        ] {
            assert!(
                ImageFormat::from_mime_type(invalid).is_none(),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn image_cache_identity_includes_declared_format() {
        let bytes = vec![1, 2, 3];
        let image = Image::from_bytes(ImageFormat::PNG, bytes.clone());
        let other = Image::from_bytes(ImageFormat::from_mime_type("image/jxl").unwrap(), bytes);
        assert_ne!(image.id(), other.id());
    }

    #[test]
    fn clipboard_preferences_rank_but_do_not_filter_formats() {
        let jxl = ImageFormat::from_mime_type("image/jxl").unwrap();
        let prefs = ClipboardImagePreferences::new(&[jxl.clone(), ImageFormat::TIFF, jxl.clone()]);
        assert_eq!(
            &prefs.formats()[..3],
            &[jxl, ImageFormat::TIFF, ImageFormat::PNG]
        );
        assert_eq!(prefs.formats().len(), BUILT_INS.len() + 1);
        let unlisted = ImageFormat::from_mime_type("image/custom").unwrap();
        assert!(prefs.rank(&ImageFormat::PNG) < prefs.rank(&unlisted));
        assert_eq!(prefs.rank(&ImageFormat::TIFF), 1);
    }
}
