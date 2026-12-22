use std::ops::Deref;

use skrifa::{
    FontRef, Tag,
    raw::{
        FontRead,
        tables::{
            bitmap::{BitmapContent, BitmapDataFormat},
            cbdt::Cbdt,
            cblc::Cblc,
            colr::Colr,
            cpal::Cpal,
            head::Head,
            hhea::Hhea,
            maxp::Maxp,
            post::Post,
            sbix::{Sbix, Strike},
        },
    },
};

use crate::{FallbackFontClass, GlyphId};

/// The `COLR` glyphs a text system's rasterizer draws in color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColrSupport {
    /// Glyphs with a version 0 base glyph record, drawn as layers of solid colors.
    Layers,
    /// Glyphs with version 0 layers or a version 1 paint graph.
    LayersAndPaintGraphs,
}

/// Whether a text system's rasterizer draws the color images of `CBDT` and `sbix` glyphs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorBitmapSupport {
    /// Color images are drawn, so glyphs with one are color glyphs.
    Drawn,
    /// Color images are not drawn, so glyphs with one are drawn from their outlines, as text.
    NotDrawn,
}

/// The color glyph formats a text system's rasterizer draws in color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ColorGlyphSupport {
    /// The `COLR` glyphs drawn in color.
    pub colr: ColrSupport,
    /// Whether `CBDT` and `sbix` color images are drawn.
    pub bitmaps: ColorBitmapSupport,
}

/// What a text system needs to know about a font face to shape with it, read from the face's
/// OpenType tables: which of its glyphs to draw in color, and which class of fallback font
/// stands in for it when it lacks a glyph.
///
/// A face whose tables can't be read has no color glyphs and is proportional.
#[derive(Clone, Debug, Default)]
pub struct FontFaceInfo {
    color_glyphs: Box<[u16]>,
    fallback_class: FallbackFontClass,
}

impl FontFaceInfo {
    /// Reads the face at `face_index` of a font file or collection.
    pub fn from_font_data(data: &[u8], face_index: u32, support: ColorGlyphSupport) -> Self {
        let Ok(face) = FontRef::from_index(data, face_index) else {
            return Self::default();
        };
        Self::from_tables(
            |tag| face.table_data(Tag::new(&tag)).map(|data| data.as_bytes()),
            support,
        )
    }

    /// Reads a face from its individual tables, for text systems that expose tables rather
    /// than font files. `table` returns the table with the given tag, if the face has it.
    pub fn from_tables<T: Deref<Target = [u8]>>(
        mut table: impl FnMut([u8; 4]) -> Option<T>,
        support: ColorGlyphSupport,
    ) -> Self {
        let ColorGlyphSupport { colr, bitmaps } = support;
        let (Some(head), Some(hhea), Some(maxp)) =
            (table(*b"head"), table(*b"hhea"), table(*b"maxp"))
        else {
            return Self::default();
        };
        let (Ok(head), Ok(_), Ok(maxp)) = (
            Head::read((&*head).into()),
            Hhea::read((&*hhea).into()),
            Maxp::read((&*maxp).into()),
        ) else {
            return Self::default();
        };
        let count = maxp.num_glyphs();
        if count == 0 || !(16..=16384).contains(&head.units_per_em()) {
            return Self::default();
        }
        let fallback_class = if read::<Post>(table(*b"post").as_deref())
            .is_some_and(|post| post.is_fixed_pitch() != 0)
        {
            FallbackFontClass::Monospace
        } else {
            FallbackFontClass::Proportional
        };
        let layers = table(*b"COLR");
        let layers = read::<Colr>(layers.as_deref())
            .filter(|_| read::<Cpal>(table(*b"CPAL").as_deref()).is_some_and(has_palettes));
        // Read bitmap tables directly: Core Text gives us individual tables, not the
        // complete font Skrifa's `BitmapStrikes` requires. `BitmapStrikes` also skips
        // `sbix` glyphs that reference another glyph's image through a `dupe` record.
        let (cbdt, cblc, sbix) = match bitmaps {
            ColorBitmapSupport::Drawn => {
                let cbdt = table(*b"CBDT");
                let cblc = cbdt.as_ref().and_then(|_| table(*b"CBLC"));
                (cbdt, cblc, table(*b"sbix"))
            }
            ColorBitmapSupport::NotDrawn => (None, None, None),
        };
        let cbdt = read::<Cbdt>(cbdt.as_deref()).zip(read::<Cblc>(cblc.as_deref()));
        let strike = sbix
            .as_deref()
            .and_then(|data| Sbix::read(data.into(), count.into()).ok())
            .and_then(|sbix| sbix.strikes().iter().flatten().max_by_key(Strike::ppem));
        if layers.is_none() && strike.is_none() && cbdt.is_none() {
            return Self {
                fallback_class,
                color_glyphs: Box::default(),
            };
        }

        let color_glyphs = (0..count)
            .filter(|&id| {
                let glyph = skrifa::GlyphId::from(id);
                let in_colr = layers.as_ref().is_some_and(|layers| {
                    layers.v0_base_glyph(glyph).is_some()
                        || (colr == ColrSupport::LayersAndPaintGraphs
                            && layers.v1_base_glyph(glyph).is_some())
                });
                in_colr
                    || if let Some(strike) = &strike {
                        has_sbix_image(strike, glyph)
                    } else {
                        cbdt.as_ref()
                            .is_some_and(|(data, locations)| has_cbdt_image(data, locations, glyph))
                    }
            })
            .collect();
        Self {
            color_glyphs,
            fallback_class,
        }
    }

