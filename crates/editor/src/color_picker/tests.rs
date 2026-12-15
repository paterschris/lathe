use super::color_literal::to_bytes;
use super::*;
use crate::editor_tests::init_test;
use gpui::{TestAppContext, VisualTestContext};
use project::{FakeFs, Project};
use util::{path, rel_path::rel_path};
use workspace::MultiWorkspace;

/// What clicking a swatch does: open the picker on the color the swatch
/// sits in front of, wherever the cursor happens to be.
#[gpui::test]
async fn pick_color_at_opens_the_picker_for_that_color(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/a"),
        serde_json::json!({ "style.css": "a { color: #ff0000; }\nb { color: red; }\n" }),
    )
    .await;
    let project = Project::test(fs, [path!("/a").as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(*window, cx);
    let worktree_id = workspace.update_in(cx, |workspace, _, cx| {
        workspace.project().update(cx, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        })
    });
    let editor = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path("style.css")), None, true, window, cx)
        })
        .await
        .unwrap()
        .downcast::<Editor>()
        .unwrap();

    // The cursor is on the second line, away from any color.
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(1, 0)..Point::new(1, 0)])
        });
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let swatch = snapshot.anchor_before(Point::new(0, 11));
        editor.pick_color_at(swatch, window, cx);
    });
    let picker = workspace.update(cx, |workspace, cx| {
        workspace.active_modal::<ColorPicker>(cx)
    });
    let picker = picker.expect("the picker opens");
    picker.read_with(cx, |picker, _| {
        assert_eq!(to_bytes(picker.literal.color), [255, 0, 0, 255]);
    });

    // Nothing opens where there is no color.
    cx.dispatch_action(menu::Cancel);
    editor.update_in(cx, |editor, window, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let not_a_color = snapshot.anchor_before(Point::new(1, 11));
        editor.pick_color_at(not_a_color, window, cx);
    });
    let picker = workspace.update(cx, |workspace, cx| {
        workspace.active_modal::<ColorPicker>(cx)
    });
    assert!(picker.is_none());
}

fn literal(text: &str) -> ColorLiteral {
    let literals = color_literals(text);
    assert_eq!(literals.len(), 1, "expected one literal in {text:?}");
    literals[0]
}

fn round_trip(text: &str) -> String {
    let literal = literal(text);
    literal.format(literal.color)
}

#[test]
fn finds_literals_and_skips_lookalikes() {
    let line = r##"color: #fff; bg: rgba(0, 0, 0, 0.5); gpui::rgb(0x1e1e2e); id = 0x1234;"##;
    let found: Vec<&str> = color_literals(line)
        .iter()
        .map(|literal| &line[literal.range.0..literal.range.1])
        .collect();
    assert_eq!(found, ["#fff", "rgba(0, 0, 0, 0.5)", "0x1e1e2e"]);

    assert!(color_literals("&#123; #12345 r#add a0x112233 #ffffffz").is_empty());
    assert!(color_literals("myrgb(1, 2, 3) rgb(1, 2)").is_empty());
}

#[test]
fn cursor_just_after_a_literal_still_finds_it() {
    let line = "a: #ff0000;";
    assert!(color_literal_at(line, 3).is_some());
    assert!(color_literal_at(line, 10).is_some());
    assert!(color_literal_at(line, 11).is_none());
    assert!(color_literal_at(line, 1).is_none());
}

#[test]
fn formats_preserve_the_original_notation() {
    for text in [
        "#fff",
        "#ABCD",
        "#1e1e2e",
        "#1E1E2E80",
        "0x1e1e2e",
        "0X1E1E2EFF",
        "rgb(30, 30, 46)",
        "rgba(30, 30, 46, 0.5)",
        "rgb(30 30 46 / 50%)",
        "hsl(240deg 21% 15%)",
        "HSLA(0, 100%, 50%, 0.25)",
    ] {
        assert_eq!(round_trip(text), text);
    }
}

#[test]
fn alpha_is_added_only_when_needed() {
    let translucent = Rgba {
        r: 1.,
        g: 0.,
        b: 0.,
        a: 0.5,
    };
    assert_eq!(literal("#f00").format(translucent), "#ff000080");
    assert_eq!(literal("0xff0000").format(translucent), "0xff000080");
    assert_eq!(
        literal("rgb(255, 0, 0)").format(translucent),
        "rgba(255, 0, 0, 0.5)"
    );
    assert_eq!(
        literal("rgb(255 0 0)").format(translucent),
        "rgb(255 0 0 / 0.5)"
    );
    assert_eq!(
        literal("#123").format(literal("#112233").color),
        "#123",
        "a color expressible in short hex keeps the short form"
    );
}

#[test]
fn hsv_round_trips_through_rgb() {
    for text in ["#ff0000", "#1e1e2e", "#89b4fa", "#000000", "#ffffff"] {
        let color = literal(text).color;
        let back = Hsva::from_rgba(color).to_rgba();
        assert_eq!(to_bytes(back), to_bytes(color), "{text}");
    }
}
