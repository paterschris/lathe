use zed_extension_api as zed;

struct TestLatheExtensionV2Alpha1;

impl zed::Extension for TestLatheExtensionV2Alpha1 {
    fn new() -> Self {
        lathe_extension_api::register_command("say-hello", "Say Hello", || {
            lathe_extension_api::set_status_text(Some("hello from alpha.1"), None)
        })
        .expect("registering say-hello");
        TestLatheExtensionV2Alpha1
    }
}

zed::register_extension!(TestLatheExtensionV2Alpha1);
