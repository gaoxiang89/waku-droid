use super::*;
use crate::ui::ActivationExt as _;
use waku_gateway::PermissionTier;

const SETTINGS_CONTENT_MAX_WIDTH: f32 = 760.0;
const SETTINGS_SIDEBAR_WIDTH: f32 = 228.0;
const SETTINGS_SEARCH_CONTEXT: &str = "SettingsSidebar";
const SETTINGS_SEARCH_PREDICATE: &str = "SettingsSidebar > TextInput";
const FONT_SIZES: [f32; 7] = [12.0, 13.0, 14.0, 15.0, 16.0, 18.0, 20.0];

const SETTINGS_PAGES: [(SettingsPage, &str, &str, &str); 5] = [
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
        SettingsPage::Gateway,
        "settings.gateway",
        "icons/lock.svg",
        "settings.gateway_keywords",
    ),
];

pub fn init(cx: &mut App) {
    use gpui::KeyBinding;
    cx.bind_keys([
        KeyBinding::new("down", SelectNextEntry, Some(SETTINGS_SEARCH_PREDICATE)),
        KeyBinding::new("up", SelectPreviousEntry, Some(SETTINGS_SEARCH_PREDICATE)),
        KeyBinding::new("escape", DismissMenu, Some("Settings")),
        KeyBinding::new("escape", DismissMenu, Some(SETTINGS_SEARCH_PREDICATE)),
    ]);
}

pub(super) fn visible_settings_pages(
    query: &str,
) -> impl Iterator<Item = (SettingsPage, String, &'static str)> + '_ {
    SETTINGS_PAGES
        .into_iter()
        .filter_map(move |(page, label_key, icon, keywords_key)| {
            let label = crate::i18n::translate(label_key);
            let keywords = crate::i18n::translate(keywords_key).to_lowercase();
            (query.is_empty() || keywords.contains(query) || label.to_lowercase().contains(query))
                .then_some((page, label, icon))
        })
}

fn font_size_label(size: f32) -> String {
    format!("{size:.0} px")
}

fn setting_card(theme: &Theme) -> Div {
    div()
        .mt(px(15.0))
        .w_full()
        .rounded(px(13.0))
        .bg(theme.raised)
}

fn setting_row(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    control: AnyElement,
    theme: &Theme,
) -> Div {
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
                        .child(title.into()),
                )
                .child(
                    div()
                        .mt(px(5.0))
                        .text_size(sp(12.5))
                        .line_height(sp(18.0))
                        .text_color(theme.text_secondary)
                        .child(description.into()),
                ),
        )
        .child(control)
}

impl Waku {
    pub(super) fn open_settings_action(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_settings(SettingsPage::General, window, cx);
    }

    pub(super) fn show_settings(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_search.update(cx, |input, cx| input.clear(cx));
        self.open_settings_page(page, cx);
        window.focus(&self.settings_focus, cx);
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_page = None;
        self.save();
        window.focus(&self.primary_workspace_focus(cx), cx);
        cx.notify();
    }

