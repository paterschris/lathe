use std::ffi::CStr;
use std::fmt::Write as _;
use std::path::PathBuf;

use objc2::{class, msg_send, rc::Retained};
#[expect(
    deprecated,
    reason = "Preserve the existing file-copy pasteboard format"
)]
use objc2_app_kit::NSFilenamesPboardType;
use objc2_app_kit::{NSPasteboard, NSPasteboardNameFind, NSPasteboardTypeString};
use objc2_foundation::{NSArray, NSData, NSString};
use objc2_uniform_type_identifiers::UTType;
use smallvec::SmallVec;

use gpui::{
    ClipboardEntry, ClipboardImagePreferences, ClipboardItem, ClipboardString, ExternalPaths,
    Image, ImageFormat,
};

const BUILTIN_IMAGE_TYPES: [(ImageFormat, &str); 9] = [
    (ImageFormat::PNG, "public.png"),
    (ImageFormat::JPEG, "public.jpeg"),
    (ImageFormat::WEBP, "org.webmproject.webp"),
    (ImageFormat::GIF, "com.compuserve.gif"),
    (ImageFormat::SVG, "public.svg-image"),
    (ImageFormat::BMP, "com.microsoft.bmp"),
    (ImageFormat::TIFF, "public.tiff"),
    (ImageFormat::ICO, "com.microsoft.ico"),
    (ImageFormat::PNM, "public.pbm"),
];

const PRIVATE_IMAGE_TYPE_PREFIX: &str = "dev.gpui.image.";

pub(crate) struct Pasteboard {
    inner: Retained<NSPasteboard>,
    text_hash_type: Retained<NSString>,
    metadata_type: Retained<NSString>,
}

impl Pasteboard {
    pub(crate) fn general() -> Option<Self> {
        let pasteboard: Option<Retained<NSPasteboard>> =
            unsafe { msg_send![class!(NSPasteboard), generalPasteboard] };
        pasteboard.map(Self::new)
    }

    pub(crate) fn find() -> Option<Self> {
        let pasteboard: Option<Retained<NSPasteboard>> =
            unsafe { msg_send![class!(NSPasteboard), pasteboardWithName: NSPasteboardNameFind] };
        pasteboard.map(Self::new)
    }

    fn new(inner: Retained<NSPasteboard>) -> Self {
        // These constructors return autoreleased objects, but a Pasteboard can
        // outlive the autorelease pool in which it was created.
        Self {
            inner,
            text_hash_type: NSString::from_str("zed-text-hash"),
            metadata_type: NSString::from_str("zed-metadata"),
        }
    }

    pub(crate) fn read(
        &self,
        image_preferences: &ClipboardImagePreferences,
    ) -> Option<ClipboardItem> {
        // SAFETY: The property list and its elements are checked before using their typed APIs.
        unsafe {
            // Check for file paths first
            #[expect(
                deprecated,
                reason = "Preserve the existing file-copy pasteboard format"
            )]
            let filenames = self.inner.propertyListForType(NSFilenamesPboardType);
            if let Some(filenames) = filenames
                .as_ref()
                .and_then(|filenames| filenames.downcast_ref::<NSArray>())
            {
                let mut paths = SmallVec::new();
                for file in filenames {
                    if let Some(file) = file.downcast_ref::<NSString>() {
                        let path = file.UTF8String();
                        if path.is_null() {
                            continue;
                        }
                        let path = CStr::from_ptr(path).to_string_lossy().into_owned();
                        paths.push(PathBuf::from(path));
                    }
                }
                if !paths.is_empty() {
                    let mut entries = vec![ClipboardEntry::ExternalPaths(ExternalPaths(paths))];

                    // Also include the string representation so text editors can
                    // paste the path as text.
                    if let Some(string_item) = self.read_string_from_pasteboard() {
                        entries.push(string_item);
                    }

                    return Some(ClipboardItem { entries });
                }
            }

