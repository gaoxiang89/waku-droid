//! The usage meter under the composer: a circular context-window gauge that
//! opens a panel with the session's context occupancy and the account's
//! rate-limit lanes, mirroring Claude Code's `/usage` rows. Context numbers
//! stream in from every provider transport that reports them; plan lanes come
//! from the Claude OAuth endpoint (fetched off-thread in [`crate::usage`]),
//! OpenCode Go's usage endpoint, Grok's billing probe, Antigravity's `/usage`
//! probe, and Codex's own rate-limit notifications. Frames read only snapshots
//! stored on the entity.

use gpui::{PathBuilder, relative};

use super::*;
use crate::usage::{PlanUsage, format_tokens, reset_label};

const USAGE_METER_MENU_ID: &str = "usage-meter";

/// Providers with an account-level plan fetcher. Codex additionally refreshes
/// live from its own stream notifications.
pub(super) const PLAN_USAGE_PROVIDERS: [ProviderKind; 5] = [
    ProviderKind::Claude,
    ProviderKind::Codex,
    ProviderKind::OpenCode,
    ProviderKind::Grok,
    ProviderKind::Antigravity,
];

/// Providers whose plan usage probe invokes a headless CLI (`agy -p`) and
/// must therefore only run on explicit user action (never background timers,
/// panel opens, or settings navigation).
pub(super) fn plan_usage_is_manual_only(provider: ProviderKind) -> bool {
    matches!(provider, ProviderKind::Antigravity)
}

/// Refresh cadences for the plan snapshots. Quota moves only when turns run,
/// so idle refreshes stay rare; a settled turn or a just-opened panel asks
/// sooner. Providers that spawn a probe process (Grok, Antigravity) keep a
/// wider idle cadence.
const PLAN_USAGE_REFRESH: Duration = Duration::from_secs(300);
const PLAN_USAGE_REFRESH_PROBE: Duration = Duration::from_secs(600);
const PLAN_USAGE_REFRESH_STALE: Duration = Duration::from_secs(30);
const PLAN_USAGE_RETRY: Duration = Duration::from_secs(90);

impl Waku {
    /// Start background fetches of any plan meters whose snapshot is due on
    /// the selected host. The slow maintenance clock and explicit panel-open
    /// requests call this; guards keep it to one in-flight fetch per provider.
    pub(super) fn maybe_refresh_plan_usage(&mut self, cx: &mut Context<Self>) {
        let host = self.selected_host_key();
        self.maybe_refresh_plan_usage_for_host(&host, cx);
    }

    /// Start background fetches of any due plan meters on `host`.
    pub(super) fn maybe_refresh_plan_usage_for_host(
        &mut self,
        host: &waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        self.refresh_plan_usage_targets(host, None, cx);
    }

    /// Force an immediate background refresh for one provider on `host`
    /// (unless a fetch for that exact key is already in flight).
    pub(super) fn refresh_plan_usage_now(
        &mut self,
        host: &waku_client::hosts::HostKey,
        provider: ProviderKind,
        account_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !PLAN_USAGE_PROVIDERS.contains(&provider) {
            return;
        }
        let key: PlanUsageKey = (host.clone(), provider, account_id.clone());
        if !self.plan_usage_pending.contains(&key) {
            self.plan_usage_checked_at.remove(&key);
        }
        self.plan_usage_error.remove(&key);
        self.plan_usage_unconfigured.remove(&key);
        self.plan_usage_stale.insert(key);
        self.refresh_plan_usage_targets(host, Some((provider, account_id)), cx);
    }

    /// Force an immediate background refresh of all enabled plan-usage
    /// providers (and their configured named accounts) on `host` (used by
    /// the Usage settings page Refresh control).
    pub(super) fn refresh_all_plan_usage_for_host(
        &mut self,
        host: &waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        for (provider, account_id) in self.enabled_plan_usage_targets_for_host(host) {
            let key: PlanUsageKey = (host.clone(), provider, account_id);
            if !self.plan_usage_pending.contains(&key) {
                self.plan_usage_checked_at.remove(&key);
            }
            self.plan_usage_unconfigured.remove(&key);
            self.plan_usage_stale.insert(key);
        }
        self.maybe_refresh_plan_usage_for_host(host, cx);
    }

