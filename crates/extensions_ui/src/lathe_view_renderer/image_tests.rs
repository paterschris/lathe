use super::images::{MAX_IMAGE_PIXELS, MAX_IMAGE_SIDE, decode, svg_scale};
use super::tests::{init_test, open};
use super::*;
use extension_host::wasm_host::lathe_views::{Node, validate};
use gpui::{ImageFormat, TestAppContext, VisualTestContext};

fn svg(width: u32, height: u32) -> NodeKind {
    NodeKind::Image {
        image: ViewImage::new(
            ImageFormat::SVG,
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"/>"#
            )
            .into_bytes(),
        ),
        alt: None,
    }
}

fn node(kind: NodeKind, children: &[u32]) -> Node {
    Node {
        kind,
        children: children.to_vec(),
    }
}

fn image_bounds(index: u32, cx: &mut VisualTestContext) -> Option<gpui::Bounds<gpui::Pixels>> {
    let name: &'static str = Box::leak(format!("lathe-view-image-{index}").into_boxed_str());
    cx.debug_bounds(name)
}

fn shown_id(
    host: &Entity<ExtensionViewHost>,
    index: u32,
    cx: &mut VisualTestContext,
) -> Option<u64> {
    host.read_with(cx, |host, _| host.image_shown.get(&index).copied())
}

fn id_of(kind: &NodeKind) -> u64 {
    match kind {
        NodeKind::Image { image, .. } => image.id(),
        _ => panic!("not an image"),
    }
}

#[gpui::test]
async fn test_images_shrink_to_fit_and_keep_full_size_in_scroll(cx: &mut TestAppContext) {
    init_test(cx);
    let view = validate(vec![
        node(NodeKind::Column, &[1, 2, 3]),
        node(svg(4000, 1000), &[]),
        node(svg(300, 100), &[]),
        node(NodeKind::Scroll, &[4]),
        node(svg(4000, 1000), &[]),
    ])
    .expect("valid view");
    let (_host, _views, _recorded, cx) = open(view, cx);
    cx.run_until_parked();
    let viewport = cx.update(|window, _| window.viewport_size());

    let wide = image_bounds(1, cx).expect("the wide image is drawn");
    assert!(wide.size.width <= viewport.width);
    assert!(
        wide.size.width < px(4000.),
        "the test window is narrower than the image"
    );
    assert!(
        (wide.size.width / wide.size.height - 4.0).abs() < 0.01,
        "it keeps its shape when it shrinks: {wide:?}"
    );

    let small = image_bounds(2, cx).expect("the small image is drawn");
    assert_eq!(
        small.size,
        gpui::size(px(300.), px(100.)),
        "never stretched"
    );

    let scrolled = image_bounds(4, cx).expect("the image in the scroll is drawn");
    assert_eq!(scrolled.size, gpui::size(px(4000.), px(1000.)));
}

#[gpui::test]
async fn test_changed_image_replaces_old_once_decoded(cx: &mut TestAppContext) {
    init_test(cx);
    let first = svg(300, 100);
    let second = svg(200, 100);
    let (first_id, second_id) = (id_of(&first), id_of(&second));
    let (host, views, _recorded, cx) = open(
        validate(vec![node(NodeKind::Column, &[1]), node(first, &[])]).expect("valid view"),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(shown_id(&host, 1, cx), Some(first_id));

    let next = validate(vec![node(NodeKind::Column, &[1]), node(second, &[])]).expect("valid view");
    views.update(cx, |views, _| {
        views.set_view("ext".into(), "main".into(), next.clone())
    });
    // Prepare without letting the decode finish: the old image stays up.
    cx.update(|window, cx| host.update(cx, |host, cx| host.prepare(&next, window, cx)));
    assert_eq!(shown_id(&host, 1, cx), Some(first_id));
    host.read_with(cx, |host, _| {
        assert!(host.images.contains_key(&first_id));
        assert!(host.images.contains_key(&second_id));
    });

    views.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(shown_id(&host, 1, cx), Some(second_id));
    assert_eq!(
        host.read_with(cx, |host, _| host
            .images
            .keys()
            .copied()
            .collect::<Vec<_>>()),
        vec![second_id],
        "the old image is forgotten once nothing shows it"
    );
    assert_eq!(
        image_bounds(1, cx).map(|bounds| bounds.size),
        Some(gpui::size(px(200.), px(100.)))
    );

    let empty = validate(vec![node(NodeKind::Column, &[])]).expect("valid view");
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), empty);
        cx.notify();
    });
    cx.run_until_parked();
    host.read_with(cx, |host, _| {
        assert!(host.images.is_empty());
        assert!(host.image_shown.is_empty());
    });
}