            // Next, check for a plain string.
            if let Some(string_entry) = self.read_string_from_pasteboard() {
                return Some(ClipboardItem {
                    entries: vec![string_entry],
                });
            }
        }

        self.read_image(image_preferences).map(ClipboardItem::from)
    }

    fn read_image(&self, preferences: &ClipboardImagePreferences) -> Option<Image> {
        let types = self.inner.types()?;
        let mut candidates = types
            .iter()
            .filter_map(|kind| Some((image_format_for_type(&kind)?, kind)))
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(format, _kind)| preferences.rank(format));
        candidates.into_iter().find_map(|(format, kind)| {
            let bytes = self
                .data_for_type(&kind)
                .filter(|bytes| !bytes.is_empty())?;
            Some(Image::from_bytes(format, bytes))
        })
    }

    fn read_string_from_pasteboard(&self) -> Option<ClipboardEntry> {
        let pasteboard_types = self.inner.types()?;
        let string_type = NSString::from_str("public.utf8-plain-text");

        if !pasteboard_types.containsObject(&string_type) {
            return None;
        }

        let text_bytes = self.data_for_type(&string_type)?;

        let text = String::from_utf8_lossy(&text_bytes).to_string();
        let metadata = self
            .data_for_type(&self.text_hash_type)
            .and_then(|hash_bytes| {
                let hash_bytes = hash_bytes.as_slice().try_into().ok()?;
                let hash = u64::from_be_bytes(hash_bytes);
                let metadata = self.data_for_type(&self.metadata_type)?;

                if hash == ClipboardString::text_hash(&text) {
                    String::from_utf8(metadata).ok()
                } else {
                    None
                }
            });

        Some(ClipboardEntry::String(ClipboardString { text, metadata }))
    }

    fn data_for_type(&self, kind: &NSString) -> Option<Vec<u8>> {
        self.inner.dataForType(kind).map(|data| data.to_vec())
    }

    pub(crate) fn write(&self, item: ClipboardItem) {
        if let [ClipboardEntry::Image(image)] = item.entries.as_slice() {
            self.write_image(image);
            return;
        }

        let mut filenames = Vec::new();
        let mut text: Option<ClipboardString> = None;
        for entry in item.entries {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => {
                    for path in paths.paths() {
                        // Never replace the clipboard with a partial list or a different filename.
                        let Some(path) = path.to_str().filter(|path| !path.contains('\0')) else {
                            return;
                        };
                        filenames.push(NSString::from_str(path));
                    }
                }
                ClipboardEntry::String(string) => {
                    if let Some(combined) = &mut text {
                        combined.text.push_str(&string.text);
                        if combined.metadata.is_none() {
                            combined.metadata = string.metadata;
                        }
                    } else {
                        text = Some(string);
                    }
                }
                // Images are only supported as standalone clipboard items.
                ClipboardEntry::Image(_) => {}
            }
        }

        self.inner.clearContents();
        if !filenames.is_empty() {
            self.write_files(&filenames);
        }
        if let Some(text) = text {
            self.write_plaintext(&text);
        }
    }

    fn write_files(&self, filenames: &[Retained<NSString>]) {
        let paths_array = NSArray::from_retained_slice(filenames);
        #[expect(
            deprecated,
            reason = "Preserve the existing file-copy pasteboard format"
        )]
        // SAFETY: AppKit provides a process-lifetime type constant, and the
        // retained array contains only strings, which are valid property list values.
        unsafe {
            self.inner
                .setPropertyList_forType(&paths_array, NSFilenamesPboardType);
        }
    }

    fn write_plaintext(&self, string: &ClipboardString) {
        // SAFETY: NSPasteboardTypeString is an immutable AppKit constant.
        unsafe {
            let text_bytes = NSData::with_bytes(string.text.as_bytes());
            self.inner
                .setData_forType(Some(&text_bytes), NSPasteboardTypeString);

            if let Some(metadata) = string.metadata.as_ref() {
                let hash_bytes = ClipboardString::text_hash(&string.text).to_be_bytes();
                let hash_bytes = NSData::with_bytes(&hash_bytes);
                self.inner
                    .setData_forType(Some(&hash_bytes), &self.text_hash_type);

                let metadata_bytes = NSData::with_bytes(metadata.as_bytes());
                self.inner
                    .setData_forType(Some(&metadata_bytes), &self.metadata_type);
            }
        }
    }

    fn write_image(&self, image: &Image) {
        self.inner.clearContents();

        let bytes = NSData::with_bytes(&image.bytes);
        let kind = pasteboard_type_for_image(&image.format);

        self.inner.setData_forType(Some(&bytes), &kind);
    }
}

fn image_format_for_type(kind: &NSString) -> Option<ImageFormat> {
    let identifier = kind.to_string();
    for (format, builtin_identifier) in BUILTIN_IMAGE_TYPES {
        if identifier == builtin_identifier {
            return Some(format);
        }
    }

    if let Some(encoded) = identifier.strip_prefix(PRIVATE_IMAGE_TYPE_PREFIX) {
        if !encoded.len().is_multiple_of(2) {
            return None;
        }
        let mime = (0..encoded.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(encoded.get(index..index + 2)?, 16).ok())
            .collect::<Option<Vec<_>>>()?;
        return ImageFormat::from_mime_type(std::str::from_utf8(&mime).ok()?);
    }

    let kind = UTType::typeWithIdentifier(kind)?;
    let mime = kind.preferredMIMEType()?.to_string();
    ImageFormat::from_mime_type(&mime)
}

