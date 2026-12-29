use super::*;

pub fn init(cx: &mut App) {
    use gpui::KeyBinding;
    let search = Some("CommandPalette > TextInput");
    cx.bind_keys([
        KeyBinding::new("down", SelectNextEntry, search),
        KeyBinding::new("up", SelectPreviousEntry, search),
        KeyBinding::new("enter", ConfirmEntry, search),
        KeyBinding::new("escape", DismissMenu, search),
    ]);
}

pub(super) struct CommandPaletteUi {
    pub(super) input: Entity<TextInput>,
    pub(super) query: String,
    pub(super) highlight: Option<usize>,
    pub(super) scroll: ScrollHandle,
}

impl CommandPaletteUi {
    pub(super) fn new(input: Entity<TextInput>) -> Self {
        Self {
            input,
            query: String::new(),
            highlight: None,
            scroll: ScrollHandle::new(),
        }
    }
}

struct PaletteCommand {
    label: String,
    detail: Option<String>,
    icon: &'static str,
    keywords: String,
    run: Box<dyn Fn(&mut Waku, &mut Window, &mut Context<Waku>)>,
}

impl Waku {
    pub(super) fn command_palette_query_edited(&mut self, query: &str, cx: &mut Context<Self>) {
        self.command_palette.query = query.to_owned();
        self.command_palette.highlight = (!query.trim().is_empty()).then_some(0);
        self.command_palette
            .scroll
            .set_offset(gpui::Point::default());
        cx.notify();
    }

    pub(super) fn toggle_command_palette_action(
        &mut self,
        _: &ToggleCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.command_palette_open {
            self.close_command_palette(window, cx);
            return;
        }
        self.command_palette_open = true;
        self.command_palette.query.clear();
        self.command_palette.highlight = None;
        self.command_palette
            .input
            .update(cx, |input, cx| input.clear(cx));
        let focus = self.command_palette.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette_open {
            self.command_palette_open = false;
            if self.settings_page.is_some() {
                window.focus(&self.settings_focus, cx);
            } else {
                window.focus(&self.primary_workspace_focus(cx), cx);
            }
            cx.notify();
        }
    }

    fn command_palette_commands(&self) -> Vec<PaletteCommand> {
        let mut commands = Vec::new();
        let mut push =
            |label: String,
             detail: Option<String>,
             icon: &'static str,
             keywords: &str,
             action: Box<dyn Fn(&mut Waku, &mut Window, &mut Context<Waku>)>| {
                commands.push(PaletteCommand {
                    label,
                    detail,
                    icon,
                    keywords: keywords.to_owned(),
                    run: action,
                });
            };

        push(
            tr!("project.add_project"),
            None,
            "icons/folder-new.svg",
            "new project open folder add",
            Box::new(move |this, _, cx| this.add_project(cx)),
        );

        push(
            tr!("menu.new_terminal"),
            None,
            "icons/terminal-square.svg",
            "terminal shell new",
            Box::new(move |this, _, cx| this.open_bottom_panel_terminal(cx)),
        );

        push(
            tr!("terminal.restore_sessions"),
            None,
            "icons/rotate-cw.svg",
            "restore terminals workspace shell",
            Box::new(move |this, _, cx| this.restore_detached_terminals(cx)),
        );

        push(
            tr!("menu.toggle_sidebar"),
            Some(tr!("menu.toggle_sidebar")),
            "icons/panel-left.svg",
            "sidebar hide show",
            Box::new(move |this, _, cx| this.toggle_sidebar(cx)),
        );

        push(
            tr!("right_panel.files"),
            None,
            "icons/folder.svg",
            "files explorer surface",
            Box::new(move |this, _, cx| {
                this.toggle_right_panel_surface(RightPanelSurface::Files, cx);
            }),
        );

        push(
            tr!("right_panel.diff"),
            None,
            "icons/file-diff.svg",
            "diff changes review",
            Box::new(move |this, _, cx| {
                this.toggle_right_panel_surface(RightPanelSurface::Diff, cx);
            }),
        );

        push(
            tr!("right_panel.git_graph"),
            None,
            "icons/git-branch.svg",
            "git graph history commits",
            Box::new(move |this, _, cx| {
                this.toggle_right_panel_surface(RightPanelSurface::GitGraph, cx);
            }),
        );

        push(
            tr!("menu.toggle_bottom_panel_maximize"),
            None,
            "icons/maximize.svg",
            "maximize terminal panel",
            Box::new(move |this, _, cx| this.toggle_bottom_panel_maximize(cx)),
        );

        push(
            tr!("menu.toggle_fps_counter"),
            None,
            "icons/gauge.svg",
            "fps frame rate counter",
            Box::new(move |this, _, cx| {
                this.fps_counter_visible = !this.fps_counter_visible;
                cx.notify();
            }),
        );
        for (page, label_key, icon, keywords) in [
            (
                SettingsPage::General,
                "settings.general",
                "icons/settings.svg",
                "settings general",
            ),
            (
                SettingsPage::Appearance,
                "settings.appearance",
                "icons/appearance.svg",
                "settings appearance theme language font",
            ),
            (
                SettingsPage::Daemon,
                "settings.daemon",
                "icons/server.svg",
                "settings daemon port token",
            ),
            (
                SettingsPage::Connections,
                "settings.connections",
                "icons/globe.svg",
                "settings connections ssh wsl host",
            ),
        ] {
            push(
                tr!(label_key),
                Some(tr!("common.settings")),
                icon,
                keywords,
                Box::new(move |this, window, cx| this.show_settings(page, window, cx)),
            );
        }
        for project in self
            .state
            .projects
            .iter()
            .filter(|project| self.state.project_is_open(project.id))
        {
            let project_id = project.id;
            let host = self.hosts.ownership.project(project_id);
            let host_label = if host == HostKey::Local {
                tr!("connections.local")
            } else {
                self.hosts
                    .get(&host)
                    .map(|h| h.name.clone())
                    .unwrap_or_default()
            };

            push(
                project.display_name(),
                Some(host_label),
                "icons/folder.svg",
                "project folder workspace open",
                Box::new(move |this, _, cx| {
                    this.select_project(project_id, cx);
                }),
            );
        }
        commands
    }