    fn enabled_plan_usage_targets_for_host(
        &self,
        host: &waku_client::hosts::HostKey,
    ) -> Vec<(ProviderKind, Option<String>)> {
        PLAN_USAGE_PROVIDERS
            .into_iter()
            .filter(|provider| {
                !plan_usage_is_manual_only(*provider) && self.provider_enabled_on(host, *provider)
            })
            .flat_map(|provider| {
                let account_ids = if provider.supports_multiple_accounts() {
                    self.provider_accounts_for_kind(host, provider)
                        .into_iter()
                        .map(|account| account.id)
                        .collect()
                } else {
                    Vec::new()
                };
                plan_usage_targets_for_provider(provider, account_ids)
            })
            .collect()
    }

    fn refresh_plan_usage_targets(
        &mut self,
        host: &waku_client::hosts::HostKey,
        explicit_target: Option<(ProviderKind, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        // Disabling a provider only stops it backing new sessions; a session
        // already locked to it keeps running, and while one is selected its
        // usage panel still owes the account meters. Without this the panel
        // would show its loading skeleton forever: fetchable provider, no
        // snapshot, and no fetch ever allowed to start.
        let Some(owner) = self.hosts.get(host) else {
            return;
        };
        let host_generation = owner.generation;
        let daemon = owner.daemon.clone();
        let is_explicit = explicit_target.is_some();
        let mut targets = if let Some(target) = explicit_target {
            vec![target]
        } else {
            self.enabled_plan_usage_targets_for_host(host)
        };
        if *host == self.selected_host_key() && !is_explicit {
            if let Some(session) = self.selected_session()
                && PLAN_USAGE_PROVIDERS.contains(&session.provider)
                && !plan_usage_is_manual_only(session.provider)
            {
                let account_id = self.validated_account_id_for_host(
                    host,
                    session.provider,
                    session.account_id.as_deref(),
                );
                let candidate = (session.provider, account_id);
                if !targets.contains(&candidate) {
                    targets.push(candidate);
                }
            }
            if PLAN_USAGE_PROVIDERS.contains(&self.state.last_provider)
                && !plan_usage_is_manual_only(self.state.last_provider)
                && self.provider_enabled_on(host, self.state.last_provider)
            {
                let account_id = self.validated_account_id_for_host(
                    host,
                    self.state.last_provider,
                    self.state.last_account_id.as_deref(),
                );
                let candidate = (self.state.last_provider, account_id);
                if !targets.contains(&candidate) {
                    targets.push(candidate);
                }
            }
        }

        for (provider, account_id) in targets {
            let key: PlanUsageKey = (host.clone(), provider, account_id.clone());
            if self.plan_usage_pending.contains(&key) {
                continue;
            }
            let interval = if self.plan_usage_error.contains_key(&key) {
                PLAN_USAGE_RETRY
            } else if self.plan_usage_stale.contains(&key) {
                PLAN_USAGE_REFRESH_STALE
            } else if matches!(provider, ProviderKind::Grok | ProviderKind::Antigravity) {
                PLAN_USAGE_REFRESH_PROBE
            } else {
                PLAN_USAGE_REFRESH
            };
            if self
                .plan_usage_checked_at
                .get(&key)
                .is_some_and(|checked| checked.elapsed() < interval)
            {
                continue;
            }
            self.plan_usage_pending.insert(key.clone());
            // Also serves as this request's generation. Account edits remove
            // it, and a replacement fetch installs a different timestamp.
            let requested_at = Instant::now();
            self.plan_usage_checked_at.insert(key.clone(), requested_at);
            let tx = self.plan_usage_tx.clone();
            let claude_version = if *host == waku_client::hosts::HostKey::Local {
                self.provider_versions
                    .get(&ProviderKind::Claude)
                    .cloned()
                    .flatten()
            } else {
                None
            };
            let binary_override =
                self.effective_binary_override_for_host(host, provider, account_id.as_deref());
            let config_dir =
                self.effective_config_dir_for_host(host, provider, account_id.as_deref());
            let daemon = daemon.clone();
            let request_host = host.clone();
            let requested_config_dir = config_dir.clone();
            cx.spawn(async move |waku, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        match daemon.client().request(
                            Uuid::nil(),
                            Uuid::nil(),
                            waku_client::Command::FetchPlanUsage {
                                provider,
                                binary_override,
                                cli_version: claude_version,
                                config_dir,
                            },
                        ) {
                            Ok(waku_client::ResponsePayload::PlanUsage { usage }) => Ok(usage),
                            Ok(_) => Err(anyhow::anyhow!(
                                "the daemon returned an invalid plan usage response"
                            )),
                            Err(error) => Err(error),
                        }
                    })
                    .await;
                let _ = waku.update(cx, |waku, cx| {
                    if !waku
                        .hosts
                        .get(&request_host)
                        .is_some_and(|owner| owner.generation == host_generation)
                        || waku.plan_usage_checked_at.get(&key) != Some(&requested_at)
                    {
                        return;
                    }
                    if waku.effective_config_dir_for_host(
                        &request_host,
                        provider,
                        account_id.as_deref(),
                    ) != requested_config_dir
                    {
                        waku.plan_usage_pending.remove(&key);
                        waku.plan_usage_checked_at.remove(&key);
                        return;
                    }
                    if tx
                        .send((
                            request_host,
                            host_generation,
                            provider,
                            account_id,
                            result.map_err(|error| format!("{error:#}")),
                        ))
                        .is_ok()
                    {
                        // Apply in this same update; no account edit can slip
                        // between identity validation and event consumption.
                        if waku.drain_plan_usage_events() {
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn drain_plan_usage_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok((host, generation, provider, account_id, result)) =
            self.plan_usage_events.try_recv()
        {
            if !self
                .hosts
                .get(&host)
                .is_some_and(|owner| owner.generation == generation)
            {
                continue;
            }
            let key: PlanUsageKey = (host, provider, account_id);
            self.plan_usage_pending.remove(&key);
            self.plan_usage_stale.remove(&key);
            self.plan_usage_checked_at
                .insert(key.clone(), Instant::now());
            match result {
                Ok(Some(usage)) => {
                    changed |= self.plan_usage.get(&key) != Some(&usage)
                        || self.plan_usage_error.contains_key(&key)
                        || self.plan_usage_unconfigured.contains(&key);
                    self.plan_usage.insert(key.clone(), usage);
                    self.plan_usage_error.remove(&key);
                    self.plan_usage_unconfigured.remove(&key);
                }
                Ok(None) => {
                    let had_usage = self.plan_usage.remove(&key).is_some();
                    let had_error = self.plan_usage_error.remove(&key).is_some();
                    let newly_unconfigured = self.plan_usage_unconfigured.insert(key);
                    changed |= had_usage || had_error || newly_unconfigured;
                }
                Err(error) => {
                    let was_unconfigured = self.plan_usage_unconfigured.remove(&key);
                    changed |= self.plan_usage_error.get(&key) != Some(&error) || was_unconfigured;
                    // Keep any previous snapshot; stale meters with reset
                    // times still self-correct visually.
                    self.plan_usage_error.insert(key, error);
                }
            }
        }
        changed
    }

    /// Whether the footer shows the gauge. Always true with a session
    /// selected — an empty ring is the honest "nothing measured yet" state,
    /// and hiding it would make the control feel intermittent.
    pub(super) fn usage_meter_available(&self) -> bool {
        !self.is_terminal_primary_active() && self.selected_session().is_some()
    }

    /// Primary modifier + U: toggle the usage panel as if its footer trigger were clicked.
    pub(super) fn toggle_usage_panel_action(
        &mut self,
        _: &ToggleUsagePanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_page.is_some() || !self.usage_meter_available() {
            return;
        }
        let menus = self.view.menus.borrow();
        let Some(handle) = menus.get(USAGE_METER_MENU_ID).cloned() else {
            return;
        };
        // A keyboard toggle produces no mouse-down for another open menu's
        // dismiss-on-down-out to see, so close the rest here.
        let other_open: Vec<_> = menus
            .iter()
            .filter(|(id, other)| id.as_ref() != USAGE_METER_MENU_ID && other.is_open())
            .map(|(_, other)| other.clone())
            .collect();
        drop(menus);
        window.defer(cx, move |window, cx| {
            for menu in other_open {
                menu.close(window, cx);
            }
            crate::ui::menu::toggle_popover(&handle, MenuAlign::AboveRight, window, cx);
        });
    }

    /// The footer's circular context gauge plus its anchored panel. `None`
    /// while there is nothing to show for the selected session's provider.
    pub(super) fn render_usage_meter(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.usage_meter_available() {
            return None;
        }
        let session = self.selected_session()?;
        let provider = session.provider;
        let host = self.selected_host_key();
        let account_id =
            self.validated_account_id_for_host(&host, provider, session.account_id.as_deref());
        let account_label = self
            .account_for_host(&host, provider, account_id.as_deref())
            .map(|account| SharedString::from(account.label.clone()));
        let key: PlanUsageKey = (host.clone(), provider, account_id.clone());
        let context = session.context_usage;
        let theme = Theme::current(cx);
        let plan = self.plan_usage.get(&key).cloned();
        let error = self.plan_usage_error.get(&key).cloned();
        let plan_pending = self.plan_usage_pending.contains(&key);
        let manual_only = plan_usage_is_manual_only(provider);
        // Fetchable but nothing cached yet: automatic providers show a skeleton
        // while the fetch lands; manual-only providers only show a skeleton
        // once the user has explicitly triggered a check.
        let plan_loading = if manual_only {
            plan.is_none() && error.is_none() && plan_pending
        } else {
            plan.is_none()
                && error.is_none()
                && !self.plan_usage_unconfigured.contains(&key)
                && PLAN_USAGE_PROVIDERS.contains(&provider)
        };

        let weak = cx.entity().downgrade();
        let refresh_weak = weak.clone();
        let refresh_host = host;
        let refresh_account_id = account_id;
        let manual_refresh: Option<(bool, std::rc::Rc<dyn Fn(&mut App)>)> = manual_only.then(|| {
            let action: std::rc::Rc<dyn Fn(&mut App)> = std::rc::Rc::new(move |cx| {
                let _ = refresh_weak.update(cx, |this, cx| {
                    this.refresh_plan_usage_now(
                        &refresh_host,
                        provider,
                        refresh_account_id.clone(),
                        cx,
                    );
                    cx.notify();
                });
            });
            (plan_pending, action)
        });
        let handle = self.menu_handle_with(USAGE_METER_MENU_ID, cx, move |open, window, cx| {
            if open {
                let mut card_focus = None;
                let _ = weak.update(cx, |this, cx| {
                    // An opening panel wants fresh numbers; the pump honors
                    // the stale flag on its next tick once the backoff allows.
                    let selected_host = this.selected_host_key();
                    if let Some((provider, raw_account_id)) = this
                        .selected_session()
                        .map(|session| (session.provider, session.account_id.clone()))
                        .filter(|(provider, _)| {
                            PLAN_USAGE_PROVIDERS.contains(provider)
                                && !plan_usage_is_manual_only(*provider)
                        })
                    {
                        let account_id = this.validated_account_id_for_host(
                            &selected_host,
                            provider,
                            raw_account_id.as_deref(),
                        );
                        this.plan_usage_stale
                            .insert((selected_host, provider, account_id));
                    }
                    this.maybe_refresh_plan_usage(cx);
                    card_focus = this
                        .view.menus
                        .borrow()
                        .get(USAGE_METER_MENU_ID)
                        .map(|handle| handle.focus_handle().clone());
                    cx.notify();
                });
                // The card is deferred, so its focus handle joins the
                // dispatch tree only after the deferred draw — the same
                // two-frame wait the menus use. Focused, the card's menu
                // context is what lets `escape` dismiss it.
                if let Some(focus) = card_focus {
                    window.on_next_frame(move |window, _| {
                        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
                    });
                }
            } else {
                let mut composer_focus = None;
                let _ = weak.update(cx, |this, cx| {
                    composer_focus = Some(this.view.composer.read(cx).focus());
                    cx.notify();
                });
                if let Some(focus) = composer_focus {
                    window.focus(&focus, cx);
                }
            }
        });

        let percent = context.and_then(context_percent);
        let fill = match percent {
            Some(percent) if percent >= 95.0 => theme.danger,
            Some(percent) if percent >= 80.0 => theme.warning,
            _ => theme.gauge,
        };
        let tooltip = match (&error, percent) {
            (Some(error), _) => SharedString::from(tr!("usage.refresh_failed", error = error)),
            (None, Some(percent)) => SharedString::from(tr!(
                "usage.context_used",
                percent = format!("{percent:.0}"),
                shortcut = crate::platform::primary_shortcut("⌘U", "Ctrl+U")
            )),
            (None, None) => SharedString::from(tr!(
                "usage.shortcut",
                shortcut = crate::platform::primary_shortcut("⌘U", "Ctrl+U")
            )),
        };

        let trigger = div()
            .id("usage-meter")
            .h(px(20.0))
            .px(px(4.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(gpui::transparent_black())
            .flex()
            .items_center()
            .flex_none()
            .cursor_default()
            .focus_visible(|element| element.border_color(theme.accent))
            .hover(|element| element.bg(theme.overlay))
            .when(handle.is_open(), |element| element.bg(theme.overlay_strong))
            .tooltip(Tooltip::text(tooltip))
            .child(context_gauge(percent, theme.border_strong, fill));

        Some(popover(
            trigger,
            &handle,
            MenuAlign::AboveRight,
            move |handle, _, cx| {
                usage_panel(
                    handle,
                    provider,
                    account_label.as_deref(),
                    context,
                    plan.clone(),
                    error.as_deref(),
                    plan_loading,
                    manual_refresh.clone(),
                    cx,
                )
            },
        ))
    }
}

/// Fraction of the window in use, capped at 100%. A provider (notably
/// OpenCode) can report a lifetime/cumulative token counter that exceeds the
/// model's window; the context can never be more than fully used, so anything
/// past the window reads as full rather than an impossible percentage.
fn context_percent(usage: ContextUsage) -> Option<f64> {
    usage
        .window
        .filter(|window| *window > 0)
        .map(|window| (usage.tokens as f64 * 100.0 / window as f64).min(100.0))
}

/// The trigger glyph: a ring whose arc fills clockwise from 12 o'clock as the
/// context window does, over a faint full ring. An unknown fraction draws the
/// track alone. This is Zed's `CircularProgress` drawing sized for the footer
/// — `PathBuilder::stroke` arcs, which lyon tessellates correctly where a
/// hand-built annulus fill does not survive GPUI's fill rule.
fn context_gauge(percent: Option<f64>, track: Hsla, fill: Hsla) -> impl IntoElement {
    const SIZE: f32 = 13.0;
    const STROKE: f32 = 2.5;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            let radius = px((SIZE - STROKE) / 2.0);

            // A full circle is two 180° arcs; lyon rejects a single
            // zero-length one.
            let full_circle = |builder: &mut PathBuilder| {
                builder.move_to(point(center.x + radius, center.y));
                builder.arc_to(
                    point(radius, radius),
                    px(0.0),
                    false,
                    true,
                    point(center.x - radius, center.y),
                );
                builder.arc_to(
                    point(radius, radius),
                    px(0.0),
                    false,
                    true,
                    point(center.x + radius, center.y),
                );
                builder.close();
            };

            let mut track_builder = PathBuilder::stroke(px(STROKE));
            full_circle(&mut track_builder);
            if let Ok(path) = track_builder.build() {
                window.paint_path(path, track);
            }

            let Some(percent) = percent else {
                return;
            };
            // Keep a visible sliver for a nearly-empty context.
            let fraction = ((percent / 100.0) as f32).clamp(0.0, 1.0).max(0.05);
            let mut arc_builder = PathBuilder::stroke(px(STROKE));
            if fraction >= 0.999 {
                full_circle(&mut arc_builder);
            } else {
                let start = -std::f32::consts::FRAC_PI_2;
                let angle = start + fraction * std::f32::consts::TAU;
                arc_builder.move_to(point(center.x, center.y - radius));
                arc_builder.arc_to(
                    point(radius, radius),
                    px(0.0),
                    fraction > 0.5,
                    true,
                    point(
                        center.x + radius * angle.cos(),
                        center.y + radius * angle.sin(),
                    ),
                );
            }
            if let Ok(path) = arc_builder.build() {
                window.paint_path(path, fill);
            }
        },
    )
    .w(px(SIZE))
    .h(px(SIZE))
    .flex_none()
}

#[allow(clippy::too_many_arguments)]
fn usage_panel(
    handle: &ContextMenuHandle,
    provider: ProviderKind,
    account_label: Option<&str>,
    context: Option<ContextUsage>,
    plan: Option<PlanUsage>,
    error: Option<&str>,
    plan_loading: bool,
    manual_refresh: Option<(bool, std::rc::Rc<dyn Fn(&mut App)>)>,
    cx: &App,
) -> AnyElement {
    let theme = Theme::current(cx);
    let now = unix_time() as i64;
    let mut panel = div()
        // Focused on open so the surrounding menu context sees `escape`.
        .track_focus(handle.focus_handle())
        .w(px(320.0))
        .p(px(14.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(theme.border_strong)
        .bg(theme.raised)
        .shadow_lg()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .text_size(sp(12.5));

    // The context row always renders; a session with nothing measured yet
    // reads "0" over an empty track, exactly like the CLI's own panel.
    let usage = context.unwrap_or_default();
    let percent = context_percent(usage);
    let value = match (usage.window, percent) {
        (Some(window), Some(percent)) => format!(
            "{} / {} ({percent:.0}%)",
            format_tokens(usage.tokens.min(window)),
            format_tokens(window)
        ),
        // The transport reports occupancy but not the window size.
        _ => format_tokens(usage.tokens),
    };
    panel = panel.child(
        div()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_color(theme.text)
                            .child(tr!("usage.context_window")),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(sp(12.5))
                            .text_color(theme.text_tertiary)
                            .child(SharedString::from(value)),
                    ),
            )
            .child(meter_bar(&theme, percent.unwrap_or(0.0))),
    );
    if plan.is_some() || error.is_some() || plan_loading || manual_refresh.is_some() {
        panel = panel.child(div().h(px(1.0)).flex_none().bg(theme.border));
    }

    let refresh_icon_button = |id: &'static str, pending: bool, on_refresh: std::rc::Rc<dyn Fn(&mut App)>| {
        let on_click = on_refresh.clone();
        let glyph: AnyElement = if pending {
            motion::spin(icon("icons/loader-circle.svg", 11.0, theme.text_tertiary))
        } else {
            icon("icons/rotate-cw.svg", 11.0, theme.text_tertiary).into_any_element()
        };
        div()
            .id(id)
            .tab_index(0)
            .size(px(20.0))
            .flex_none()
            .rounded(px(4.0))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(|style| style.border_color(theme.accent))
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .hover(|element| element.bg(theme.overlay))
            .tooltip(Tooltip::text(tr!("usage.check_manually")))
            .on_click(move |_, _, cx| {
                on_click(cx);
                cx.stop_propagation();
            })
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    on_refresh(cx);
                    cx.stop_propagation();
                }
            })
            .child(glyph)
    };

    if let Some(plan) = plan {
        let base_header = match &plan.plan_label {
            Some(label) => tr!("usage.plan_limits_named", plan = label),
            None => tr!("usage.plan_limits"),
        };
        let header = match account_label {
            Some(account) => format!("{base_header} · {account}"),
            None => base_header,
        };
        let usage_url = match provider {
            ProviderKind::Claude => Some("https://claude.ai/settings/usage"),
            ProviderKind::Codex => Some("https://chatgpt.com/codex/settings/usage"),
            _ => None,
        };
        let header_row = div().flex().items_center().gap(px(6.0)).child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(sp(12.5))
                .text_color(theme.text_tertiary)
                .child(SharedString::from(header)),
        );
        panel = panel.child(match (usage_url, manual_refresh) {
            (Some(url), _) => header_row
                .id("plan-usage-link")
                .tab_index(0)
                .rounded(px(4.0))
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .cursor_default()
                .hover(|element| element.opacity(0.8))
                .tooltip(Tooltip::text(tr!("usage.open_account_settings")))
                .on_click(move |_, _, cx| {
                    cx.open_url(url);
                    cx.stop_propagation();
                })
                .on_key_down(move |event: &KeyDownEvent, _, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        cx.open_url(url);
                        cx.stop_propagation();
                    }
                })
                .child(icon("icons/arrow-right.svg", 10.0, theme.text_tertiary))
                .into_any_element(),
            (None, Some((pending, on_refresh))) => header_row
                .child(refresh_icon_button(
                    "plan-usage-manual-refresh",
                    pending,
                    on_refresh,
                ))
                .into_any_element(),
            (None, None) => header_row.into_any_element(),
        });
        for window in &plan.windows {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                // A long lane label gives way — truncated
                                // with an ellipsis — rather than pushing the
                                // reset time and percent past the card edge.
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_color(theme.text)
                                    .child(SharedString::from(window.label.clone())),
                            )
                            .children(window.resets_at.map(|resets_at| {
                                div()
                                    .flex_none()
                                    .text_size(sp(12.5))
                                    .text_color(theme.text_tertiary)
                                    .child(SharedString::from(reset_label(resets_at, now)))
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(sp(12.5))
                                    .text_color(theme.text_secondary)
                                    .child(SharedString::from(format!("{:.0}%", window.percent))),
                            ),
                    )
                    .child(meter_bar(&theme, window.percent)),
            );
        }
    } else if plan_loading {
        panel = panel.child(plan_skeleton(&theme));
    } else if let Some(error) = error {
        let error_header = match account_label {
            Some(account) => format!("{} · {account}", tr!("usage.plan_limits")),
            None => tr!("usage.plan_limits"),
        };
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(sp(12.5))
                                .text_color(theme.text_tertiary)
                                .child(SharedString::from(error_header)),
                        )
                        .children(manual_refresh.map(|(pending, on_refresh)| {
                            refresh_icon_button("plan-usage-error-refresh", pending, on_refresh)
                        })),
                )
                .child(
                    div()
                        .text_size(sp(12.5))
                        .text_color(theme.text_secondary)
                        .child(SharedString::from(tr!("usage.unavailable", error = error))),
                ),
        );
    } else if let Some((_, on_refresh)) = manual_refresh {
        let header = match account_label {
            Some(account) => format!("{} · {account}", tr!("usage.plan_limits")),
            None => tr!("usage.plan_limits"),
        };
        let on_click = on_refresh.clone();
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(sp(12.5))
                        .text_color(theme.text_tertiary)
                        .child(SharedString::from(header)),
                )
                .child(
                    div()
                        .text_size(sp(12.0))
                        .text_color(theme.text_secondary)
                        .child(tr!("usage.manual_probe_hint")),
                )
                .child(
                    div()
                        .id("plan-usage-check-manually")
                        .tab_index(0)
                        .self_start()
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme.border_strong)
                        .focus_visible(|style| style.border_color(theme.accent))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_default()
                        .hover(|element| element.bg(theme.overlay))
                        .text_size(sp(12.0))
                        .text_color(theme.text)
                        .on_click(move |_, _, cx| {
                            on_click(cx);
                            cx.stop_propagation();
                        })
                        .on_key_down(move |event: &KeyDownEvent, _, cx| {
                            if !event.keystroke.modifiers.modified()
                                && matches!(event.keystroke.key.as_str(), "enter" | "space")
                            {
                                on_refresh(cx);
                                cx.stop_propagation();
                            }
                        })
                        .child(icon("icons/rotate-cw.svg", 11.0, theme.text_secondary))
                        .child(tr!("usage.check_manually")),
                ),
        );
    }

    panel.into_any_element()
}

