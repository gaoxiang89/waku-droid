use super::composer::next_picker_highlight;
use super::*;
use crate::ui::ActivationExt as _;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum AccountFormMode {
    Add(ProviderKind),
    Edit { provider: ProviderKind, id: String },
}

impl AccountFormMode {
    pub(super) fn provider(&self) -> ProviderKind {
        match self {
            Self::Add(provider) | Self::Edit { provider, .. } => *provider,
        }
    }
}

const SETTINGS_CONTENT_MAX_WIDTH: f32 = 760.0;

fn workspace_mode_label(mode: waku_client::persistence::WorkspaceMode) -> String {
    match mode {
        waku_client::persistence::WorkspaceMode::Chat => tr!("settings.workspace_mode_chat"),
        waku_client::persistence::WorkspaceMode::TerminalFirst => {
            tr!("settings.workspace_mode_terminal_first")
        }
    }
}

/// What the header button, `⌘J`, and the matching command do. The saved
/// workspace mode stays put; only the column on screen changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BottomPanelToggle {
    /// Chat is the saved mode, or there is no project to host a shell.
    /// Show or hide the bottom drawer.
    Drawer,
    /// Terminal-first with a project in the center. Reveal the transcript.
    ShowChat,
    /// Terminal-first, transcript currently covering the center. Put the
    /// shell back.
    ShowTerminal,
}

/// Chat provider, billing, skill, and autocomplete probes run only while
/// the chat column is drawn. Terminal-first with a project and no session
/// override is the one case that defers them.
pub(super) fn terminal_primary_active(
    mode: waku_client::persistence::WorkspaceMode,
    chat_surface_override: bool,
    has_project: bool,
) -> bool {
    mode == waku_client::persistence::WorkspaceMode::TerminalFirst
        && !chat_surface_override
        && has_project
}

pub(super) fn bottom_panel_toggle_kind(
    mode: waku_client::persistence::WorkspaceMode,
    chat_surface_override: bool,
    has_project: bool,
) -> BottomPanelToggle {
    if mode == waku_client::persistence::WorkspaceMode::TerminalFirst && has_project {
        if chat_surface_override {
            BottomPanelToggle::ShowTerminal
        } else {
            BottomPanelToggle::ShowChat
        }
    } else {
        BottomPanelToggle::Drawer
    }
}

/// The Usage page is a dashboard, not a form; it mirrors T3 Code's wide
/// two-column layout and needs the extra room for the chart.
const SETTINGS_USAGE_MAX_WIDTH: f32 = 1024.0;

/// Key context the settings sidebar declares around its search field.
const SETTINGS_SIDEBAR_CONTEXT: &str = "SettingsSidebar";

/// The search field while focused inside the sidebar. The field holds real
/// focus the whole time — the sidebar's selection is only drawn — so `up` and
/// `down` have to be claimed from under it, and only a binding can do that:
/// they arrive as actions, which consume the keystroke before the field sees
/// it.
const SETTINGS_SEARCH_CONTEXT: &str = "SettingsSidebar > TextInput";

/// The sidebar's rows in display order, each with the keyword haystack the
/// search field filters against.
const SETTINGS_PAGES: [(SettingsPage, &str, &str, &str); 8] = [
    (
        SettingsPage::General,
        "settings.general",
        "icons/settings.svg",
        "settings.general_keywords",
    ),
    (
        SettingsPage::Appearance,
        "settings.appearance",
        "icons/appearance.svg",
        "settings.appearance_keywords",
    ),
    (
        SettingsPage::Providers,
        "settings.providers",
        "icons/bot.svg",
        "settings.providers_keywords",
    ),
    (
        SettingsPage::Skills,
        "settings.skills",
        "icons/package.svg",
        "settings.skills_keywords",
    ),
    (
        SettingsPage::Usage,
        "settings.usage",
        "icons/chart-column.svg",
        "settings.usage_keywords",
    ),
    (
        SettingsPage::Daemon,
        "settings.daemon",
        "icons/server.svg",
        "settings.daemon_keywords",
    ),
    (
        SettingsPage::Connections,
        "settings.connections",
        "icons/globe.svg",
        "settings.connections_keywords",
    ),
    (
        SettingsPage::ComputerUse,
        "settings.computer_use",
        "icons/cursor-spark.svg",
        "settings.computer_use_keywords",
    ),
];

/// Bind the search field's list-navigation keys. Called once at startup.
pub fn init(cx: &mut App) {
    use gpui::KeyBinding;
    cx.bind_keys([
        KeyBinding::new("down", SelectNextEntry, Some(SETTINGS_SEARCH_CONTEXT)),
        KeyBinding::new("up", SelectPreviousEntry, Some(SETTINGS_SEARCH_CONTEXT)),
    ]);
}