    fn filtered_commands(&self) -> Vec<PaletteCommand> {
        let query = self.command_palette.query.trim().to_lowercase();
        self.command_palette_commands()
            .into_iter()
            .filter(|command| {
                query.is_empty()
                    || command.label.to_lowercase().contains(&query)
                    || command.keywords.contains(&query)
            })
            .collect()
    }

    fn move_palette_selection(&mut self, down: bool, count: usize, cx: &mut Context<Self>) {
        if count == 0 {
            return;
        }
        let next = match (self.command_palette.highlight, down) {
            (Some(index), true) => (index + 1) % count,
            (None, true) => 0,
            (index, false) => (index.unwrap_or(0) + count - 1) % count,
        };
        self.command_palette.highlight = Some(next);
        self.command_palette.scroll.scroll_to_item(next);
        cx.notify();
    }

    fn run_command(
        &mut self,
        command: &PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = None;
        self.close_command_palette(window, cx);
        (command.run)(self, window, cx);
    }

    pub(super) fn render_command_palette(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.command_palette_open {
            return None;
        }
        let theme = Theme::current(cx);
        let commands = Rc::new(self.filtered_commands());
        let count = commands.len();
        let highlight = self
            .command_palette
            .highlight
            .filter(|index| *index < count);

        let mut list = div()
            .id("command-palette-list")
            .max_h(px(360.0))
            .overflow_y_scroll()
            .track_scroll(&self.command_palette.scroll)
            .flex()
            .flex_col()
            .p(px(4.0));
        for (row_index, command) in commands.iter().enumerate() {
            let row_selected = highlight == Some(row_index);
            let label = command.label.clone();
            let detail = command.detail.clone();
            let icon_path = command.icon;
            let commands = commands.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!(
                        "command-palette-row-{row_index}"
                    )))
                    .flex_none()
                    .h(px(32.0))
                    .px(px(9.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .cursor_default()
                    .when(row_selected, |element| element.bg(theme.overlay_strong))
                    .hover(|element| element.bg(theme.overlay))
                    .child(icon(icon_path, 14.0, theme.text_tertiary))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(sp(13.0))
                            .text_color(theme.text)
                            .child(SharedString::from(label)),
                    )
                    .when_some(detail, |element, detail| {
                        element.child(
                            div()
                                .flex_none()
                                .text_size(sp(12.0))
                                .text_color(theme.text_tertiary)
                                .child(SharedString::from(detail)),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_command(&commands[row_index], window, cx);
                    })),
            );
        }
        if count == 0 {
            list = list.child(
                div()
                    .h(px(64.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(sp(12.5))
                    .text_color(theme.text_tertiary)
                    .child(tr!("command_palette.no_results")),
            );
        }
        Some(
            div()
                .id("command-palette-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .pt(px(72.0))
                .bg(gpui::Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.28,
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_command_palette(window, cx);
                    }),
                )
                .key_context("CommandPalette")
                .on_action(cx.listener(|this, _: &DismissMenu, window, cx| {
                    this.close_command_palette(window, cx)
                }))
                .on_action(cx.listener(move |this, _: &SelectNextEntry, _, cx| {
                    this.move_palette_selection(true, count, cx)
                }))
                .on_action(cx.listener(move |this, _: &SelectPreviousEntry, _, cx| {
                    this.move_palette_selection(false, count, cx)
                }))
                .on_action(cx.listener(move |this, _: &ConfirmEntry, window, cx| {
                    if let Some(command) = commands.get(this.command_palette.highlight.unwrap_or(0))
                    {
                        this.run_command(command, window, cx);
                    }
                }))
                .child(
                    div()
                        .w(px(560.0))
                        .max_h(px(460.0))
                        .rounded(px(13.0))
                        .border_1()
                        .border_color(theme.border_strong)
                        .bg(theme.raised)
                        .shadow_lg()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .h(px(46.0))
                                .px(px(14.0))
                                .flex()
                                .items_center()
                                .gap(px(9.0))
                                .border_b_1()
                                .border_color(theme.border)
                                .child(icon("icons/search.svg", 15.0, theme.text_tertiary))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(self.command_palette.input.clone()),
                                ),
                        )
                        .child(list),
                )
                .into_any_element(),
        )
    }
}
