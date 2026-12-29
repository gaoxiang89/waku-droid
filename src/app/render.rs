use super::*;

impl Waku {
    pub(super) fn render_panel_resize_handle(
        &self,
        id: &'static str,
        target: PanelResizeTarget,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let active = self
            .panel_resize_drag
            .is_some_and(|drag| drag.target == target);
        let (strip_left, strip_width) = match target {
            PanelResizeTarget::RightPanel => (-7.0, 8.0),
            PanelResizeTarget::Sidebar
            | PanelResizeTarget::FileTree
            | PanelResizeTarget::FilesPanel
            | PanelResizeTarget::GitGraphColumn => (-5.0, 10.0),
            PanelResizeTarget::BottomPanel => (-5.0, 10.0),
        };
        div()
            .id(id)
            .absolute()
            .top_0()
            .left(px(strip_left))
            .w(px(strip_width))
            .h_full()
            .group("panel-resize-handle")
            .cursor_col_resize()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(5.0))
                    .w(px(2.0))
                    .h_full()
                    .bg(if active {
                        theme.resize_handle
                    } else {
                        gpui::transparent_black()
                    })
                    .group_hover("panel-resize-handle", |element| {
                        element.bg(theme.resize_handle)
                    }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event, window, cx| {
                    this.begin_panel_resize(target, event, window, cx);
                }),
            )
    }
}

#[derive(Clone, Copy)]
struct PanelFrame {
    sidebar_content: f32,
    right_panel_content: f32,
    bottom_panel_content: f32,
    sidebar: f32,
    right_panel: f32,
    files_panel: f32,
    bottom_panel: f32,
    sidebar_sliding: bool,
    right_panel_sliding: bool,
    bottom_panel_sliding: bool,
    sliding: bool,
}

fn slide_width(slide: &mut Option<motion::WidthTween>, target: f32) -> f32 {
    match slide.and_then(|slide| slide.width_toward(target)) {
        Some(width) => width,
        None => {
            *slide = None;
            target
        }
    }
}

impl Waku {
    pub(super) fn panels_sliding(&self) -> bool {
        self.sidebar_slide.is_some()
            || self.right_panel_slide.is_some()
            || self.bottom_panel_slide.is_some()
    }

    fn settle_panel_slides(&mut self, window: &Window) -> PanelFrame {
        let was_sliding = self.panels_sliding();
        if self.settings_page.is_some() {
            self.sidebar_slide = None;
            self.right_panel_slide = None;
            self.bottom_panel_slide = None;
        }
        let (sidebar_content, right_panel_content) = self.effective_panel_widths(window);
        let sidebar = slide_width(
            &mut self.sidebar_slide,
            if self.sidebar_visible {
                sidebar_content
            } else {
                0.0
            },
        );
        let right_panel = slide_width(
            &mut self.right_panel_slide,
            if self.right_panel_visible {
                right_panel_content
            } else {
                0.0
            },
        );
        let bottom_panel_content = self.effective_bottom_panel_height(window);
        if self.is_bottom_panel_maximized() || self.is_terminal_primary_active() {
            self.bottom_panel_slide = None;
        }
        let bottom_panel = slide_width(
            &mut self.bottom_panel_slide,
            if self.bottom_panel_visible {
                bottom_panel_content
            } else {
                0.0
            },
        );
        self.sidebar_rendered_width = sidebar;
        self.right_panel_rendered_width = right_panel;
        self.bottom_panel_rendered_height = bottom_panel;
        let sliding = self.panels_sliding();
        if was_sliding && !sliding {
            let root = window.current_view();
            window.on_next_frame(move |_, cx| cx.notify(root));
        }
        PanelFrame {
            sidebar_content,
            right_panel_content,
            bottom_panel_content,
            sidebar,
            right_panel,
            files_panel: self.effective_files_panel_width(window),
            bottom_panel,
            sidebar_sliding: self.sidebar_slide.is_some(),
            right_panel_sliding: self.right_panel_slide.is_some(),
            bottom_panel_sliding: self.bottom_panel_slide.is_some(),
            sliding,
        }
    }

