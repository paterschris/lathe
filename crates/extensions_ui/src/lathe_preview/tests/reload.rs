//! Previews across rebuilds and updates of their extension.

use super::*;

#[gpui::test]
async fn test_rebuilding_the_extension_redraws_open_previews(cx: &mut TestAppContext) {
    let (app_state, received, availability) = init_test_with(Arc::default(), true, cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;
    open(&workspace, open_preview_action(), cx);
    let preview = only_preview(&workspace, cx);
    let view_id = opened_view_id(&received);
    received.lock().clear();
    let host = |preview: &Entity<ExtensionPreview>, cx: &mut VisualTestContext| {
        preview.read_with(cx, |preview, _| match &preview.state {
            PreviewState::Ready(host) => Some(host.entity_id()),
            _ => None,
        })
    };
    let first_host = host(&preview, cx).expect("ready");
    assert_eq!(availability.take_log(), ["preview-opened", "view-shown"]);

    availability.notify(cx);
    assert!(
        received.lock().is_empty(),
        "a store change that leaves the extension loaded asks for nothing"
    );

    availability.reload(cx);
    assert_eq!(
        std::mem::take(&mut *received.lock()),
        vec![(
            LatheSurfaceEvent::PreviewOpened {
                preview_id: "csv".into(),
                view_id,
                path: Some("data.csv".into()),
                abs_path: Some(path!("/root/data.csv").into()),
            },
            Some("a,b\n1,2\n3,4\n".to_string()),
        )],
        "the rebuilt extension hears about the open preview, under the same view id"
    );
    assert_eq!(
        host(&preview, cx),
        Some(first_host),
        "the old drawing stays up until the new copy replaces it"
    );
    assert_eq!(
        availability.take_log(),
        ["preview-opened", "view-shown"],
        "the new copy hears the preview is open, then that it's shown"
    );

    availability.notify(cx);
    assert!(received.lock().is_empty(), "once per reload");
}

#[gpui::test]
async fn test_reload_during_the_first_open(cx: &mut TestAppContext) {
    let (app_state, received, availability) = init_test_with(Arc::default(), true, cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;
    availability.take_log();

    // Reload before the first `preview-opened` has been answered.
    workspace.update_in(cx, |workspace, window, cx| {
        open_preview(workspace, &open_preview_action(), window, cx)
    });
    availability.reload_without_waiting(cx);
    cx.run_until_parked();

    assert_eq!(
        availability.take_log(),
        ["preview-opened", "preview-opened", "view-shown"],
        "the new copy hears about the preview before it hears it's shown"
    );
    assert_eq!(received.lock().len(), 2);
    let preview = only_preview(&workspace, cx);
    assert!(preview.read_with(cx, |preview, _| matches!(
        preview.state,
        PreviewState::Ready(_)
    )));
}

#[gpui::test]
async fn test_rebuilding_retries_a_failed_preview(cx: &mut TestAppContext) {
    let fail_opens = Arc::new(AtomicBool::new(true));
    let (app_state, received, availability) = init_test_with(fail_opens.clone(), true, cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;
    open(&workspace, open_preview_action(), cx);
    let preview = only_preview(&workspace, cx);
    assert!(preview.read_with(cx, |preview, _| matches!(
        preview.state,
        PreviewState::Failed(_)
    )));

    fail_opens.store(false, Ordering::SeqCst);
    received.lock().clear();
    availability.reload(cx);
    assert!(
        preview.read_with(cx, |preview, _| matches!(
            preview.state,
            PreviewState::Ready(_)
        )),
        "a fixed and rebuilt extension gets another chance"
    );
    assert!(matches!(
        received.lock().first(),
        Some((LatheSurfaceEvent::PreviewOpened { .. }, _))
    ));
}
