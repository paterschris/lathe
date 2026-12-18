use super::tests::{init_test, open};
use super::*;
use extension_host::wasm_host::lathe_views::{Node, validate};
use gpui::{ImageFormat, TestAppContext, VisualTestContext};

fn svg(width: u32, height: u32) -> NodeKind {
    NodeKind::Image {
        image: ViewImage::new(
            ImageFormat::Svg,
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
        image: ViewImage::new(ImageFormat::Png, b"not a png".to_vec()),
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