fn pasteboard_type_for_image(format: &ImageFormat) -> Retained<NSString> {
    for (builtin_format, identifier) in BUILTIN_IMAGE_TYPES {
        if format == &builtin_format {
            return NSString::from_str(identifier);
        }
    }

    let mime = format.mime_type();
    if let Some(kind) = UTType::typeWithMIMEType(&NSString::from_str(mime))
        && !kind.isDynamic()
    {
        let identifier = kind.identifier();
        if image_format_for_type(&identifier).as_ref() == Some(format) {
            return identifier;
        }
    }

    let mut identifier = String::from(PRIVATE_IMAGE_TYPE_PREFIX);
    for byte in mime.bytes() {
        write!(&mut identifier, "{byte:02x}").expect("writing to a String cannot fail");
    }
    NSString::from_str(&identifier)
}

#[cfg(test)]
mod tests {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSPasteboardTypePNG;

    use super::*;

    /// A private named pasteboard for one test, released when dropped.
    ///
    /// Named pasteboards are shared system-wide, so the name includes the test
    /// and the process: concurrent test runs on one machine then never share a
    /// pasteboard, while names stay predictable within a run.
    struct TestPasteboard(Pasteboard);

    impl TestPasteboard {
        fn new(test_name: &str) -> Self {
            let name = NSString::from_str(&format!(
                "zed-test-pasteboard-{}-{test_name}",
                std::process::id()
            ));
            let pasteboard = Pasteboard::new(NSPasteboard::pasteboardWithName(&name));
            // A crashed earlier run whose process ID was reused may have left
            // contents behind.
            pasteboard.inner.clearContents();
            Self(pasteboard)
        }

        fn read(&self) -> Option<ClipboardItem> {
            self.0.read(&ClipboardImagePreferences::default())
        }
    }

    impl std::ops::Deref for TestPasteboard {
        type Target = Pasteboard;

        fn deref(&self) -> &Pasteboard {
            &self.0
        }
    }

    impl Drop for TestPasteboard {
        fn drop(&mut self) {
            // SAFETY: `releaseGlobally` takes no arguments and returns nothing,
            // and the pasteboard is not used after this.
            let _: () = unsafe { msg_send![&*self.0.inner, releaseGlobally] };
        }
    }

    #[test]
    fn test_string() {
        let pasteboard = TestPasteboard::new("test_string");
        assert_eq!(pasteboard.read(), None);

        let item = ClipboardItem::new_string("1".to_string());
        pasteboard.write(item.clone());
        assert_eq!(pasteboard.read(), Some(item));

        let item = ClipboardItem {
            entries: vec![ClipboardEntry::String(
                ClipboardString::new("2".to_string()).with_json_metadata(vec![3, 4]),
            )],
        };
        pasteboard.write(item.clone());
        assert_eq!(pasteboard.read(), Some(item));

        let text_from_other_app = "text from other app";
        unsafe {
            let bytes = NSData::with_bytes(text_from_other_app.as_bytes());
            pasteboard
                .inner
                .setData_forType(Some(&bytes), NSPasteboardTypeString);
        }
        assert_eq!(
            pasteboard.read(),
            Some(ClipboardItem::new_string(text_from_other_app.to_string()))
        );

        for text in ["", "héllo\0世界🦀"] {
            let item = ClipboardItem::new_string(text.to_string());
            pasteboard.write(item.clone());
            assert_eq!(pasteboard.read(), Some(item));
        }
    }

    #[test]
    fn test_custom_types_survive_creation_autorelease_pool() {
        let pasteboard = autoreleasepool(|_| {
            TestPasteboard::new("test_custom_types_survive_creation_autorelease_pool")
        });

        assert_eq!(pasteboard.text_hash_type.to_string(), "zed-text-hash");
        assert_eq!(pasteboard.metadata_type.to_string(), "zed-metadata");

        let item = ClipboardItem {
            entries: vec![ClipboardEntry::String(
                ClipboardString::new("retained pasteboard".to_string())
                    .with_json_metadata(vec![1, 2]),
            )],
        };
        autoreleasepool(|_| pasteboard.write(item.clone()));
        assert_eq!(autoreleasepool(|_| pasteboard.read()), Some(item));
    }

