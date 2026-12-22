use std::sync::LazyLock;

use anyhow::Result;
use itertools::Itertools;
use windows::Win32::{
    Foundation::{HANDLE, HGLOBAL},
    System::{
        DataExchange::{
            CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats,
            GetClipboardData, GetClipboardFormatNameW, OpenClipboard, RegisterClipboardFormatW,
            SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT},
    },
    UI::Shell::{DragQueryFileW, HDROP},
};
use windows::core::{Owned, PCWSTR};

use gpui::{
    ClipboardEntry, ClipboardImagePreferences, ClipboardItem, ClipboardString, ExternalPaths,
    Image, ImageDecodeLimits, ImageFormat,
};

const DRAGDROP_GET_FILES_COUNT: u32 = 0xFFFFFFFF;

static CLIPBOARD_HASH_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("GPUI internal text hash")));
static CLIPBOARD_METADATA_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("GPUI internal metadata")));
static CLIPBOARD_PNG_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("PNG")));

static CLIPBOARD_GIF_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("GIF")));
static CLIPBOARD_JPEG_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("JFIF")));

fn image_format_id(format: &ImageFormat) -> Result<u32> {
    match format.mime_type() {
        "image/png" => Ok(*CLIPBOARD_PNG_FORMAT),
        "image/gif" => Ok(*CLIPBOARD_GIF_FORMAT),
        "image/jpeg" => Ok(*CLIPBOARD_JPEG_FORMAT),
        mime => {
            let name = windows::core::HSTRING::from(mime);
            // SAFETY: `name` owns the null-terminated UTF-16 string for the call.
            let id = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
            anyhow::ensure!(id != 0, "could not register clipboard format {mime}");
            Ok(id)
        }
    }
}

fn image_format(id: u32) -> Option<ImageFormat> {
    if id == CF_DIB.0 as u32 {
        return Some(ImageFormat::BMP);
    }
    if id < 0xc000 {
        return None;
    }
    if id == *CLIPBOARD_PNG_FORMAT {
        return Some(ImageFormat::PNG);
    }
    if id == *CLIPBOARD_GIF_FORMAT {
        return Some(ImageFormat::GIF);
    }
    if id == *CLIPBOARD_JPEG_FORMAT {
        return Some(ImageFormat::JPEG);
    }
    let mut buffer = [0u16; 256];
    // SAFETY: the binding passes the length of the writable buffer.
    let len = unsafe { GetClipboardFormatNameW(id, &mut buffer) };
    let name = String::from_utf16(&buffer[..len as usize]).ok()?;
    ImageFormat::from_mime_type(&name)
}

fn register_clipboard_format(format: PCWSTR) -> u32 {
    let ret = unsafe { RegisterClipboardFormatW(format) };
    if ret == 0 {
        panic!(
            "Error when registering clipboard format: {}",
            std::io::Error::last_os_error()
        );
    }
    log::debug!(
        "Registered clipboard format {} as {}",
        unsafe { format.display() },
        ret
    );
    ret
}

fn get_clipboard_data(format: u32) -> Option<LockedGlobal> {
    let global = HGLOBAL(unsafe { GetClipboardData(format).ok() }?.0);
    LockedGlobal::lock(global)
}

fn png_fallback(item: &ClipboardItem) -> Option<Vec<u8>> {
    if item.entries().iter().any(
        |entry| matches!(entry, ClipboardEntry::Image(image) if image.format == ImageFormat::PNG),
    ) {
        return None;
    }

    item.entries().iter().find_map(|entry| {
        let ClipboardEntry::Image(image) = entry else {
            return None;
        };
        if image.format == ImageFormat::SVG {
            return None;
        }
        crate::wic::convert_to_png(image.bytes(), ImageDecodeLimits::default())
            .map_err(|error| {
                log::debug!(
                    "No clipboard PNG fallback for {:?}: {error:#}",
                    image.format
                )
            })
            .ok()
    })
}

pub(crate) fn write_to_clipboard(item: ClipboardItem) {
    let png = png_fallback(&item);
    let Some(_clip) = ClipboardGuard::open() else {
        return;
    };

    let result: Result<()> = (|| {
        unsafe { EmptyClipboard()? };
        for entry in item.entries() {
            match entry {
                ClipboardEntry::String(string) => write_string(string)?,
                ClipboardEntry::Image(image) => {
                    set_clipboard_bytes(image.bytes(), image_format_id(&image.format)?)?;
                }
                ClipboardEntry::ExternalPaths(_) => {}
            }
        }
        if let Some(png) = png {
            set_clipboard_bytes(&png, *CLIPBOARD_PNG_FORMAT)?;
        }
        Ok(())
    })();

    if let Err(e) = result {
        log::error!("Failed to write to clipboard: {e}");
    }
}