    pub(super) fn terminal_viewport_width(&self, window: &Window) -> f32 {
        (f32::from(window.viewport_size().width)
            - self.sidebar_rendered_width
            - self.right_panel_rendered_width
            - self.effective_files_panel_width(window))
        .max(0.0)
    }

    pub(super) fn sidebar_pane_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (sidebar_width, _) = self.effective_panel_widths(window);
        self.render_sidebar(sidebar_width, window, cx)
            .into_any_element()
    }

    pub(super) fn right_panel_pane_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (_, right_panel_width) = self.effective_panel_widths(window);
        self.render_right_panel(right_panel_width, window, cx)
            .into_any_element()
    }

    pub(super) fn files_panel_pane_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_files_panel(self.effective_files_panel_width(window), cx)
            .into_any_element()
    }

    fn maximized_bottom_panel_size(&self, window: &Window) -> (f32, f32) {
        let viewport = window.viewport_size();
        let (horizontal_inset, vertical_inset) = match window.window_decorations() {
            gpui::Decorations::Client { tiling } => {
                let edge = 11.0;
                let horizontal =
                    if !tiling.left { edge } else { 0.0 } + if !tiling.right { edge } else { 0.0 };
                let vertical =
                    if !tiling.top { edge } else { 0.0 } + if !tiling.bottom { edge } else { 0.0 };
                (horizontal, vertical)
            }
            gpui::Decorations::Server => (0.0, 0.0),
        };
        let width = (f32::from(viewport.width) - horizontal_inset).max(0.0);
        let height = (f32::from(viewport.height) - vertical_inset - WINDOW_HEADER_HEIGHT).max(0.0);
        (width, height)
    }

    fn primary_terminal_height(&self, window: &Window) -> f32 {
        const WORKSPACE_FOOTER_HEIGHT: f32 = 40.0;
        (self.maximized_bottom_panel_size(window).1 - WORKSPACE_FOOTER_HEIGHT).max(0.0)
    }

    pub(super) fn bottom_panel_pane_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (width, height) = if self.is_bottom_panel_maximized() {
            self.maximized_bottom_panel_size(window)
        } else if self.is_terminal_primary_active() {
            (
                self.terminal_viewport_width(window),
                self.primary_terminal_height(window),
            )
        } else {
            (
                self.terminal_viewport_width(window),
                self.effective_bottom_panel_height(window),
            )
        };
        self.render_bottom_panel(height, width, window, cx)
            .into_any_element()
    }

    fn tick_fps(&mut self, window: &Window) {
        let now = Instant::now();
        self.fps_frame_count = self.fps_frame_count.saturating_add(1);
        if now.duration_since(self.fps_last_frame) >= Duration::from_secs(1) {
            self.fps_value = self.fps_frame_count as u32;
            self.fps_frame_count = 0;
            self.fps_last_frame = now;
        }
        window.request_animation_frame();
    }

    pub(super) fn render_empty_state(&mut self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let disconnected = self.selected_host_disconnected();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.0))
            .px(px(32.0))
            .child(
                div()
                    .text_size(sp(19.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(tr!("onboarding.open_project_to_begin")),
            )
            .child(
                div()
                    .max_w(px(520.0))
                    .text_align(gpui::TextAlign::Center)
                    .text_size(sp(13.0))
                    .line_height(sp(19.0))
                    .text_color(theme.text_tertiary)
                    .child(tr!("onboarding.description")),
            )
            .child(
                div()
                    .id("empty-add-project")
                    .track_focus(&self.onboarding_add_project_focus)
                    .tab_index(0)
                    .h(px(34.0))
                    .px(px(14.0))
                    .rounded(px(8.0))
                    .bg(theme.accent)
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .cursor_default()
                    .text_size(sp(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.raised)
                    .focus_visible(|style| style.border_1().border_color(theme.text))
                    .child(icon("icons/folder.svg", 14.0, theme.raised))
                    .child(tr!("project.add_project"))
                    .on_click(cx.listener(|this, _, _, cx| this.add_project(cx)))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.add_project(cx);
                            cx.stop_propagation();
                        }
                    })),
            )
            .when(disconnected, |element| {
                element.child(
                    div()
                        .text_size(sp(12.5))
                        .text_color(theme.warning)
                        .child(tr!("connections.reconnecting")),
                )
            })
    }

    fn render_notifications(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.start_toast_dismiss_timer(cx);
        let toast = self
            .toast
            .as_ref()
            .map(|toast| (toast.message.clone(), toast.tone, toast.id));
        let downloads: Vec<(u64, TransferKind, String, u64, u64)> = self
            .downloads
            .iter()
            .map(|download| {
                (
                    download.id,
                    download.kind,
                    download.name.clone(),
                    download.written,
                    download.total_bytes,
                )
            })
            .collect();
        if toast.is_none() && downloads.is_empty() {
            return None;
        }
        let theme = Theme::current(cx);
        let mut column = div()
            .absolute()
            .left_0()
            .top(px(56.0))
            .w_full()
            .px(px(20.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.0));
        if let Some((message, tone, id)) = toast {
            let (status_icon, status_color) = match tone {
                ToastTone::Alert => ("icons/alert.svg", theme.danger),
                ToastTone::Success => ("icons/check.svg", theme.success),
            };
            column = column.child(
                div()
                    .id(SharedString::from(format!("toast-{id}")))
                    .occlude()
                    .max_w(px(560.0))
                    .min_w_0()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.raised)
                    .shadow_lg()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(sp(12.5))
                    .line_height(sp(16.0))
                    .text_color(theme.text)
                    .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                        this.set_toast_hovered(*hovering, cx);
                    }))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(icon(status_icon, 14.0, status_color))
                    .child(div().flex_1().min_w_0().child(SharedString::from(message)))
                    .child(
                        div()
                            .id(SharedString::from(format!("dismiss-toast-{id}")))
                            .tab_index(0)
                            .size(px(24.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_default()
                            .hover(|element| element.bg(theme.overlay))
                            .child(icon("icons/x.svg", 12.0, theme.text_tertiary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hide_toast();
                                cx.notify();
                                cx.stop_propagation();
                            })),
                    ),
            );
        }
        for (id, kind, name, written, total_bytes) in downloads {
            let fraction = if total_bytes > 0 {
                (written as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let percent = (fraction * 100.0).round() as u32;
            let (icon_path, card_prefix, cancel_prefix) = match kind {
                TransferKind::Download => {
                    ("icons/download.svg", "download-card", "cancel-download")
                }
                TransferKind::Upload => ("icons/cloud-upload.svg", "upload-card", "cancel-upload"),
            };
            column = column.child(
                div()
                    .id(SharedString::from(format!("{card_prefix}-{id}")))
                    .occlude()
                    .min_w(px(360.0))
                    .max_w(px(560.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.raised)
                    .shadow_lg()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(sp(12.5))
                    .text_color(theme.text)
                    .child(icon(icon_path, 14.0, theme.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme.text_tertiary)
                            .child(SharedString::from(format!("{percent}%"))),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{cancel_prefix}-{id}")))
                            .tab_index(0)
                            .size(px(24.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_default()
                            .hover(|element| element.bg(theme.overlay))
                            .child(icon("icons/x.svg", 12.0, theme.text_tertiary))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.cancel_download(id, cx);
                                cx.stop_propagation();
                            })),
                    ),
            );
        }
        Some(column.into_any_element())
    }
}

