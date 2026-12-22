use core_foundation::{
    array::{
        CFArray, CFArrayAppendValue, CFArrayCreateMutable, CFArrayRef, CFMutableArrayRef,
        kCFTypeArrayCallBacks,
    },
    base::{CFRange, CFRelease, CFType, TCFType, kCFAllocatorDefault},
    dictionary::{
        CFDictionary, CFDictionaryCreate, CFDictionaryRef, kCFTypeDictionaryKeyCallBacks,
        kCFTypeDictionaryValueCallBacks,
    },
    number::CFNumber,
    string::{CFString, CFStringRef},
};
use core_foundation_sys::locale::CFLocaleCopyPreferredLanguages;
use core_graphics::geometry::CGAffineTransform;
use core_text::font_descriptor::{
    kCTFontFamilyNameAttribute, kCTFontItalicTrait, kCTFontSlantTrait, kCTFontTraitsAttribute,
    kCTFontWeightTrait,
};
use core_text::{
    font::{CTFont, CTFontRef},
    font_descriptor::{
        CTFontDescriptor, CTFontDescriptorCreateWithAttributes, CTFontDescriptorRef,
        kCTFontCascadeListAttribute, kCTFontFeatureSettingsAttribute, kCTFontVariationAttribute,
    },
};
use font_kit::font::Font as FontKitFont;
use gpui::{FontFallbacks, FontFeatures, FontWeight};
use objc2_core_text::{kCTFontOpenTypeFeatureTag, kCTFontOpenTypeFeatureValue};

use crate::text_system::utf16_cf_string;

/// A face loaded from font data an app added.
///
/// Core Text finds a fallback family by name only among installed fonts, so a fallback family the
/// app added is listed by the descriptors of its faces instead.
pub(crate) struct AddedFace {
    family: String,
    descriptor: CTFontDescriptor,
    weight: f64,
    italic: bool,
}

impl AddedFace {
    pub(crate) fn new(descriptor: CTFontDescriptor, family: String, font: &CTFont) -> Self {
        Self {
            family,
            weight: normalized_weight(font),
            italic: font.symbolic_traits() & kCTFontItalicTrait != 0,
            descriptor,
        }
    }
}

/// A font's weight from -1.0 to 1.0, or 0.0, the regular weight, for a font that doesn't report
/// one. `TraitAccessors::normalized_weight` panics on such fonts, which do occur in the wild.
fn normalized_weight(font: &CTFont) -> f64 {
    // SAFETY: `kCTFontWeightTrait` is an immutable string constant Core Text exports.
    let weight_key = unsafe { kCTFontWeightTrait };
    font.all_traits()
        .find(weight_key)
        .and_then(|weight| weight.downcast::<CFNumber>())
        .and_then(|weight| weight.to_f64())
        .unwrap_or(0.0)
}

pub(crate) fn apply_features_and_fallbacks(
    font: &mut FontKitFont,
    features: &FontFeatures,
    fallbacks: Option<&FontFallbacks>,
    added_faces: &[AddedFace],
) -> anyhow::Result<()> {
    unsafe {
        let mut keys = vec![kCTFontFeatureSettingsAttribute];
        let mut values = vec![generate_feature_array(features)];
        // Always install a cascade list that ends in the system fallback fonts, even
        // when the user configured no explicit fallbacks. Fonts we bundle and load from
        // memory (e.g. Lilex / IBM Plex) carry no default cascade list of their own, so
        // without this CoreText renders `.notdef` (tofu) for any codepoint the primary
        // font lacks instead of substituting a system font. That is what made symbols
        // like `⏺`, `⎿`, and todo checkboxes emitted by terminal TUIs render as a
        // `?`-in-a-box. When present, the user's fallbacks take precedence over the
        // system ones.
        let user_fallbacks = fallbacks.filter(|fallbacks| !fallbacks.fallback_list().is_empty());
        keys.push(kCTFontCascadeListAttribute);
        values.push(generate_fallback_array(user_fallbacks, font, added_faces));
        let attrs = CFDictionaryCreate(
            kCFAllocatorDefault,
            keys.as_ptr() as _,
            values.as_ptr() as _,
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );

        for value in &values {
            CFRelease(*value as _);
        }

        let new_descriptor = CTFontDescriptorCreateWithAttributes(attrs);
        CFRelease(attrs as _);
        let new_descriptor = CTFontDescriptor::wrap_under_create_rule(new_descriptor);
        *font = copy_with_attributes(font, &new_descriptor);

        Ok(())
    }
}

