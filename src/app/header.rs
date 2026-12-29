use super::*;

impl Waku {
    pub(super) fn render_header(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::current(cx);
        let title = self
            .selected_project()
            .map(Project::display_name)
            .unwrap_or_else(|| crate::identity::APP_NAME.to_owned());
        div()
            .id("window-header")
            .h(px(WINDOW_HEADER_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .pr(px(6.0))
            .bg(theme.surface)
            .border_b_1()
            .border_color(theme.border)
            .children(self.render_client_window_controls(
                super::window_chrome::WindowControlSide::Left,
                window,
                cx,
            ))
            .child(
                self.window_drag_region(
                    div()
                        .id("header-traffic-light-drag-region")
                        .w(px(TRAFFIC_LIGHT_CLEARANCE))
                        .h_full()
                        .flex_none(),
                    cx,
                ),
            )
            .child(
                div()
                    .id("header-navigation-controls")
                    .tab_group()
                    .tab_stop(false)
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(self.render_sidebar_toggle(cx))
                    .when(!self.sidebar_visible, |controls| {
                        controls.child(
                            div()
                                .id("header-open-folder")
                                .tab_index(0)
                                .focus_visible(|style| style.border_1().border_color(theme.accent))
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(6.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_default()
                                .hover(|element| element.bg(theme.overlay))
                                .tooltip(Tooltip::text(tr!("project.add_project")))
                                .child(icon("icons/folder-new.svg", 14.0, theme.text_tertiary))
                                .on_click(cx.listener(|this, _, _, cx| this.add_project(cx))),
                        )
                    }),
            )
            .child(
                self.window_drag_region(
                    div()
                        .id("header-title-drag-region")
                        .h_full()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(sp(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .child(SharedString::from(title)),
                        )
                        .when(self.selected_project().is_none(), |element| {
                            element.child(
                                div()
                                    .text_size(sp(12.0))
                                    .text_color(theme.text_tertiary)
                                    .child(tr!("onboarding.open_project_to_begin")),
                            )
                        }),
                    cx,
                ),
            )
            .when(self.fps_counter_visible, |element| {
                element.child(self.render_fps_counter(cx))
            })
            .child(self.render_workspace_controls(cx))
            .child(
                div()
                    .id("header-panel-controls")
                    .tab_group()
                    .tab_stop(false)
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(self.is_terminal_primary_active(), |controls| {
                        controls.child(self.render_bottom_panel_toggle(cx))
                    })
                    .child(self.render_header_surface_buttons(cx))
                    .child(self.render_notifications_control(cx)),
            )
            .child(div().w(px(1.0)).h(px(18.0)).flex_none().bg(theme.border))
            .children(self.render_client_window_controls(
                super::window_chrome::WindowControlSide::Right,
                window,
                cx,
            ))
    }

    pub(super) fn render_sidebar_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus("toggle-sidebar", cx);
        let tooltip_label = if self.sidebar_visible {
            tr!("command_palette.hide_sidebar")
        } else {
            tr!("command_palette.show_sidebar")
        };
        div()
            .id("toggle-sidebar")
            .track_focus(&focus)
            .tab_index(0)
            .w(px(26.0))
            .h(px(26.0))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon("icons/panel-left.svg", 14.0, theme.text_tertiary))
            .tooltip(Tooltip::with_shortcut(
                tooltip_label,
                crate::platform::primary_shortcut("⌘B", "Ctrl+B"),
            ))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_sidebar(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.toggle_sidebar(cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn render_fps_counter(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let fps = self.fps_value;
        let dot = if fps == 0 {
            theme.text_ghost
        } else if fps >= 55 {
            theme.success
        } else if fps >= 30 {
            theme.warning
        } else {
            theme.danger
        };
        div()
            .flex_none()
            .h(px(26.0))
            .px(px(6.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(sp(12.5))
            .line_height(sp(0.0))
            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(dot))
            .child(
                div()
                    .text_color(theme.text_tertiary)
                    .font_family(crate::md::render::MONO_FAMILY)
                    .child(SharedString::from(format!("{fps} FPS"))),
            )
    }

    /// The selected workspace's change-count chip and "open in" control for
    /// the toolbar.
    pub(super) fn render_workspace_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let workspace_path = self.selected_workspace_path();
        let host = self.selected_host_key();
        let snapshot = workspace_path.and_then(|path| {
            self.visible_branch_snapshot
                .as_ref()
                .filter(|(scope, _)| scope.host == host && scope.workspace == path)
                .map(|(_, snapshot)| snapshot)
        });
        let change_counts = snapshot
            .map(|snapshot| (snapshot.additions, snapshot.deletions))
            .filter(|(additions, deletions)| *additions > 0 || *deletions > 0);
        let theme = Theme::current(cx);
        let git_status = change_counts.map(|(additions, deletions)| {
            let focus = self.transcript_control_focus("header-git-status", cx);
            div()
                .id("header-git-status")
                .track_focus(&focus)
                .tab_index(0)
                .h(px(28.0))
                .px(px(7.0))
                .rounded(px(7.0))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .text_size(sp(12.5))
                .font_weight(FontWeight::MEDIUM)
                .focus_visible(|style| {
                    style
                        .bg(theme.overlay)
                        .border_1()
                        .border_color(theme.accent)
                })
                .hover(|style| style.bg(theme.overlay))
                .active(|style| style.bg(theme.overlay_strong))
                .when(additions > 0, |button| {
                    button.child(
                        div()
                            .text_color(theme.success)
                            .child(format!("+{additions}")),
                    )
                })
                .when(deletions > 0, |button| {
                    button.child(
                        div()
                            .text_color(theme.danger)
                            .child(format!("-{deletions}")),
                    )
                })
                .tooltip(Tooltip::text(tr!("environment.changes")))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.set_right_panel_diff_source(ReviewDiffSource::Uncommitted, cx);
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        this.set_right_panel_diff_source(ReviewDiffSource::Uncommitted, cx);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element()
        });
        let open_in = self.render_open_in_control(workspace_path, cx);
        div()
            .id("header-environment-controls")
            .tab_group()
            .tab_stop(false)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .children(git_status)
            .children(open_in)
            .into_any_element()
    }

    pub(super) fn detect_open_in_apps(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let apps = cx
                .background_executor()
                .spawn(async move { crate::platform::detect_open_in_apps() })
                .await;
            if apps.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.open_in_apps = Rc::new(apps);
                cx.notify();
            });
        })
        .detach();
    }

    fn preferred_open_in_app(&self) -> Option<&crate::platform::ExternalApp> {
        self.state
            .open_in_app
            .as_deref()
            .and_then(|id| self.open_in_apps.iter().find(|app| app.id == id))
            .or_else(|| self.open_in_apps.iter().find(|app| app.id == "finder"))
            .or_else(|| self.open_in_apps.first())
    }

    fn open_workspace_in_app(&mut self, path: &Path, app_id: &str, cx: &mut Context<Self>) {
        let Some(app) = self.open_in_apps.iter().find(|app| app.id == app_id) else {
            return;
        };
        let bundle_id = app.bundle_id.clone();
        if self.state.open_in_app.as_deref() != Some(app_id) {
            self.state.open_in_app = Some(app_id.to_owned());
            self.save();
        }
        crate::platform::open_path_in_app(path, &bundle_id);
        cx.notify();
    }

    fn render_open_in_control(
        &self,
        workspace_path: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.selected_daemon().is_remote() {
            return None;
        }
        let path: Rc<Path> = Rc::from(workspace_path?);
        let preferred = self.preferred_open_in_app()?;
        let preferred_id = preferred.id;
        let preferred_label = preferred.label;
        let preferred_icon = preferred.icon.clone();
        let apps = self.open_in_apps.clone();
        let theme = Theme::current(cx);
        let handle = self.menu_handle(OPEN_IN_MENU_ID, cx);
        let focus = self.transcript_control_focus("header-open-in", cx);

        let primary_path = path.clone();
        let key_path = path.clone();
        let primary = div()
            .id("header-open-in")
            .track_focus(&focus)
            .tab_index(0)
            .h_full()
            .px(px(6.0))
            .rounded_tl(px(6.0))
            .rounded_bl(px(6.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|style| style.bg(theme.overlay))
            .active(|style| style.bg(theme.overlay_strong))
            .tooltip(Tooltip::text(tr!("open_in.open", app = preferred_label)))
            .child(img(preferred_icon).size(px(16.0)).flex_none())
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_workspace_in_app(&primary_path, preferred_id, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.open_workspace_in_app(&key_path, preferred_id, cx);
                    cx.stop_propagation();
                }
            }));