impl Render for Waku {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panels = self.settle_panel_slides(window);
        if panels.sliding {
            window.request_animation_frame();
        }
        self.sync_browser_webviews(cx);
        if self.fps_counter_visible {
            self.tick_fps(window);
        }
        if self.settings_page.is_some() {
            let command_palette = self.render_command_palette(window, cx);
            let commit_dialog = self.render_commit_dialog(cx);
            let project_delete_dialog = self.render_project_delete_dialog(cx);
            let right_panel_delete_confirm = self.render_right_panel_delete_confirm(cx);
            let right_panel_upload_confirm = self.render_right_panel_upload_confirm(cx);
            let daemon_replace_dialog = self.render_daemon_replace_dialog(window, cx);
            let git_graph_dialog = self.render_git_graph_dialog(cx);
            let remote_folder_picker = self.render_remote_folder_picker(window, cx);
            let toast = self.render_notifications(cx);
            let content = div()
                .relative()
                .size_full()
                .on_action(cx.listener(Self::toggle_command_palette_action))
                .child(self.render_settings(window, cx))
                .children(toast)
                .children(command_palette)
                .children(commit_dialog)
                .children(project_delete_dialog)
                .children(right_panel_delete_confirm)
                .children(right_panel_upload_confirm)
                .children(daemon_replace_dialog)
                .children(git_graph_dialog)
                .children(remote_folder_picker)
                .into_any_element();
            return self.render_window_frame(content, window, cx);
        }