    fn cycle_settings_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let query = self
            .settings_search
            .read(cx)
            .content()
            .trim()
            .to_lowercase();
        let pages: Vec<_> = visible_settings_pages(&query)
            .map(|(page, ..)| page)
            .collect();
        if pages.is_empty() {
            return;
        }
        let current = pages
            .iter()
            .position(|&page| Some(page) == self.settings_page);
        let next = if forward {
            current.map_or(0, |index| (index + 1) % pages.len())
        } else {
            (current.unwrap_or(0) + pages.len() - 1) % pages.len()
        };
        self.open_settings_page(pages[next], cx);
    }

    pub(super) fn open_settings_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.settings_page = Some(page);
        self.settings_scroll.set_offset(gpui::Point::default());
        self.automatic_updates_enabled = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|updater| updater.0.as_ref())
            .is_some_and(|updater| updater.automatically_checks_for_updates());
        cx.notify();
    }

    pub(super) fn render_settings(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        div()
            .key_context("Waku Settings")
            .on_action(
                cx.listener(|this, _: &DismissMenu, window, cx| this.close_settings(window, cx)),
            )
            .track_focus(&self.settings_focus)
            .on_action(cx.listener(|this, _: &CloseWindow, window, _| this.close_window(window)))
            .on_action(cx.listener(Self::new_project_action))
            .on_action(cx.listener(Self::open_settings_action))
            .on_action(cx.listener(Self::toggle_sidebar_action))
            .on_action(cx.listener(Self::toggle_command_palette_action))
            .on_action(cx.listener(Self::toggle_fps_counter_action))
            .size_full()
            .flex()
            .bg(theme.canvas)
            .text_color(theme.text)
            .font_family(".SystemUIFont")
            .child(self.render_settings_sidebar(window, cx))
            .child(self.render_settings_content(window, cx))
            .into_any_element()
    }

    fn close_window(&mut self, window: &mut Window) {
        crate::platform::hide_window(window);
    }

    fn render_settings_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let current_page = self.settings_page.unwrap_or(SettingsPage::General);
        let query = self
            .settings_search
            .read(cx)
            .content()
            .trim()
            .to_lowercase();
        let mut navigation = div().flex().flex_col().gap(px(3.0));
        for (page, label, icon_path) in visible_settings_pages(&query) {
            let selected = current_page == page;
            let tab_focus = self.transcript_control_focus(format!("settings-tab-{label}"), cx);
            navigation = navigation.child(
                div()
                    .id(SharedString::from(format!("settings-tab-{label}")))
                    .track_focus(&tab_focus)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .h(px(36.0))
                    .px(px(11.0))
                    .rounded(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .cursor_default()
                    .text_size(sp(13.0))
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if selected {
                        theme.text
                    } else {
                        theme.text_secondary
                    })
                    .when(selected, |element| element.bg(theme.overlay_strong))
                    .when(!selected, |element| {
                        element.hover(|element| element.bg(theme.overlay))
                    })
                    .child(icon(icon_path, 15.0, theme.text_tertiary))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_settings_page(page, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.open_settings_page(page, cx);
                            cx.stop_propagation();
                        }
                    })),
            );
        }
        div()
            .w(px(SETTINGS_SIDEBAR_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                div()
                    .flex_none()
                    .h(px(WINDOW_HEADER_HEIGHT))
                    .px(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .children(self.render_client_window_controls(
                        super::window_chrome::WindowControlSide::Left,
                        window,
                        cx,
                    ))
                    .child({
                        let close_focus = self.transcript_control_focus("settings-close", cx);
                        div()
                            .id("settings-close")
                            .track_focus(&close_focus)
                            .tab_index(0)
                            .focus_visible(|style| style.border_1().border_color(theme.accent))
                            .h(px(28.0))
                            .px(px(9.0))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_default()
                            .text_size(sp(12.5))
                            .text_color(theme.text_secondary)
                            .hover(|element| element.bg(theme.overlay))
                            .child(icon("icons/arrow-left.svg", 13.0, theme.text_tertiary))
                            .child(tr!("settings.back"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_settings(window, cx);
                            }))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                    this.close_settings(window, cx);
                                    cx.stop_propagation();
                                }
                            }))
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(12.0))
                    .pt(px(8.0))
                    .pb(px(6.0))
                    .child(
                        div()
                            // TextInput supplies its own child context. The ">" predicate
                            // belongs only in KeyBinding; GPUI cannot parse it as a context.
                            .key_context(SETTINGS_SEARCH_CONTEXT)
                            .on_action(cx.listener(|this, _: &SelectNextEntry, _, cx| {
                                this.cycle_settings_page(true, cx)
                            }))
                            .on_action(cx.listener(|this, _: &SelectPreviousEntry, _, cx| {
                                this.cycle_settings_page(false, cx)
                            }))
                            .h(px(34.0))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme.overlay)
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon("icons/search.svg", 14.0, theme.text_tertiary))
                            .child(div().flex_1().min_w_0().child(TextField::new(
                                "settings-search-field",
                                self.settings_search.clone(),
                            ))),
                    ),
            )
            .child(
                div()
                    .id("settings-navigation-scroll")
                    .flex_1()
                    .min_h_0()
                    .px(px(12.0))
                    .py(px(6.0))
                    .overflow_y_scroll()
                    .child(navigation),
            )
    }

    fn render_settings_content(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let current_page = self.settings_page.unwrap_or(SettingsPage::General);
        let title = match current_page {
            SettingsPage::General => tr!("settings.general"),
            SettingsPage::Appearance => tr!("settings.appearance"),
            SettingsPage::Daemon => tr!("settings.daemon"),
            SettingsPage::Connections => tr!("settings.connections"),
            SettingsPage::Gateway => tr!("settings.gateway"),
        };
        let body = match current_page {
            SettingsPage::General => self.render_general_settings(cx),
            SettingsPage::Appearance => self.render_appearance_settings(cx),
            SettingsPage::Daemon => self.render_daemon_settings(cx),
            SettingsPage::Connections => self.render_connections_settings(cx),
            SettingsPage::Gateway => self.render_gateway_settings(cx),
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .relative()
            .child(
                div()
                    .flex_none()
                    .h(px(WINDOW_HEADER_HEIGHT))
                    .px(px(28.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(sp(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(title),
                    )
                    .children(self.render_client_window_controls(
                        super::window_chrome::WindowControlSide::Right,
                        window,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.settings_scroll)
                    .child(
                        div()
                            .max_w(px(SETTINGS_CONTENT_MAX_WIDTH))
                            .mx_auto()
                            .w_full()
                            .px(px(28.0))
                            .pb(px(48.0))
                            .child(body),
                    ),
            )
    }

    fn render_general_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let updater_available = self.updater_available;
        let mut column = div();
        column = column.child(
            setting_card(&theme).child(setting_row(
                tr!("settings.render_math"),
                tr!("settings.render_math_description"),
                toggle_switch(
                    "render-math-toggle",
                    self.state.render_math,
                    false,
                    theme,
                    cx,
                    {
                        let enabled = self.state.render_math;
                        move |this, _, cx| this.set_render_math(!enabled, cx)
                    },
                )
                .into_any_element(),
                &theme,
            )),
        );
        column = column.child(
            setting_card(&theme).child(setting_row(
                tr!("settings.terminal_copy_on_select"),
                tr!("settings.terminal_copy_on_select_description"),
                toggle_switch(
                    "terminal-copy-on-select-toggle",
                    self.state.terminal_copy_on_select,
                    false,
                    theme,
                    cx,
                    {
                        let enabled = self.state.terminal_copy_on_select;
                        move |this, _, cx| this.set_terminal_copy_on_select(!enabled, cx)
                    },
                )
                .into_any_element(),
                &theme,
            )),
        );
        if updater_available {
            let enabled = self.automatic_updates_enabled;
            let mut control = div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(toggle_switch(
                    "automatic-updates-toggle",
                    enabled,
                    false,
                    theme,
                    cx,
                    move |this, _, cx| this.set_automatic_updates_enabled(!enabled, cx),
                ));
            if self.updater_status == crate::updater::UpdateStatus::Available {
                control = control.child(
                    div()
                        .id("install-update-settings-button")
                        .tab_index(0)
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_default()
                        .bg(theme.gauge)
                        .text_size(sp(12.5))
                        .text_color(theme.raised)
                        .hover(|element| element.opacity(0.92))
                        .child(tr!("updater.update"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(updater) = this
                                .updater_available
                                .then(|| {
                                    cx.try_global::<crate::updater::UpdaterState>()
                                        .and_then(|state| state.0.as_ref())
                                        .map(|updater| updater.install_available_update())
                                })
                                .flatten()
                            {
                                let _ = updater;
                            }
                            cx.notify();
                        })),
                );
            }
            column = column.child(setting_card(&theme).child(setting_row(
                tr!("settings.automatic_updates"),
                tr!("settings.automatic_updates_description"),
                control.into_any_element(),
                &theme,
            )));
        }
        column = column.child(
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
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(sp(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("settings.about")),
                        )
                        .child(
                            div()
                                .text_size(sp(13.0))
                                .text_color(theme.text_secondary)
                                .child(format!(
                                    "{} {}",
                                    crate::identity::APP_NAME,
                                    env!("CARGO_PKG_VERSION")
                                )),
                        ),
                )
                .child(
                    div()
                        .mt(px(6.0))
                        .text_size(sp(12.0))
                        .text_color(theme.text_secondary)
                        .child(tr!("settings.about_provenance")),
                ),
        );
        column.into_any_element()
    }

    fn render_appearance_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let selected_theme = self.state.theme;
        let selected_language = self.state.language;
        let selected_ui_font_size = self.state.ui_font_size;
        let selected_code_font_size = self.state.code_font_size;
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
        let weak = cx.entity().downgrade();
        let ui_font_handle = self.menu_handle("ui-font-size-selector", cx);
        let ui_font_selector = dropdown_menu(
            MenuChip::new("ui-font-size-selector")
                .label(font_size_label(selected_ui_font_size))
                .outlined()
                .selected(ui_font_handle.is_open())
                .w(px(116.0))
                .justify_between(),
            "ui-font-size-selector-menu",
            &ui_font_handle,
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
        let weak = cx.entity().downgrade();
        let code_font_handle = self.menu_handle("code-font-size-selector", cx);
        let code_font_selector = dropdown_menu(
            MenuChip::new("code-font-size-selector")
                .label(font_size_label(selected_code_font_size))
                .outlined()
                .selected(code_font_handle.is_open())
                .w(px(116.0))
                .justify_between(),
            "code-font-size-selector-menu",
            &code_font_handle,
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
        div()
            .mt(px(15.0))
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(13.0))
            .overflow_hidden()
            .bg(theme.raised)
            .child(setting_row(
                tr!("settings.theme"),
                tr!("settings.theme_description"),
                theme_selector,
                &theme,
            ))
            .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
            .child(setting_row(
                tr!("language.title"),
                tr!("language.description"),
                language_selector,
                &theme,
            ))
            .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
            .child(setting_row(
                tr!("settings.ui_font_size"),
                tr!("settings.ui_font_size_description"),
                ui_font_selector,
                &theme,
            ))
            .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
            .child(setting_row(
                tr!("settings.code_font_size"),
                tr!("settings.code_font_size_description"),
                code_font_selector,
                &theme,
            ))
            .into_any_element()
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
            .when(!apply_disabled, |element| {
                element
                    .tab_index(0)
                    .hover(|element| element.bg(theme.overlay))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_daemon_exposure_fields(cx);
                    }))
            })
            .child(if pending {
                tr!("daemon.restarting")
            } else {
                tr!("daemon.apply")
            });
        let token_revealed = self.daemon_token_revealed;
        let shown_token = if token_revealed {
            token.clone()
        } else {
            "•".repeat(token.len().min(32))
        };
        let copy_url = websocket_url.clone();
        let copy_token = token.clone();
        div()
            .mt(px(15.0))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                setting_card(&theme)
                    .child(setting_row(
                        tr!("daemon.expose_title"),
                        tr!("daemon.expose_description"),
                        exposure_toggle.into_any_element(),
                        &theme,
                    ))
                    .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
                    .child(
                        div()
                            .px(px(20.0))
                            .py(px(12.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_secondary)
                                    .child(tr!("daemon.port")),
                            )
                            .child(
                                div()
                                    .h(px(34.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(theme.surface)
                                    .border_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .items_center()
                                    .child(self.daemon_port_input.clone()),
                            )
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_secondary)
                                    .child(tr!("daemon.allowed_origins")),
                            )
                            .child(
                                div()
                                    .h(px(34.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(theme.surface)
                                    .border_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .items_center()
                                    .child(self.daemon_origins_input.clone()),
                            )
                            .child(div().flex().justify_end().child(apply_button)),
                    ),
            )
            .child(
                setting_card(&theme).child(
                    div()
                        .px(px(20.0))
                        .py(px(14.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(sp(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("daemon.credentials_title")),
                        )
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .text_color(theme.text_secondary)
                                .child(tr!("daemon.credentials_description")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(30.0))
                                        .px(px(9.0))
                                        .rounded(px(7.0))
                                        .bg(theme.surface)
                                        .border_1()
                                        .border_color(theme.border)
                                        .flex()
                                        .items_center()
                                        .text_size(sp(12.0))
                                        .child(SharedString::from(websocket_url.clone())),
                                )
                                .child(
                                    div()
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
                                        .hover(|element| element.bg(theme.overlay))
                                        .child(icon("icons/copy.svg", 11.0, theme.text_tertiary))
                                        .child(tr!("common.copy"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                copy_url.clone(),
                                            ));
                                            this.show_control_copied("daemon-url", cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(30.0))
                                        .px(px(9.0))
                                        .rounded(px(7.0))
                                        .bg(theme.surface)
                                        .border_1()
                                        .border_color(theme.border)
                                        .flex()
                                        .items_center()
                                        .text_size(sp(12.0))
                                        .truncate()
                                        .child(SharedString::from(shown_token)),
                                )
                                .child(
                                    div()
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
                                        .hover(|element| element.bg(theme.overlay))
                                        .child(icon(
                                            if token_revealed {
                                                "icons/eye-off.svg"
                                            } else {
                                                "icons/eye.svg"
                                            },
                                            12.0,
                                            theme.text_tertiary,
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.daemon_token_revealed =
                                                !this.daemon_token_revealed;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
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
                                        .hover(|element| element.bg(theme.overlay))
                                        .child(icon("icons/copy.svg", 11.0, theme.text_tertiary))
                                        .child(tr!("common.copy"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                copy_token.clone(),
                                            ));
                                            this.show_control_copied("daemon-token", cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_size(sp(12.0))
                                .line_height(sp(17.0))
                                .text_color(theme.warning)
                                .child(tr!("daemon.security_warning")),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_gateway_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let running = self.gateway.handle.is_some();
        let enabled = running || self.gateway.config.enabled;
        let pending = self.gateway.pending;
        let fields_dirty = self.gateway_fields_dirty(cx);
        let status = self.gateway.cached_status.as_ref();
        let gateway_id = status
            .map(|s| s.gateway_id)
            .unwrap_or(self.gateway.config.gateway_id);
        let gateway_id_full = gateway_id.to_string();
        let gateway_id_short = gateway_id_full.chars().take(8).collect::<String>();
        let listen_label = status
            .and_then(|s| s.listen_addr)
            .map(|addr| addr.to_string())
            .unwrap_or_else(|| format!("127.0.0.1:{}", self.gateway.config.port));
        let active_connections = status.map(|s| s.active_connections).unwrap_or(0);
        let prevent_sleep = self.gateway.config.prevent_sleep;

        let enable_toggle = toggle_switch(
            "gateway-enabled-toggle",
            enabled,
            pending,
            theme,
            cx,
            move |this, _, cx| this.set_gateway_enabled(!enabled, cx),
        );

        let sleep_toggle = toggle_switch(
            "gateway-prevent-sleep-toggle",
            prevent_sleep,
            pending,
            theme,
            cx,
            move |this, _, cx| this.set_gateway_prevent_sleep(!prevent_sleep, cx),
        );

        let apply_disabled = pending || !fields_dirty;
        let apply_focus = self.transcript_control_focus("gateway-apply-settings", cx);
        let apply_button = div()
            .id("gateway-apply-settings")
            .track_focus(&apply_focus)
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .h(px(29.0))
            .px(px(12.0))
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
            .when(!apply_disabled, |element| {
                element
                    .hover(|element| element.bg(theme.overlay))
                    .on_activation(cx, |this, _, cx| {
                        this.apply_gateway_settings(cx);
                    })
            })
            .child(if pending {
                tr!("gateway.applying")
            } else {
                tr!("daemon.apply")
            });

        let copy_gateway_id = gateway_id_full.clone();
        let gateway_id_copied = self.copied_control_feedback.contains_key("gateway-id");
        let copy_id_focus = self.transcript_control_focus("gateway-copy-id", cx);
        let status_badge_color = if running {
            theme.accent
        } else {
            theme.text_tertiary
        };
        let status_text = if pending {
            tr!("gateway.status_updating")
        } else if running {
            tr!(
                "gateway.status_running",
                addr = listen_label.as_str(),
                count = active_connections
            )
        } else {
            tr!("gateway.status_stopped")
        };

        let status_strip = div()
            .px(px(20.0))
            .pb(px(12.0))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(999.0))
                    .bg(theme.surface)
                    .border_1()
                    .border_color(theme.border)
                    .child(div().size(px(7.0)).rounded_full().bg(status_badge_color))
                    .child(
                        div()
                            .text_size(sp(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(status_text),
                    ),
            )
            .child(
                div()
                    .id("gateway-copy-id")
                    .track_focus(&copy_id_focus)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(theme.surface)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .cursor_default()
                    .text_size(sp(11.5))
                    .text_color(theme.text_secondary)
                    .hover(|element| element.bg(theme.overlay))
                    .child(SharedString::from(format!("ID {gateway_id_short}…")))
                    .child(icon(
                        if gateway_id_copied {
                            "icons/check.svg"
                        } else {
                            "icons/copy.svg"
                        },
                        11.0,
                        theme.text_tertiary,
                    ))
                    .on_activation(cx, move |this, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                            copy_gateway_id.clone(),
                        ));
                        this.show_control_copied("gateway-id", cx);
                    }),
            );

        let error_banner = self.gateway.last_error.as_ref().map(|err| {
            div()
                .mx(px(20.0))
                .mb(px(12.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.danger)
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon("icons/alert.svg", 13.0, theme.danger))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(sp(12.0))
                        .text_color(theme.danger)
                        .child(SharedString::from(err.clone())),
                )
        });

        let selected_tier = self.gateway.pairing_tier;
        let tier_readonly_focus = self.transcript_control_focus("gateway-tier-readonly", cx);
        let tier_full_focus = self.transcript_control_focus("gateway-tier-full", cx);
        let tier_selector = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id("gateway-tier-readonly")
                    .track_focus(&tier_readonly_focus)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .h(px(30.0))
                    .px(px(12.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if selected_tier == PermissionTier::ReadOnly {
                        theme.accent
                    } else {
                        theme.border_strong
                    })
                    .bg(if selected_tier == PermissionTier::ReadOnly {
                        theme.overlay_strong
                    } else {
                        theme.surface
                    })
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_default()
                    .text_size(sp(12.5))
                    .font_weight(if selected_tier == PermissionTier::ReadOnly {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(theme.text)
                    .hover(|element| element.bg(theme.overlay))
                    .child(icon("icons/eye.svg", 12.0, theme.text_secondary))
                    .child(tr!("gateway.tier_read_only"))
                    .on_activation(cx, |this, _, cx| {
                        this.set_gateway_pairing_tier(PermissionTier::ReadOnly, cx);
                    }),
            )
            .child(
                div()
                    .id("gateway-tier-full")
                    .track_focus(&tier_full_focus)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .h(px(30.0))
                    .px(px(12.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if selected_tier == PermissionTier::Full {
                        theme.warning
                    } else {
                        theme.border_strong
                    })
                    .bg(if selected_tier == PermissionTier::Full {
                        theme.overlay_strong
                    } else {
                        theme.surface
                    })
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_default()
                    .text_size(sp(12.5))
                    .font_weight(if selected_tier == PermissionTier::Full {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(theme.text)
                    .hover(|element| element.bg(theme.overlay))
                    .child(icon("icons/terminal.svg", 12.0, theme.warning))
                    .child(tr!("gateway.tier_full"))
                    .on_activation(cx, |this, _, cx| {
                        this.set_gateway_pairing_tier(PermissionTier::Full, cx);
                    }),
            );

        let full_shell_warning = (selected_tier == PermissionTier::Full).then(|| {
            div()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.warning)
                .flex()
                .items_start()
                .gap(px(8.0))
                .child(
                    div()
                        .pt(px(2.0))
                        .child(icon("icons/alert.svg", 13.0, theme.warning)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(sp(12.0))
                        .line_height(sp(17.0))
                        .text_color(theme.warning)
                        .child(tr!("gateway.full_shell_warning")),
                )
        });

        let pairing_active = self.gateway.active_pairing.is_some();
        let pair_button_focus = self.transcript_control_focus("gateway-pair-toggle-btn", cx);
        let pair_button_disabled = !running || pending;
        let pair_action_button = div()
            .id("gateway-pair-toggle-btn")
            .track_focus(&pair_button_focus)
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .h(px(30.0))
            .px(px(12.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(theme.border_strong)
            .bg(theme.surface)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .cursor_default()
            .text_size(sp(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text)
            .opacity(if pair_button_disabled { 0.55 } else { 1.0 })
            .when(!pair_button_disabled, |element| {
                element
                    .hover(|element| element.bg(theme.overlay))
                    .on_activation(cx, move |this, _, cx| {
                        if pairing_active {
                            this.close_gateway_pairing(cx);
                        } else {
                            this.open_gateway_pairing(cx);
                        }
                    })
            })
            .child(if pairing_active {
                tr!("gateway.close_pairing_window")
            } else {
                tr!("gateway.open_pairing_window")
            });

        let active_pairing_view = self.gateway.active_pairing.as_ref().map(|active| {
            let remaining_secs = (active.info.expires_at - Utc::now().timestamp()).max(0);
            let mins = remaining_secs / 60;
            let secs = remaining_secs % 60;
            let expiry_text = tr!(
                "gateway.pairing_expires_in",
                time = format!("{mins}:{secs:02}").as_str()
            );
            let copy_uri = active.info.pairing_uri.clone();
            let uri_copied = self
                .copied_control_feedback
                .contains_key("gateway-pair-uri");
            let copy_uri_focus = self.transcript_control_focus("gateway-copy-pair-uri", cx);

            let qr_element = active.qr_matrix.as_ref().map(|matrix| {
                let cell_px = (180.0 / matrix.size.max(1) as f32).clamp(3.0, 6.0).floor();
                let quiet_pad = cell_px * 3.0;
                let mut rows = div().flex().flex_col();
                for r in 0..matrix.size {
                    let mut row_div = div().flex().flex_row();
                    for c in 0..matrix.size {
                        let dark = matrix.is_dark(r, c);
                        row_div = row_div.child(
                            div()
                                .w(px(cell_px))
                                .h(px(cell_px))
                                .when(dark, |cell| cell.bg(rgb(0x111111))),
                        );
                    }
                    rows = rows.child(row_div);
                }
                div()
                    .p(px(quiet_pad))
                    .rounded(px(10.0))
                    .bg(rgb(0xffffff))
                    .border_1()
                    .border_color(theme.border)
                    .flex_none()
                    .child(rows)
            });

            div()
                .mt(px(4.0))
                .p(px(14.0))
                .rounded(px(10.0))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(16.0))
                        .children(qr_element)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(sp(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child(tr!("gateway.scan_qr_hint")),
                                )
                                .child(
                                    div()
                                        .text_size(sp(12.0))
                                        .text_color(theme.text_secondary)
                                        .child(expiry_text),
                                )
                                .child(
                                    div()
                                        .text_size(sp(11.5))
                                        .line_height(sp(16.0))
                                        .text_color(theme.text_tertiary)
                                        .child(tr!("gateway.pairing_security_note")),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h(px(30.0))
                                .px(px(9.0))
                                .rounded(px(7.0))
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.border)
                                .flex()
                                .items_center()
                                .text_size(sp(11.5))
                                .text_color(theme.text_secondary)
                                .truncate()
                                .child(SharedString::from(active.info.pairing_uri.clone())),
                        )
                        .child(
                            div()
                                .id("gateway-copy-pair-uri")
                                .track_focus(&copy_uri_focus)
                                .tab_index(0)
                                .focus_visible(|style| style.border_1().border_color(theme.accent))
                                .h(px(28.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.border_strong)
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .cursor_default()
                                .text_size(sp(12.0))
                                .text_color(theme.text_secondary)
                                .hover(|element| element.bg(theme.overlay))
                                .child(icon(
                                    if uri_copied {
                                        "icons/check.svg"
                                    } else {
                                        "icons/copy.svg"
                                    },
                                    11.0,
                                    theme.text_tertiary,
                                ))
                                .child(tr!("common.copy"))
                                .on_activation(cx, move |this, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy_uri.clone(),
                                    ));
                                    this.show_control_copied("gateway-pair-uri", cx);
                                }),
                        ),
                )
        });

        let devices = &self.gateway.cached_devices;
        let mut device_rows = div().flex().flex_col();
        if devices.is_empty() {
            device_rows = device_rows.child(
                div()
                    .px(px(20.0))
                    .pb(px(16.0))
                    .text_size(sp(12.5))
                    .text_color(theme.text_tertiary)
                    .child(tr!("gateway.no_devices")),
            );
        } else {
            for (index, dev) in devices.iter().enumerate() {
                if index > 0 {
                    device_rows = device_rows.child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border));
                }
                let device_id = dev.device_id;
                let revoke_id = format!("gateway-revoke-{device_id}");
                let revoke_focus = self.transcript_control_focus(revoke_id.clone(), cx);
                let tier_label = match dev.permission_tier {
                    PermissionTier::Full => tr!("gateway.tier_full"),
                    PermissionTier::ReadOnly => tr!("gateway.tier_read_only"),
                };
                let hosts_label = match &dev.allowed_hosts {
                    None => tr!("gateway.all_hosts"),
                    Some(list) if list.is_empty() => tr!("gateway.no_hosts"),
                    Some(list) => list.join(", "),
                };
                let last_active_label = dev
                    .last_active_at
                    .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
                    .map(|dt| {
                        dt.with_timezone(&Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_else(|| tr!("gateway.never_active"));
                let connection_label = if dev.connected {
                    tr!("gateway.device_online")
                } else {
                    tr!("gateway.device_offline")
                };

                device_rows = device_rows.child(
                    div()
                        .px(px(20.0))
                        .py(px(12.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(sp(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.text)
                                                .child(SharedString::from(dev.device_name.clone())),
                                        )
                                        .child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(999.0))
                                                .bg(theme.surface)
                                                .border_1()
                                                .border_color(theme.border)
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .text_size(sp(11.0))
                                                .text_color(if dev.connected {
                                                    theme.accent
                                                } else {
                                                    theme.text_tertiary
                                                })
                                                .child(div().size(px(6.0)).rounded_full().bg(
                                                    if dev.connected {
                                                        theme.accent
                                                    } else {
                                                        theme.text_tertiary
                                                    },
                                                ))
                                                .child(connection_label),
                                        )
                                        .child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(999.0))
                                                .bg(theme.surface)
                                                .border_1()
                                                .border_color(
                                                    if dev.permission_tier == PermissionTier::Full {
                                                        theme.warning
                                                    } else {
                                                        theme.border
                                                    },
                                                )
                                                .text_size(sp(11.0))
                                                .text_color(
                                                    if dev.permission_tier == PermissionTier::Full {
                                                        theme.warning
                                                    } else {
                                                        theme.text_secondary
                                                    },
                                                )
                                                .child(tier_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(sp(11.5))
                                        .text_color(theme.text_secondary)
                                        .child(SharedString::from(tr!(
                                            "gateway.device_meta",
                                            hosts = hosts_label.as_str(),
                                            last_active = last_active_label.as_str()
                                        ))),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(revoke_id))
                                .track_focus(&revoke_focus)
                                .tab_index(0)
                                .focus_visible(|style| style.border_1().border_color(theme.danger))
                                .h(px(28.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.border_strong)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_default()
                                .text_size(sp(12.0))
                                .text_color(theme.danger)
                                .hover(|element| element.bg(theme.overlay))
                                .child(tr!("gateway.revoke"))
                                .on_activation(cx, move |this, _, cx| {
                                    this.revoke_gateway_device(device_id, cx);
                                }),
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
                setting_card(&theme)
                    .child(setting_row(
                        tr!("gateway.enable_title"),
                        tr!("gateway.enable_description"),
                        enable_toggle.into_any_element(),
                        &theme,
                    ))
                    .child(status_strip)
                    .children(error_banner)
                    .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
                    .child(
                        div()
                            .px(px(20.0))
                            .py(px(14.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_secondary)
                                    .child(tr!("gateway.port")),
                            )
                            .child(
                                div()
                                    .h(px(34.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(theme.surface)
                                    .border_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .items_center()
                                    .child(self.gateway.port_input.clone()),
                            )
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_secondary)
                                    .child(tr!("gateway.public_url")),
                            )
                            .child(
                                div()
                                    .h(px(34.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(theme.surface)
                                    .border_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .items_center()
                                    .child(self.gateway.public_url_input.clone()),
                            )
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_secondary)
                                    .child(tr!("gateway.trusted_proxy_header")),
                            )
                            .child(
                                div()
                                    .h(px(34.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(theme.surface)
                                    .border_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .items_center()
                                    .child(self.gateway.trusted_proxy_header_input.clone()),
                            )
                            .child(div().flex().justify_end().child(apply_button)),
                    )
                    .child(div().mx(px(20.0)).h(px(1.0)).bg(theme.border))
                    .child(setting_row(
                        tr!("gateway.prevent_sleep_title"),
                        tr!("gateway.prevent_sleep_description"),
                        sleep_toggle.into_any_element(),
                        &theme,
                    )),
            )
            .child(
                setting_card(&theme).child(
                    div()
                        .px(px(20.0))
                        .py(px(14.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(sp(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("gateway.pair_title")),
                        )
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .text_color(theme.text_secondary)
                                .child(tr!("gateway.pair_description")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(tier_selector)
                                .child(pair_action_button),
                        )
                        .children(full_shell_warning)
                        .children(active_pairing_view),
                ),
            )
            .child(
                setting_card(&theme)
                    .child(
                        div()
                            .px(px(20.0))
                            .pt(px(14.0))
                            .pb(px(10.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(sp(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(tr!("gateway.devices_title")),
                            )
                            .child(
                                div()
                                    .text_size(sp(12.0))
                                    .text_color(theme.text_tertiary)
                                    .child(SharedString::from(format!("{}", devices.len()))),
                            ),
                    )
                    .child(device_rows),
            )
            .into_any_element()
    }

    fn daemon_exposure_fields_dirty(&self, cx: &App) -> bool {
        let port_text = self.daemon_port_input.read(cx).content().trim();
        let origins = self.daemon_origins_input.read(cx).content().trim();
        port_text != self.state.daemon_exposure.port.to_string()
            || origins != self.state.daemon_exposure.allowed_origins_text().trim()
    }

    pub(super) fn apply_daemon_exposure_fields(&mut self, cx: &mut Context<Self>) {
        if self.daemon_reconfigure_pending {
            return;
        }
        let port_text = self.daemon_port_input.read(cx).content().trim().to_owned();
        let origins_text = self.daemon_origins_input.read(cx).content().to_owned();
        let port = match port_text.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                self.show_toast(tr!("daemon.invalid_port"));
                cx.notify();
                return;
            }
        };
        let mut next = match self
            .state
            .daemon_exposure
            .clone()
            .with_allowed_origins_text(&origins_text)
        {
            Ok(next) => next,
            Err(_) => {
                self.show_toast(tr!("daemon.invalid_settings"));
                cx.notify();
                return;
            }
        };
        next.port = port;
        let next = match next.validate() {
            Ok(next) => next,
            Err(_) => {
                self.show_toast(tr!("daemon.invalid_settings"));
                cx.notify();
                return;
            }
        };
        self.state.daemon_exposure = next.clone();
        self.save();
        self.daemon_reconfigure_pending = true;
        let daemon = self.daemon.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { daemon.reconfigure(next) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.daemon_reconfigure_pending = false;
                match result {
                    Ok(()) => this.show_success_toast(tr!("daemon.settings_applied")),
                    Err(error) => {
                        this.show_toast(tr!("daemon.restart_failed", error = format!("{error:#}")))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_daemon_exposure_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.state.daemon_exposure.enabled == enabled {
            return;
        }
        self.state.daemon_exposure.enabled = enabled;
        self.save();
        self.apply_daemon_exposure_fields(cx);
    }

    pub(super) fn show_control_copied(&mut self, id: &str, cx: &mut Context<Self>) {
        self.copied_control_generation = self.copied_control_generation.wrapping_add(1);
        let generation = self.copied_control_generation;
        self.copied_control_feedback
            .insert(id.to_owned(), generation);
        cx.notify();
        let key = id.to_owned();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_control_feedback.get(&key) == Some(&generation) {
                    this.copied_control_feedback.remove(&key);
                    cx.notify();
                }
            });
        })
        .detach();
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

    fn set_automatic_updates_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.automatic_updates_enabled == enabled {
            return;
        }
        self.automatic_updates_enabled = enabled;
        if let Some(updater) = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|state| state.0.as_ref())
        {
            updater.set_automatically_checks_for_updates(enabled);
        }
        cx.notify();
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
        crate::set_app_menus(cx, self.updater_available);
        self.save();
        window.refresh();
        cx.notify();
    }

    fn set_ui_font_size(&mut self, size: f32, window: &mut Window, cx: &mut Context<Self>) {
        let size = waku_client::persistence::sanitized_ui_font_size(size);
        if self.state.ui_font_size == size {
            return;
        }
        self.state.ui_font_size = size;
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

    fn remeasure_font_sized_surfaces(&self) {
        let line_count = self
            .right_panel_diff_snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.lines.len());
        self.right_panel_diff_list_state.reset(line_count);
        self.right_panel_diff_tree_list_state
            .reset(self.right_panel_diff_tree_rows.borrow().len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{KeyBinding, KeyContext};

    #[test]
    fn settings_search_binds_arrows_only_inside_the_sidebar_input() {
        let contexts = [
            KeyContext::parse("Waku Settings").unwrap(),
            KeyContext::parse(SETTINGS_SEARCH_CONTEXT).unwrap(),
            KeyContext::parse("TextInput").unwrap(),
        ];
        let binding = KeyBinding::new("down", SelectNextEntry, Some(SETTINGS_SEARCH_PREDICATE));
        let predicate = binding.predicate().unwrap();
        assert!(predicate.eval(&contexts));
        assert!(!predicate.eval(&contexts[..2]));
        assert!(!predicate.eval(&contexts[2..]));
    }

    #[test]
    fn settings_contains_only_workspace_preferences() {
        let pages = |query| {
            visible_settings_pages(query)
                .map(|(page, ..)| page)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pages(""),
            [
                SettingsPage::General,
                SettingsPage::Appearance,
                SettingsPage::Daemon,
                SettingsPage::Connections,
                SettingsPage::Gateway
            ]
        );
        assert_eq!(pages("ssh"), [SettingsPage::Connections]);
        assert_eq!(pages("gateway"), [SettingsPage::Gateway]);
        assert_eq!(pages("mobile"), [SettingsPage::Gateway]);
        assert!(pages("acp").is_empty());
    }
}