    /// Returns whether the rasterizer draws `glyph_id` in color.
    pub fn is_color_glyph(&self, glyph_id: GlyphId) -> bool {
        u16::try_from(glyph_id.0)
            .is_ok_and(|glyph_id| self.color_glyphs.binary_search(&glyph_id).is_ok())
    }

    /// Returns the class of fallback font that stands in for this face, from the `isFixedPitch`
    /// field of its `post` table.
    pub fn fallback_class(&self) -> FallbackFontClass {
        self.fallback_class
    }
}

fn read<'a, T: FontRead<'a, Args = ()>>(bytes: Option<&'a [u8]>) -> Option<T> {
    T::read(bytes?.into()).ok()
}

fn has_palettes(cpal: Cpal<'_>) -> bool {
    // Cpal::read checks only the header. The indices and color records are read lazily.
    let Some(Ok(records)) = cpal.color_records_array() else {
        return false;
    };
    let indices = cpal.color_record_indices();
    let entries = usize::from(cpal.num_palette_entries());
    cpal.version() <= 1
        && entries > 0
        && !indices.is_empty()
        && indices.len() == usize::from(cpal.num_palettes())
        && indices
            .iter()
            .all(|index| usize::from(index.get()) + entries <= records.len())
}

fn has_sbix_image(strike: &Strike, mut glyph: skrifa::GlyphId) -> bool {
    // A duplicate bitmap can itself point to another duplicate. Bound cycles in bad fonts.
    for _ in 0..10 {
        let Ok(Some(image)) = strike.glyph_data(glyph) else {
            return false;
        };
        if image.graphic_type() == Tag::new(b"png ") {
            // An sbix PNG must at least contain the IHDR dimensions.
            return image.data().len() >= 24 && image.data().starts_with(b"\x89PNG\r\n\x1a\n");
        }
        let [hi, lo] = image.data() else { return false };
        if image.graphic_type() != Tag::new(b"dupe") {
            return false;
        }
        glyph = u16::from_be_bytes([*hi, *lo]).into();
    }
    false
}