pub(crate) fn read_from_clipboard(
    preferences: Option<&ClipboardImagePreferences>,
) -> Option<ClipboardItem> {
    let _clip = ClipboardGuard::open()?;

    let mut entries = Vec::new();
    let mut have_text = false;
    let mut images = Vec::new();
    let mut image_index = 0;
    let mut have_files = false;

    let count = unsafe { CountClipboardFormats() };
    let mut format = 0;
    for _ in 0..count {
        format = unsafe { EnumClipboardFormats(format) };

        if !have_text && format == CF_UNICODETEXT.0 as u32 {
            if let Some(entry) = read_string() {
                entries.push(entry);
                have_text = true;
            }
        } else if !have_files && format == CF_HDROP.0 as u32 {
            if let Some(entry) = read_files() {
                entries.push(entry);
                have_files = true;
            }
        } else if let Some(image) = image_format(format) {
            if images.is_empty() {
                image_index = entries.len();
            }
            images.push((format, image));
        }
    }

    order_images(&mut images, preferences);
    if let Some(entry) = images
        .into_iter()
        .find_map(|(id, format)| read_image(id, format))
    {
        entries.insert(image_index, entry);
    }

    if entries.is_empty() {
        log_unsupported_clipboard_formats();
        return None;
    }
    Some(ClipboardItem { entries })
}

fn order_images(
    images: &mut [(u32, ImageFormat)],
    preferences: Option<&ClipboardImagePreferences>,
) {
    if let Some(preferences) = preferences {
        images.sort_by_key(|(_, format)| preferences.rank(format));
    } else {
        static BUILT_INS: LazyLock<ClipboardImagePreferences> =
            LazyLock::new(ClipboardImagePreferences::default);
        images.sort_by_key(|(_, format)| !BUILT_INS.formats().contains(format));
    }
}

pub(crate) fn with_file_names<F>(hdrop: HDROP, mut f: F)
where
    F: FnMut(String),
{
    let file_count = unsafe { DragQueryFileW(hdrop, DRAGDROP_GET_FILES_COUNT, None) };
    for file_index in 0..file_count {
        let filename_length = unsafe { DragQueryFileW(hdrop, file_index, None) } as usize;
        let mut buffer = vec![0u16; filename_length + 1];
        let ret = unsafe { DragQueryFileW(hdrop, file_index, Some(buffer.as_mut_slice())) };
        if ret == 0 {
            log::error!("unable to read file name of dragged file");
            continue;
        }
        match String::from_utf16(&buffer[0..filename_length]) {
            Ok(file_name) => f(file_name),
            Err(e) => log::error!("dragged file name is not UTF-16: {}", e),
        }
    }
}

fn set_clipboard_bytes<T>(data: &[T], format: u32) -> Result<()> {
    unsafe {
        let global = Owned::new(GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(data))?);
        let ptr = GlobalLock(*global);
        anyhow::ensure!(!ptr.is_null(), "GlobalLock returned null");
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as _, data.len());
        GlobalUnlock(*global).ok();
        SetClipboardData(format, Some(HANDLE(global.0)))?;
        // SetClipboardData succeeded — the system now owns the memory.
        std::mem::forget(global);
    }
    Ok(())
}

fn get_clipboard_string(format: u32) -> Option<String> {
    let locked = get_clipboard_data(format)?;
    let bytes = locked.as_bytes();
    let words_len = bytes.len() / std::mem::size_of::<u16>();
    if words_len == 0 {
        return Some(String::new());
    }
    let slice = unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u16, words_len) };
    let actual_len = slice.iter().position(|&c| c == 0).unwrap_or(words_len);
    Some(String::from_utf16_lossy(&slice[..actual_len]))
}