/// The sidebar rows the query leaves visible, in display order. `query` must
/// already be trimmed and lowercased; when it is empty every page matches.
pub(super) fn visible_settings_pages(
    query: &str,
) -> impl Iterator<Item = (SettingsPage, String, &'static str)> + '_ {
    SETTINGS_PAGES
        .into_iter()
        .filter(|(page, ..)| page.is_visible_in_navigation())
        .filter_map(move |(page, label_key, icon, keywords_key)| {
            let label = crate::i18n::translate(label_key);
            let keywords = crate::i18n::translate(keywords_key).to_lowercase();
            (query.is_empty() || keywords.contains(query)).then_some((page, label, icon))
        })
}

impl Waku {
    pub(super) fn render_settings(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);

        div()
            .key_context("Waku")
            .track_focus(&self.settings_focus)
            .on_action(
                cx.listener(|this, _: &CloseWindow, window, _| this.close_or_hide_window(window)),
            )
            .on_action(cx.listener(Self::new_session_action))
            .on_action(cx.listener(Self::new_project_action))
            .on_action(cx.listener(Self::open_settings_action))
            .on_action(cx.listener(Self::toggle_sidebar_action))
            .on_action(cx.listener(Self::toggle_right_panel_action))
            .on_action(cx.listener(Self::toggle_bottom_panel_action))
            .on_action(cx.listener(Self::toggle_bottom_panel_maximize_action))
            .on_action(cx.listener(Self::new_terminal_action))
            .on_action(cx.listener(Self::toggle_command_palette_action))
            .on_action(cx.listener(Self::toggle_fps_counter_action))
            .on_action(cx.listener(Self::navigate_back_action))
            .on_action(cx.listener(Self::navigate_forward_action))
            .on_action(cx.listener(Self::focus_composer_action))
            .on_action(cx.listener(Self::cancel_turn_action))
            .capture_any_mouse_down(cx.listener(Self::navigation_mouse_down))
            .size_full()
            .flex()
            .bg(theme.canvas)
            .text_color(theme.text)
            .font_family(".SystemUIFont")
            .child(self.render_settings_sidebar(window, cx))
            .child(self.render_settings_content(window, cx))
            .into_any_element()
    }

    fn render_settings_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let current_page = self.settings_page.unwrap_or(SettingsPage::General);
        let query = self.settings_search_query(cx);
        let mut navigation = div().flex().flex_col().gap(px(3.0));

        for (page, label, icon_path) in visible_settings_pages(&query) {
            let selected = current_page == page;
            navigation = navigation.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-tab-{}",
                        label.to_lowercase()
                    )))
                    .h(px(36.0))
                    .px(px(11.0))
                    .rounded(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .cursor_default()
                    .text_size(sp(13.0))
                    .text_color(if selected {
                        theme.text
                    } else {
                        theme.text_secondary
                    })
                    .when(selected, |element| {
                        element.bg(theme.sidebar_item_background)
                    })
                    .hover(|element| element.bg(theme.sidebar_item_background))
                    .active(|element| element.bg(theme.sidebar_item_background))
                    .child(icon(
                        icon_path,
                        15.0,
                        if selected {
                            theme.text_secondary
                        } else {
                            theme.text_tertiary
                        },
                    ))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_settings_page(page, cx);
                    })),
            );
        }

        div()
            .key_context(SETTINGS_SIDEBAR_CONTEXT)
            .on_action(cx.listener(|this, _: &SelectNextEntry, _, cx| {
                this.cycle_settings_page("down", cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPreviousEntry, _, cx| {
                this.cycle_settings_page("up", cx);
            }))
            .w(px(DEFAULT_SIDEBAR_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme.sidebar)
            .child(self.render_settings_sidebar_titlebar(window, cx))
            .child(
                div().px(px(12.0)).child(
                    div()
                        .id("settings-back")
                        .tab_index(0)
                        .focus_visible(|style| style.border_1().border_color(theme.accent))
                        .h(px(34.0))
                        .px(px(9.0))
                        .rounded(px(8.0))
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .cursor_default()
                        .text_size(sp(13.0))
                        .text_color(theme.text_secondary)
                        .hover(|element| element.bg(theme.overlay))
                        .active(|element| element.bg(theme.overlay_strong))
                        .child(icon("icons/arrow-left.svg", 15.0, theme.text_tertiary))
                        .child(tr!("settings.back"))
                        .on_activation(cx, |this, window, cx| {
                            this.settings_page = None;
                            this.focus_primary_workspace(window, cx);
                            cx.notify();
                        }),
                ),
            )
            .child(
                div().px(px(12.0)).pt(px(8.0)).child(
                    TextField::new("settings-search-field", self.settings_search.clone())
                        .icon("icons/search.svg", 13.0),
                ),
            )
            .child(div().h(px(18.0)))
            .child(div().px(px(12.0)).child(navigation))
    }

    /// The search field's content, normalized the way the page filter expects.
    fn settings_search_query(&self, cx: &App) -> String {
        self.settings_search
            .read(cx)
            .content()
            .trim()
            .to_lowercase()
    }

    /// Step the selected page through the rows the search leaves visible,
    /// wrapping at both ends. The field keeps focus so typing keeps narrowing
    /// the list; the landing page renders immediately, so there is no separate
    /// confirm step. A selection filtered out by the query re-enters the list
    /// from whichever end matches the key.
    fn cycle_settings_page(&mut self, key: &str, cx: &mut Context<Self>) {
        let query = self.settings_search_query(cx);
        let pages = visible_settings_pages(&query)
            .map(|(page, ..)| page)
            .collect::<Vec<_>>();
        let current_page = self.settings_page.unwrap_or(SettingsPage::General);
        let current = pages.iter().position(|page| *page == current_page);
        let Some(next) = next_picker_highlight(current, pages.len(), key) else {
            return;
        };
        self.open_settings_page(pages[next], cx);
    }

    fn render_settings_sidebar_titlebar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let left_window_controls = self.render_client_window_controls(
            super::window_chrome::WindowControlSide::Left,
            window,
            cx,
        );
        // Only as tall as whatever actually sits in it: macOS's native
        // traffic lights, or the client-side buttons a Linux desktop puts on
        // this side. Windows keeps all three on the far side, and a desktop
        // like GNOME keeps none here, so there is nothing to clear and the
        // strip is only somewhere to drag the window by — the content
        // column's own titlebar carries the rest of that job.
        let height = if cfg!(target_os = "macos") || left_window_controls.is_some() {
            48.0
        } else {
            12.0
        };

        div()
            .id("settings-sidebar-titlebar")
            .h(px(height))
            .flex_none()
            .flex()
            .items_center()
            .children(left_window_controls)
            .child(
                self.window_drag_region(
                    div()
                        .id("settings-sidebar-traffic-light-drag-region")
                        .w(px(TRAFFIC_LIGHT_CLEARANCE))
                        .h_full()
                        .flex_none(),
                    cx,
                ),
            )
            .child(
                self.render_settings_drag_region("settings-sidebar-titlebar-drag-region", cx)
                    .h(px(height))
                    .flex_1(),
            )
    }

    fn render_settings_content(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let page = self.settings_page.unwrap_or(SettingsPage::General);
        let right_window_controls = self.render_client_window_controls(
            super::window_chrome::WindowControlSide::Right,
            window,
            cx,
        );
        // The Skills page is a mail-style split that owns the whole content
        // column — no page title, no titlebar strip, no width cap, no card.
        // Window dragging stays with the sidebar's own titlebar region.
        if page == SettingsPage::Skills {
            return div()
                .flex_1()
                .h_full()
                .min_w_0()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(theme.sidebar_border)
                .bg(theme.surface)
                .children(right_window_controls.map(|controls| {
                    self.render_settings_drag_region("settings-skills-titlebar", cx)
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(controls)
                }))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_skills_settings(cx)),
                );
        }
        // The Monthly and Projects list views own their own scrolling, so
        // their pages fill the viewport instead of riding the shared scroll
        // container.
        let fills_viewport = page == SettingsPage::Usage
            && matches!(
                self.usage_view,
                UsageViewMode::Monthly | UsageViewMode::Projects
            );
        // The titlebar strip is transparent; once content slides under it, a
        // hairline marks the boundary so the clip edge reads as a header
        // rather than a glitch.
        let content_scrolled = !fills_viewport && self.settings_scroll.offset().y < px(-1.0);

        let inner = div()
            .w_full()
            .max_w(px(match page {
                SettingsPage::Usage => SETTINGS_USAGE_MAX_WIDTH,
                _ => SETTINGS_CONTENT_MAX_WIDTH,
            }))
            .mx_auto()
            .when(fills_viewport, |element| {
                element.h_full().min_h_0().flex().flex_col()
            })
            .child(
                div()
                    .pt(px(2.0))
                    .flex_none()
                    .text_size(sp(18.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(match page {
                        SettingsPage::General => tr!("settings.general"),
                        SettingsPage::Providers => tr!("settings.providers"),
                        SettingsPage::Skills => tr!("settings.skills"),
                        SettingsPage::Usage => tr!("settings.usage"),
                        SettingsPage::Daemon => tr!("settings.daemon"),
                        SettingsPage::Connections => tr!("settings.connections"),
                        SettingsPage::ComputerUse => tr!("settings.computer_use"),
                        SettingsPage::Appearance => tr!("settings.appearance"),
                    }),
            )
            .child(match page {
                SettingsPage::General => self.render_general_settings(cx),
                SettingsPage::Providers => self.render_providers_settings(cx),
                SettingsPage::Skills => self.render_skills_settings(cx),
                SettingsPage::Usage => self.render_usage_settings(cx),
                SettingsPage::Daemon => self.render_daemon_settings(cx),
                SettingsPage::Connections => self.render_connections_settings(cx),
                SettingsPage::ComputerUse => self.render_computer_use_settings(cx),
                SettingsPage::Appearance => self.render_appearance_settings(cx),
            });

        div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(theme.sidebar_border)
            .bg(theme.surface)
            .child(
                self.render_settings_drag_region("settings-content-titlebar", cx)
                    .flex()
                    .items_center()
                    .justify_end()
                    .children(right_window_controls)
                    .when(content_scrolled, |element| {
                        element.border_b_1().border_color(theme.border)
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        div()
                            .id("settings-content-scroll")
                            .size_full()
                            .when(!fills_viewport, |element| {
                                element
                                    .overflow_y_scroll()
                                    .track_scroll(&self.settings_scroll)
                                    .pb(px(48.0))
                            })
                            .when(fills_viewport, |element| {
                                element.min_h_0().flex().flex_col()
                            })
                            .px(px(32.0))
                            .child(inner),
                    )
                    .when(!fills_viewport, |element| {
                        element.child(scrollbar::vertical(
                            &self.settings_scroll,
                            &self.settings_scrollbar,
                        ))
                    }),
            )
    }

    fn render_general_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let updater_available = self.updater_available;
        let selected_workspace_mode = self.state.workspace_mode;
        let weak = cx.entity().downgrade();
        let workspace_mode_handle = self.menu_handle("workspace-mode-selector", cx);
        let workspace_mode_selector = dropdown_menu(
            MenuChip::new("workspace-mode-selector")
                .label(workspace_mode_label(selected_workspace_mode))
                .outlined()
                .selected(workspace_mode_handle.is_open())
                .w(px(148.0))
                .justify_between(),
            "workspace-mode-selector-menu",
            &workspace_mode_handle,
            MenuAlign::BelowRight,
            move |_| {
                waku_client::persistence::WorkspaceMode::ALL
                    .into_iter()
                    .map(|mode| {
                        let weak = weak.clone();
                        MenuItem::new(workspace_mode_label(mode), move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.set_workspace_mode(mode, cx);
                            });
                        })
                        .selected(mode == selected_workspace_mode)
                    })
                    .collect()
            },
        );
        div()
            .child(
                div()
                    .mt(px(15.0))
                    .w_full()
                    .min_h(px(60.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("settings.workspace_mode")),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("settings.workspace_mode_description")),
                            ),
                    )
                    .child(workspace_mode_selector),
            )
            .child(
                div()
                    .mt(px(15.0))
                    .w_full()
                    .px(px(20.0))
                    .py(px(14.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .child(
                        div()
                            .text_size(sp(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(tr!("settings.local_by_default")),
                    )
                    .child(
                        div()
                            .mt(px(5.0))
                            .text_size(sp(12.5))
                            .line_height(sp(18.0))
                            .text_color(theme.text_secondary)
                            .child(tr!("settings.local_by_default_description")),
                    ),
            )
            .child(
                div()
                    .mt(px(15.0))
                    .w_full()
                    .min_h(px(60.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("settings.render_math")),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("settings.render_math_description")),
                            ),
                    )
                    .child(toggle_switch(
                        "render-math-toggle",
                        self.state.render_math,
                        false,
                        theme,
                        cx,
                        {
                            let enabled = self.state.render_math;
                            move |this, _, cx| this.set_render_math(!enabled, cx)
                        },
                    )),
            )
            .child(
                div()
                    .mt(px(15.0))
                    .w_full()
                    .min_h(px(60.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("settings.terminal_copy_on_select")),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("settings.terminal_copy_on_select_description")),
                            ),
                    )
                    .child(toggle_switch(
                        "terminal-copy-on-select-toggle",
                        self.state.terminal_copy_on_select,
                        false,
                        theme,
                        cx,
                        {
                            let enabled = self.state.terminal_copy_on_select;
                            move |this, _, cx| this.set_terminal_copy_on_select(!enabled, cx)
                        },
                    )),
            )
            .when(updater_available, |column| {
                let enabled = self.automatic_updates_enabled;
                let toggle = toggle_switch(
                    "automatic-updates-toggle",
                    enabled,
                    false,
                    theme,
                    cx,
                    move |this, _, cx| this.set_automatic_updates_enabled(!enabled, cx),
                );
                let action_button = if self.updater_status
                    == crate::updater::UpdateStatus::Available
                {
                    div()
                        .id("install-update-settings-button")
                        .tab_index(0)
                        .focus_visible(|style| style.border_1().border_color(theme.accent))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_default()
                        .bg(theme.gauge)
                        .hover(|element| element.opacity(0.92))
                        .text_size(sp(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xFFFFFF))
                        .child(tr!("updater.update"))
                        .on_activation(cx, |this, _, cx| {
                            this.start_available_update(cx);
                        })
                } else if self.updater_status == crate::updater::UpdateStatus::Updating {
                    div()
                        .id("updating-settings-indicator")
                        .px(px(12.0))
                        .py(px(6.0))
                        .text_size(sp(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_secondary)
                        .child(tr!("updater.updating"))
                } else {
                    div()
                        .id("check-for-updates-settings-button")
                        .tab_index(0)
                        .focus_visible(|style| style.border_1().border_color(theme.accent))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_default()
                        .bg(theme.overlay)
                        .hover(|element| element.bg(theme.overlay_strong))
                        .active(|element| element.bg(theme.raised))
                        .text_size(sp(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(tr!("settings.check_for_updates"))
                        .on_activation(cx, |this, _, cx| {
                            this.show_toast_with_tone(tr!("updater.checking"), ToastTone::Success);
                            if let Some(updater) = cx
                                .try_global::<crate::updater::UpdaterState>()
                                .and_then(|updater| updater.0.as_ref())
                            {
                                updater.check_for_updates();
                            }
                        })
                };
                column
                    .child(
                        div()
                            .mt(px(15.0))
                            .w_full()
                            .min_h(px(60.0))
                            .px(px(20.0))
                            .py(px(12.0))
                            .rounded(px(13.0))
                            .bg(theme.raised)
                            .flex()
                            .items_center()
                            .gap(px(24.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(sp(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(tr!("settings.automatic_updates")),
                                    )
                                    .child(
                                        div()
                                            .mt(px(5.0))
                                            .text_size(sp(12.5))
                                            .line_height(sp(18.0))
                                            .text_color(theme.text_secondary)
                                            .child(tr!("settings.automatic_updates_description")),
                                    ),
                            )
                            .child(toggle),
                    )
                    .child(
                        div()
                            .mt(px(15.0))
                            .w_full()
                            .min_h(px(60.0))
                            .px(px(20.0))
                            .py(px(12.0))
                            .rounded(px(13.0))
                            .bg(theme.raised)
                            .flex()
                            .items_center()
                            .gap(px(24.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(sp(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(tr!("settings.check_for_updates")),
                                    )
                                    .child(
                                        div()
                                            .mt(px(5.0))
                                            .text_size(sp(12.5))
                                            .line_height(sp(18.0))
                                            .text_color(theme.text_secondary)
                                            .child(tr!("settings.check_for_updates_description")),
                                    ),
                            )
                            .child(action_button),
                    )
            })
            .child(self.render_about_card(theme))
            .into_any_element()
    }

    /// The app's own version, then the version each connected daemon
    /// announced in its handshake. A remote host keeps the daemon installed
    /// there until the desktop replaces it, so the two can differ.
    fn render_about_card(&self, theme: Theme) -> Div {
        let version_row = |label: SharedString, value: SharedString| {
            div()
                .mt(px(8.0))
                .flex()
                .items_center()
                .gap(px(16.0))
                .text_size(sp(12.5))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.text_secondary)
                        .child(label),
                )
                .child(div().text_color(theme.text).child(value))
        };
        let daemon_rows = self.hosts.hosts.iter().map(|host| {
            let label = match &host.key {
                waku_client::hosts::HostKey::Local => tr!("settings.about_local_daemon"),
                waku_client::hosts::HostKey::Connection(_) => {
                    tr!("settings.about_host_daemon", host = host.name.as_str())
                }
            };
            let value = if self.host_disconnected.contains(&host.key) {
                tr!("daemon.phase_disconnected")
            } else {
                host.daemon.client().daemon_version().to_owned()
            };
            version_row(label.into(), value.into())
        });
        div()
            .mt(px(15.0))
            .w_full()
            .px(px(20.0))
            .py(px(14.0))
            .rounded(px(13.0))
            .bg(theme.raised)
            .child(
                div()
                    .text_size(sp(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(tr!("settings.about")),
            )
            .child(version_row(
                crate::identity::APP_NAME.into(),
                env!("CARGO_PKG_VERSION").into(),
            ))
            .children(daemon_rows)
            .child(
                div()
                    .mt(px(10.0))
                    .text_size(sp(12.0))
                    .text_color(theme.text_secondary)
                    .child(tr!("settings.about_provenance")),
            )
    }

    fn set_automatic_updates_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.automatic_updates_enabled = enabled;
        if let Some(updater) = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|updater| updater.0.as_ref())
        {
            updater.set_automatically_checks_for_updates(enabled);
        }
        cx.notify();
    }

    fn render_daemon_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        if self.daemon.is_remote() {
            return div()
                .mt(px(15.0))
                .w_full()
                .px(px(20.0))
                .py(px(16.0))
                .rounded(px(13.0))
                .bg(theme.raised)
                .child(
                    div()
                        .text_size(sp(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(tr!("daemon.external_title")),
                )
                .child(
                    div()
                        .mt(px(5.0))
                        .text_size(sp(12.5))
                        .line_height(sp(18.0))
                        .text_color(theme.text_secondary)
                        .child(tr!("daemon.external_description")),
                )
                .into_any_element();
        }

        let enabled = self.state.daemon_exposure.enabled;
        let pending = self.daemon_reconfigure_pending;
        let fields_dirty = self.daemon_exposure_fields_dirty(cx);
        let port = self.state.daemon_exposure.port;
        let websocket_url = format!("ws://{}:{port}", self.daemon_hostname);
        let token = self.state.daemon_exposure.token.clone();

        let exposure_toggle = toggle_switch(
            "daemon-exposure-toggle",
            enabled,
            pending,
            theme,
            cx,
            move |this, _, cx| this.set_daemon_exposure_enabled(!enabled, cx),
        );

        let apply_disabled = pending || !fields_dirty;
        let apply_button = div()
            .id("apply-daemon-settings")
            .h(px(29.0))
            .px(px(11.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_secondary)
            .opacity(if apply_disabled { 0.55 } else { 1.0 })
            .focus_visible(|style| style.border_color(theme.accent))
            .when(!apply_disabled, |element| {
                element
                    .tab_index(0)
                    .hover(|element| element.bg(theme.overlay))
                    .on_activation(cx, |this, _, cx| {
                        this.apply_daemon_exposure_fields(cx);
                    })
            })
            .child(if pending {
                tr!("daemon.restarting")
            } else {
                tr!("daemon.apply")
            });

        let copy_url_feedback_id = "daemon-url";
        let url_copied = self.control_was_copied(copy_url_feedback_id);
        let copy_url = websocket_url.clone();
        let copy_url_button = div()
            .id("copy-daemon-url")
            .tab_index(0)
            .h(px(27.0))
            .px(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .gap(px(5.0))
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_secondary)
            .focus_visible(|style| style.border_color(theme.accent))
            .hover(|element| element.bg(theme.overlay))
            .child(icon(
                if url_copied {
                    "icons/check.svg"
                } else {
                    "icons/copy.svg"
                },
                11.0,
                theme.text_tertiary,
            ))
            .child(if url_copied {
                tr!("common.copied")
            } else {
                tr!("common.copy")
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                this.show_control_copied(copy_url_feedback_id, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(websocket_url.clone()));
                    this.show_control_copied(copy_url_feedback_id, cx);
                    cx.stop_propagation();
                }
            }));

        let copy_token_feedback_id = "daemon-token";
        let token_copied = self.control_was_copied(copy_token_feedback_id);
        let click_token = token.clone();
        let key_token = token.clone();
        let token_revealed = self.daemon_token_revealed;
        let reveal_token_button = div()
            .id("reveal-daemon-token")
            .tab_index(0)
            .size(px(27.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .text_color(theme.text_secondary)
            .focus_visible(|style| style.border_color(theme.accent))
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon(
                if token_revealed {
                    "icons/eye-off.svg"
                } else {
                    "icons/eye.svg"
                },
                12.0,
                theme.text_tertiary,
            ))
            .tooltip(Tooltip::text(if token_revealed {
                tr!("daemon.hide_token")
            } else {
                tr!("daemon.reveal_token")
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                this.daemon_token_revealed = !this.daemon_token_revealed;
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.daemon_token_revealed = !this.daemon_token_revealed;
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        let copy_token_button = div()
            .id("copy-daemon-token")
            .tab_index(0)
            .h(px(27.0))
            .px(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .gap(px(5.0))
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_secondary)
            .focus_visible(|style| style.border_color(theme.accent))
            .hover(|element| element.bg(theme.overlay))
            .child(icon(
                if token_copied {
                    "icons/check.svg"
                } else {
                    "icons/copy.svg"
                },
                11.0,
                theme.text_tertiary,
            ))
            .child(if token_copied {
                tr!("common.copied")
            } else {
                tr!("common.copy")
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(click_token.clone()));
                this.show_control_copied(copy_token_feedback_id, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(key_token.clone()));
                    this.show_control_copied(copy_token_feedback_id, cx);
                    cx.stop_propagation();
                }
            }));

        let regenerate_button = div()
            .id("regenerate-daemon-token")
            .h(px(27.0))
            .px(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_secondary)
            .opacity(if pending { 0.55 } else { 1.0 })
            .focus_visible(|style| style.border_color(theme.accent))
            .when(!pending, |element| {
                element
                    .tab_index(0)
                    .hover(|element| element.bg(theme.overlay))
                    .on_activation(cx, |this, _, cx| {
                        this.regenerate_daemon_token(cx);
                    })
            })
            .child(tr!("daemon.regenerate_token"));

        div()
            .mt(px(15.0))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .min_h(px(66.0))
                    .px(px(20.0))
                    .py(px(13.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(
                                        div()
                                            .text_size(sp(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(tr!("daemon.expose_title")),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded_full()
                                            .text_size(sp(12.5))
                                            .text_color(if enabled {
                                                theme.success
                                            } else {
                                                theme.text_tertiary
                                            })
                                            .bg(theme.overlay)
                                            .child(if pending {
                                                tr!("daemon.status_restarting")
                                            } else if enabled {
                                                tr!("daemon.status_exposed")
                                            } else {
                                                tr!("daemon.status_local")
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("daemon.expose_description")),
                            ),
                    )
                    .child(exposure_toggle),
            )
            .when(enabled, |column| {
                column.child(
                    div()
                        .px(px(20.0))
                        .py(px(15.0))
                        .rounded(px(13.0))
                        .bg(theme.raised)
                        .child(
                            div()
                                .text_size(sp(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("daemon.connection_title")),
                        )
                        .child(
                            div()
                                .mt(px(4.0))
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(sp(12.5))
                                .line_height(sp(16.0))
                                .text_color(theme.text_secondary)
                                .child(tr!("daemon.connection_description")),
                        )
                        .child(
                            div()
                                .mt(px(14.0))
                                .flex()
                                .items_start()
                                .gap(px(24.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(sp(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.text)
                                                .child(tr!("daemon.port")),
                                        )
                                        .child(
                                            div()
                                                .mt(px(3.0))
                                                .whitespace_normal()
                                                .text_size(sp(12.5))
                                                .line_height(sp(14.0))
                                                .text_color(theme.text_tertiary)
                                                .child(tr!("daemon.port_description")),
                                        ),
                                )
                                .child(
                                    div().flex_1().min_w_0().flex().justify_end().child(
                                        TextField::new(
                                            "daemon-port-field",
                                            self.daemon_port_input.clone(),
                                        )
                                        .w(px(150.0)),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .mt(px(14.0))
                                .flex()
                                .items_start()
                                .gap(px(24.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(sp(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.text)
                                                .child(tr!("daemon.allowed_origins")),
                                        )
                                        .child(
                                            div()
                                                .mt(px(3.0))
                                                .whitespace_normal()
                                                .text_size(sp(12.5))
                                                .line_height(sp(14.0))
                                                .text_color(theme.text_tertiary)
                                                .child(tr!("daemon.allowed_origins_description")),
                                        ),
                                )
                                .child(
                                    div().flex_1().min_w_0().flex().justify_end().child(
                                        TextField::new(
                                            "daemon-origins-field",
                                            self.daemon_origins_input.clone(),
                                        )
                                        .w_full()
                                        .max_w(px(360.0)),
                                    ),
                                ),
                        )
                        .child(div().mt(px(13.0)).flex().justify_end().child(apply_button)),
                )
            })
            .when(enabled, |column| {
                column.child(
                    div()
                        .px(px(20.0))
                        .py(px(15.0))
                        .rounded(px(13.0))
                        .bg(theme.raised)
                        .child(
                            div()
                                .text_size(sp(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("daemon.credentials_title")),
                        )
                        .child(
                            div()
                                .mt(px(4.0))
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(sp(12.5))
                                .line_height(sp(16.0))
                                .text_color(theme.text_secondary)
                                .child(tr!("daemon.credentials_description")),
                        )
                        .child(
                            div()
                                .mt(px(13.0))
                                .py(px(8.0))
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .w(px(80.0))
                                        .flex_none()
                                        .text_size(sp(12.5))
                                        .text_color(theme.text_tertiary)
                                        .child(tr!("daemon.websocket_url")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(".SystemUIFontMonospaced")
                                        .text_size(sp(12.5))
                                        .text_color(theme.text)
                                        .child(SharedString::from(format!(
                                            "ws://{}:{port}",
                                            self.daemon_hostname
                                        ))),
                                )
                                .child(copy_url_button),
                        )
                        .child(
                            div()
                                .py(px(8.0))
                                .border_t_1()
                                .border_color(theme.border)
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .w(px(80.0))
                                        .flex_none()
                                        .text_size(sp(12.5))
                                        .text_color(theme.text_tertiary)
                                        .child(tr!("daemon.token")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(".SystemUIFontMonospaced")
                                        .text_size(sp(12.5))
                                        .text_color(theme.text)
                                        .child(SharedString::from(if token_revealed {
                                            token.clone()
                                        } else {
                                            "••••••••••••••••••••••••••••••••".to_owned()
                                        })),
                                )
                                .child(reveal_token_button)
                                .child(copy_token_button)
                                .child(regenerate_button),
                        )
                        .child(
                            div()
                                .mt(px(7.0))
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .bg(theme.inset)
                                .w_full()
                                .min_w_0()
                                .flex()
                                .gap(px(8.0))
                                .child(icon("icons/alert.svg", 13.0, theme.warning))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_size(sp(12.5))
                                        .line_height(sp(15.0))
                                        .text_color(theme.text_secondary)
                                        .child(tr!("daemon.security_warning")),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    fn daemon_exposure_from_fields(
        &self,
        cx: &App,
    ) -> Result<waku_client::DaemonExposureSettings, String> {
        let port = self
            .daemon_port_input
            .read(cx)
            .content()
            .trim()
            .parse::<u16>()
            .map_err(|_| tr!("daemon.invalid_port"))?;
        if port == 0 {
            return Err(tr!("daemon.invalid_port"));
        }
        let origins = self.daemon_origins_input.read(cx).content().to_owned();
        let mut settings = self.state.daemon_exposure.clone();
        settings.port = port;
        settings
            .with_allowed_origins_text(&origins)
            .and_then(waku_client::DaemonExposureSettings::validate)
            .map_err(|error| error.to_string())
    }

    fn daemon_exposure_fields_dirty(&self, cx: &App) -> bool {
        self.daemon_exposure_from_fields(cx)
            .map(|settings| {
                settings.port != self.state.daemon_exposure.port
                    || settings.allowed_origins != self.state.daemon_exposure.allowed_origins
            })
            .unwrap_or(true)
    }

    fn set_daemon_exposure_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !enabled {
            self.daemon_token_revealed = false;
        }
        let settings = if enabled {
            match self.daemon_exposure_from_fields(cx) {
                Ok(mut settings) => {
                    settings.enabled = true;
                    settings
                }
                Err(error) => {
                    self.show_toast(tr!("daemon.invalid_settings", error = error));
                    return;
                }
            }
        } else {
            let mut settings = self.state.daemon_exposure.clone();
            settings.enabled = false;
            settings
        };
        self.apply_daemon_exposure(settings, cx);
    }

    pub(super) fn apply_daemon_exposure_fields(&mut self, cx: &mut Context<Self>) {
        let settings = match self.daemon_exposure_from_fields(cx) {
            Ok(settings) => settings,
            Err(error) => {
                self.show_toast(tr!("daemon.invalid_settings", error = error));
                return;
            }
        };
        self.apply_daemon_exposure(settings, cx);
    }

    fn regenerate_daemon_token(&mut self, cx: &mut Context<Self>) {
        let mut settings = match self.daemon_exposure_from_fields(cx) {
            Ok(settings) => settings,
            Err(error) => {
                self.show_toast(tr!("daemon.invalid_settings", error = error));
                return;
            }
        };
        settings.token = waku_client::DaemonExposureSettings::new_token();
        self.daemon_token_revealed = false;
        self.apply_daemon_exposure(settings, cx);
    }

    fn apply_daemon_exposure(
        &mut self,
        settings: waku_client::DaemonExposureSettings,
        cx: &mut Context<Self>,
    ) {
        if self.daemon_reconfigure_pending || settings == self.state.daemon_exposure {
            return;
        }
        if self.daemon.is_remote() {
            self.show_toast(tr!("daemon.external_description"));
            return;
        }
        if self
            .state
            .sessions
            .iter()
            .any(|session| !matches!(session.status, SessionStatus::Idle | SessionStatus::Failed))
        {
            self.show_toast(tr!("daemon.stop_active_tasks"));
            return;
        }

        let needs_restart = self.state.daemon_exposure.enabled || settings.enabled;
        if !needs_restart {
            self.state.daemon_exposure = settings;
            self.save();
            cx.notify();
            return;
        }

        self.daemon_reconfigure_pending = true;
        let daemon = self.daemon.clone();
        let applied = settings.clone();
        let restart = cx
            .background_executor()
            .spawn(async move { daemon.reconfigure(settings) });
        cx.spawn(async move |this, cx| {
            let result = restart.await;
            let _ = this.update(cx, |this, cx| {
                this.daemon_reconfigure_pending = false;
                match result {
                    Ok(()) => {
                        this.state.daemon_exposure = applied.clone();
                        this.runtimes.clear();
                        this.daemon_port_input.update(cx, |input, cx| {
                            input.set_content(applied.port.to_string(), cx)
                        });
                        this.daemon_origins_input.update(cx, |input, cx| {
                            input.set_content(applied.allowed_origins_text(), cx)
                        });
                        this.save();
                        this.show_success_toast(tr!("daemon.settings_applied"));
                    }
                    Err(error) => {
                        this.show_toast(tr!("daemon.restart_failed", error = error.to_string()))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_appearance_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let selected_theme = self.state.theme;
        let selected_language = self.state.language;
        let weak = cx.entity().downgrade();
        let theme_handle = self.menu_handle("theme-selector", cx);
        let theme_selector = dropdown_menu(
            MenuChip::new("theme-selector")
                .label(selected_theme.label())
                .outlined()
                .selected(theme_handle.is_open())
                .w(px(116.0))
                .justify_between(),
            "theme-selector-menu",
            &theme_handle,
            MenuAlign::BelowRight,
            move |_| {
                ThemePreference::ALL
                    .into_iter()
                    .map(|preference| {
                        let weak = weak.clone();
                        MenuItem::new(preference.label(), move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.set_theme_preference(preference, window, cx);
                            });
                        })
                        .selected(preference == selected_theme)
                    })
                    .collect()
            },
        );

        let selected_ui_font_size = self.state.ui_font_size;
        let weak = cx.entity().downgrade();
        let ui_font_size_handle = self.menu_handle("ui-font-size-selector", cx);
        let ui_font_size_selector = dropdown_menu(
            MenuChip::new("ui-font-size-selector")
                .label(font_size_label(selected_ui_font_size))
                .outlined()
                .selected(ui_font_size_handle.is_open())
                .w(px(116.0))
                .justify_between(),
            "ui-font-size-selector-menu",
            &ui_font_size_handle,
            MenuAlign::BelowRight,
            move |_| {
                FONT_SIZES
                    .into_iter()
                    .map(|size| {
                        let weak = weak.clone();
                        MenuItem::new(font_size_label(size), move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.set_ui_font_size(size, window, cx);
                            });
                        })
                        .selected(size == selected_ui_font_size)
                    })
                    .collect()
            },
        );

        let selected_code_font_size = self.state.code_font_size;
        let weak = cx.entity().downgrade();
        let code_font_size_handle = self.menu_handle("code-font-size-selector", cx);
        let code_font_size_selector = dropdown_menu(
            MenuChip::new("code-font-size-selector")
                .label(font_size_label(selected_code_font_size))
                .outlined()
                .selected(code_font_size_handle.is_open())
                .w(px(116.0))
                .justify_between(),
            "code-font-size-selector-menu",
            &code_font_size_handle,
            MenuAlign::BelowRight,
            move |_| {
                FONT_SIZES
                    .into_iter()
                    .map(|size| {
                        let weak = weak.clone();
                        MenuItem::new(font_size_label(size), move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.set_code_font_size(size, cx);
                            });
                        })
                        .selected(size == selected_code_font_size)
                    })
                    .collect()
            },
        );

        let weak = cx.entity().downgrade();
        let language_handle = self.menu_handle("language-selector", cx);
        let language_selector = dropdown_menu(
            MenuChip::new("language-selector")
                .label(selected_language.label())
                .outlined()
                .selected(language_handle.is_open())
                .w(px(116.0))
                .justify_between(),
            "language-selector-menu",
            &language_handle,
            MenuAlign::BelowRight,
            move |_| {
                crate::i18n::AppLanguage::ALL
                    .into_iter()
                    .map(|language| {
                        let weak = weak.clone();
                        MenuItem::new(language.label(), move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.set_language(language, window, cx);
                            });
                        })
                        .selected(language == selected_language)
                    })
                    .collect()
            },
        );

        div()
            .mt(px(15.0))
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(13.0))
            .overflow_hidden()
            .bg(theme.raised)
            .child(
                div()
                    .w_full()
                    .min_h(px(60.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("settings.theme")),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("settings.theme_description")),
                            ),
                    )
                    .child(theme_selector),
            )
            .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
            .child(
                div()
                    .w_full()
                    .min_h(px(60.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("language.title")),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("language.description")),
                            ),
                    )
                    .child(language_selector),
            )
            .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
            .child(
                div()
                    .w_full()
                    .min_h(px(60.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("settings.ui_font_size")),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("settings.ui_font_size_description")),
                            ),
                    )
                    .child(ui_font_size_selector),
            )
            .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
            .child(
                div()
                    .w_full()
                    .min_h(px(60.0))
                    .px(px(20.0))
                    .py(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("settings.code_font_size")),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("settings.code_font_size_description")),
                            ),
                    )
                    .child(code_font_size_selector),
            )
            .into_any_element()
    }

    pub(super) fn has_real_selected_project(&self) -> bool {
        self.selected_project()
            .is_some_and(|project| !project.is_projectless())
    }

    fn fallback_real_project_for_terminal(&self) -> Option<Uuid> {
        let host = self.selected_host_key();
        self.state
            .sessions
            .iter()
            .filter(|session| {
                !session.archived
                    && self.hosts.ownership.session(session.id) == host
                    && self.state.project_is_open(session.project_id)
                    && self.state.projects.iter().any(|project| {
                        project.id == session.project_id && !project.is_projectless()
                    })
            })
            .max_by_key(|session| session.updated_at)
            .map(|session| session.project_id)
            .or_else(|| {
                self.state
                    .projects
                    .iter()
                    .find(|project| {
                        !project.is_projectless()
                            && self.state.project_is_open(project.id)
                            && self.hosts.ownership.project(project.id) == host
                    })
                    .map(|project| project.id)
            })
    }

    pub(super) fn is_terminal_first_mode(&self) -> bool {
        self.state.workspace_mode == waku_client::persistence::WorkspaceMode::TerminalFirst
    }

    pub(crate) fn is_terminal_primary_active(&self) -> bool {
        terminal_primary_active(
            self.state.workspace_mode,
            self.chat_surface_override,
            self.has_real_selected_project(),
        )
    }

    /// Focus handle for whichever surface owns the center column: the active
    /// center terminal when mounted, otherwise the focused chat composer.
    pub(super) fn primary_workspace_focus(&self, cx: &App) -> FocusHandle {
        if self.is_terminal_primary_active()
            && let Some(terminal) = self.active_bottom_panel_terminal()
        {
            return terminal.read(cx).focus_handle(cx);
        }
        self.composer_focus(cx)
    }

    /// Return keyboard focus to the active center column surface (immediately
    /// if the terminal view is mounted, or via `bottom_panel_pending_terminal_focus`
    /// while its layout is restoring).
    pub(super) fn focus_primary_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_terminal_primary_active() {
            if let Some(terminal) = self.active_bottom_panel_terminal() {
                let focus = terminal.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                self.bottom_panel_pending_terminal_focus = false;
            } else {
                self.bottom_panel_pending_terminal_focus = true;
            }
        } else {
            let focus = self.composer_focus(cx);
            window.focus(&focus, cx);
        }
    }

    /// Show the transcript without changing the saved workspace mode.
    /// `focus_composer` is for actions whose job is the prompt; a split
    /// keeps focus on the pane it just opened.
    pub(super) fn show_chat_surface(&mut self, focus_composer: bool, cx: &mut Context<Self>) {
        let entering = self.is_terminal_primary_active();
        if self.is_terminal_first_mode() {
            self.chat_surface_override = true;
        }
        if entering {
            self.set_bottom_panel_maximized(false, cx);
            self.bottom_panel_pending_terminal_focus = false;
            self.warm_chat_background_probes(cx);
        }
        if focus_composer && self.settings_page.is_none() {
            self.composer_focus_pending = true;
        }
        cx.notify();
    }

    /// Put the shell back in the center column. The saved mode is unchanged.
    pub(super) fn show_terminal_surface(&mut self, cx: &mut Context<Self>) {
        self.chat_surface_override = false;
        if !self.is_terminal_first_mode() {
            cx.notify();
            return;
        }
        if self.selected_project().is_some_and(Project::is_projectless)
            && let Some(project_id) = self.fallback_real_project_for_terminal()
        {
            self.select_project(project_id, cx);
        }
        if !self.has_real_selected_project() {
            cx.notify();
            return;
        }
        self.bottom_panel_slide = None;
        self.ensure_bottom_panel_terminal(cx);
        self.bottom_panel_pending_terminal_focus = true;
        cx.notify();
    }

    /// Header button and `⌘J`. Terminal-first swaps the center column.
    /// Chat mode still opens and closes the drawer.
    pub(super) fn toggle_bottom_panel_or_center(&mut self, cx: &mut Context<Self>) {
        match bottom_panel_toggle_kind(
            self.state.workspace_mode,
            self.chat_surface_override,
            self.has_real_selected_project(),
        ) {
            BottomPanelToggle::Drawer => {
                self.set_bottom_panel_visible(!self.bottom_panel_visible, cx);
            }
            BottomPanelToggle::ShowChat => self.show_chat_surface(true, cx),
            BottomPanelToggle::ShowTerminal => self.show_terminal_surface(cx),
        }
    }

    pub(super) fn set_workspace_mode(
        &mut self,
        mode: waku_client::persistence::WorkspaceMode,
        cx: &mut Context<Self>,
    ) {
        if self.state.workspace_mode == mode {
            return;
        }
        self.state.workspace_mode = mode;
        // The preference is now the column on screen.
        self.chat_surface_override = false;
        match mode {
            waku_client::persistence::WorkspaceMode::TerminalFirst => {
                self.bottom_panel_slide = None;
                if self.selected_project().is_some_and(Project::is_projectless)
                    && let Some(project_id) = self.fallback_real_project_for_terminal()
                {
                    self.select_project(project_id, cx);
                }
                if self.has_real_selected_project() {
                    self.ensure_bottom_panel_terminal(cx);
                    self.bottom_panel_pending_terminal_focus = true;
                }
            }
            waku_client::persistence::WorkspaceMode::Chat => {
                self.set_bottom_panel_maximized(false, cx);
                self.bottom_panel_pending_terminal_focus = false;
                self.warm_chat_background_probes(cx);
                if self.settings_page.is_none() {
                    self.composer_focus_pending = true;
                }
            }
        }
        self.save();
        cx.notify();
    }

    pub(super) fn toggle_workspace_mode(&mut self, cx: &mut Context<Self>) {
        let next = if self.is_terminal_first_mode() {
            waku_client::persistence::WorkspaceMode::Chat
        } else {
            waku_client::persistence::WorkspaceMode::TerminalFirst
        };
        self.set_workspace_mode(next, cx);
    }

    pub(super) fn warm_chat_background_probes(&mut self, cx: &mut Context<Self>) {
        if self.provider_detection_checked_at.is_none() && self.provider_detection_remaining == 0 {
            self.refresh_provider_detection(None);
        }
        let remote_hosts = self
            .hosts
            .hosts
            .iter()
            .filter(|host| host.key != waku_client::hosts::HostKey::Local)
            .filter(|host| !self.host_disconnected.contains(&host.key))
            .filter(|host| {
                self.host_catalogs.get(&host.key).is_none_or(|catalog| {
                    catalog.checked_at.is_none() && catalog.pending.is_empty()
                })
            })
            .map(|host| host.key.clone())
            .collect::<Vec<_>>();
        for host in remote_hosts {
            self.refresh_host_catalog(host, None, false);
        }
        self.refresh_composer_sources(cx);
        self.ensure_skills_catalog(false, cx);
        self.refresh_selected_antigravity_swarm_if_relevant(cx);
        self.maybe_refresh_plan_usage(cx);
    }

    fn set_render_math(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.state.render_math == enabled {
            return;
        }
        self.state.render_math = enabled;
        self.remeasure_font_sized_surfaces();
        self.save();
        cx.notify();
    }

    fn set_terminal_copy_on_select(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.state.terminal_copy_on_select == enabled {
            return;
        }
        self.state.terminal_copy_on_select = enabled;
        for terminal in self
            .right_panel_terminal_groups
            .values()
            .flat_map(SplitGroup::panes)
            .chain(
                self.bottom_panel_terminal_groups
                    .iter()
                    .flat_map(SplitGroup::panes),
            )
            .chain(
                self.bottom_panel_workspace_states
                    .values()
                    .flat_map(|state| state.groups.iter().flat_map(SplitGroup::panes)),
            )
        {
            terminal.update(cx, |terminal, _| terminal.set_copy_on_select(enabled));
        }
        self.save();
        cx.notify();
    }

    fn set_ui_font_size(&mut self, size: f32, window: &mut Window, cx: &mut Context<Self>) {
        let size = waku_client::persistence::sanitized_ui_font_size(size);
        if self.state.ui_font_size == size {
            return;
        }
        self.state.ui_font_size = size;
        // Chrome is authored in `sp` rems; the rem size is the setting.
        window.set_rem_size(px(size));
        self.remeasure_font_sized_surfaces();
        self.save();
        window.refresh();
        cx.notify();
    }

    fn set_code_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = waku_client::persistence::sanitized_code_font_size(size);
        if self.state.code_font_size == size {
            return;
        }
        self.state.code_font_size = size;
        self.remeasure_font_sized_surfaces();
        self.save();
        cx.notify();
    }

    /// Drop every cached row height that a font size participates in. The
    /// virtualized lists remember measured heights, so a stale entry would
    /// misplace scroll anchors until the row happened to remeasure. The
    /// sidebar list keeps its uniform row height and needs no reset.
    fn remeasure_font_sized_surfaces(&self) {
        self.reset_transcript_rows(self.transcript_row_count());
        let line_count = self
            .right_panel_diff_snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.lines.len());
        self.right_panel_diff_list_state.reset(line_count);
        self.right_panel_diff_tree_list_state
            .reset(self.right_panel_diff_tree_rows.borrow().len());
        self.skills_list_state
            .reset(self.skills_rows.borrow().len());
    }

    pub(super) fn render_settings_host_tabs(
        &self,
        id_prefix: &'static str,
        selected_host: &waku_client::hosts::HostKey,
        theme: &Theme,
        cx: &mut Context<Self>,
        on_select: fn(&mut Self, waku_client::hosts::HostKey, &mut Context<Self>),
    ) -> Option<Div> {
        (self.hosts.hosts.len() > 1).then(|| {
            let mut tabs = div()
                .rounded(px(7.0))
                .border_1()
                .border_color(theme.border_strong)
                .flex()
                .overflow_hidden();
            let hosts_len = self.hosts.hosts.len();
            let selected_index = self
                .hosts
                .hosts
                .iter()
                .position(|host| &host.key == selected_host)
                .unwrap_or(0);
            for (index, host) in self.hosts.hosts.iter().enumerate() {
                let key = host.key.clone();
                let key_for_keydown = key.clone();
                let label: SharedString = if key == waku_client::hosts::HostKey::Local {
                    tr!("connections.local").into()
                } else {
                    host.name.clone().into()
                };
                let selected = &key == selected_host;
                tabs = tabs.child(
                    super::usage_page::round_horizontal_segment_edges(
                        div()
                            .id(SharedString::from(format!("{id_prefix}-host-tab-{index}")))
                            .tab_index(0)
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .focus_visible(|style| style.border_color(theme.accent))
                            .h(px(26.0))
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .cursor_default()
                            .text_size(sp(12.5))
                            .text_color(if selected {
                                theme.text
                            } else {
                                theme.text_secondary
                            })
                            .when(selected, |element| element.bg(theme.overlay))
                            .when(!selected, |element| {
                                element.hover(|element| element.text_color(theme.text))
                            }),
                        index,
                        hosts_len,
                        px(6.0),
                    )
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        on_select(this, key.clone(), cx);
                        cx.stop_propagation();
                    }))
                    .on_key_down(cx.listener(
                        move |this, event: &KeyDownEvent, _, cx| {
                            if event.keystroke.modifiers.modified() {
                                return;
                            }
                            let pressed = event.keystroke.key.as_str();
                            if matches!(pressed, "enter" | "space") {
                                on_select(this, key_for_keydown.clone(), cx);
                                cx.stop_propagation();
                            } else if let Some(next_index) =
                                next_host_tab_index(selected_index, this.hosts.hosts.len(), pressed)
                                && let Some(next_host) = this.hosts.hosts.get(next_index)
                            {
                                on_select(this, next_host.key.clone(), cx);
                                cx.stop_propagation();
                            }
                        },
                    )),
                );
            }
            div().flex().child(tabs)
        })
    }

    fn render_providers_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        // The page is scoped to one host's daemon: detection, binary
        // overrides, and which providers may back new tasks all act on that
        // host alone. Local and a WSL or SSH host keep separate switches.
        let host_key = if self.hosts.get(&self.provider_settings_host).is_some() {
            self.provider_settings_host.clone()
        } else {
            waku_client::hosts::HostKey::Local
        };
        let local = host_key == waku_client::hosts::HostKey::Local;
        let probes = self.provider_probes_for_host(&host_key);
        let checking = if local {
            self.provider_detection_remaining > 0
        } else {
            self.host_catalog_pending(&host_key)
        };
        let checked_label = if local {
            self.provider_detection_checked_at
                .filter(|_| !checking)
                .map(|checked_at| detection_checked_label(checked_at.elapsed()))
        } else {
            None
        };

        let refresh_click_host = host_key.clone();
        let refresh_key_host = host_key.clone();
        let refresh = div()
            .id("refresh-providers")
            .tab_index(0)
            .focus_visible(|style| style.border_color(theme.accent))
            .h(px(28.0))
            .px(px(11.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_secondary)
            .opacity(if checking { 0.6 } else { 1.0 })
            .hover(|element| element.bg(theme.overlay))
            .child(icon("icons/rotate-cw.svg", 11.0, theme.text_tertiary))
            .child(if checking {
                tr!("common.checking")
            } else {
                tr!("common.refresh")
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.refresh_providers_for_host(refresh_click_host.clone(), cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.refresh_providers_for_host(refresh_key_host.clone(), cx);
                    cx.stop_propagation();
                }
            }));

        let host_tabs = self
            .render_settings_host_tabs(
                "provider",
                &host_key,
                &theme,
                cx,
                Self::set_provider_settings_host,
            )
            .map(|tabs| tabs.mt(px(10.0)).mb(px(-2.0)));

        let mut rows = div().mt(px(4.0)).flex().flex_col();
        let provider_count = ProviderKind::ALL.len();
        for (index, kind) in ProviderKind::ALL.into_iter().enumerate() {
            let probe = probes.iter().find(|probe| probe.provider == kind);
            let installed = probe.is_some_and(|probe| probe.installed);
            let binary_path = probe
                .filter(|probe| probe.installed)
                .and_then(|probe| probe.path.as_deref())
                .map(|path| {
                    if local {
                        abbreviate_home_path(path, self.home_directory.as_deref())
                    } else {
                        path.display().to_string()
                    }
                });
            let model_count = probe.map(|probe| probe.models.len()).unwrap_or(0);
            let version = local
                .then(|| self.provider_versions.get(&kind))
                .flatten()
                .and_then(|version| version.clone());
            let switched_off = self.disabled_providers_for(&host_key).contains(&kind);

            let dot_color = if !installed {
                theme.text_ghost
            } else if switched_off {
                theme.warning
            } else {
                theme.success
            };

            let detail: AnyElement = if installed {
                let mut parts = Vec::new();
                if let Some(path) = binary_path {
                    parts.push(path);
                }
                if switched_off {
                    parts.push(tr!("providers.disabled_for_new_tasks"));
                } else if model_count > 0 {
                    parts.push(if model_count == 1 {
                        tr!("providers.model_count_one", count = model_count)
                    } else {
                        tr!("providers.model_count_many", count = model_count)
                    });
                }
                div()
                    .truncate()
                    .child(SharedString::from(parts.join("  ·  ")))
                    .into_any_element()
            } else if switched_off {
                div()
                    .flex()
                    .items_baseline()
                    .child(tr!("providers.disabled_for_new_tasks"))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .items_baseline()
                    .child(SharedString::from(tr!(
                        "providers.not_detected_as",
                        command = kind.command()
                    )))
                    .into_any_element()
            };

            // The switch is available before a CLI is found, so a provider can
            // be opted out of detection entirely.
            let toggle_host = host_key.clone();
            let toggle = toggle_switch(
                SharedString::from(format!("provider-enabled-{}", kind.id())),
                !switched_off,
                false,
                theme,
                cx,
                move |this, _, cx| {
                    this.set_provider_enabled(toggle_host.clone(), kind, switched_off, cx);
                },
            );

            let expanded = self.expanded_provider_settings == Some(kind);
            let expand_button = icon_button(
                SharedString::from(format!("provider-expand-{}", kind.id())),
                if expanded {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-right.svg"
                },
                theme,
            )
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .on_activation(cx, move |this, window, cx| {
                this.toggle_provider_expanded(kind, window, cx);
            });

            let header = div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .relative()
                        .w(px(30.0))
                        .h(px(30.0))
                        .flex_none()
                        .rounded(px(7.0))
                        .bg(theme.overlay)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(provider_mark(
                            kind,
                            16.0,
                            provider_color(&theme, kind).opacity(if installed { 1.0 } else { 0.5 }),
                        ))
                        .child(
                            div()
                                .absolute()
                                .bottom(px(-2.0))
                                .right(px(-2.0))
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded_full()
                                .border_2()
                                .border_color(theme.raised)
                                .bg(dot_color),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(7.0))
                                .child(
                                    div()
                                        .text_size(sp(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if installed {
                                            theme.text
                                        } else {
                                            theme.text_secondary
                                        })
                                        .child(kind.display_name()),
                                )
                                .when_some(version, |element, version| {
                                    element.child(
                                        div()
                                            .font_family(crate::md::render::MONO_FAMILY)
                                            .text_size(sp(12.5))
                                            .text_color(theme.text_tertiary)
                                            .child(SharedString::from(format!("v{version}"))),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .mt(px(3.0))
                                .text_size(sp(12.5))
                                .text_color(theme.text_tertiary)
                                .child(detail),
                        ),
                )
                .child(expand_button)
                .child(toggle);

            rows = rows.child(
                div()
                    .py(px(11.0))
                    .flex()
                    .flex_col()
                    .when(index + 1 != provider_count, |element| {
                        element.border_b_1().border_color(theme.border)
                    })
                    .child(header)
                    .when(expanded, |element| {
                        element.child(self.render_provider_expanded_settings(kind, theme, cx))
                    }),
            );
        }

        div()
            .when_some(host_tabs, |element, tabs| element.child(tabs))
            .child(
                div()
                    .mt(px(15.0))
                    .w_full()
                    .px(px(20.0))
                    .py(px(14.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(20.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(sp(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(tr!("providers.coding_agents")),
                                    )
                                    .child(
                                        div()
                                            .mt(px(5.0))
                                            .text_size(sp(12.5))
                                            .line_height(sp(18.0))
                                            .text_color(theme.text_secondary)
                                            .child(tr!("providers.description")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(6.0))
                                    .child(refresh)
                                    .when_some(checked_label, |element, label| {
                                        element.child(
                                            div()
                                                .text_size(sp(12.5))
                                                .text_color(theme.text_ghost)
                                                .child(SharedString::from(label)),
                                        )
                                    }),
                            ),
                    )
                    .child(rows),
            )
            .into_any_element()
    }

    /// The expanded row's settings body: the binary override for this
    /// provider on the page's host, with that host's detection result as its
    /// caption, plus multi-account configuration for supported providers.
    fn render_provider_expanded_settings(
        &self,
        kind: ProviderKind,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let host_key = self.provider_settings_host.clone();
        let override_value = self.provider_override_for_host(&host_key, kind).cloned();
        let full_path = self
            .provider_probes_for_host(&host_key)
            .iter()
            .find(|probe| probe.provider == kind)
            .filter(|probe| probe.installed)
            .and_then(|probe| probe.path.as_ref())
            .map(|path| path.display().to_string());

        let caption = match (&override_value, full_path) {
            (Some(_), Some(path)) => tr!("providers.using_override", path = path),
            (Some(_), None) => tr!("providers.invalid_override"),
            (None, Some(path)) => tr!("providers.detected_at", path = path),
            (None, None) => tr!("providers.searches_path", command = kind.command()),
        };

        let reset = div()
            .id(SharedString::from(format!(
                "provider-path-reset-{}",
                kind.id()
            )))
            .tab_index(0)
            .focus_visible(|style| style.border_color(theme.accent))
            .h(px(29.0))
            .px(px(10.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .flex_none()
            .items_center()
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_secondary)
            .hover(|element| element.bg(theme.overlay))
            .child(tr!("common.reset"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.reset_provider_path_override(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.reset_provider_path_override(cx);
                    cx.stop_propagation();
                }
            }));

        div()
            .mt(px(10.0))
            .pl(px(42.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(tr!("providers.binary_path")),
            )
            .child(
                div()
                    .text_size(sp(12.5))
                    .line_height(sp(15.0))
                    .text_color(theme.text_tertiary)
                    .child(SharedString::from(tr!(
                        "providers.binary_path_description",
                        provider = kind.short_name()
                    ))),
            )
            .child(
                div()
                    .mt(px(3.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        TextField::new(
                            SharedString::from(format!("provider-path-field-{}", kind.id())),
                            self.provider_path_input.clone(),
                        )
                        .flex_1()
                        .max_w(px(430.0)),
                    )
                    .when(override_value.is_some(), |element| element.child(reset)),
            )
            .child(
                div()
                    .text_size(sp(12.5))
                    .text_color(theme.text_ghost)
                    .child(SharedString::from(caption)),
            )
            .when(kind.supports_multiple_accounts(), |element| {
                element.child(self.render_provider_accounts_section(kind, &host_key, theme, cx))
            })
    }

    fn render_provider_accounts_section(
        &self,
        kind: ProviderKind,
        host_key: &waku_client::hosts::HostKey,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let local = *host_key == waku_client::hosts::HostKey::Local;
        let home = local.then_some(self.home_directory.as_deref()).flatten();
        let default_path = default_account_hint_path(kind, home, local);
        let accounts = self.provider_accounts_for_kind(host_key, kind);

        let mut list = div()
            .mt(px(6.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col();

        // Default account row.
        list = list.child(
            div()
                .px(px(12.0))
                .py(px(9.0))
                .when(!accounts.is_empty(), |row| {
                    row.border_b_1().border_color(theme.border)
                })
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("providers.default_account")),
                        )
                        .child(
                            div()
                                .mt(px(2.0))
                                .font_family(crate::md::render::MONO_FAMILY)
                                .text_size(sp(11.5))
                                .text_color(theme.text_tertiary)
                                .truncate()
                                .child(SharedString::from(tr!(
                                    "providers.default_account_hint",
                                    path = default_path
                                ))),
                        ),
                ),
        );

        let account_count = accounts.len();
        for (index, account) in accounts.into_iter().enumerate() {
            let is_last = index + 1 == account_count;
            let account_id = account.id.clone();
            let dir_display = abbreviate_home_path(Path::new(&account.config_dir), home);
            let windows_shell = (local && cfg!(windows))
                || waku_protocol::lexical_path::is_windows_absolute(account.config_dir.trim());
            let login_cmd =
                format_account_login_command(account.provider, &account.config_dir, windows_shell);
            let copy_login_cmd = login_cmd.clone();
            let key_login_cmd = login_cmd;
            let feedback_id = format!("provider-account-login-{account_id}");
            let copied = self.control_was_copied(&feedback_id);
            let click_feedback_id = feedback_id.clone();
            let key_feedback_id = feedback_id;

            let copy_button = div()
                .id(SharedString::from(format!(
                    "provider-account-copy-login-{account_id}"
                )))
                .tab_index(0)
                .focus_visible(|style| style.border_color(theme.accent))
                .h(px(26.0))
                .px(px(9.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme.border_strong)
                .flex()
                .items_center()
                .gap(px(5.0))
                .cursor_default()
                .text_size(sp(12.0))
                .text_color(theme.text_secondary)
                .hover(|element| element.bg(theme.overlay).text_color(theme.text))
                .child(icon(
                    if copied {
                        "icons/check.svg"
                    } else {
                        "icons/copy.svg"
                    },
                    11.0,
                    if copied {
                        theme.success
                    } else {
                        theme.text_tertiary
                    },
                ))
                .child(if copied {
                    tr!("common.copied")
                } else {
                    tr!("providers.account_copy_login")
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_login_cmd.clone()));
                    this.show_control_copied(&click_feedback_id, cx);
                    this.show_success_toast(tr!("providers.account_login_copied"));
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        cx.write_to_clipboard(ClipboardItem::new_string(key_login_cmd.clone()));
                        this.show_control_copied(&key_feedback_id, cx);
                        this.show_success_toast(tr!("providers.account_login_copied"));
                        cx.stop_propagation();
                    }
                }));

            let edit_account = account.clone();
            let key_edit_account = account.clone();
            let edit_button = div()
                .id(SharedString::from(format!(
                    "provider-account-edit-{account_id}"
                )))
                .tab_index(0)
                .focus_visible(|style| style.border_color(theme.accent))
                .h(px(26.0))
                .px(px(9.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme.border_strong)
                .flex()
                .items_center()
                .cursor_default()
                .text_size(sp(12.0))
                .text_color(theme.text_secondary)
                .hover(|element| element.bg(theme.overlay).text_color(theme.text))
                .child(tr!("providers.edit_account"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.begin_edit_provider_account(edit_account.clone(), window, cx);
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        this.begin_edit_provider_account(key_edit_account.clone(), window, cx);
                        cx.stop_propagation();
                    }
                }));

            let remove_host = host_key.clone();
            let key_remove_host = host_key.clone();
            let remove_id = account_id.clone();
            let key_remove_id = account_id.clone();
            let remove_button = div()
                .id(SharedString::from(format!(
                    "provider-account-remove-{account_id}"
                )))
                .tab_index(0)
                .focus_visible(|style| style.border_color(theme.accent))
                .h(px(26.0))
                .px(px(9.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme.border_strong)
                .flex()
                .items_center()
                .cursor_default()
                .text_size(sp(12.0))
                .text_color(theme.text_secondary)
                .hover(|element| element.bg(theme.overlay).text_color(theme.danger))
                .tooltip(Tooltip::text(tr!("providers.account_remove")))
                .child(tr!("common.remove"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.remove_provider_account(remove_host.clone(), kind, remove_id.clone(), cx);
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        this.remove_provider_account(
                            key_remove_host.clone(),
                            kind,
                            key_remove_id.clone(),
                            cx,
                        );
                        cx.stop_propagation();
                    }
                }));

            list = list.child(
                div()
                    .px(px(12.0))
                    .py(px(9.0))
                    .when(!is_last, |row| row.border_b_1().border_color(theme.border))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .truncate()
                                    .child(SharedString::from(account.label)),
                            )
                            .child(
                                div()
                                    .mt(px(2.0))
                                    .font_family(crate::md::render::MONO_FAMILY)
                                    .text_size(sp(11.5))
                                    .text_color(theme.text_tertiary)
                                    .truncate()
                                    .child(SharedString::from(dir_display)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(copy_button)
                            .child(edit_button)
                            .child(remove_button),
                    ),
            );
        }

        let form_active = self
            .account_form_mode
            .as_ref()
            .is_some_and(|mode| mode.provider() == kind);

        let footer = if form_active {
            let browse_button = local.then(|| {
                div()
                    .id(SharedString::from(format!(
                        "provider-account-browse-{}",
                        kind.id()
                    )))
                    .tab_index(0)
                    .focus_visible(|style| style.border_color(theme.accent))
                    .h(px(29.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(theme.border_strong)
                    .flex()
                    .flex_none()
                    .items_center()
                    .cursor_default()
                    .text_size(sp(12.5))
                    .text_color(theme.text_secondary)
                    .hover(|element| element.bg(theme.overlay).text_color(theme.text))
                    .child(tr!("providers.account_browse_dir"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.browse_provider_account_dir(cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if !event.keystroke.modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            this.browse_provider_account_dir(cx);
                            cx.stop_propagation();
                        }
                    }))
            });

            let cancel_button = div()
                .id(SharedString::from(format!(
                    "provider-account-cancel-{}",
                    kind.id()
                )))
                .tab_index(0)
                .focus_visible(|style| style.border_color(theme.accent))
                .h(px(28.0))
                .px(px(11.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(theme.border_strong)
                .flex()
                .items_center()
                .cursor_default()
                .text_size(sp(12.5))
                .text_color(theme.text_secondary)
                .hover(|element| element.bg(theme.overlay).text_color(theme.text))
                .child(tr!("providers.account_cancel"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.cancel_provider_account_form(cx);
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        this.cancel_provider_account_form(cx);
                        cx.notify();
                        cx.stop_propagation();
                    }
                }));

            let save_button = div()
                .id(SharedString::from(format!(
                    "provider-account-save-{}",
                    kind.id()
                )))
                .tab_index(0)
                .focus_visible(|style| style.border_1().border_color(theme.text))
                .h(px(28.0))
                .px(px(12.0))
                .rounded(px(7.0))
                .bg(theme.accent)
                .flex()
                .items_center()
                .cursor_default()
                .text_size(sp(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xffffff))
                .hover(|element| element.opacity(0.92))
                .child(tr!("providers.account_save"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.save_provider_account_form(cx);
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        this.save_provider_account_form(cx);
                        cx.stop_propagation();
                    }
                }));

            div()
                .mt(px(8.0))
                .p(px(12.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(theme.border_strong)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(sp(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text_secondary)
                                .child(tr!("providers.account_name")),
                        )
                        .child(
                            TextField::new(
                                SharedString::from(format!(
                                    "provider-account-name-field-{}",
                                    kind.id()
                                )),
                                self.account_label_input.clone(),
                            )
                            .max_w(px(280.0)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(sp(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text_secondary)
                                .child(tr!("providers.account_config_dir")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    TextField::new(
                                        SharedString::from(format!(
                                            "provider-account-dir-field-{}",
                                            kind.id()
                                        )),
                                        self.account_dir_input.clone(),
                                    )
                                    .flex_1()
                                    .max_w(px(430.0)),
                                )
                                .when_some(browse_button, |row, button| row.child(button)),
                        ),
                )
                .when_some(self.account_form_error.as_ref(), |form, error| {
                    form.child(
                        div()
                            .text_size(sp(12.0))
                            .text_color(theme.danger)
                            .child(SharedString::from(error.clone())),
                    )
                })
                .child(
                    div()
                        .mt(px(2.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(save_button)
                        .child(cancel_button),
                )
                .into_any_element()
        } else {
            div()
                .mt(px(8.0))
                .flex()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "provider-account-add-{}",
                            kind.id()
                        )))
                        .tab_index(0)
                        .focus_visible(|style| style.border_color(theme.accent))
                        .h(px(28.0))
                        .px(px(11.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(theme.border_strong)
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_default()
                        .text_size(sp(12.5))
                        .text_color(theme.text_secondary)
                        .hover(|element| element.bg(theme.overlay).text_color(theme.text))
                        .child(icon("icons/plus.svg", 11.0, theme.text_tertiary))
                        .child(tr!("providers.add_account"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.begin_add_provider_account(kind, window, cx);
                        }))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            if !event.keystroke.modifiers.modified()
                                && matches!(event.keystroke.key.as_str(), "enter" | "space")
                            {
                                this.begin_add_provider_account(kind, window, cx);
                                cx.stop_propagation();
                            }
                        })),
                )
                .into_any_element()
        };

        div()
            .mt(px(14.0))
            .pt(px(12.0))
            .border_t_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(tr!("providers.accounts")),
            )
            .child(
                div()
                    .text_size(sp(12.5))
                    .line_height(sp(15.0))
                    .text_color(theme.text_tertiary)
                    .child(SharedString::from(tr!(
                        "providers.accounts_description",
                        provider = kind.short_name()
                    ))),
            )
            .child(list)
            .child(footer)
    }

    fn begin_add_provider_account(
        &mut self,
        kind: ProviderKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.account_form_mode = Some(AccountFormMode::Add(kind));
        self.account_form_error = None;
        self.account_label_input
            .update(cx, |input, cx| input.clear(cx));
        self.account_dir_input.update(cx, |input, cx| {
            input.set_placeholder(
                tr!(
                    "providers.account_config_dir_placeholder",
                    path = default_account_example_dir(kind)
                ),
                cx,
            );
            input.clear(cx);
        });
        let focus = self.account_label_input.read(cx).focus();
        window.focus(&focus, cx);
        cx.notify();
    }

    fn begin_edit_provider_account(
        &mut self,
        account: waku_client::ProviderAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = account.provider;
        let local = self.provider_settings_host == waku_client::hosts::HostKey::Local;
        let home = local.then_some(self.home_directory.as_deref()).flatten();
        let dir_text = abbreviate_home_path(Path::new(&account.config_dir), home);
        self.account_form_mode = Some(AccountFormMode::Edit {
            provider: kind,
            id: account.id,
        });
        self.account_form_error = None;
        self.account_label_input
            .update(cx, |input, cx| input.set_content(account.label, cx));
        self.account_dir_input.update(cx, |input, cx| {
            input.set_placeholder(
                tr!(
                    "providers.account_config_dir_placeholder",
                    path = default_account_example_dir(kind)
                ),
                cx,
            );
            input.set_content(dir_text, cx);
        });
        let focus = self.account_label_input.read(cx).focus();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn cancel_provider_account_form(&mut self, cx: &mut Context<Self>) {
        self.account_form_mode = None;
        self.account_form_error = None;
        self.account_label_input
            .update(cx, |input, cx| input.clear(cx));
        self.account_dir_input
            .update(cx, |input, cx| input.clear(cx));
    }

    fn browse_provider_account_dir(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("providers.account_config_dir").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    let display = abbreviate_home_path(&path, this.home_directory.as_deref());
                    this.account_dir_input
                        .update(cx, |input, cx| input.set_content(display, cx));
                    this.account_form_error = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn save_provider_account_form(&mut self, cx: &mut Context<Self>) {
        let Some(mode) = self.account_form_mode.clone() else {
            return;
        };
        let kind = mode.provider();
        let label = self
            .account_label_input
            .read(cx)
            .content()
            .trim()
            .to_owned();
        if label.is_empty() {
            self.account_form_error = Some(tr!("providers.account_error_empty_name"));
            cx.notify();
            return;
        }
        let raw_dir = self.account_dir_input.read(cx).content().trim().to_owned();
        if raw_dir.is_empty() {
            self.account_form_error = Some(tr!("providers.account_error_empty_dir"));
            cx.notify();
            return;
        }

        let host_key = self.provider_settings_host.clone();
        let local = host_key == waku_client::hosts::HostKey::Local;
        let home = local.then_some(self.home_directory.as_deref()).flatten();
        let config_dir = expand_account_config_dir(&raw_dir, home, local);
        let candidate_key = account_config_dir_key(&config_dir, local);

        let default_hint = default_account_hint_path(kind, home, local);
        let matches_default = if local {
            default_provider_config_dir(kind, home).is_some_and(|default_dir| {
                account_config_dir_key(&default_dir, local) == candidate_key
            })
        } else {
            account_config_dir_key(Path::new(&default_hint), local) == candidate_key
        };
        if matches_default {
            self.account_form_error = Some(tr!(
                "providers.account_error_default_dir",
                path = default_hint
            ));
            cx.notify();
            return;
        }

        let editing_id = match &mode {
            AccountFormMode::Add(_) => None,
            AccountFormMode::Edit { id, .. } => Some(id.as_str()),
        };
        let duplicate = self
            .provider_accounts_for(&host_key)
            .iter()
            .any(|existing| {
                existing.provider == kind
                    && editing_id != Some(existing.id.as_str())
                    && account_config_dir_key(Path::new(&existing.config_dir), local)
                        == candidate_key
            });
        if duplicate {
            self.account_form_error = Some(tr!(
                "providers.account_error_duplicate_dir",
                provider = kind.short_name()
            ));
            cx.notify();
            return;
        }

        let config_dir_string = config_dir.to_string_lossy().into_owned();
        let updated_id = match mode {
            AccountFormMode::Add(_) => {
                let id = format!(
                    "{}-{}",
                    kind.id(),
                    &Uuid::new_v4().simple().to_string()[..8]
                );
                let entry = waku_client::ProviderAccount {
                    id: id.clone(),
                    provider: kind,
                    label,
                    config_dir: config_dir_string,
                    binary_override: None,
                };
                if local {
                    self.state.provider_accounts.push(entry);
                    self.save();
                } else if !self.mutate_remote_provider_accounts(&host_key, |accounts| {
                    accounts.push(entry);
                }) {
                    cx.notify();
                    return;
                }
                id
            }
            AccountFormMode::Edit { id, .. } => {
                if local {
                    if let Some(existing) = self
                        .state
                        .provider_accounts
                        .iter_mut()
                        .find(|account| account.id == id && account.provider == kind)
                    {
                        existing.label = label;
                        existing.config_dir = config_dir_string;
                    }
                    self.save();
                } else if !self.mutate_remote_provider_accounts(&host_key, |accounts| {
                    if let Some(existing) = accounts
                        .iter_mut()
                        .find(|account| account.id == id && account.provider == kind)
                    {
                        existing.label = label;
                        existing.config_dir = config_dir_string;
                    }
                }) {
                    cx.notify();
                    return;
                }
                id
            }
        };

        if local {
            self.invalidate_local_account_probe(kind, &updated_id);
        }
        let usage_key = (host_key.clone(), kind, Some(updated_id));
        self.plan_usage.remove(&usage_key);
        self.plan_usage_error.remove(&usage_key);
        self.plan_usage_pending.remove(&usage_key);
        self.plan_usage_checked_at.remove(&usage_key);
        self.plan_usage_unconfigured.remove(&usage_key);
        self.plan_usage_stale.insert(usage_key);
        // Account config changes affect every project/worktree on this host,
        // including background tabs and their in-flight discovery tokens.
        super::autocomplete::invalidate_account_command_catalog(
            &mut self.slash_commands,
            &host_key,
            kind,
        );
        self.cancel_provider_account_form(cx);
        self.invalidate_composer_sources(cx);
        self.invalidate_skills_catalog_for_host(&host_key, cx);
        if (local && kind.supports_model_discovery() || kind == ProviderKind::Antigravity)
            && host_key == self.selected_host_key()
        {
            self.refresh_provider_model_discovery(kind);
        }
        self.maybe_refresh_plan_usage(cx);
        cx.notify();
    }

    fn invalidate_skills_catalog_for_host(
        &mut self,
        host_key: &waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        if self.skills_catalog_host.as_ref() == Some(host_key) {
            self.skills_scanned_at = None;
        }
        if self.effective_skills_host() == *host_key {
            self.skills_scan_generation += 1;
            self.skills_scan_pending = false;
            self.ensure_skills_catalog(true, cx);
        }
    }

    fn remove_provider_account(
        &mut self,
        host_key: waku_client::hosts::HostKey,
        kind: ProviderKind,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        let local = host_key == waku_client::hosts::HostKey::Local;
        if local {
            self.state
                .provider_accounts
                .retain(|account| !(account.provider == kind && account.id == account_id));
            self.invalidate_local_account_probe(kind, &account_id);
        } else if !self.mutate_remote_provider_accounts(&host_key, |accounts| {
            accounts.retain(|account| !(account.provider == kind && account.id == account_id));
        }) {
            cx.notify();
            return;
        }

        if matches!(
            &self.account_form_mode,
            Some(AccountFormMode::Edit { id, .. }) if id == &account_id
        ) {
            self.cancel_provider_account_form(cx);
        }

        if local && self.state.last_account_id.as_deref() == Some(account_id.as_str()) {
            self.state.last_account_id = None;
        }
        if self
            .model_picker_account
            .get(&kind)
            .and_then(Option::as_deref)
            == Some(account_id.as_str())
        {
            self.model_picker_account.remove(&kind);
        }

        let usage_key = (host_key.clone(), kind, Some(account_id.clone()));
        super::autocomplete::invalidate_account_command_catalog(
            &mut self.slash_commands,
            &host_key,
            kind,
        );
        self.plan_usage.remove(&usage_key);
        self.plan_usage_error.remove(&usage_key);
        self.plan_usage_pending.remove(&usage_key);
        self.plan_usage_unconfigured.remove(&usage_key);
        self.plan_usage_checked_at.remove(&usage_key);
        self.plan_usage_stale.remove(&usage_key);

        let affected_sessions = self
            .state
            .sessions
            .iter()
            .filter(|session| {
                self.hosts.ownership.session(session.id) == host_key
                    && session.provider == kind
                    && session.account_id.as_deref() == Some(account_id.as_str())
                    && !session.is_busy()
            })
            .map(|session| session.id)
            .collect::<Vec<_>>();
        for session_id in affected_sessions {
            if let Some(session) = self.state.session_mut(session_id) {
                session.switch_agent(kind, None);
            }
            self.reset_session_runtime(session_id);
        }

        if local {
            self.save();
        }
        self.invalidate_composer_sources(cx);
        self.invalidate_skills_catalog_for_host(&host_key, cx);
        if (local && kind.supports_model_discovery() || kind == ProviderKind::Antigravity)
            && host_key == self.selected_host_key()
        {
            self.refresh_provider_model_discovery(kind);
        }
        self.maybe_refresh_plan_usage(cx);
        cx.notify();
    }

    fn mutate_remote_provider_accounts(
        &mut self,
        host_key: &waku_client::hosts::HostKey,
        mutate: impl FnOnce(&mut Vec<waku_client::ProviderAccount>),
    ) -> bool {
        let Some(host) = self.hosts.get(host_key) else {
            return false;
        };
        let mut settings = host.daemon.settings();
        mutate(&mut settings.provider_accounts);
        let name = host.name.clone();
        if let Err(error) = host.daemon.update_settings(settings) {
            self.show_toast(tr!(
                "errors.save_remote_settings",
                name = name.as_str(),
                error = error.to_string()
            ));
            return false;
        }
        self.sync_host_provider_settings(host_key);
        true
    }

    fn toggle_provider_expanded(
        &mut self,
        provider: ProviderKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Commit any pending edit for the previously expanded provider before
        // the input is handed to another row.
        self.apply_provider_path_override(cx);
        self.cancel_provider_account_form(cx);
        if self.expanded_provider_settings == Some(provider) {
            self.expanded_provider_settings = None;
        } else {
            self.expanded_provider_settings = Some(provider);
            let host_key = self.provider_settings_host.clone();
            if host_key != waku_client::hosts::HostKey::Local {
                self.sync_host_provider_settings(&host_key);
            }
            let override_value = self
                .provider_override_for_host(&host_key, provider)
                .cloned()
                .unwrap_or_default();
            self.provider_path_input
                .update(cx, |input, cx| input.set_content(override_value, cx));
            let focus = self.provider_path_input.read(cx).focus();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Commit the binary override edit for the expanded provider against the
    /// page's host: empty means detect from PATH. Local re-detects through the
    /// desktop daemon; a remote host's settings persist on that host and a
    /// forced re-probe picks the new path up.
    pub(super) fn apply_provider_path_override(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.expanded_provider_settings else {
            return;
        };
        let text = self
            .provider_path_input
            .read(cx)
            .content()
            .trim()
            .to_owned();
        let host_key = self.provider_settings_host.clone();
        let current = self
            .provider_override_for_host(&host_key, provider)
            .cloned()
            .unwrap_or_default();
        if text == current {
            return;
        }
        if host_key == waku_client::hosts::HostKey::Local {
            if text.is_empty() {
                self.state.provider_binary_overrides.remove(&provider);
            } else {
                self.state
                    .provider_binary_overrides
                    .insert(provider, text.clone());
            }
            self.save();
            self.refresh_provider_detection(Some(provider));
            self.refresh_composer_sources(cx);
        } else {
            self.apply_host_provider_override(&host_key, provider, &text);
        }
        cx.notify();
    }

    /// Providers switched off here stop offering models to new sessions on
    /// this host; sessions already locked to them keep working. Local and
    /// each remote daemon store the switch separately.
    fn set_provider_enabled(
        &mut self,
        host_key: waku_client::hosts::HostKey,
        provider: ProviderKind,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if host_key == waku_client::hosts::HostKey::Local {
            if enabled {
                self.state
                    .disabled_providers
                    .retain(|kind| *kind != provider);
            } else if !self.state.disabled_providers.contains(&provider) {
                self.state.disabled_providers.push(provider);
            }
        } else if !self.set_remote_provider_enabled(&host_key, provider, enabled) {
            cx.notify();
            return;
        }
        // Turning a provider back on is the moment to look for it. While it
        // stays off, detection and catalog refreshes leave it alone.
        if enabled {
            if host_key == waku_client::hosts::HostKey::Local {
                self.refresh_provider_detection(Some(provider));
            } else {
                self.refresh_host_catalog(host_key.clone(), Some(provider), true);
            }
        }
        if !enabled
            && let Some(fallback) = ProviderKind::ALL
                .into_iter()
                .find(|kind| self.provider_enabled_on(&host_key, *kind))
        {
            // New work on this host must land somewhere usable: move its
            // unstarted drafts off the switched-off provider. The remembered
            // model belongs to the old provider, so it resets with it. The
            // desktop default only moves when this computer's own switch
            // changes — a WSL or SSH host does not rewrite it.
            if host_key == waku_client::hosts::HostKey::Local
                && self.state.last_provider == provider
            {
                self.state.last_provider = fallback;
                self.state.last_account_id = None;
                self.state.last_model = None;
                self.state.last_reasoning_effort = None;
                self.state.last_service_tier = None;
                self.state.last_context_window = None;
            }
            let draft_ids = self
                .state
                .sessions
                .iter()
                .filter(|session| session.provider == provider && !session.has_started())
                .map(|session| session.id)
                .collect::<Vec<_>>();
            let draft_ids = draft_ids
                .into_iter()
                .filter(|id| self.hosts.ownership.session(*id) == host_key)
                .collect::<Vec<_>>();
            for id in draft_ids {
                if let Some(session) = self.state.session_mut(id) {
                    session.provider = fallback;
                    session.account_id = None;
                    session.model = None;
                    session.reasoning_effort = None;
                    session.service_tier = None;
                    session.context_window = None;
                }
            }
        }
        self.save();
        cx.notify();
    }

    fn render_computer_use_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        if self.daemon.is_remote() {
            return div()
                .mt(px(15.0))
                .w_full()
                .px(px(20.0))
                .py(px(16.0))
                .rounded(px(13.0))
                .bg(theme.raised)
                .child(
                    div()
                        .text_size(sp(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(tr!("daemon.external_title")),
                )
                .child(
                    div()
                        .mt(px(5.0))
                        .text_size(sp(12.5))
                        .line_height(sp(18.0))
                        .text_color(theme.text_secondary)
                        .child(tr!("daemon.external_description")),
                )
                .into_any_element();
        }

        let enabled = self.state.computer_use_enabled;
        let permissions = self.computer_permissions.clone();
        let pending = self.computer_permission_request_pending;
        let helper_name = crate::computer_use::helper_display_name();
        let mut allowed_apps = div().flex().flex_col().gap(px(1.0));
        if self.state.computer_use_allowed_apps.is_empty() {
            allowed_apps = allowed_apps.child(
                div()
                    .py(px(12.0))
                    .text_size(sp(12.5))
                    .text_color(theme.text_tertiary)
                    .child(tr!("computer_use.no_always_allowed_apps")),
            );
        } else {
            for (index, grant) in self.state.computer_use_allowed_apps.iter().enumerate() {
                let key = grant.key();
                let click_key = key.clone();
                let key_key = key.clone();
                let is_last = index + 1 == self.state.computer_use_allowed_apps.len();
                let app_icon = self.computer_use_app_icon(&grant.bundle_id, cx);
                allowed_apps = allowed_apps.child(
                    div()
                        .py(px(9.0))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .when(!is_last, |element| {
                            element.border_b_1().border_color(theme.border)
                        })
                        .child(
                            div()
                                .w(px(32.0))
                                .h(px(32.0))
                                .flex_none()
                                .rounded(px(7.0))
                                .when_some(app_icon, |element, app_icon| {
                                    element.child(img(app_icon).size_full().rounded(px(7.0)))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(sp(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child(SharedString::from(grant.app_name.clone())),
                                )
                                .child(
                                    div()
                                        .mt(px(2.0))
                                        .text_size(sp(12.5))
                                        .text_color(theme.text_tertiary)
                                        .truncate()
                                        .child(SharedString::from(grant.bundle_id.clone())),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("revoke-computer-app-{key}")))
                                .tab_index(0)
                                .focus_visible(|style| style.border_color(theme.accent))
                                .h(px(25.0))
                                .px(px(9.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.border_strong)
                                .flex()
                                .items_center()
                                .cursor_default()
                                .text_size(sp(12.5))
                                .text_color(theme.text_secondary)
                                .hover(|element| element.bg(theme.overlay).text_color(theme.danger))
                                .child(tr!("common.revoke"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.revoke_computer_app(&click_key, cx);
                                }))
                                .on_key_down(cx.listener(
                                    move |this, event: &KeyDownEvent, _, cx| {
                                        if !event.keystroke.modifiers.modified()
                                            && matches!(
                                                event.keystroke.key.as_str(),
                                                "enter" | "space"
                                            )
                                        {
                                            this.revoke_computer_app(&key_key, cx);
                                            cx.stop_propagation();
                                        }
                                    },
                                )),
                        ),
                );
            }
        }

        div()
            .mt(px(15.0))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .px(px(20.0))
                    .py(px(14.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .flex()
                    .items_center()
                    .gap(px(20.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(sp(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(tr!("computer_use.allow_apps")),
                                    )
                                    .when(self.selected_daemon().is_remote(), |element| {
                                        element.child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(999.0))
                                                .bg(theme.overlay)
                                                .text_size(sp(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.text_secondary)
                                                .child(tr!("daemon.status_local")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .line_height(sp(18.0))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("computer_use.availability")),
                            ),
                    )
                    .child(toggle_switch(
                        "computer-use-enabled",
                        enabled,
                        false,
                        theme,
                        cx,
                        move |this, _, cx| this.set_computer_use_enabled(!enabled, cx),
                    )),
            )
            .when(cfg!(target_os = "macos"), |element| {
                element.child(
                    div()
                        .px(px(20.0))
                        .py(px(14.0))
                        .rounded(px(13.0))
                        .bg(theme.raised)
                        .child(
                            div()
                                .text_size(sp(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("computer_use.macos_access")),
                        )
                        .child(
                            div()
                                .mt(px(4.0))
                                .text_size(sp(12.5))
                                .text_color(theme.text_secondary)
                                .child(SharedString::from(tr!(
                                    "computer_use.helper_access",
                                    helper = helper_name
                                ))),
                        )
                        .child(permission_status_row(
                            tr!("computer_use.screen_recording"),
                            tr!("computer_use.screen_recording_description"),
                            permissions.screen_recording,
                            "screen-recording-settings",
                            theme,
                            cx,
                        ))
                        .child(permission_status_row(
                            tr!("computer_use.accessibility"),
                            tr!("computer_use.accessibility_description"),
                            permissions.accessibility,
                            "accessibility-settings",
                            theme,
                            cx,
                        ))
                        .child(
                            div().mt(px(11.0)).flex().items_center().gap(px(8.0)).child(
                                div()
                                    .id("recheck-computer-permissions")
                                    .tab_index(0)
                                    .focus_visible(|style| style.border_color(theme.accent))
                                    .h(px(28.0))
                                    .px(px(11.0))
                                    .rounded(px(7.0))
                                    .border_1()
                                    .border_color(theme.border_strong)
                                    .text_color(theme.text_secondary)
                                    .flex()
                                    .items_center()
                                    .cursor_default()
                                    .text_size(sp(12.5))
                                    .opacity(if pending { 0.6 } else { 1.0 })
                                    .child(if pending {
                                        tr!("common.checking")
                                    } else {
                                        tr!("common.recheck")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.request_computer_permissions(false, cx);
                                    }))
                                    .on_key_down(cx.listener(
                                        |this, event: &KeyDownEvent, _, cx| {
                                            if !event.keystroke.modifiers.modified()
                                                && matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                )
                                            {
                                                this.request_computer_permissions(false, cx);
                                                cx.stop_propagation();
                                            }
                                        },
                                    )),
                            ),
                        ),
                )
            })
            .when(!cfg!(target_os = "macos"), |element| {
                element.child(
                    div()
                        .px(px(20.0))
                        .py(px(14.0))
                        .rounded(px(13.0))
                        .bg(theme.raised)
                        .child(
                            div()
                                .text_size(sp(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("computer_use.desktop_access")),
                        )
                        .child(
                            div()
                                .mt(px(5.0))
                                .text_size(sp(12.5))
                                .line_height(sp(18.0))
                                .text_color(theme.text_secondary)
                                .child(if cfg!(target_os = "windows") {
                                    tr!("computer_use.windows_access_description")
                                } else {
                                    tr!("computer_use.linux_access_description")
                                }),
                        ),
                )
            })
            .child(
                div()
                    .px(px(20.0))
                    .py(px(14.0))
                    .rounded(px(13.0))
                    .bg(theme.raised)
                    .child(
                        div()
                            .text_size(sp(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(tr!("computer_use.always_allowed_apps")),
                    )
                    .child(
                        div()
                            .mt(px(4.0))
                            .text_size(sp(12.5))
                            .text_color(theme.text_secondary)
                            .child(tr!("computer_use.always_allowed_apps_description")),
                    )
                    .child(allowed_apps),
            )
            .into_any_element()
    }

    fn set_computer_use_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.state.computer_use_enabled = enabled;
        self.save();
        if enabled {
            self.request_computer_permissions(true, cx);
        }
        cx.notify();
    }

    pub(super) fn request_computer_permissions(&mut self, prompt: bool, cx: &mut Context<Self>) {
        if self.daemon.is_remote()
            || !cfg!(target_os = "macos")
            || !crate::computer_use::is_available()
            || self.computer_permission_request_pending
        {
            return;
        }
        self.computer_permission_request_pending = true;
        let tx = self.computer_permission_tx.clone();
        let event_wake = self.event_wake_tx.clone();
        let daemon = self.daemon.client();
        std::thread::Builder::new()
            .name("waku-computer-permission-request".into())
            .spawn(move || {
                let result = match daemon.request(
                    Uuid::nil(),
                    Uuid::nil(),
                    waku_client::Command::ProbeComputerPermissions { prompt },
                ) {
                    Ok(waku_client::ResponsePayload::ComputerPermissions { permissions }) => {
                        Ok(permissions)
                    }
                    Ok(_) => Err("the daemon returned an invalid permission response".into()),
                    Err(error) => Err(error.to_string()),
                };
                if tx.send(result).is_ok() {
                    signal_event_pump(&event_wake);
                }
            })
            .ok();
        cx.notify();
    }

    fn revoke_computer_app(&mut self, key: &str, cx: &mut Context<Self>) {
        self.state
            .computer_use_allowed_apps
            .retain(|grant| grant.key() != key);
        self.save();
        cx.notify();
    }

    fn refresh_providers_for_host(
        &mut self,
        host: waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        if host == waku_client::hosts::HostKey::Local {
            self.refresh_provider_detection(None);
        } else {
            self.refresh_host_catalog(host, None, true);
        }
        cx.notify();
    }

    fn reset_provider_path_override(&mut self, cx: &mut Context<Self>) {
        self.provider_path_input
            .update(cx, |input, cx| input.clear(cx));
        self.apply_provider_path_override(cx);
    }

    fn computer_use_app_icon(
        &self,
        bundle_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<std::sync::Arc<gpui::Image>> {
        if let Some(icon) = self.computer_use_app_icons.borrow().get(bundle_id) {
            return icon.clone();
        }

        let bundle_id = bundle_id.to_owned();
        if self
            .computer_use_app_icon_loads
            .borrow_mut()
            .insert(bundle_id.clone())
        {
            cx.spawn(async move |this, cx| {
                let load_bundle_id = bundle_id.clone();
                let icon =
                    cx.background_executor()
                        .spawn(async move {
                            crate::platform::load_app_icon_for_bundle_id(&load_bundle_id)
                        })
                        .await;
                let _ = this.update(cx, |this, cx| {
                    this.computer_use_app_icon_loads
                        .borrow_mut()
                        .remove(&bundle_id);
                    this.computer_use_app_icons
                        .borrow_mut()
                        .insert(bundle_id, icon);
                    cx.notify();
                });
            })
            .detach();
        }
        None
    }

    fn render_settings_drag_region(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let region = div().id(id);
        // Windows drags from the hit test rather than a mouse-move handler.
        #[cfg(target_os = "windows")]
        let region = region.window_control_area(gpui::WindowControlArea::Drag);

        region
            .h(px(48.0))
            .flex_none()
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    crate::platform::titlebar_double_click(window);
                }
            })
            .on_mouse_down_out(cx.listener(|this, _, _, _| {
                this.header_drag_armed = false;
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.header_drag_armed = true;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.header_drag_armed = false;
                }),
            )
            .on_mouse_move(cx.listener(|this, _, window, _| {
                if this.header_drag_armed {
                    this.header_drag_armed = false;
                    crate::platform::start_window_move(window);
                }
            }))
    }

    fn set_theme_preference(
        &mut self,
        preference: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.theme == preference {
            return;
        }
        self.state.theme = preference;
        crate::theme::apply_theme_preference(preference, window, cx);
        self.save();
        cx.notify();
    }

    fn set_language(
        &mut self,
        language: crate::i18n::AppLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.language == language {
            return;
        }

        self.state.language = language;
        crate::i18n::set_language(language);

        self.view.composer.update(cx, |input, cx| {
            input.set_placeholder(tr!("input.do_anything"), cx)
        });
        self.model_search.update(cx, |input, cx| {
            input.set_placeholder(tr!("input.search_models"), cx)
        });
        self.branch_search.update(cx, |input, cx| {
            input.set_placeholder(tr!("input.search_branches"), cx)
        });
        self.branch_create_input.update(cx, |input, cx| {
            input.set_placeholder(tr!("input.new_branch_name"), cx)
        });
        self.git_graph_search.update(cx, |input, cx| {
            input.set_placeholder(tr!("git_graph.search"), cx)
        });
        self.project_search.update(cx, |input, cx| {
            input.set_placeholder(tr!("input.search_projects"), cx)
        });
        self.settings_search.update(cx, |input, cx| {
            input.set_placeholder(tr!("settings.search"), cx)
        });
        self.skills_search.update(cx, |input, cx| {
            input.set_placeholder(tr!("skills.search"), cx)
        });
        self.provider_path_input.update(cx, |input, cx| {
            input.set_placeholder(tr!("input.detected_automatically"), cx)
        });
        self.account_label_input.update(cx, |input, cx| {
            input.set_placeholder(tr!("providers.account_name_placeholder"), cx)
        });
        let account_example_dir = self
            .account_form_mode
            .as_ref()
            .map(|mode| default_account_example_dir(mode.provider()))
            .unwrap_or("~/.claude-work");
        self.account_dir_input.update(cx, |input, cx| {
            input.set_placeholder(
                tr!(
                    "providers.account_config_dir_placeholder",
                    path = account_example_dir
                ),
                cx,
            )
        });
        self.usage_project_filter.update(cx, |input, cx| {
            input.set_placeholder(tr!("input.filter_projects"), cx)
        });
        self.refresh_command_palette_localized_text(cx);
        self.refresh_file_search_localized_text(cx);
        self.refresh_transcript_search_localized_text(cx);
        self.refresh_connections_localized_text(cx);
        for browser in self.right_panel_browsers.values() {
            browser.update(cx, |browser, cx| browser.refresh_localized_text(cx));
        }
        for terminal in self
            .right_panel_terminal_groups
            .values()
            .flat_map(SplitGroup::panes)
        {
            terminal.update(cx, |terminal, cx| terminal.refresh_localized_text(cx));
        }
        for terminal in self
            .bottom_panel_terminal_groups
            .iter()
            .flat_map(|group| group.panes())
            .chain(
                self.bottom_panel_workspace_states
                    .values()
                    .flat_map(|state| state.groups.iter().flat_map(|group| group.panes())),
            )
        {
            terminal.update(cx, |terminal, cx| terminal.refresh_localized_text(cx));
        }
        for probe in &mut self.probes {
            probe.models = crate::model_catalog::fallback_models(probe.provider);
        }
        self.refresh_provider_detection(None);
        self.invalidate_composer_sources(cx);

        let updater_available = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|updater| updater.0.as_ref())
            .is_some();
        crate::set_app_menus(cx, updater_available);
        self.save();
        window.refresh();
        cx.notify();
    }
}

/// Sizes offered by the font-size dropdowns. A hand-edited `app.json` may
/// hold values outside this list; they render as-is and simply select
/// nothing here.
const FONT_SIZES: [f32; 8] = [11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 18.0, 20.0];

fn font_size_label(size: f32) -> String {
    if size.fract() == 0.0 {
        format!("{size:.0} px")
    } else {
        format!("{size} px")
    }
}

/// "Checked …" caption for the Providers page. Recomputed whenever the page
/// redraws; precision beyond the minute is noise here.
fn detection_checked_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 90 {
        tr!("providers.checked_just_now")
    } else if seconds < 3600 {
        tr!("providers.checked_minutes_ago", count = seconds / 60)
    } else {
        tr!("providers.checked_hours_ago", count = seconds / 3600)
    }
}

/// Keep the full binary path, abbreviating only the user's home directory.
fn abbreviate_home_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(relative) if relative.as_os_str().is_empty() => "~".to_owned(),
        Some(relative) => format!("~/{}", relative.display()),
        None => path.display().to_string(),
    }
}

fn default_account_example_dir(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Antigravity => "~/.gemini/antigravity-work",
        ProviderKind::Claude => "~/.claude-work",
        ProviderKind::Codex => "~/.codex-work",
        _ => "~/.config-work",
    }
}

fn default_account_tilde_dir(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Antigravity => "~/.gemini/antigravity-cli",
        ProviderKind::Claude => "~/.claude",
        ProviderKind::Codex => "~/.codex",
        _ => "~",
    }
}

fn default_provider_config_dir(kind: ProviderKind, home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    match kind {
        ProviderKind::Antigravity => Some(home.join(".gemini").join("antigravity-cli")),
        ProviderKind::Claude => Some(home.join(".claude")),
        ProviderKind::Codex => Some(home.join(".codex")),
        _ => None,
    }
}

fn next_host_tab_index(current: usize, count: usize, key: &str) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let last = count - 1;
    let current = current.min(last);
    match key {
        "left" => Some(current.saturating_sub(1)),
        "right" => Some((current + 1).min(last)),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

fn quote_posix_shell_arg(value: &str) -> String {
    // Preserve leading `~/` tilde expansion for remote POSIX paths while
    // single-quoting the remainder so spaces and shell metacharacters
    // (`'`, `"`, `$`, `;`, etc.) stay strictly literal.
    if value == "~" {
        return "~".to_owned();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        if rest.is_empty() {
            return "~/".to_owned();
        }
        return format!("~/'{}'", rest.replace('\'', "'\\''"));
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn quote_powershell_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn format_account_login_command(
    kind: ProviderKind,
    config_dir: &str,
    windows_shell: bool,
) -> String {
    let trimmed = config_dir.trim();
    let quoted = if windows_shell {
        quote_powershell_arg(trimmed)
    } else {
        quote_posix_shell_arg(trimmed)
    };
    match (kind, windows_shell) {
        (ProviderKind::Antigravity, _) => {
            format!("agy acp --gemini-dir {quoted} --app-data-dir . --login")
        }
        (ProviderKind::Claude, true) => {
            format!("$env:CLAUDE_CONFIG_DIR={quoted}; claude auth login")
        }
        (ProviderKind::Claude, false) => format!("CLAUDE_CONFIG_DIR={quoted} claude auth login"),
        (ProviderKind::Codex, true) => format!("$env:CODEX_HOME={quoted}; codex login"),
        (ProviderKind::Codex, false) => format!("CODEX_HOME={quoted} codex login"),
        _ => String::new(),
    }
}

fn default_account_hint_path(kind: ProviderKind, home: Option<&Path>, local: bool) -> String {
    if local {
        default_provider_config_dir(kind, home)
            .map(|path| abbreviate_home_path(&path, home))
            .unwrap_or_else(|| default_account_tilde_dir(kind).to_owned())
    } else {
        default_account_tilde_dir(kind).to_owned()
    }
}

fn expand_account_config_dir(raw: &str, home: Option<&Path>, local: bool) -> PathBuf {
    let trimmed = raw.trim();
    if local && let Some(home) = home {
        if trimmed == "~" {
            return home.to_path_buf();
        }
        if let Some(rest) = trimmed
            .strip_prefix("~/")
            .or_else(|| trimmed.strip_prefix("~\\"))
        {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn account_config_dir_key(path: &Path, local: bool) -> String {
    let raw = path.to_string_lossy();
    normalized_config_dir_key(
        path,
        (local && cfg!(windows)) || waku_protocol::lexical_path::is_windows_absolute(&raw),
    )
}

fn normalized_config_dir_key(path: &Path, case_insensitive: bool) -> String {
    let mut text = path.to_string_lossy().replace('\\', "/");
    while text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    if case_insensitive {
        text.make_ascii_lowercase();
    }
    text
}

fn permission_status_row(
    name: String,
    description: String,
    granted: bool,
    id: &'static str,
    theme: Theme,
    cx: &mut Context<Waku>,
) -> Div {
    let status = if granted {
        div()
            .id(id)
            .h(px(25.0))
            .px(px(4.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.success)
            .child(icon("icons/check.svg", 12.0, theme.success))
            .child(tr!("computer_use.access_granted"))
    } else {
        div()
            .id(id)
            .tab_index(0)
            .focus_visible(|style| style.border_color(theme.accent))
            .h(px(25.0))
            .px(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_secondary)
            .hover(|element| element.bg(theme.overlay).text_color(theme.text))
            .child(tr!("computer_use.grant_access"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.request_computer_permissions(true, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.request_computer_permissions(true, cx);
                    cx.stop_propagation();
                }
            }))
    };

    div()
        .mt(px(10.0))
        .pt(px(10.0))
        .border_t_1()
        .border_color(theme.border)
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(sp(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(name),
                )
                .child(
                    div()
                        .mt(px(2.0))
                        .text_size(sp(12.5))
                        .text_color(theme.text_tertiary)
                        .child(description),
                ),
        )
        .child(status)
}

#[cfg(test)]
mod tests {
    use super::{
        ProviderKind, abbreviate_home_path, default_account_example_dir, default_account_tilde_dir,
        default_provider_config_dir, format_account_login_command, next_host_tab_index,
        normalized_config_dir_key,
    };
    use std::path::Path;

    #[test]
    fn provider_paths_abbreviate_only_the_home_prefix() {
        let home = Path::new("/Users/example");

        assert_eq!(
            abbreviate_home_path(Path::new("/Users/example/.local/bin/amp"), Some(home)),
            "~/.local/bin/amp"
        );
        assert_eq!(
            abbreviate_home_path(Path::new("/opt/homebrew/bin/codex"), Some(home)),
            "/opt/homebrew/bin/codex"
        );
    }

    #[test]
    fn config_dir_keys_preserve_posix_case_when_case_sensitive() {
        assert_eq!(
            normalized_config_dir_key(Path::new("/home/Alice/.claude-Work/"), false),
            "/home/Alice/.claude-Work"
        );
        assert_eq!(
            normalized_config_dir_key(Path::new(r"C:\Users\Alice\.claude-Work\"), true),
            "c:/users/alice/.claude-work"
        );
    }

    #[test]
    fn account_login_commands_use_powershell_only_for_windows_shells() {
        assert_eq!(
            format_account_login_command(
                ProviderKind::Claude,
                r"C:\Users\My Name\.claude-alt",
                true
            ),
            r"$env:CLAUDE_CONFIG_DIR='C:\Users\My Name\.claude-alt'; claude auth login"
        );
        assert_eq!(
            format_account_login_command(ProviderKind::Codex, "~/.codex-work", true),
            "$env:CODEX_HOME='~/.codex-work'; codex login"
        );
        assert_eq!(
            format_account_login_command(ProviderKind::Claude, "/home/alice/.claude work", false),
            "CLAUDE_CONFIG_DIR='/home/alice/.claude work' claude auth login"
        );
        assert_eq!(
            format_account_login_command(ProviderKind::Codex, "~/.codex-work", false),
            "CODEX_HOME=~/'.codex-work' codex login"
        );
    }

    #[test]
    fn account_login_commands_escape_shell_metacharacters() {
        assert_eq!(
            format_account_login_command(
                ProviderKind::Claude,
                r#"/home/o'brien/"$USER";id dir"#,
                false
            ),
            r#"CLAUDE_CONFIG_DIR='/home/o'\''brien/"$USER";id dir' claude auth login"#
        );
        assert_eq!(
            format_account_login_command(
                ProviderKind::Codex,
                r#"~/o'brien/"$HOME";rm -rf /"#,
                false
            ),
            r#"CODEX_HOME=~/'o'\''brien/"$HOME";rm -rf /' codex login"#
        );
        assert_eq!(
            format_account_login_command(
                ProviderKind::Claude,
                r#"C:\Users\O'Brien\"$env:PATH";calc"#,
                true
            ),
            r#"$env:CLAUDE_CONFIG_DIR='C:\Users\O''Brien\"$env:PATH";calc'; claude auth login"#
        );
        assert_eq!(
            format_account_login_command(
                ProviderKind::Codex,
                r#"C:\Users\My 'Work'\$dir;echo hi"#,
                true
            ),
            r#"$env:CODEX_HOME='C:\Users\My ''Work''\$dir;echo hi'; codex login"#
        );
    }

    #[test]
    fn antigravity_account_defaults_and_login_commands_match_cli_layout() {
        let home = Path::new("/Users/example");
        assert_eq!(
            default_account_example_dir(ProviderKind::Antigravity),
            "~/.gemini/antigravity-work"
        );
        assert_eq!(
            default_account_tilde_dir(ProviderKind::Antigravity),
            "~/.gemini/antigravity-cli"
        );
        assert_eq!(
            default_provider_config_dir(ProviderKind::Antigravity, Some(home)),
            Some(home.join(".gemini").join("antigravity-cli"))
        );
        assert_eq!(
            default_provider_config_dir(ProviderKind::Antigravity, None),
            None
        );

        assert_eq!(
            format_account_login_command(
                ProviderKind::Antigravity,
                "~/.gemini/antigravity-work",
                false
            ),
            "agy acp --gemini-dir ~/'.gemini/antigravity-work' --app-data-dir . --login"
        );
        assert_eq!(
            format_account_login_command(
                ProviderKind::Antigravity,
                "/home/alice/.gemini/agy work",
                false
            ),
            "agy acp --gemini-dir '/home/alice/.gemini/agy work' --app-data-dir . --login"
        );
        assert_eq!(
            format_account_login_command(
                ProviderKind::Antigravity,
                r"C:\Users\My Name\.gemini\agy-work",
                true
            ),
            r"agy acp --gemini-dir 'C:\Users\My Name\.gemini\agy-work' --app-data-dir . --login"
        );
        assert_eq!(
            format_account_login_command(
                ProviderKind::Antigravity,
                r#"C:\Users\O'Brien\.gemini\agy-work"#,
                true
            ),
            r"agy acp --gemini-dir 'C:\Users\O''Brien\.gemini\agy-work' --app-data-dir . --login"
        );
    }

    #[test]
    fn host_tab_navigation_clamps_on_arrows_and_jumps_on_home_end() {
        assert_eq!(next_host_tab_index(0, 3, "left"), Some(0));
        assert_eq!(next_host_tab_index(0, 3, "right"), Some(1));
        assert_eq!(next_host_tab_index(2, 3, "right"), Some(2));
        assert_eq!(next_host_tab_index(2, 3, "home"), Some(0));
        assert_eq!(next_host_tab_index(0, 3, "end"), Some(2));
        assert_eq!(next_host_tab_index(0, 3, "up"), None);
        assert_eq!(next_host_tab_index(0, 0, "right"), None);
    }

    #[test]
    fn terminal_center_stays_a_preference_until_chat_is_shown() {
        use super::{BottomPanelToggle, bottom_panel_toggle_kind, terminal_primary_active};
        use waku_client::persistence::WorkspaceMode;

        let terminal = WorkspaceMode::TerminalFirst;
        let chat = WorkspaceMode::Chat;

        assert!(terminal_primary_active(terminal, false, true));
        assert!(!terminal_primary_active(terminal, true, true));
        // Projectless or missing projects fall back to chat and the drawer toggle.
        assert!(!terminal_primary_active(terminal, false, false));
        assert!(!terminal_primary_active(chat, false, true));
        assert!(!terminal_primary_active(chat, true, true));

        assert_eq!(
            bottom_panel_toggle_kind(terminal, false, true),
            BottomPanelToggle::ShowChat
        );
        assert_eq!(
            bottom_panel_toggle_kind(terminal, true, true),
            BottomPanelToggle::ShowTerminal
        );
        assert_eq!(
            bottom_panel_toggle_kind(terminal, false, false),
            BottomPanelToggle::Drawer
        );
        assert_eq!(
            bottom_panel_toggle_kind(terminal, true, false),
            BottomPanelToggle::Drawer
        );
        assert_eq!(
            bottom_panel_toggle_kind(chat, false, true),
            BottomPanelToggle::Drawer
        );
    }
}