fn has_cbdt_image(data: &Cbdt, locations: &Cblc, glyph: skrifa::GlyphId) -> bool {
    let Some(size) = locations
        .bitmap_sizes()
        .iter()
        .filter(|size| {
            (size.start_glyph_index().to_u32()..=size.end_glyph_index().to_u32())
                .contains(&glyph.to_u32())
        })
        .max_by_key(|size| size.ppem_x())
    else {
        return false;
    };
    let Ok(location) = size.location(locations.offset_data(), glyph) else {
        return false;
    };
    if location.is_empty() {
        return false;
    }
    let Ok(bitmap) = data.data(&location) else {
        return false;
    };
    match bitmap.content {
        BitmapContent::Data(format, bytes) => {
            !bytes.is_empty() && (format == BitmapDataFormat::Png || location.bit_depth == 32)
        }
        BitmapContent::Composite(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skrifa::MetadataProvider;

    const COLOR_FONT: &[u8] = include_bytes!("../../test_fonts/GpuiTestColor.ttf");
    const COLOR_V1_FONT: &[u8] = include_bytes!("../../test_fonts/GpuiTestColorV1.ttf");
    const LILEX: &[u8] = include_bytes!("../../../../assets/fonts/lilex/Lilex-Regular.ttf");

    const LAYERS: ColorGlyphSupport = ColorGlyphSupport {
        colr: ColrSupport::Layers,
        bitmaps: ColorBitmapSupport::Drawn,
    };
    const PAINT_GRAPHS: ColorGlyphSupport = ColorGlyphSupport {
        colr: ColrSupport::LayersAndPaintGraphs,
        bitmaps: ColorBitmapSupport::Drawn,
    };

    fn glyph(data: &[u8], character: char) -> GlyphId {
        let face = FontRef::new(data).unwrap();
        GlyphId(face.charmap().map(character).unwrap().to_u32())
    }

    fn from_tables(data: &[u8], support: ColorGlyphSupport) -> FontFaceInfo {
        let face = FontRef::new(data).unwrap();
        FontFaceInfo::from_tables(
            |tag| {
                face.table_data(Tag::new(&tag))
                    .map(|data| data.as_bytes().to_vec())
            },
            support,
        )
    }

    #[test]
    fn colr_layer_glyphs_are_color_glyphs() {
        for info in [
            FontFaceInfo::from_font_data(COLOR_FONT, 0, LAYERS),
            from_tables(COLOR_FONT, LAYERS),
        ] {
            assert!(info.is_color_glyph(glyph(COLOR_FONT, 'A')));
            assert!(!info.is_color_glyph(glyph(COLOR_FONT, 'm')));
        }
    }

    #[test]
    fn colr_paint_graphs_are_color_glyphs_only_where_drawn() {
        let paint_graph = glyph(COLOR_V1_FONT, 'A');
        for (support, is_color_glyph) in [(LAYERS, false), (PAINT_GRAPHS, true)] {
            for info in [
                FontFaceInfo::from_font_data(COLOR_V1_FONT, 0, support),
                from_tables(COLOR_V1_FONT, support),
            ] {
                assert_eq!(
                    info.is_color_glyph(paint_graph),
                    is_color_glyph,
                    "{support:?}"
                );
            }
        }
    }

    const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";

    #[test]
    fn empty_bitmap_does_not_borrow_the_next_glyphs_image() {
        // One CBLC size with a format 1 index. Glyphs 1 and 2 start at the
        // same offset, so only glyph 2 owns the format 17 PNG in CBDT.
        let mut locations = Vec::new();
        for value in [0x00030000u32, 1, 56, 28, 1] {
            locations.extend(value.to_be_bytes());
        }
        locations.resize(48, 0);
        locations.extend([0, 1, 0, 2, 16, 16, 32, 1]);
        locations.extend([0, 1, 0, 2, 0, 0, 0, 8]);
        locations.extend([0, 1, 0, 17, 0, 0, 0, 4]);
        locations.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 33]);
        let mut data = vec![0, 3, 0, 0, 1, 1, 0, 0, 1, 0, 0, 0, 24];
        data.extend(PNG_HEADER);
        let data = Cbdt::read(data.as_slice().into()).unwrap();
        let locations = Cblc::read(locations.as_slice().into()).unwrap();
        assert!(!has_cbdt_image(&data, &locations, skrifa::GlyphId::new(1)));
        assert!(has_cbdt_image(&data, &locations, skrifa::GlyphId::new(2)));
    }

    #[test]
    fn sbix_follows_duplicate_images_but_stops_on_cycles() {
        // Three glyphs: a PNG header, a duplicate of it and a self-reference.
        let mut bytes = vec![0, 16, 0, 72];
        for offset in [20u32, 52, 62, 72] {
            bytes.extend(offset.to_be_bytes());
        }
        bytes.extend(b"\0\0\0\0png ");
        bytes.extend(PNG_HEADER);
        bytes.extend(b"\0\0\0\0dupe\0\0");
        bytes.extend(b"\0\0\0\0dupe\0\x02");
        let strike = Strike::read(bytes.as_slice().into(), 3).unwrap();
        assert!(has_sbix_image(&strike, skrifa::GlyphId::new(0)));
        assert!(has_sbix_image(&strike, skrifa::GlyphId::new(1)));
        assert!(!has_sbix_image(&strike, skrifa::GlyphId::new(2)));
    }

    #[test]
    fn missing_palette_and_disabled_bitmaps_do_not_mark_color_glyphs() {
        let face = FontRef::new(COLOR_FONT).unwrap();
        let info = FontFaceInfo::from_tables(
            |tag| match &tag {
                b"CPAL" => None,
                b"CBDT" | b"CBLC" | b"sbix" => panic!("bitmap lookup is disabled"),
                _ => face.table_data(Tag::new(&tag)).map(|data| data.as_bytes()),
            },
            ColorGlyphSupport {
                bitmaps: ColorBitmapSupport::NotDrawn,
                ..LAYERS
            },
        );
        assert!(!info.is_color_glyph(glyph(COLOR_FONT, 'A')));
    }

    #[test]
    fn unusable_palettes_do_not_mark_color_glyphs() {
        let face = FontRef::new(COLOR_FONT).unwrap();
        let palette = face.table_data(Tag::new(b"CPAL")).unwrap().as_bytes();
        let cpal = Cpal::read(palette.into()).unwrap();
        let mut empty = palette.to_vec();
        empty[cpal.num_palette_entries_byte_range()].fill(0);
        let mut invalid_index = palette.to_vec();
        invalid_index[cpal.color_record_indices_byte_range()].fill(0xff);
        for (case, data) in [
            ("no palettes", &[0; 12][..]),
            ("empty palette", empty.as_slice()),
            ("out-of-range index", invalid_index.as_slice()),
            ("missing indices", &palette[..12]),
            ("truncated records", &palette[..palette.len() - 1]),
        ] {
            let info = FontFaceInfo::from_tables(
                |tag| match &tag {
                    b"CPAL" => Some(data),
                    _ => face.table_data(Tag::new(&tag)).map(|data| data.as_bytes()),
                },
                LAYERS,
            );
            assert!(!info.is_color_glyph(glyph(COLOR_FONT, 'A')), "{case}");
        }
    }

    #[test]
    fn fallback_class_follows_fixed_pitch() {
        for (data, fallback_class) in [
            (LILEX, FallbackFontClass::Monospace),
            (COLOR_FONT, FallbackFontClass::Proportional),
        ] {
            assert_eq!(
                FontFaceInfo::from_font_data(data, 0, LAYERS).fallback_class(),
                fallback_class
            );
            assert_eq!(from_tables(data, LAYERS).fallback_class(), fallback_class);
        }
    }
}