    #[test]
    fn test_read_external_path() {
        let pasteboard = TestPasteboard::new("test_read_external_path");

        unsafe {
            simulate_external_file_copy(&pasteboard, &["/test.txt"]);
        }

        let item = pasteboard.read().expect("should read clipboard item");

        // Test both ExternalPaths and String entries exist
        assert_eq!(item.entries.len(), 2);

        // Test first entry is ExternalPaths
        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(ep.paths(), &[PathBuf::from("/test.txt")]);
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }

        // Test second entry is String
        match &item.entries[1] {
            ClipboardEntry::String(s) => {
                assert_eq!(s.text(), "/test.txt");
            }
            other => panic!("expected String, got {:?}", other),
        }
    }

    #[test]
    fn test_read_external_paths_with_spaces() {
        let pasteboard = TestPasteboard::new("test_read_external_paths_with_spaces");
        let paths = ["/some file with spaces.txt"];

        unsafe {
            simulate_external_file_copy(&pasteboard, &paths);
        }

        let item = pasteboard.read().expect("should read clipboard item");

        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(ep.paths(), &[PathBuf::from("/some file with spaces.txt")]);
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }
    }

    #[test]
    fn test_read_multiple_external_paths() {
        let pasteboard = TestPasteboard::new("test_read_multiple_external_paths");
        let paths = ["/file.txt", "/image.png"];

        unsafe {
            simulate_external_file_copy(&pasteboard, &paths);
        }

        let item = pasteboard.read().expect("should read clipboard item");
        assert_eq!(item.entries.len(), 2);

        // Test both ExternalPaths and String entries exist
        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(
                    ep.paths(),
                    &[PathBuf::from("/file.txt"), PathBuf::from("/image.png"),]
                );
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }

        match &item.entries[1] {
            ClipboardEntry::String(s) => {
                assert_eq!(s.text(), "/file.txt\n/image.png");
                assert_eq!(s.metadata, None);
            }
            other => panic!("expected String, got {:?}", other),
        }

        pasteboard.inner.clearContents();
        pasteboard.write(item.clone());
        assert_eq!(pasteboard.read(), Some(item));
    }

    #[test]
    fn test_write_external_paths() {
        let pasteboard = TestPasteboard::new("test_write_external_paths");
        let paths = [
            PathBuf::from("/file.txt"),
            PathBuf::from("/some file with spaces.txt"),
            PathBuf::from("/dir/image.png"),
        ];

        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                paths.iter().cloned().collect(),
            ))],
        };
        pasteboard.write(item);

        let item = pasteboard.read().expect("should read clipboard item");
        let [ClipboardEntry::ExternalPaths(files), ..] = item.entries.as_slice() else {
            panic!("expected files, got {item:?}");
        };
        assert_eq!(files.paths(), &paths);
    }

    #[test]
    fn test_invalid_path_preserves_clipboard() {
        use std::os::unix::ffi::OsStrExt;

        let pasteboard = TestPasteboard::new("test_invalid_path_preserves_clipboard");
        let original = ClipboardItem::new_string("previous contents".into());
        pasteboard.write(original.clone());
        let invalid = PathBuf::from(std::ffi::OsStr::from_bytes(b"/file-\xff"));
        pasteboard.write(ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                [PathBuf::from("/valid"), invalid].into_iter().collect(),
            ))],
        });
        assert_eq!(pasteboard.read(), Some(original));
    }

    #[test]
    fn test_read_image() {
        let pasteboard = TestPasteboard::new("test_read_image");

        // Smallest valid PNG: 1x1 transparent pixel
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x62, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE5, 0x27, 0xDE, 0xFC, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        // SAFETY: NSPasteboardTypePNG is AppKit's initialized, immutable type constant.
        unsafe {
            let ns_png_type = NSPasteboardTypePNG;
            let types_array = NSArray::from_slice(&[ns_png_type]);
            pasteboard.inner.declareTypes_owner(&types_array, None);

            let data = NSData::with_bytes(png_bytes);
            pasteboard.inner.setData_forType(Some(&data), ns_png_type);
        }

        let item = pasteboard.read().expect("should read PNG image");

        // Test Image entry exists
        assert_eq!(item.entries.len(), 1);
        match &item.entries[0] {
            ClipboardEntry::Image(img) => {
                assert_eq!(img.format, ImageFormat::PNG);
                assert_eq!(img.bytes, png_bytes);
            }
            other => panic!("expected Image, got {:?}", other),
        }
    }

    #[test]
    fn test_ranked_image_read_preserves_text_precedence() {
        let pasteboard = TestPasteboard::new("test_ranked_image_read_preserves_text_precedence");
        let preferences = ClipboardImagePreferences::new(&[ImageFormat::TIFF]);
        let fallback = Image::from_bytes(ImageFormat::PNG, vec![1]);
        let preferred = Image::from_bytes(ImageFormat::TIFF, vec![2]);
        let fallback_type = pasteboard_type_for_image(&fallback.format);
        let preferred_type = pasteboard_type_for_image(&preferred.format);
        let types = NSArray::from_slice(&[&*fallback_type, &*preferred_type]);
        // SAFETY: A nil owner requires no Objective-C callbacks.
        unsafe { pasteboard.inner.declareTypes_owner(&types, None) };
        assert!(
            pasteboard
                .inner
                .setData_forType(Some(&NSData::with_bytes(&fallback.bytes)), &fallback_type)
        );
        assert_eq!(
            pasteboard.0.read(&preferences),
            Some(fallback.clone().into())
        );
        assert!(
            pasteboard
                .inner
                .setData_forType(Some(&NSData::with_bytes(&[])), &preferred_type)
        );
        assert_eq!(pasteboard.0.read(&preferences), Some(fallback.into()));
        assert!(
            pasteboard
                .inner
                .setData_forType(Some(&NSData::with_bytes(&preferred.bytes)), &preferred_type)
        );
        assert_eq!(pasteboard.0.read(&preferences), Some(preferred.into()));

        // SAFETY: NSPasteboardTypeString is AppKit's initialized, immutable type constant.
        let text_type = unsafe { NSPasteboardTypeString };
        let types = NSArray::from_slice(&[text_type]);
        // SAFETY: A nil owner requires no Objective-C callbacks.
        unsafe { pasteboard.inner.addTypes_owner(&types, None) };
        assert!(
            pasteboard
                .inner
                .setData_forType(Some(&NSData::with_bytes(b"keep the text")), text_type)
        );
        assert_eq!(
            pasteboard.read(),
            Some(ClipboardItem::new_string("keep the text".to_string()))
        );
    }

    #[test]
    fn test_registered_custom_image_type() {
        let pasteboard = TestPasteboard::new("test_registered_custom_image_type");
        let image = Image::from_bytes(
            ImageFormat::from_mime_type("image/heic").unwrap(),
            vec![1, 2, 3],
        );
        pasteboard.write(image.clone().into());

        assert_eq!(
            pasteboard.data_for_type(&NSString::from_str("public.heic")),
            Some(image.bytes.clone())
        );
        assert_eq!(pasteboard.read(), Some(image.into()));
    }

    #[test]
    fn test_unregistered_image_type_round_trip() {
        let pasteboard = TestPasteboard::new("test_unregistered_image_type_round_trip");
        let image = Image::from_bytes(
            ImageFormat::from_mime_type("image/x-gpui-test-raster+binary").unwrap(),
            vec![1, 2, 3],
        );
        pasteboard.write(image.clone().into());

        let types = pasteboard.inner.types().unwrap();
        assert!(
            types
                .iter()
                .any(|kind| kind.to_string().starts_with(PRIVATE_IMAGE_TYPE_PREFIX))
        );
        assert_eq!(pasteboard.read(), Some(image.into()));
    }

    unsafe fn simulate_external_file_copy(pasteboard: &Pasteboard, paths: &[&str]) {
        unsafe {
            let ns_paths = paths
                .iter()
                .map(|path| NSString::from_str(path))
                .collect::<Vec<_>>();
            let ns_array = NSArray::from_retained_slice(&ns_paths);

            #[expect(
                deprecated,
                reason = "Preserve the existing file-copy pasteboard format"
            )]
            let types_array = NSArray::from_slice(&[NSFilenamesPboardType, NSPasteboardTypeString]);
            pasteboard.inner.declareTypes_owner(&types_array, None);

            #[expect(
                deprecated,
                reason = "Preserve the existing file-copy pasteboard format"
            )]
            pasteboard
                .inner
                .setPropertyList_forType(&ns_array, NSFilenamesPboardType);

            let joined = paths.join("\n");
            let bytes = NSData::with_bytes(joined.as_bytes());
            pasteboard
                .inner
                .setData_forType(Some(&bytes), NSPasteboardTypeString);
        }
    }
}
