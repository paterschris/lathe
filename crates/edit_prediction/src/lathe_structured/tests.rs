mod patch_tests;
mod request_tests;

use db::AppDatabase;
use feature_flags::{FeatureFlag as _, FeatureFlagAppExt as _, FeatureFlagsSettings};
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::SettingsStore;

use crate::EditPredictionJumpsFeatureFlag;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(AppDatabase::test_new());
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        // Structured requests must not depend on Zed's jumps rollout flag.
        SettingsStore::update_global(cx, |store, cx| {
            store.register_setting::<FeatureFlagsSettings>();
            store.update_user_settings(cx, |content| {
                content.feature_flags.get_or_insert_default().insert(
                    EditPredictionJumpsFeatureFlag::NAME.to_string(),
                    "off".to_string(),
                );
            });
        });
        cx.update_flags(false, vec![]);
    });
}