/// The `wght` variation axis, by its OpenType tag.
const WEIGHT_AXIS: i64 = u32::from_be_bytes(*b"wght") as i64;

/// The range and current coordinate of a variable face's weight axis.
#[derive(Clone, Copy)]
pub(crate) struct WeightAxis {
    min: f64,
    max: f64,
    pub(crate) current: f64,
}

impl WeightAxis {
    pub(crate) fn of(native_font: &CTFont) -> Option<Self> {
        unsafe extern "C" {
            static kCTFontVariationAxisIdentifierKey: CFStringRef;
            static kCTFontVariationAxisMinimumValueKey: CFStringRef;
            static kCTFontVariationAxisMaximumValueKey: CFStringRef;
            static kCTFontVariationAxisDefaultValueKey: CFStringRef;
            fn CTFontCopyVariation(font: CTFontRef) -> CFDictionaryRef;
        }
        let axis_value = |axis: &CFDictionary<CFString, CFType>, key: CFStringRef| {
            axis.find(key)?.downcast::<CFNumber>()?.to_f64()
        };
        // SAFETY: the keys are immutable string constants Core Text exports.
        let (identifier_key, minimum_key, maximum_key, default_key) = unsafe {
            (
                kCTFontVariationAxisIdentifierKey,
                kCTFontVariationAxisMinimumValueKey,
                kCTFontVariationAxisMaximumValueKey,
                kCTFontVariationAxisDefaultValueKey,
            )
        };
        let axes = native_font.get_variation_axes()?;
        let weight_axis = axes
            .iter()
            .find(|axis| axis_value(axis, identifier_key) == Some(WEIGHT_AXIS as f64))?;
        let min = axis_value(&weight_axis, minimum_key)?;
        let max = axis_value(&weight_axis, maximum_key)?;
        let default = axis_value(&weight_axis, default_key)?;
        // Core Text can expose inverted bounds from a malformed fvar table.
        if !min.is_finite() || !max.is_finite() || min > max {
            return None;
        }

        let weight_axis = CFNumber::from(WEIGHT_AXIS);
        // SAFETY: `native_font` is a valid font. The function follows the Create Rule, so a non-null
        // result is owned here and wrapped exactly once. It holds only non-default axis values.
        let current = unsafe {
            let variation = CTFontCopyVariation(native_font.as_concrete_TypeRef());
            (!variation.is_null())
                .then(|| CFDictionary::<CFNumber, CFNumber>::wrap_under_create_rule(variation))
                .and_then(|variation| variation.find(&weight_axis)?.to_f64())
                .unwrap_or(default)
        };
        Some(Self { min, max, current })
    }

    /// Return the new axis position only if the requested weight changes the face.
    pub(crate) fn at_weight(self, weight: FontWeight) -> Option<Self> {
        let current = f64::from(weight.0).clamp(self.min, self.max);
        (weight.0.is_finite() && current != self.current).then_some(Self { current, ..self })
    }

    pub(crate) fn apply(self, font: &FontKitFont) -> FontKitFont {
        let weight_axis = CFNumber::from(WEIGHT_AXIS);
        let variation =
            CFDictionary::from_CFType_pairs(&[(weight_axis, CFNumber::from(self.current))]);
        // SAFETY: `kCTFontVariationAttribute` is an immutable string constant Core Text exports.
        let variation_key = unsafe { CFString::wrap_under_get_rule(kCTFontVariationAttribute) };
        let descriptor = core_text::font_descriptor::new_from_attributes(
            &CFDictionary::from_CFType_pairs(&[(variation_key, variation.as_CFType())]),
        );
        copy_with_attributes(font, &descriptor)
    }
}

