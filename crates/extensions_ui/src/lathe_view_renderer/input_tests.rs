use gpui::{TestAppContext, VisualTestContext};

use super::tests::{click, init_test, open, sample_view, take};
use super::*;

#[gpui::test]
async fn test_clicks_reach_the_extension(cx: &mut TestAppContext) {
    init_test(cx);
    let (_host, _views, recorded, cx) = open(sample_view("", false), cx);

    click("go", cx);
    click("hidden", cx);
    click("main", cx);
    assert_eq!(
        take(&recorded),
        vec![
            ("go".to_string(), ViewEvent::Clicked),
            ("hidden".to_string(), ViewEvent::Toggled(true)),
            ("main".to_string(), ViewEvent::Clicked),
        ]
    );
}

#[gpui::test]
async fn test_typing_and_enter(cx: &mut TestAppContext) {
    init_test(cx);
    let (host, views, recorded, cx) = open(sample_view("", false), cx);
    let editor_handle = host.read_with(cx, |host, cx| {
        host.element_focus_handle("filter", cx).unwrap()
    });
    cx.update(|window, cx| window.focus(&editor_handle, cx));
    cx.simulate_input("rs");
    cx.run_until_parked();
    assert_eq!(take(&recorded), vec![], "nothing until typing pauses");

    cx.executor().advance_clock(INPUT_DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(
        take(&recorded),
        vec![("filter".to_string(), ViewEvent::InputChanged("rs".into()))]
    );

    cx.simulate_input("t");
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(
        take(&recorded),
        vec![
            ("filter".to_string(), ViewEvent::InputChanged("rst".into())),
            ("filter".to_string(), ViewEvent::Submitted("rst".into())),
        ],
        "Enter flushes the pending change before submitting"
    );
    cx.executor().advance_clock(INPUT_DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(
        take(&recorded),
        vec![],
        "the flushed change isn't sent twice"
    );

    // While the user is in the field, a value from the extension doesn't
    // overwrite what they typed.
    let editor_text = |host: &Entity<ExtensionViewHost>, cx: &mut VisualTestContext| {
        host.read_with(cx, |host, cx| {
            host.inputs["filter"].editor.read(cx).text(cx)
        })
    };
    views.update(cx, |views, cx| {
        views.set_view(
            "ext".into(),
            "main".into(),
            sample_view("from extension", false),
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(editor_text(&host, cx), "rst");

    let host_focus = host.read_with(cx, |host, cx| host.focus_handle(cx));
    cx.update(|window, cx| window.focus(&host_focus, cx));
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), sample_view("synced", false));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(
        editor_text(&host, cx),
        "synced",
        "once unfocused, it takes the new value"
    );
}

#[gpui::test]
async fn test_keyboard_focus_and_enter(cx: &mut TestAppContext) {
    init_test(cx);
    let (host, _views, recorded, cx) = open(sample_view("", false), cx);
    let host_focus = host.read_with(cx, |host, cx| host.focus_handle(cx));
    cx.update(|window, cx| window.focus(&host_focus, cx));

    let focused = |id: &str, host: &Entity<ExtensionViewHost>, cx: &mut VisualTestContext| {
        let handle = host.read_with(cx, |host, cx| host.element_focus_handle(id, cx).unwrap());
        cx.update(|window, _| handle.is_focused(window))
    };

    cx.dispatch_action(menu::SelectNext);
    cx.run_until_parked();
    assert!(focused("go", &host, cx), "Tab reaches the first button");
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(
        take(&recorded),
        vec![("go".to_string(), ViewEvent::Clicked)]
    );

    cx.dispatch_action(menu::SelectNext);
    cx.run_until_parked();
    assert!(focused("filter", &host, cx), "then the text input");
}
