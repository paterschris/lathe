//! `update-view` for extensions built with `lathe_extension_api` 0.2.0-alpha.5
//! or earlier, whose `node-kind` has no `image` case. See `legacy_views.wit`.

use super::*;
use v0_2_0::lathe::extension0_2_0::views as wit_views;

wasmtime::component::bindgen!({
    imports: {
        default: async | trappable,
    },
    path: "src/wasm_host/lathe/legacy_views.wit",
    world: "lathe:extension/legacy-views@0.2.0",
});

use self::lathe::extension::views as legacy;

/// Replaces the current `update-view` in a linker that already has the 0.2
/// imports. Every other `views` function stays as it is.
pub(super) fn shadow_update_view(linker: &mut Linker<WasmState>) -> wasmtime::Result<()> {
    linker.allow_shadowing(true);
    let result = LegacyViews::add_to_linker::<_, WasmState>(linker, |state| state);
    linker.allow_shadowing(false);
    result
}

impl legacy::Host for WasmState {
    async fn update_view(
        &mut self,
        view_id: String,
        view: legacy::View,
    ) -> wasmtime::Result<Result<(), String>> {
        wit_views::Host::update_view(self, view_id, to_current_view(view)).await
    }
}

fn to_current_tone(tone: legacy::Tone) -> wit_views::Tone {
    match tone {
        legacy::Tone::Neutral => wit_views::Tone::Neutral,
        legacy::Tone::Accent => wit_views::Tone::Accent,
        legacy::Tone::Success => wit_views::Tone::Success,
        legacy::Tone::Warning => wit_views::Tone::Warning,
        legacy::Tone::Error => wit_views::Tone::Error,
    }
}

pub(super) fn to_current_view(view: legacy::View) -> wit_views::View {
    wit_views::View {
        nodes: view
            .nodes
            .into_iter()
            .map(|node| wit_views::Node {
                kind: to_current_kind(node.kind),
                children: node.children,
            })
            .collect(),
    }
}

fn to_current_kind(kind: legacy::NodeKind) -> wit_views::NodeKind {
    use wit_views::NodeKind;
    match kind {
        legacy::NodeKind::Column => NodeKind::Column,
        legacy::NodeKind::Row => NodeKind::Row,
        legacy::NodeKind::Scroll => NodeKind::Scroll,
        legacy::NodeKind::Text(text) => NodeKind::Text(wit_views::TextNode {
            text: text.text,
            style: match text.style {
                legacy::TextStyle::Body => wit_views::TextStyle::Body,
                legacy::TextStyle::Muted => wit_views::TextStyle::Muted,
                legacy::TextStyle::Heading => wit_views::TextStyle::Heading,
                legacy::TextStyle::Code => wit_views::TextStyle::Code,
            },
            tone: to_current_tone(text.tone),
        }),
        legacy::NodeKind::Button(button) => NodeKind::Button(wit_views::ButtonNode {
            id: button.id,
            label: button.label,
            icon: button.icon,
            tooltip: button.tooltip,
            disabled: button.disabled,
        }),
        legacy::NodeKind::ListItem(item) => NodeKind::ListItem(wit_views::ListItemNode {
            id: item.id,
            label: item.label,
            detail: item.detail,
            icon: item.icon,
            tooltip: item.tooltip,
            selected: item.selected,
            disabled: item.disabled,
            indent: item.indent,
            disclosure: match item.disclosure {
                legacy::Disclosure::None => wit_views::Disclosure::None,
                legacy::Disclosure::Collapsed => wit_views::Disclosure::Collapsed,
                legacy::Disclosure::Expanded => wit_views::Disclosure::Expanded,
            },
            menu: item
                .menu
                .into_iter()
                .map(|entry| wit_views::MenuEntry {
                    id: entry.id,
                    label: entry.label,
                })
                .collect(),
        }),
        legacy::NodeKind::TextInput(input) => NodeKind::TextInput(wit_views::TextInputNode {
            id: input.id,
            value: input.value,
            placeholder: input.placeholder,
            disabled: input.disabled,
        }),
        legacy::NodeKind::Checkbox(checkbox) => NodeKind::Checkbox(wit_views::CheckboxNode {
            id: checkbox.id,
            label: checkbox.label,
            checked: checkbox.checked,
            disabled: checkbox.disabled,
        }),
        legacy::NodeKind::Badge(badge) => NodeKind::Badge(wit_views::BadgeNode {
            text: badge.text,
            tone: to_current_tone(badge.tone),
        }),
        legacy::NodeKind::Select(select) => NodeKind::Select(wit_views::SelectNode {
            id: select.id,
            options: select
                .options
                .into_iter()
                .map(|option| wit_views::SelectOption {
                    value: option.value,
                    label: option.label,
                })
                .collect(),
            selected: select.selected,
            placeholder: select.placeholder,
            disabled: select.disabled,
        }),
        legacy::NodeKind::VirtualList(list) => NodeKind::VirtualList(wit_views::VirtualListNode {
            id: list.id,
            row_count: list.row_count,
            revision: list.revision,
        }),
        legacy::NodeKind::Progress(progress) => NodeKind::Progress(wit_views::ProgressNode {
            fraction: progress.fraction,
            label: progress.label,
        }),
        legacy::NodeKind::Markdown(markdown) => NodeKind::Markdown(markdown),
        legacy::NodeKind::Icon(name) => NodeKind::Icon(name),
        legacy::NodeKind::Divider => NodeKind::Divider,
        legacy::NodeKind::Spacer => NodeKind::Spacer,
    }
}