/// A copy of `font` with the attributes of `descriptor` added to its own.
fn copy_with_attributes(font: &FontKitFont, descriptor: &CTFontDescriptor) -> FontKitFont {
    // font-kit uses the older core-text wrappers. Borrow the same CF objects for the generated
    // API, then transfer its create-rule ownership back.
    // SAFETY: both are valid Core Text objects of the types they're cast to.
    unsafe {
        let native_font = font.native_font();
        let generated_font = &*native_font
            .as_concrete_TypeRef()
            .cast::<objc2_core_text::CTFont>();
        let descriptor = &*descriptor
            .as_concrete_TypeRef()
            .cast::<objc2_core_text::CTFontDescriptor>();
        let new_font = generated_font.copy_with_attributes(0.0, std::ptr::null(), Some(descriptor));
        let new_font = CTFont::wrap_under_create_rule(
            objc2_core_foundation::CFRetained::into_raw(new_font)
                .as_ptr()
                .cast(),
        );
        font_kit::font::Font::from_native_font(&new_font)
    }
}

fn generate_feature_array(features: &FontFeatures) -> CFMutableArrayRef {
    unsafe {
        let feature_array = CFArrayCreateMutable(kCFAllocatorDefault, 0, &kCFTypeArrayCallBacks);
        for (tag, value) in features.tag_value_list() {
            let keys = [
                kCTFontOpenTypeFeatureTag as *const _,
                kCTFontOpenTypeFeatureValue as *const _,
            ];
            let tag = CFString::new(tag.as_ref());
            let value = CFNumber::from(*value as i32);
            let values = [tag.as_CFTypeRef(), value.as_CFTypeRef()];
            let dict = CFDictionaryCreate(
                kCFAllocatorDefault,
                &keys as *const _ as _,
                &values as *const _ as _,
                2,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            CFArrayAppendValue(feature_array, dict as _);
            CFRelease(dict as _);
        }
        feature_array
    }
}

fn generate_fallback_array(
    fallbacks: Option<&FontFallbacks>,
    font: &mut FontKitFont,
    added_faces: &[AddedFace],
) -> CFMutableArrayRef {
    unsafe {
        let symbolic_traits = font.native_font().symbolic_traits();
        let weight = normalized_weight(&font.native_font());
        let italic = symbolic_traits & kCTFontItalicTrait != 0;

        let fallback_array = CFArrayCreateMutable(kCFAllocatorDefault, 0, &kCFTypeArrayCallBacks);
        if let Some(fallbacks) = fallbacks {
            for user_fallback in fallbacks.fallback_list() {
                let mut family_faces: Vec<&AddedFace> = added_faces
                    .iter()
                    .filter(|face| face.family == *user_fallback)
                    .collect();
                if !family_faces.is_empty() {
                    family_faces.sort_by(|a, b| {
                        (a.italic != italic).cmp(&(b.italic != italic)).then(
                            (a.weight - weight)
                                .abs()
                                .total_cmp(&(b.weight - weight).abs()),
                        )
                    });
                    for face in family_faces {
                        CFArrayAppendValue(
                            fallback_array,
                            face.descriptor.as_concrete_TypeRef() as _,
                        );
                    }
                    continue;
                }

                let name = CFString::from(user_fallback.as_str());

                let traits_keys = [kCTFontWeightTrait, kCTFontSlantTrait];
                let weight_value = CFNumber::from(weight);
                let slant_value = CFNumber::from(if italic { 1.0 } else { 0.0 });
                let traits_values = [weight_value.as_CFTypeRef(), slant_value.as_CFTypeRef()];
                let traits = CFDictionaryCreate(
                    kCFAllocatorDefault,
                    &traits_keys as *const _ as _,
                    &traits_values as *const _ as _,
                    traits_keys.len() as isize,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                );
                drop(weight_value);
                drop(slant_value);

                let attr_keys = [kCTFontFamilyNameAttribute, kCTFontTraitsAttribute];
                let attr_values = [name.as_CFTypeRef(), traits as _];
                let attrs = CFDictionaryCreate(
                    kCFAllocatorDefault,
                    &attr_keys as *const _ as _,
                    &attr_values as *const _ as _,
                    attr_keys.len() as isize,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                );
                CFRelease(traits as _);

                let fallback_desc = CTFontDescriptorCreateWithAttributes(attrs);
                CFRelease(attrs as _);

                CFArrayAppendValue(fallback_array, fallback_desc as _);
                CFRelease(fallback_desc as _);
            }
        }

        append_system_fallbacks(fallback_array, &font.native_font());
        fallback_array
    }
}

fn append_system_fallbacks(fallback_array: CFMutableArrayRef, font: &CTFont) {
    let Some(default_fallbacks) = default_cascade(font) else {
        return;
    };
    for desc in default_fallbacks
        .iter()
        .filter(|desc| desc.font_path().is_some())
    {
        // SAFETY: The destination is a mutable CFArray with CFType callbacks that retain `desc`.
        unsafe { CFArrayAppendValue(fallback_array, desc.as_concrete_TypeRef() as _) };
    }
}

fn default_cascade(font: &CTFont) -> Option<CFArray<CTFontDescriptor>> {
    unsafe extern "C" {
        fn CTFontCopyDefaultCascadeListForLanguages(
            font: CTFontRef,
            languages: CFArrayRef,
        ) -> CFArrayRef;
    }
    // SAFETY: The font is live and Core Text accepts null for the languages. Both
    // functions return owned references on success.
    unsafe {
        let languages = CFLocaleCopyPreferredLanguages();
        let cascade =
            CTFontCopyDefaultCascadeListForLanguages(font.as_concrete_TypeRef(), languages);
        if !languages.is_null() {
            CFRelease(languages.cast());
        }
        if cascade.is_null() {
            return None;
        }
        Some(CFArray::wrap_under_create_rule(cascade))
    }
}

pub(crate) fn find_fallback<T>(
    font: &CTFont,
    character: char,
    accept: impl Fn(&CTFont) -> Option<T>,
) -> Option<(CTFont, T)> {
    unsafe extern "C" {
        fn CTFontCreateForString(font: CTFontRef, text: CFStringRef, range: CFRange) -> CTFontRef;
        fn CTFontCreateWithFontDescriptor(
            descriptor: CTFontDescriptorRef,
            size: f64,
            matrix: *const CGAffineTransform,
        ) -> CTFontRef;
    }

    let check = |candidate: CTFont| {
        let accepted = accept(&candidate)?;
        let mut units = [0; 2];
        let units = character.encode_utf16(&mut units);
        let mut glyphs = [0; 2];
        // SAFETY: Both arrays hold at least `units.len()` elements and are live for the call.
        unsafe {
            candidate.get_glyphs_for_characters(
                units.as_ptr(),
                glyphs.as_mut_ptr(),
                units.len() as _,
            );
        }
        (glyphs[0] != 0).then_some((candidate, accepted))
    };

    let text = utf16_cf_string(character.encode_utf8(&mut [0; 4]));
    let range = CFRange::init(0, character.len_utf16() as _);
    // SAFETY: Both objects are live and the range spans the string's UTF-16 code units.
    let candidate = unsafe {
        CTFontCreateForString(
            font.as_concrete_TypeRef(),
            text.as_concrete_TypeRef(),
            range,
        )
    };
    if !candidate.is_null() {
        // SAFETY: Create Rule gives us ownership of this non-null font.
        if let Some(result) = check(unsafe { CTFont::wrap_under_create_rule(candidate) }) {
            return Some(result);
        }
    }

    let from_descriptor = |descriptor: &CTFontDescriptor| {
        // SAFETY: The descriptor is live; a null transform requests the default.
        let candidate = unsafe {
            CTFontCreateWithFontDescriptor(
                descriptor.as_concrete_TypeRef(),
                font.pt_size(),
                std::ptr::null(),
            )
        };
        if candidate.is_null() {
            return None;
        }
        // SAFETY: Create Rule gives us ownership of this non-null font.
        check(unsafe { CTFont::wrap_under_create_rule(candidate) })
    };

    let attributes = font.copy_descriptor().attributes();
    // SAFETY: Core Text exports this immutable string constant.
    let cascade_key = unsafe { kCTFontCascadeListAttribute };
    if let Some(cascade) = attributes
        .find(cascade_key)
        .and_then(|cascade| cascade.downcast::<CFArray>())
    {
        // SAFETY: Core Text's cascade is an array of CF objects.
        let cascade =
            unsafe { CFArray::<CFType>::wrap_under_get_rule(cascade.as_concrete_TypeRef()) };
        if let Some(result) = cascade
            .iter()
            .find_map(|descriptor| from_descriptor(&descriptor.downcast::<CTFontDescriptor>()?))
        {
            return Some(result);
        }
    }
    default_cascade(font)?
        .iter()
        .find_map(|descriptor| from_descriptor(&descriptor))
}

/// Rebuild the selected face as a standalone SFNT, even if it came from a collection.
pub(crate) fn serialize_face(font: &CTFont) -> Option<Vec<u8>> {
    const HEAD: u32 = u32::from_be_bytes(*b"head");
    const DSIG: u32 = u32::from_be_bytes(*b"DSIG");
    const CFF: u32 = u32::from_be_bytes(*b"CFF ");
    const CFF2: u32 = u32::from_be_bytes(*b"CFF2");

    let tags = font.get_available_font_tables()?;
    let mut tags = tags.iter().map(|tag| *tag).collect::<Vec<_>>();
    tags.retain(|tag| *tag != DSIG);
    tags.sort_unstable();
    let head = tags.binary_search(&HEAD).ok()?;
    let version = if tags.contains(&CFF) || tags.contains(&CFF2) {
        *b"OTTO"
    } else {
        [0, 1, 0, 0]
    };
    let count = u16::try_from(tags.len()).ok()?;
    let entry_selector = count.ilog2() as u16;
    let search_range = (1_u16 << entry_selector).checked_mul(16)?;
    let range_shift = u16::try_from(u32::from(count) * 16 - u32::from(search_range)).ok()?;
    let mut data = Vec::new();
    data.extend(version);
    for field in [count, search_range, entry_selector, range_shift] {
        data.extend(field.to_be_bytes());
    }
    data.resize(12 + tags.len() * 16, 0);

    let mut adjustment_offset = 0;
    for (index, tag) in tags.into_iter().enumerate() {
        let table = font.get_font_table(tag)?;
        let offset = data.len();
        data.extend_from_slice(table.bytes());
        data.resize(data.len().next_multiple_of(4), 0);
        if index == head {
            if table.bytes().len() < 12 {
                return None;
            }
            adjustment_offset = offset + 8;
            data[adjustment_offset..adjustment_offset + 4].fill(0);
        }
        let checksum = sfnt_checksum(&data[offset..]);
        let offset = u32::try_from(offset).ok()?;
        let length = u32::try_from(table.bytes().len()).ok()?;
        let record = 12 + index * 16;
        for (field, value) in [tag, checksum, offset, length].into_iter().enumerate() {
            let start = record + field * 4;
            data[start..start + 4].copy_from_slice(&value.to_be_bytes());
        }
    }
    let adjustment = 0xb1b0_afba_u32.wrapping_sub(sfnt_checksum(&data));
    data[adjustment_offset..adjustment_offset + 4].copy_from_slice(&adjustment.to_be_bytes());
    Some(data)
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    data.as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_be_bytes(*word))
        .fold(0, u32::wrapping_add)
}