#[gpui::test]
async fn test_undecodable_image_shows_nothing_drawn(cx: &mut TestAppContext) {
    init_test(cx);
    let broken = NodeKind::Image {
        image: ViewImage::new(ImageFormat::PNG, b"not a png".to_vec()),
        alt: Some("A diagram".into()),
    };
    let (host, _views, _recorded, cx) = open(
        validate(vec![node(NodeKind::Column, &[1]), node(broken, &[])]).expect("valid view"),
        cx,
    );
    cx.run_until_parked();
    assert!(image_bounds(1, cx).is_none());
    host.read_with(cx, |host, _| {
        assert!(
            host.images
                .values()
                .all(|state| matches!(state.decoded, Some(Err(_))))
        );
    });
}

#[gpui::test]
async fn test_images_in_a_row_make_room_for_their_siblings(cx: &mut TestAppContext) {
    init_test(cx);
    let label = NodeKind::Text {
        text: "A label beside the image".into(),
        style: TextStyle::Body,
        tone: Tone::Neutral,
    };
    let view = validate(vec![
        node(NodeKind::Column, &[1]),
        node(NodeKind::Row, &[2, 3]),
        node(label, &[]),
        node(svg(4000, 1000), &[]),
    ])
    .expect("valid view");
    let (_host, _views, _recorded, cx) = open(view, cx);
    cx.run_until_parked();
    let viewport = cx.update(|window, _| window.viewport_size());

    let wide = image_bounds(3, cx).expect("the image is drawn");
    assert!(
        wide.right() <= viewport.width,
        "the image shrinks to the room its sibling leaves: {wide:?} in {viewport:?}"
    );
    assert!(
        wide.origin.x > px(0.),
        "the label keeps its place: {wide:?}"
    );
    assert!(
        (wide.size.width / wide.size.height - 4.0).abs() < 0.01,
        "it keeps its shape when it shrinks: {wide:?}"
    );
}

/// A PNG declaring 20,000 × 20,000 pixels, with an empty image data chunk.
const HUGE_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x4e, 0x20, 0x00, 0x00, 0x4e, 0x20, 0x08, 0x06, 0x00, 0x00, 0x00, 0xe3, 0x70, 0x46,
    0x39, 0x00, 0x00, 0x00, 0x08, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x48, 0x06, 0x89, 0xd2, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60,
    0x82,
];

#[gpui::test]
async fn test_images_too_big_to_draw_are_refused_before_decoding(cx: &mut TestAppContext) {
    init_test(cx);
    let svg_renderer = cx.update(|cx| cx.svg_renderer());

    let error = decode(
        &ViewImage::new(ImageFormat::PNG, HUGE_PNG.to_vec()),
        svg_renderer.clone(),
    )
    .err()
    .expect("a 20,000 pixel square PNG is refused");
    assert!(error.to_string().contains("20000×20000"), "{error:#}");

    let huge_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20000" height="20000"/>"#;
    assert!(
        decode(
            &ViewImage::new(ImageFormat::SVG, huge_svg.to_vec()),
            svg_renderer.clone()
        )
        .is_err(),
        "an SVG too big to draw even at half resolution is refused"
    );

    // A big diagram is drawn at fewer pixels per point, but keeps its size.
    let big_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="6000" height="6000"/>"#;
    let decoded = decode(
        &ViewImage::new(ImageFormat::SVG, big_svg.to_vec()),
        svg_renderer,
    )
    .expect("a big SVG is drawn");
    assert_eq!(decoded.size, gpui::size(px(6000.), px(6000.)));
    let pixels = decoded.image.size(0);
    assert!(
        u64::try_from(pixels.width.0).unwrap_or(0) * u64::try_from(pixels.height.0).unwrap_or(0)
            <= MAX_IMAGE_PIXELS,
        "{pixels:?}"
    );
}

#[test]
fn test_svg_scale_fits_the_pixel_budget() {
    let scale = |width: f32, height: f32| svg_scale(gpui::size(width, height)).ok();
    assert_eq!(scale(300., 100.), Some(gpui::SMOOTH_SVG_SCALE_FACTOR));
    let big = scale(6000., 6000.).expect("drawn");
    assert!(big < 1.0 && 6000. * 6000. * big * big <= MAX_IMAGE_PIXELS as f32);
    let long = scale(30000., 10.).expect("drawn");
    assert!(30000. * long <= MAX_IMAGE_SIDE as f32);
    assert_eq!(scale(100_000., 10.), None, "too long to draw legibly");
}
