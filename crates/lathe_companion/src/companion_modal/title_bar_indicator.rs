//! The title bar button that shows whether paired phones are connected.

use super::*;

/// Phone icon in the title bar while the companion is on. Its color shows the
/// connection, and clicking it opens the companion dialog. "Idle" shows next to
/// it once you've been away from Lathe long enough for phones to get pushes.
struct TitleBarIndicator {
    companion: Entity<Companion>,
    idle: bool,
    _subscription: Subscription,
    _activity: Task<()>,
}

/// How often the indicator checks whether you went idle or came back.
const ACTIVITY_CHECK: Duration = Duration::from_secs(1);

pub(crate) fn register_title_bar_indicator(cx: &mut App) {
    let Some(companion) = Companion::global(cx) else {
        return;
    };
    let indicator = cx.new(|cx| TitleBarIndicator {
        _subscription: cx.observe(&companion, |_, _, cx| cx.notify()),
        idle: !activity::is_active(cx),
        // Input doesn't reach this view, so it checks, and redraws on a change.
        _activity: cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(ACTIVITY_CHECK).await;
                let changed = this.update(cx, |this: &mut TitleBarIndicator, cx| {
                    let idle = !activity::is_active(cx);
                    if idle != this.idle {
                        this.idle = idle;
                        cx.notify();
                    }
                });
                if changed.is_err() {
                    return;
                }
            }
        }),
        companion,
    });
    lathe_hooks::LatheHooks::update(cx, |hooks| {
        hooks
            .title_bar_status_items
            .push(std::rc::Rc::new(move |_, cx| {
                let visible = CompanionSettings::get_global(cx).enabled;
                visible.then(|| indicator.clone().into_any_element())
            }));
    });
}

impl Render for TitleBarIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let companion = self.companion.read(cx);
        let online = companion
            .devices()
            .iter()
            .filter(|device| companion.is_online(&device.device_id))
            .map(|device| device.name.clone())
            .collect::<Vec<_>>();
        let (color, tooltip): (Color, SharedString) = match companion.status() {
            ConnectionStatus::Connected if !online.is_empty() => (
                Color::Accent,
                format!("Lathe Companion: {} connected", online.join(", ")).into(),
            ),
            ConnectionStatus::Connected if companion.devices().is_empty() => {
                (Color::Muted, "Lathe Companion: no phone paired".into())
            }
            ConnectionStatus::Connected => {
                (Color::Muted, "Lathe Companion: no phone connected".into())
            }
            ConnectionStatus::Off | ConnectionStatus::Connecting => {
                (Color::Muted, "Lathe Companion: connecting…".into())
            }
            ConnectionStatus::Reconnecting { .. } => (
                Color::Warning,
                "Lathe Companion: reconnecting to the relay…".into(),
            ),
            ConnectionStatus::Stopped { .. } | ConnectionStatus::Failed { .. } => {
                (Color::Error, "Lathe Companion: not connected".into())
            }
        };
        let minutes = CompanionSettings::get_global(cx).idle_minutes;
        h_flex()
            .gap_1()
            .child(
                IconButton::new("lathe-companion-indicator", IconName::Phone)
                    .icon_size(IconSize::Small)
                    .icon_color(color)
                    .tooltip(Tooltip::text(tooltip))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenCompanion), cx)),
            )
            // Hidden with idle_minutes at 0, since then you're never "active".
            // No tooltip: reaching for it with the mouse makes you active, and
            // the label goes before you could read one. The dialog explains it.
            .when(self.idle && minutes > 0, |this| {
                this.child(
                    Label::new("Idle")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
    }
}
