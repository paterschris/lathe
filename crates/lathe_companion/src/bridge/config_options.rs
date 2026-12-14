//! Conversion of agent session config options into the phone protocol.

use super::*;

/// The thread's model and effort choices, as the phone sees them. Modes and
/// anything else stay on the desk: some modes skip permission prompts.
pub(super) fn phone_config_options(thread: &AcpThread, cx: &App) -> Option<Vec<ConfigOption>> {
    let provider = thread
        .connection()
        .session_config_options(thread.session_id(), cx)?;
    let options = convert_config_options(&provider.config_options());
    (!options.is_empty()).then_some(options)
}

/// Only a value the agent offered is passed on.
pub(super) fn config_value(
    option: &ConfigOption,
    value: &serde_json::Value,
) -> Result<acp::SessionConfigOptionValue, ErrorBody> {
    match (&option.kind, value) {
        (ConfigKind::Select { options, .. }, serde_json::Value::String(value))
            if options.iter().any(|choice| &choice.value == value) =>
        {
            Ok(acp::SessionConfigOptionValue::id(value.clone()))
        }
        (ConfigKind::Boolean { .. }, serde_json::Value::Bool(value)) => {
            Ok(acp::SessionConfigOptionValue::boolean(*value))
        }
        _ => Err(ErrorBody::new(
            ErrorCode::BadMessage,
            "That choice isn't offered for this thread.",
        )),
    }
}

pub(super) fn convert_config_options(options: &[acp::SessionConfigOption]) -> Vec<ConfigOption> {
    options
        .iter()
        .filter_map(|option| {
            let category = match option.category.as_ref()? {
                acp::SessionConfigOptionCategory::Model => ConfigCategory::Model,
                acp::SessionConfigOptionCategory::ThoughtLevel => ConfigCategory::ThoughtLevel,
                _ => return None,
            };
            let kind = match &option.kind {
                acp::SessionConfigKind::Select(select) => {
                    let choice = |choice: &acp::SessionConfigSelectOption, group: Option<&str>| {
                        ConfigChoice {
                            value: choice.value.0.to_string(),
                            name: choice.name.clone(),
                            description: choice.description.clone(),
                            group: group.map(str::to_string),
                        }
                    };
                    let options = match &select.options {
                        acp::SessionConfigSelectOptions::Ungrouped(options) => {
                            options.iter().map(|option| choice(option, None)).collect()
                        }
                        acp::SessionConfigSelectOptions::Grouped(groups) => groups
                            .iter()
                            .flat_map(|group| {
                                group
                                    .options
                                    .iter()
                                    .map(|option| choice(option, Some(&group.name)))
                            })
                            .collect(),
                        _ => return None,
                    };
                    ConfigKind::Select {
                        current_value: select.current_value.0.to_string(),
                        options,
                    }
                }
                acp::SessionConfigKind::Boolean(boolean) => ConfigKind::Boolean {
                    current_value: boolean.current_value,
                },
                _ => return None,
            };
            Some(ConfigOption {
                config_id: option.config_id.0.to_string(),
                name: option.name.clone(),
                description: option.description.clone(),
                category,
                kind,
            })
        })
        .collect()
}