fn write_string(item: &ClipboardString) -> Result<()> {
    // CF_UNICODETEXT is null-terminated, so replace embedded NUL characters with spaces.
    let text = item.text.replace('\0', " ").replace("\r\n", "\n");
    // Windows applications expect CRLF line endings in CF_UNICODETEXT.
    let wide: Vec<u16> = text
        .replace('\n', "\r\n")
        .encode_utf16()
        .chain(Some(0))
        .collect_vec();
    set_clipboard_bytes(&wide, CF_UNICODETEXT.0 as u32)?;

    if let Some(metadata) = item.metadata.as_ref() {
        let hash_bytes = ClipboardString::text_hash(&text).to_ne_bytes();
        set_clipboard_bytes(&hash_bytes, *CLIPBOARD_HASH_FORMAT)?;

        let wide: Vec<u16> = metadata.encode_utf16().chain(Some(0)).collect_vec();
        set_clipboard_bytes(&wide, *CLIPBOARD_METADATA_FORMAT)?;
    }
    Ok(())
}

fn read_string() -> Option<ClipboardEntry> {
    // Normalize to LF so that apps the same line endings on every platform.
    let text = get_clipboard_string(CF_UNICODETEXT.0 as u32)?.replace("\r\n", "\n");
    let metadata = read_clipboard_metadata(&text);
    Some(ClipboardEntry::String(ClipboardString { text, metadata }))
}

fn read_clipboard_metadata(text: &str) -> Option<String> {
    let locked = get_clipboard_data(*CLIPBOARD_HASH_FORMAT)?;
    let hash_bytes: [u8; 8] = locked.as_bytes().get(..8)?.try_into().ok()?;
    let hash = u64::from_ne_bytes(hash_bytes);
    if hash != ClipboardString::text_hash(text) {
        return None;
    }
    get_clipboard_string(*CLIPBOARD_METADATA_FORMAT)
}

fn read_image(id: u32, format: ImageFormat) -> Option<ClipboardEntry> {
    let locked = get_clipboard_data(id)?;
    if locked.as_bytes().is_empty() {
        return None;
    }
    let bytes = if id == CF_DIB.0 as u32 {
        convert_dib_to_bmp(locked.as_bytes())?
    } else {
        locked.as_bytes().to_vec()
    };
    Some(ClipboardEntry::Image(Image::from_bytes(format, bytes)))
}

fn read_files() -> Option<ClipboardEntry> {
    let locked = get_clipboard_data(CF_HDROP.0 as u32)?;
    let hdrop = HDROP(locked.ptr as *mut _);
    let mut filenames = Vec::new();
    with_file_names(hdrop, |name| filenames.push(std::path::PathBuf::from(name)));
    Some(ClipboardEntry::ExternalPaths(ExternalPaths(
        filenames.into(),
    )))
}

/// DIB is BMP without the 14-byte BITMAPFILEHEADER. Prepend one.
fn convert_dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }

    let header_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);

    let color_table_size = if bit_count <= 8 {
        let colors_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);
        (if colors_used == 0 {
            1u32 << bit_count
        } else {
            colors_used
        }) * 4
    } else if compression == 3 {
        12 // BI_BITFIELDS
    } else {
        0
    };

    let pixel_offset = 14 + header_size + color_table_size;
    let file_size = 14 + dib.len() as u32;

    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]); // reserved
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

fn log_unsupported_clipboard_formats() {
    let count = unsafe { CountClipboardFormats() };
    let mut format = 0;
    for _ in 0..count {
        format = unsafe { EnumClipboardFormats(format) };
        let mut buffer = [0u16; 64];
        unsafe { GetClipboardFormatNameW(format, &mut buffer) };
        let format_name = String::from_utf16_lossy(&buffer);
        log::warn!(
            "Try to paste with unsupported clipboard format: {}, {}.",
            format,
            format_name
        );
    }
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Option<Self> {
        match unsafe { OpenClipboard(None) } {
            Ok(()) => Some(Self),
            Err(e) => {
                log::error!("Failed to open clipboard: {e}");
                None
            }
        }
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        if let Err(e) = unsafe { CloseClipboard() } {
            log::error!("Failed to close clipboard: {e}");
        }
    }
}

struct LockedGlobal {
    global: HGLOBAL,
    ptr: *const u8,
    size: usize,
}

impl LockedGlobal {
    fn lock(global: HGLOBAL) -> Option<Self> {
        let size = unsafe { GlobalSize(global) };
        let ptr = unsafe { GlobalLock(global) };
        if ptr.is_null() {
            return None;
        }
        Some(Self {
            global,
            ptr: ptr as *const u8,
            size,
        })
    }

    fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.size) }
    }
}

