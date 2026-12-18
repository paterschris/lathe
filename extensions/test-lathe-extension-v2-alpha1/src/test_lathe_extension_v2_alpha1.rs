use zed_extension_api as zed;

struct TestLatheExtensionV2Alpha1;

impl zed::Extension for TestLatheExtensionV2Alpha1 {
    fn new() -> Self {
        lathe_extension_api::register_command("say-hello", "Say Hello", || {
            lathe_extension_api::set_status_text(Some("hello from alpha.1"), None)?;
            // Imports `update-view` with the `view` type from before images.
            let mut view = lathe_extension_api::ViewBuilder::column();
            view.text("hello from alpha.1", lathe_extension_api::TextStyle::Body);
            lathe_extension_api::update_view("hello", &view.build())
        })
        .expect("registering say-hello");
        TestLatheExtensionV2Alpha1
    }
}

zed::register_extension!(TestLatheExtensionV2Alpha1);