/// Placeholder for the plan section while its first fetch is in flight:
/// a header bar and two quota rows, pulsing gently. `with_animation` honors
/// the system's reduce-motion setting on its own.
pub(super) fn plan_skeleton(theme: &Theme) -> AnyElement {
    let theme = *theme;
    let bar = move |width: f32| {
        div()
            .h(px(9.0))
            .w(px(width))
            .flex_none()
            .rounded(px(4.5))
            .bg(theme.overlay_strong)
    };
    let row = move |label_width: f32, value_width: f32| {
        div()
            .flex()
            .flex_col()
            .gap(px(9.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(bar(label_width))
                    .child(div().flex_1())
                    .child(bar(value_width)),
            )
            .child(
                div()
                    .h(px(3.0))
                    .w_full()
                    .flex_none()
                    .rounded_full()
                    .bg(theme.overlay_strong),
            )
    };
    motion::pulse(Duration::from_millis(1400), move |phase| {
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(bar(132.0))
            .child(row(96.0, 64.0))
            .child(row(120.0, 64.0))
            .opacity(pulsating_between(0.45, 0.9)(phase))
            .into_any_element()
    })
    .every(2)
    .into_any_element()
}

/// A quota bar: full-width track, fill proportional to `percent`. A lane in
/// use keeps a visible sliver even under one percent.
pub(super) fn meter_bar(theme: &Theme, percent: f64) -> Div {
    let fraction = (percent / 100.0).clamp(0.0, 1.0) as f32;
    let fraction = if fraction > 0.0 {
        fraction.max(0.015)
    } else {
        0.0
    };
    let fill = if percent >= 95.0 {
        theme.danger
    } else if percent >= 80.0 {
        theme.warning
    } else {
        theme.gauge
    };
    div()
        .h(px(3.0))
        .w_full()
        .flex_none()
        .rounded_full()
        .bg(theme.overlay_strong)
        .child(div().h_full().w(relative(fraction)).rounded_full().bg(fill))
}

/// Expands a plan-usage provider into its default account target `(provider, None)`
/// plus any configured named accounts when the provider supports multiple accounts.
fn plan_usage_targets_for_provider(
    provider: ProviderKind,
    account_ids: impl IntoIterator<Item = String>,
) -> Vec<(ProviderKind, Option<String>)> {
    let mut targets = vec![(provider, None)];
    if provider.supports_multiple_accounts() {
        for id in account_ids {
            let candidate = (provider, Some(id));
            if !targets.contains(&candidate) {
                targets.push(candidate);
            }
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_usage_providers_include_antigravity() {
        assert!(PLAN_USAGE_PROVIDERS.contains(&ProviderKind::Antigravity));
        assert!(plan_usage_is_manual_only(ProviderKind::Antigravity));
        assert!(!plan_usage_is_manual_only(ProviderKind::Claude));
        assert!(!plan_usage_is_manual_only(ProviderKind::Codex));
    }

    #[test]
    fn plan_usage_targets_include_named_accounts_only_for_multi_account_providers() {
        assert_eq!(
            plan_usage_targets_for_provider(
                ProviderKind::Antigravity,
                ["work".to_owned(), "personal".to_owned(), "work".to_owned()]
            ),
            vec![
                (ProviderKind::Antigravity, None),
                (ProviderKind::Antigravity, Some("work".to_owned())),
                (ProviderKind::Antigravity, Some("personal".to_owned())),
            ]
        );
        assert_eq!(
            plan_usage_targets_for_provider(ProviderKind::Claude, ["team".to_owned()]),
            vec![
                (ProviderKind::Claude, None),
                (ProviderKind::Claude, Some("team".to_owned())),
            ]
        );
        assert_eq!(
            plan_usage_targets_for_provider(ProviderKind::Grok, ["ignored".to_owned()]),
            vec![(ProviderKind::Grok, None)]
        );
    }

    #[test]
    fn context_percent_caps_at_full_when_provider_over_reports() {
        // OpenCode reports lifetime/cumulative session counters that can run
        // far past the model's window; the meter must read "full", never an
        // impossible percentage like 472%.
        let usage = ContextUsage {
            tokens: 4_718_002,
            window: Some(1_000_000),
        };
        assert_eq!(context_percent(usage), Some(100.0));
    }

    #[test]
    fn context_percent_reports_partial_usage_verbatim() {
        let usage = ContextUsage {
            tokens: 250_000,
            window: Some(1_000_000),
        };
        assert_eq!(context_percent(usage), Some(25.0));
    }

    #[test]
    fn context_percent_is_none_without_a_positive_window() {
        assert_eq!(
            context_percent(ContextUsage {
                tokens: 4_718_002,
                window: None,
            }),
            None
        );
        assert_eq!(
            context_percent(ContextUsage {
                tokens: 4_718_002,
                window: Some(0),
            }),
            None
        );
    }
}