impl Drop for LockedGlobal {
    fn drop(&mut self) {
        unsafe { GlobalUnlock(self.global).ok() };
    }
}

#[cfg(test)]
pub(crate) fn read_raw_clipboard_text() -> Option<String> {
    let _clip = ClipboardGuard::open()?;
    get_clipboard_string(CF_UNICODETEXT.0 as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::ComApartment;
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;

    const GIF: &[u8] = b"GIF89a\x02\0\x02\0\x80\0\0\xff\0\0\0\0\0\
        \x2c\x01\0\x01\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";

    #[test]
    fn clipboard_png_checks_the_logical_canvas_before_encoding() {
        let _com = ComApartment::new(COINIT_APARTMENTTHREADED).unwrap();
        let mut limits = ImageDecodeLimits {
            max_frame_bytes: 16,
            ..ImageDecodeLimits::default()
        };
        crate::wic::convert_to_png(GIF, limits).unwrap();
        limits.max_frame_bytes = 15;
        let error = crate::wic::convert_to_png(GIF, limits).unwrap_err();
        assert!(error.to_string().contains("canvas exceeds"), "{error}");
    }

    #[test]
    fn clipboard_png_uses_the_bytes_and_skips_failed_conversions() {
        let _com = ComApartment::new(COINIT_APARTMENTTHREADED).unwrap();
        let bad = Image::from_bytes(ImageFormat::JPEG, b"not an image".to_vec());
        let mut item = ClipboardItem::from(bad.clone());
        assert!(png_fallback(&item).is_none());
        let mut dib = [0u8; 44];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1u32.to_le_bytes());
        dib[8..12].copy_from_slice(&1u32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        dib[40..43].copy_from_slice(&[30, 20, 10]);
        let image = Image::from_bytes(
            ImageFormat::from_mime_type("image/x-custom-bitmap").unwrap(),
            convert_dib_to_bmp(&dib).unwrap(),
        );
        item.entries.push(image.into());
        let png = png_fallback(&item).unwrap();
        let pixels = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(pixels.as_raw(), &[10, 20, 30, 255]);
        assert_eq!(item.entries[0], ClipboardEntry::Image(bad));
    }

    #[test]
    fn clipboard_png_preserves_gif_canvas_and_offset() {
        let _com = ComApartment::new(COINIT_APARTMENTTHREADED).unwrap();
        let item = ClipboardItem::from(Image::from_bytes(ImageFormat::GIF, GIF.to_vec()));
        let png = png_fallback(&item).expect("expected a PNG representation");
        let pixels = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(pixels.dimensions(), (2, 2));
        assert_eq!(pixels.get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert_eq!(pixels.get_pixel(1, 1).0, [255, 0, 0, 255]);
    }

    #[test]
    fn clipboard_png_never_replaces_an_explicit_png() {
        let _com = ComApartment::new(COINIT_APARTMENTTHREADED).unwrap();
        let item = ClipboardItem {
            entries: vec![
                Image::from_bytes(ImageFormat::PNG, vec![1, 2, 3]).into(),
                Image::from_bytes(ImageFormat::GIF, GIF.to_vec()).into(),
            ],
        };
        assert!(png_fallback(&item).is_none());
    }

    #[test]
    fn custom_images_yield_to_native_order_unless_preferred() {
        let jxl = ImageFormat::from_mime_type("image/jxl").unwrap();
        let mut images = [
            (1, jxl.clone()),
            (2, ImageFormat::JPEG),
            (3, ImageFormat::PNG),
        ];
        order_images(&mut images, None);
        assert_eq!(images.each_ref().map(|(id, _)| *id), [2, 3, 1]);
        let preferences = ClipboardImagePreferences::new(&[jxl]);
        order_images(&mut images, Some(&preferences));
        assert_eq!(images[0].0, 1);
    }

    #[test]
    fn image_format_registration_round_trips_native_and_custom_types() {
        let custom = ImageFormat::from_mime_type("image/x-gpui-test").unwrap();
        for format in [
            ImageFormat::PNG,
            ImageFormat::JPEG,
            ImageFormat::GIF,
            custom,
        ] {
            let id = image_format_id(&format).unwrap();
            assert_eq!(image_format(id), Some(format));
        }
        assert_eq!(image_format(CF_DIB.0 as u32), Some(ImageFormat::BMP));
        assert_eq!(image_format(*CLIPBOARD_METADATA_FORMAT), None);
    }
}