        let theme = Theme::current(cx);
        let has_project = self.selected_project().is_some();
        let command_palette = self.render_command_palette(window, cx);
        let commit_dialog = self.render_commit_dialog(cx);
        let project_delete_dialog = self.render_project_delete_dialog(cx);
        let right_panel_delete_confirm = self.render_right_panel_delete_confirm(cx);
        let right_panel_upload_confirm = self.render_right_panel_upload_confirm(cx);
        let daemon_replace_dialog = self.render_daemon_replace_dialog(window, cx);
        let git_graph_dialog = self.render_git_graph_dialog(cx);
        let remote_folder_picker = self.render_remote_folder_picker(window, cx);
        let toast = self.render_notifications(cx);
        let bottom_panel_maximized = self.is_bottom_panel_maximized();
        let (center_toast, maximized_toast) = if bottom_panel_maximized {
            (None, toast)
        } else {
            (toast, None)
        };
        let center = if has_project {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .relative()
                .when(!bottom_panel_maximized, |center| {
                    center.child(
                        self.bottom_panel_pane
                            .clone()
                            .cached(StyleRefinement::default().size_full()),
                    )
                })
                .into_any_element()
        } else {
            self.render_empty_state(cx).into_any_element()
        };
        let content = div()
            .key_context(if bottom_panel_maximized {
                "Waku BottomPanelMaximized"
            } else {
                "Waku"
            })
            .on_action(cx.listener(Self::close_window_or_right_panel_tab_action))
            .on_action(cx.listener(Self::new_project_action))
            .on_action(cx.listener(Self::open_settings_action))
            .on_action(cx.listener(Self::toggle_sidebar_action))
            .on_action(cx.listener(Self::toggle_right_panel_action))
            .on_action(cx.listener(Self::toggle_bottom_panel_action))
            .on_action(cx.listener(Self::toggle_bottom_panel_maximize_action))
            .on_action(cx.listener(Self::toggle_files_surface_action))
            .on_action(cx.listener(Self::toggle_git_graph_surface_action))
            .on_action(cx.listener(Self::new_terminal_action))
            .on_action(cx.listener(Self::next_terminal_action))
            .on_action(cx.listener(Self::previous_terminal_action))
            .on_action(cx.listener(Self::split_terminal_right_action))
            .on_action(cx.listener(Self::split_terminal_down_action))
            .on_action(cx.listener(Self::close_terminal_pane_action))
            .on_action(cx.listener(Self::resize_terminal_pane_left_action))
            .on_action(cx.listener(Self::resize_terminal_pane_right_action))
            .on_action(cx.listener(Self::resize_terminal_pane_up_action))
            .on_action(cx.listener(Self::resize_terminal_pane_down_action))
            .on_action(cx.listener(Self::focus_terminal_pane_left_action))
            .on_action(cx.listener(Self::focus_terminal_pane_right_action))
            .on_action(cx.listener(Self::focus_terminal_pane_up_action))
            .on_action(cx.listener(Self::focus_terminal_pane_down_action))
            .on_action(cx.listener(Self::toggle_command_palette_action))
            .on_action(cx.listener(Self::toggle_fps_counter_action))
            .on_action(cx.listener(Self::save_right_panel_file_action))
            .on_action(cx.listener(Self::copy_selection_action))
            .on_action(cx.listener(Self::open_find_action))
            .on_action(cx.listener(Self::open_find_replace_action))
            .on_action(cx.listener(Self::close_find_action))
            .on_action(cx.listener(Self::find_next_action))
            .on_action(cx.listener(Self::find_previous_action))
            .on_action(cx.listener(Self::toggle_find_case_action))
            .on_action(cx.listener(Self::toggle_find_whole_word_action))
            .on_action(cx.listener(Self::toggle_find_regex_action))
            .on_action(cx.listener(Self::replace_all_matches_action))
            .capture_any_mouse_down(cx.listener(Self::navigation_mouse_down))
            .on_mouse_move(cx.listener(Self::resize_panel_mouse_move))
            .on_mouse_move(cx.listener(Self::split_divider_mouse_move))
            .capture_any_mouse_up(cx.listener(Self::finish_panel_resize))
            .capture_any_mouse_up(cx.listener(Self::finish_split_divider_drag))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .text_color(theme.text)
            .font_family(".SystemUIFont")
            .child(self.render_header(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .flex()
                    .when(panels.sidebar > 0.0, |root| {
                        root.child(
                            div()
                                .h_full()
                                .flex_none()
                                .w(px(panels.sidebar))
                                .when(panels.sidebar_sliding, |element| element.overflow_hidden())
                                .child(
                                    self.sidebar_pane.clone().cached(
                                        StyleRefinement::default()
                                            .w(px(panels.sidebar_content))
                                            .h_full()
                                            .flex_none(),
                                    ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .bg(theme.surface)
                            .when(panels.sidebar > 0.0, |element| {
                                element.border_l_1().border_color(theme.sidebar_border)
                            })
                            .child(center)
                            .when(has_project, |element| {
                                element.child(self.render_workspace_footer(cx))
                            })
                            .relative()
                            .children(center_toast)
                            .when(self.sidebar_visible, |element| {
                                element.child(self.render_panel_resize_handle(
                                    "sidebar-resize-handle",
                                    PanelResizeTarget::Sidebar,
                                    cx,
                                ))
                            }),
                    )
                    .when(panels.right_panel > 0.0, |root| {
                        root.child(
                            div()
                                .h_full()
                                .flex_none()
                                .w(px(panels.right_panel))
                                .flex()
                                .relative()
                                .when(panels.right_panel_sliding, |element| {
                                    element.overflow_hidden()
                                })
                                .child(
                                    self.right_panel_pane.clone().cached(
                                        StyleRefinement::default()
                                            .absolute()
                                            .top_0()
                                            .right_0()
                                            .w(px(panels.right_panel_content))
                                            .h_full(),
                                    ),
                                ),
                        )
                    })
                    .when(panels.files_panel > 0.0, |root| {
                        root.child(
                            self.files_panel_pane.clone().cached(
                                StyleRefinement::default()
                                    .w(px(panels.files_panel))
                                    .h_full()
                                    .flex_none(),
                            ),
                        )
                    })
                    .when(bottom_panel_maximized, |root| {
                        root.child(
                            div()
                                .id("bottom-panel-maximized-layer")
                                .occlude()
                                .absolute()
                                .inset_0()
                                .overflow_hidden()
                                .bg(theme.surface)
                                .child(
                                    self.bottom_panel_pane
                                        .clone()
                                        .cached(StyleRefinement::default().size_full()),
                                ),
                        )
                    })
                    .children(maximized_toast),
            )
            .children(command_palette)
            .children(commit_dialog)
            .children(project_delete_dialog)
            .children(right_panel_delete_confirm)
            .children(right_panel_upload_confirm)
            .children(daemon_replace_dialog)
            .children(git_graph_dialog)
            .children(remote_folder_picker)
            .children(
                self.image_viewer
                    .clone()
                    .map(|viewer| div().absolute().inset_0().occlude().child(viewer)),
            )
            .into_any_element();

        self.render_window_frame(content, window, cx)
    }
}
