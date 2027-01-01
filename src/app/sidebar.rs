use super::*;

pub fn init(_cx: &mut App) {}

pub(super) fn format_time_ago(seconds: u64) -> String {
    match seconds {
        0..=59 => tr!("sidebar.just_now"),
        60..=3_599 => tr!("sidebar.minutes_ago", count = seconds / 60),
        3_600..=86_399 => tr!("sidebar.hours_ago", count = seconds / 3_600),
        _ => tr!("sidebar.days_ago", count = seconds / 86_400),
    }
}

pub(super) fn restore_collapsed_hosts(keys: &[String]) -> HashSet<HostKey> {
    keys.iter()
        .filter_map(|key| {
            (key == "local").then_some(HostKey::Local).or_else(|| {
                key.strip_prefix("connection:")
                    .map(|id| HostKey::Connection(id.to_owned()))
            })
        })
        .collect()
}

fn sidebar_host_persistence_key(host: &HostKey) -> String {
    match host {
        HostKey::Local => "local".to_owned(),
        HostKey::Connection(id) => format!("connection:{id}"),
    }
}

impl Waku {
    pub(super) fn set_sidebar_host_collapsed(
        &mut self,
        host: HostKey,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = if collapsed {
            self.collapsed_hosts.insert(host)
        } else {
            self.collapsed_hosts.remove(&host)
        };
        if changed {
            self.save_sidebar_collapsed_state();
            cx.notify();
        }
    }

    pub(super) fn toggle_sidebar_host(&mut self, host: HostKey, cx: &mut Context<Self>) {
        let collapsed = !self.collapsed_hosts.contains(&host);
        self.set_sidebar_host_collapsed(host, collapsed, cx);
    }

    pub(super) fn save_sidebar_collapsed_state(&mut self) {
        self.state.sidebar_collapsed_hosts = self
            .collapsed_hosts
            .iter()
            .map(sidebar_host_persistence_key)
            .collect();
        self.state.sidebar_collapsed_hosts.sort();
        self.save();
    }

    fn host_focus(&self, key: &HostKey, index: usize, cx: &mut App) -> FocusHandle {
        self.host_focuses
            .borrow_mut()
            .entry(key.clone())
            .or_insert_with(|| [cx.focus_handle(), cx.focus_handle()])[index]
            .clone()
    }

