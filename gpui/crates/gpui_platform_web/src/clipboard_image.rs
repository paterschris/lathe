use gpui::{ClipboardImagePreferences, Image, ImageFormat};

pub(crate) struct ClipboardImageType {
    format: ImageFormat,
    type_key: String,
    entry_index: usize,
}

impl ClipboardImageType {
    pub(crate) fn parse(type_key: String, entry_index: usize) -> Option<Self> {
        let mime_type = type_key.strip_prefix("web ").unwrap_or(&type_key);
        let format = ImageFormat::from_mime_type(mime_type)?;
        Some(Self {
            format,
            type_key,
            entry_index,
        })
    }
}

pub(crate) async fn read_preferred_image(
    mut image_types: Vec<ClipboardImageType>,
    preferences: &ClipboardImagePreferences,
    mut read_bytes: impl AsyncFnMut(&str) -> Option<Vec<u8>>,
) -> Option<(usize, Image)> {
    image_types.sort_by_key(|image_type| preferences.rank(&image_type.format));
    for ClipboardImageType {
        format,
        type_key,
        entry_index,
    } in image_types
    {
        let Some(bytes) = read_bytes(&type_key)
            .await
            .filter(|bytes| !bytes.is_empty())
        else {
            continue;
        };
        return Some((entry_index, Image::from_bytes(format, bytes)));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;

    #[test]
    fn preferred_custom_image_uses_the_original_browser_type_key() {
        let custom_key = "web Image/JXL; example=value";
        let format = ImageFormat::from_mime_type("image/jxl").unwrap();
        let preferences = ClipboardImagePreferences::new(std::slice::from_ref(&format));
        let image_types = ["image/png", custom_key]
            .into_iter()
            .enumerate()
            .filter_map(|(index, key)| ClipboardImageType::parse(key.into(), index))
            .collect();
        let (index, image) = block_on(read_preferred_image(
            image_types,
            &preferences,
            async |key| {
                assert_eq!(key, custom_key);
                Some(vec![1])
            },
        ))
        .expect("expected a custom image");
        assert_eq!(index, 1);
        assert_eq!(image.format, format);
        assert_eq!(image.bytes, [1]);
    }

    #[test]
    fn empty_preferred_image_falls_back_to_the_next_representation() {
        let image_types = ["image/jpeg", "image/png"]
            .into_iter()
            .enumerate()
            .filter_map(|(index, key)| ClipboardImageType::parse(key.into(), index))
            .collect();
        let preferences = ClipboardImagePreferences::default();
        let mut keys = ["image/png", "image/jpeg"].into_iter();
        let (index, image) = block_on(read_preferred_image(
            image_types,
            &preferences,
            async |key| {
                assert_eq!(keys.next(), Some(key));
                Some(if key == "image/png" { vec![] } else { vec![1] })
            },
        ))
        .expect("expected a fallback image");
        assert_eq!(index, 0);
        assert_eq!(image.format, ImageFormat::JPEG);
        assert_eq!(image.bytes, [1]);
    }
}