        let caret = div()
            .id("header-open-in-caret")
            .h_full()
            .w(px(18.0))
            .rounded_tr(px(6.0))
            .rounded_br(px(6.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|style| style.bg(theme.overlay))
            .when(handle.is_open(), |style| style.bg(theme.overlay_strong))
            .tooltip(Tooltip::text(tr!("open_in.choose")))
            .child(icon("icons/chevron-down.svg", 11.0, theme.text_tertiary));

        let weak = cx.entity().downgrade();
        let menu = dropdown_menu(
            caret,
            "header-open-in-menu",
            &handle,
            MenuAlign::BelowRight,
            move |_| {
                apps.iter()
                    .map(|app| {
                        let weak = weak.clone();
                        let path = path.clone();
                        let app_id = app.id;
                        MenuItem::new(app.label, move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.open_workspace_in_app(&path, app_id, cx);
                            });
                        })
                        .image(app.icon.clone())
                        .selected(app.id == preferred_id)
                    })
                    .collect()
            },
        );

        Some(
            div()
                .h(px(28.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(theme.border_strong)
                .flex_none()
                .flex()
                .items_center()
                .child(primary)
                .child(div().w(px(1.0)).h_full().flex_none().bg(theme.border))
                .child(menu)
                .into_any_element(),
        )
    }

    pub(super) fn render_notifications_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let unread_count = self.app_notification_count();
        let theme = Theme::current(cx);
        let handle = self.menu_handle(NOTIFICATION_MENU_ID, cx);
        let rows = Rc::new(if handle.is_open() {
            self.app_notification_rows(cx)
        } else {
            Vec::new()
        });
        let tooltip = if unread_count == 0 {
            tr!("notifications.title")
        } else {
            tr!("notifications.count", count = unread_count)
        };
        let trigger = div()
            .id("notification-queue-trigger")
            .size(px(28.0))
            .relative()
            .rounded(px(7.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|style| style.bg(theme.overlay))
            .when(handle.is_open(), |style| style.bg(theme.overlay_strong))
            .tooltip(Tooltip::text(tooltip))
            .child(icon("icons/bell.svg", 15.0, theme.text_tertiary))
            .when(unread_count > 0, |trigger| {
                trigger.child(
                    div()
                        .absolute()
                        .top(px(2.0))
                        .right(px(2.0))
                        .min_w(px(14.0))
                        .h(px(14.0))
                        .px(px(4.0))
                        .rounded_full()
                        .bg(theme.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(sp(8.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.raised)
                        .child(if unread_count > 9 {
                            "9+".to_owned()
                        } else {
                            unread_count.to_string()
                        }),
                )
            });
        let clear_focus = self.transcript_control_focus("notification-queue-clear", cx);
        let weak = cx.entity().downgrade();
        popover(
            trigger,
            &handle,
            MenuAlign::BelowRight,
            move |_handle, _, cx| {
                let theme = Theme::current(cx);
                let mut card = div()
                    .w(px(320.0))
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.raised)
                    .shadow_lg()
                    .overflow_hidden();
                if rows.is_empty() {
                    card = card.child(
                        div()
                            .h(px(72.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(sp(12.5))
                            .text_color(theme.text_tertiary)
                            .child(tr!("notifications.empty")),
                    );
                } else {
                    card = card.child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(sp(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_tertiary)
                                    .child(tr!("notifications.title")),
                            )
                            .child(
                                div()
                                    .id("notification-queue-clear")
                                    .track_focus(&clear_focus)
                                    .tab_index(0)
                                    .h(px(24.0))
                                    .px(px(7.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .cursor_default()
                                    .text_size(sp(12.0))
                                    .text_color(theme.text_secondary)
                                    .hover(|element| element.bg(theme.overlay))
                                    .child(tr!("notifications.clear"))
                                    .on_click({
                                        let weak = weak.clone();
                                        move |_, _, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.clear_app_notifications(cx);
                                            });
                                        }
                                    }),
                            ),
                    );
                    for row in rows.iter() {
                        let row = row.clone();
                        let open_weak = weak.clone();
                        let dismiss_weak = weak.clone();
                        let row_id = row.id;
                        card = card.child(
                            div()
                                .id(SharedString::from(format!("app-notification-{}", row.id)))
                                .track_focus(&row.focus)
                                .tab_index(0)
                                .px(px(10.0))
                                .py(px(8.0))
                                .flex()
                                .items_center()
                                .gap(px(9.0))
                                .cursor_default()
                                .hover(|element| element.bg(theme.overlay))
                                .child(icon(row.kind.icon_path(), 14.0, row.kind.color(theme)))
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
                                                .child(SharedString::from(row.title.clone())),
                                        )
                                        .child(
                                            div()
                                                .text_size(sp(12.0))
                                                .text_color(theme.text_secondary)
                                                .truncate()
                                                .child(SharedString::from(row.body.clone())),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(sp(11.5))
                                        .text_color(theme.text_ghost)
                                        .child(SharedString::from(row.age.clone())),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "dismiss-notification-{}",
                                            row.id
                                        )))
                                        .size(px(22.0))
                                        .rounded(px(5.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_default()
                                        .hover(|element| element.bg(theme.overlay_strong))
                                        .child(icon("icons/x.svg", 11.0, theme.text_tertiary))
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = dismiss_weak.update(cx, |this, cx| {
                                                this.dismiss_app_notification(row_id, cx);
                                            });
                                        }),
                                )
                                .on_click(move |_, _, cx| {
                                    let _ = open_weak.update(cx, |this, cx| {
                                        this.open_app_notification(row_id, cx);
                                    });
                                    cx.stop_propagation();
                                }),
                        );
                    }
                }
                card.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .into_any_element()
            },
        )
    }

    pub(super) fn render_updater_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let status = self.updater_status;
        if status == crate::updater::UpdateStatus::Idle {
            return None;
        }
        let theme = Theme::current(cx);
        let foreground = rgb(0xFFFFFF).into();
        let available = status == crate::updater::UpdateStatus::Available;
        let label: SharedString = tr_cow!("updater.update").into();
        let button = div()
            .id("sidebar-update")
            .track_focus(&self.updater_button_focus)
            .when(available, |button| button.tab_index(0))
            .h(px(20.0))
            .min_w(px(UPDATER_BUTTON_COLLAPSED_WIDTH))
            .px(px(8.0))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .gap(px(5.0))
            .cursor_default()
            .bg(theme.gauge)
            .text_color(foreground)
            .text_size(sp(12.0))
            .font_weight(FontWeight::MEDIUM)
            .when(available, |button| {
                button
                    .hover(|style| style.opacity(0.92))
                    .focus_visible(|style| style.border_1().border_color(rgb(0xFFFFFF)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start_available_update(cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.start_available_update(cx);
                            cx.stop_propagation();
                        }
                    }))
            });
        if available {
            Some(
                button
                    .child(icon("icons/download.svg", 11.0, foreground))
                    .child(label)
                    .into_any_element(),
            )
        } else {
            Some(
                button
                    .child(motion::spin_slow(icon(
                        "icons/loader-circle.svg",
                        13.0,
                        foreground,
                    )))
                    .into_any_element(),
            )
        }
    }

    pub(super) fn start_available_update(&mut self, cx: &mut Context<Self>) {
        if let Some(updater) = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|state| state.0.as_ref())
        {
            updater.install_available_update();
        }
        cx.notify();
    }
}