    pub(super) fn render_sidebar(
        &self,
        width: f32,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let is_resizing = self
            .panel_resize_drag
            .is_some_and(|drag| drag.target == PanelResizeTarget::Sidebar);
        div()
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(if is_resizing {
                theme.sidebar_drag_background
            } else {
                theme.sidebar
            })
            .child(
                div()
                    .flex_none()
                    .px(px(10.0))
                    .pt(px(8.0))
                    .pb(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(self.render_sidebar_new_project(cx)),
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .px(px(10.0))
                    .overflow_y_scroll()
                    .child(self.render_sidebar_hosts(cx)),
            )
            .child(self.render_sidebar_footer(cx))
    }

    fn render_sidebar_new_project(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus("sidebar-new-project", cx);
        let host = self.selected_host_key();
        div()
            .id("sidebar-new-project")
            .track_focus(&focus)
            .tab_index(0)
            .h(px(32.0))
            .w_full()
            .px(px(9.0))
            .rounded(px(7.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon("icons/folder-new.svg", 14.0, theme.text_tertiary))
            .child(
                div()
                    .text_size(sp(13.0))
                    .text_color(theme.text_secondary)
                    .child(tr!("project.add_project")),
            )
            .on_click(cx.listener({
                let host = host.clone();
                move |this, _, _, cx| {
                    this.add_project_on_host(host.clone(), cx);
                }
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.add_project_on_host(host.clone(), cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn render_sidebar_hosts(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let mut column = div().flex().flex_col().gap(px(2.0)).py(px(4.0));
        let host_keys = self
            .hosts
            .hosts
            .iter()
            .map(|host| host.key.clone())
            .collect::<Vec<_>>();
        for key in host_keys {
            let Some(host) = self.hosts.get(&key) else {
                continue;
            };
            let collapsed = self.collapsed_hosts.contains(&key);
            let disconnected = key != HostKey::Local
                && (self.host_disconnected.contains(&key) || host.daemon.is_disconnected());
            let name = if key == HostKey::Local {
                SharedString::from(tr!("connections.local"))
            } else {
                SharedString::from(host.name.clone())
            };
            let header_focus = self.host_focus(&key, 0, cx);
            let add_focus = self.host_focus(&key, 1, cx);
            let toggle_key = key.clone();
            let toggle_key_key = key.clone();
            let add_key = key.clone();
            let add_key_key = key.clone();
            let chevron = if collapsed {
                "icons/chevron-right.svg"
            } else {
                "icons/chevron-down.svg"
            };
            let header = div()
                .id(SharedString::from(format!("sidebar-host-{name}")))
                .track_focus(&header_focus)
                .tab_index(0)
                .h(px(28.0))
                .px(px(6.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .hover(|element| element.bg(theme.overlay))
                .child(icon(chevron, 11.0, theme.text_ghost))
                .child(icon(
                    if key == HostKey::Local {
                        "icons/laptop.svg"
                    } else {
                        "icons/server.svg"
                    },
                    11.0,
                    theme.text_tertiary,
                ))
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex_1()
                        .truncate()
                        .text_size(sp(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_tertiary)
                        .child(name.clone()),
                )
                .when(disconnected, |element| {
                    element.child(icon("icons/alert.svg", 11.0, theme.warning))
                })
                .child(
                    div()
                        .id(SharedString::from(format!("sidebar-host-add-{name}")))
                        .track_focus(&add_focus)
                        .tab_index(0)
                        .size(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_default()
                        .focus_visible(|style| style.border_1().border_color(theme.accent))
                        .hover(|element| element.bg(theme.overlay_strong))
                        .child(icon("icons/plus.svg", 12.0, theme.text_tertiary))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.add_project_on_host(add_key.clone(), cx);
                        }))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                this.add_project_on_host(add_key_key.clone(), cx);
                            }
                        })),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_sidebar_host(toggle_key.clone(), cx);
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        this.toggle_sidebar_host(toggle_key_key.clone(), cx);
                        cx.stop_propagation();
                    }
                }));
            column = column.child(header);
            if collapsed {
                continue;
            }
            let mut projects = self
                .state
                .projects
                .iter()
                .filter(|project| {
                    self.hosts.ownership.project(project.id) == key
                        && self.state.project_is_open(project.id)
                })
                .collect::<Vec<_>>();
            projects.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.name.cmp(&b.name))
            });
            if projects.is_empty() {
                column = column.child(
                    div()
                        .h(px(26.0))
                        .px(px(14.0))
                        .flex()
                        .items_center()
                        .text_size(sp(12.0))
                        .text_color(theme.text_ghost)
                        .child(tr!("project.none_found")),
                );
                continue;
            }
            for project in projects {
                column = column.child(self.render_sidebar_project(project, cx));
            }
        }
        column
    }

    fn render_sidebar_project(&self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let project_id = project.id;
        let project_title = project.display_name();
        let selected = self.state.selected_project == Some(project_id);
        let renaming = self.project_rename == Some(project_id);
        let focus = self.transcript_control_focus(format!("sidebar-project-{project_id}"), cx);
        let row = if renaming {
            div()
                .id(SharedString::from(format!("sidebar-project-{project_id}")))
                .h(px(32.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(theme.overlay_strong)
                .flex()
                .items_center()
                .child(div().flex_1().min_w_0().child(TextField::new(
                    "project-rename-field",
                    self.sidebar_rename_input.clone(),
                )))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.cancel_project_rename(window, cx);
                        cx.stop_propagation();
                    }
                }))
        } else {
            let attention_count = self.project_attention_count(project_id, cx);
            let menu_handle = self.menu_handle(
                SharedString::from(format!("sidebar-project-menu-{project_id}")),
                cx,
            );
            let trigger = div()
                .id(SharedString::from(format!(
                    "sidebar-project-menu-trigger-{project_id}"
                )))
                .size(px(22.0))
                .rounded(px(5.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .hover(|element| element.bg(theme.overlay_strong))
                .child(icon("icons/ellipsis.svg", 12.0, theme.text_tertiary));
            let weak = cx.entity().downgrade();
            let rename_weak = weak.clone();
            let remove_weak = weak.clone();
            let menu_focus = focus.clone();
            let menu_title = project_title.clone();
            let menu = dropdown_menu(
                trigger,
                SharedString::from(format!("sidebar-project-menu-{project_id}")),
                &menu_handle,
                MenuAlign::BelowRight,
                move |_| {
                    let rename_weak = rename_weak.clone();
                    let remove_weak = remove_weak.clone();
                    let project_title = menu_title.clone();
                    let row_focus = menu_focus.clone();
                    vec![
                        MenuItem::new(tr!("common.rename"), move |window, cx| {
                            let _ = rename_weak.update(cx, |this, cx| {
                                this.begin_project_rename(project_id, cx);
                                window.focus(&this.sidebar_rename_input.focus_handle(cx), cx);
                            });
                        })
                        .icon("icons/pencil.svg"),
                        MenuItem::new(tr!("project.delete"), move |window, cx| {
                            let row_focus = row_focus.clone();
                            let _ = remove_weak.update(cx, |this, cx| {
                                this.project_delete_confirm = Some(ProjectDeleteConfirm {
                                    project_id,
                                    title: project_title.clone(),
                                    row_focus: row_focus.clone(),
                                });
                                this.save();
                                window.focus(&this.project_delete_cancel_focus, cx);
                                cx.notify();
                            });
                        })
                        .icon("icons/trash.svg"),
                    ]
                },
            );
            div()
                .id(SharedString::from(format!("sidebar-project-{project_id}")))
                .track_focus(&focus)
                .tab_index(0)
                .h(px(32.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .cursor_default()
                .when(selected, |element| element.bg(theme.overlay_strong))
                .when(!selected, |element| {
                    element.hover(|element| element.bg(theme.overlay))
                })
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .child(icon("icons/folder.svg", 13.0, theme.text_tertiary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(sp(13.0))
                        .text_color(if selected {
                            theme.text
                        } else {
                            theme.text_secondary
                        })
                        .child(SharedString::from(project_title.clone())),
                )
                .when(attention_count > 0, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "project-attention-{project_id}"
                            )))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .text_size(sp(12.0))
                            .text_color(theme.text)
                            .child(icon("icons/terminal-square.svg", 12.0, theme.warning))
                            .child(attention_count.to_string())
                            .tooltip(Tooltip::text(tr_cow!("terminal.needs_attention"))),
                    )
                })
                .child(menu)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_project(project_id, cx);
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        this.select_project(project_id, cx);
                        cx.stop_propagation();
                    }
                }))
        };
        row.into_any_element()
    }

    fn render_sidebar_footer(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        div()
            .flex_none()
            .h(px(40.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .child(
                div()
                    .id("open-settings")
                    .track_focus(&self.transcript_control_focus("open-settings", cx))
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .w(px(26.0))
                    .h(px(26.0))
                    .flex_none()
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_default()
                    .hover(|element| element.bg(theme.overlay))
                    .active(|element| element.bg(theme.overlay_strong))
                    .tooltip(Tooltip::text(tr_cow!("common.settings")))
                    .child(icon("icons/settings.svg", 14.0, theme.text_tertiary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_action(&OpenSettings, window, cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.open_settings_action(&OpenSettings, window, cx);
                            cx.stop_propagation();
                        }
                    })),
            )
            .when_some(self.remote_connection_name(), |footer, name| {
                let disconnected = self.selected_host_disconnected();
                footer.child(
                    div()
                        .id("remote-connection-chip")
                        .ml(px(6.0))
                        .h(px(24.0))
                        .px(px(8.0))
                        .min_w_0()
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_default()
                        .text_size(sp(12.0))
                        .text_color(if disconnected {
                            theme.warning
                        } else {
                            theme.text_secondary
                        })
                        .child(icon(
                            if disconnected {
                                "icons/alert.svg"
                            } else {
                                "icons/server.svg"
                            },
                            12.0,
                            if disconnected {
                                theme.warning
                            } else {
                                theme.text_tertiary
                            },
                        ))
                        .child(div().truncate().child(name)),
                )
            })
            .child(div().flex_1())
            .when_some(self.render_updater_button(cx), |footer, button| {
                footer.child(button)
            })
    }

    fn dismiss_project_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(confirm) = self.project_delete_confirm.take() {
            window.focus(&confirm.row_focus, cx);
            cx.notify();
        }
    }

    pub(super) fn render_project_delete_dialog(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.project_delete_confirm.clone()?;
        let theme = Theme::current(cx);
        let cancel_focus = self.project_delete_cancel_focus.clone();
        let confirm_focus = self.project_delete_confirm_focus.clone();
        let title = tr!("project.delete_confirm_title");
        let message = tr!(
            "project.delete_confirm_message",
            title = confirm.title.as_str()
        );
        Some(
            div()
                .id("project-delete-dialog")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.35,
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.project_delete_confirm = None;
                        cx.notify();
                    }),
                )
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.dismiss_project_delete(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .w(px(420.0))
                        .p(px(20.0))
                        .rounded(px(13.0))
                        .border_1()
                        .border_color(theme.border_strong)
                        .bg(theme.raised)
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .text_size(sp(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(sp(13.0))
                                .line_height(sp(19.0))
                                .text_color(theme.text_secondary)
                                .child(message),
                        )
                        .child(
                            div()
                                .mt(px(8.0))
                                .flex()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("cancel-project-delete")
                                        .track_focus(&cancel_focus)
                                        .tab_index(0)
                                        .h(px(30.0))
                                        .px(px(11.0))
                                        .rounded(px(7.0))
                                        .border_1()
                                        .border_color(theme.border_strong)
                                        .flex()
                                        .items_center()
                                        .cursor_default()
                                        .text_size(sp(12.5))
                                        .text_color(theme.text_secondary)
                                        .hover(|element| element.bg(theme.overlay))
                                        .child(tr!("common.cancel"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.dismiss_project_delete(window, cx);
                                        }))
                                        .on_key_down(cx.listener(
                                            |this, event: &KeyDownEvent, window, cx| {
                                                if matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                ) {
                                                    this.dismiss_project_delete(window, cx);
                                                    cx.stop_propagation();
                                                }
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .id("confirm-project-delete")
                                        .track_focus(&confirm_focus)
                                        .tab_index(0)
                                        .h(px(30.0))
                                        .px(px(11.0))
                                        .rounded(px(7.0))
                                        .bg(theme.danger)
                                        .flex()
                                        .items_center()
                                        .cursor_default()
                                        .text_size(sp(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.raised)
                                        .hover(|element| element.opacity(0.92))
                                        .child(tr!("project.delete"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(confirm) =
                                                this.project_delete_confirm.take()
                                            {
                                                this.remove_project(confirm.project_id, cx);
                                            }
                                            cx.notify();
                                        }))
                                        .on_key_down(cx.listener(
                                            |this, event: &KeyDownEvent, _, cx| {
                                                if matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                ) {
                                                    if let Some(confirm) =
                                                        this.project_delete_confirm.take()
                                                    {
                                                        this.remove_project(confirm.project_id, cx);
                                                    }
                                                    cx.notify();
                                                    cx.stop_propagation();
                                                }
                                            },
                                        )),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
