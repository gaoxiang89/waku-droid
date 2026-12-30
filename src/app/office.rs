//! Read-only Office (`.docx`, `.xlsx`) preview and live CSV/TSV table preview.
mod parse;
#[cfg(test)]
mod tests;
use super::*;
use crate::ui::ActivationExt as _;
use gpui::{ListAlignment, ListState, ScrollDelta, ScrollStrategy, UniformListScrollHandle, uniform_list};
use parse::{Content, Sheet};

pub(super) fn supports(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("docx") || ext.eq_ignore_ascii_case("xlsx")
    })
}

pub(super) fn is_delimited_table(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("csv") || ext.eq_ignore_ascii_case("tsv")
    })
}

fn delimiter_for_path(path: &str) -> u8 {
    if path
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("tsv"))
    {
        b'\t'
    } else {
        b','
    }
}

#[derive(PartialEq)]
struct Key {
    host: HostKey,
    generation: u64,
    root: PathBuf,
    path: String,
}

pub(super) struct CachedPreview {
    key: Rc<Key>,
    state: State,
    index: usize,
    /// When reloading an already-open workbook (e.g., from workspace watch),
    /// remember which sheet index was active so the user does not jump back to
    /// sheet 0.
    preferred_index: usize,
}

pub(super) struct CsvPreview {
    path: String,
    source: SharedString,
    sheet: Arc<Sheet>,
    truncated: bool,
    grid: Grid,
}

enum State {
    Loading(gpui::Task<()>),
    Failed(String),
    Word {
        view: Rc<RefCell<MarkdownView>>,
        list: ListState,
        bar: Rc<ScrollbarState>,
        truncated: bool,
        images: md::render::ImageLoader,
    },
    Excel {
        sheets: Vec<Arc<Sheet>>,
        truncated: bool,
        grid: Grid,
    },
}

struct Grid {
    row: usize,
    col: usize,
    left: usize,
    scroll: UniformListScrollHandle,
    bar: Rc<ScrollbarState>,
}
impl Grid {
    fn new() -> Self {
        Self {
            row: 0,
            col: 0,
            left: 0,
            scroll: UniformListScrollHandle::new(),
            bar: ScrollbarState::new(),
        }
    }
}

fn column(mut c: usize) -> String {
    let mut name = String::new();
    loop {
        name.insert(0, (b'A' + (c % 26) as u8) as char);
        if c < 26 {
            return name;
        }
        c = c / 26 - 1;
    }
}

fn display(value: &str) -> String {
    if value.len() <= 512 {
        value.to_owned()
    } else {
        format!("{}…", &value[..value.floor_char_boundary(512)])
    }
}

impl CachedPreview {
    fn ready(data: Content, preferred_index: usize) -> (State, usize) {
        match data {
            Content::Workbook { sheets, truncated } => {
                let index = preferred_index.min(sheets.len().saturating_sub(1));
                (
                    State::Excel {
                        sheets: sheets.into_iter().map(Arc::new).collect(),
                        truncated,
                        grid: Grid::new(),
                    },
                    index,
                )
            }
            Content::Document {
                markdown,
                truncated,
                images,
            } => {
                let mut view = MarkdownView::new();
                view.set_text(&markdown, false);
                let block_count = view.block_count();
                let list = ListState::new(block_count, ListAlignment::Top, px(360.0));
                let images = Rc::new(move |path: &md::image_path::ImagePath| {
                    images
                        .get(&path.path)
                        .cloned()
                        .map(gpui::ImageSource::from)
                        .unwrap_or_else(|| gpui::ImageSource::Custom(Arc::new(|_, _| None)))
                });
                (
                    State::Word {
                        view: Rc::new(RefCell::new(view)),
                        list,
                        bar: ScrollbarState::new(),
                        truncated,
                        images,
                    },
                    0,
                )
            }
        }
    }
}

#[derive(Clone, Copy)]
enum GridTarget {
    Office,
    Csv,
}

#[derive(Clone, Copy)]
enum Action {
    Refresh,
    Previous,
    Next,
    SelectSheet(usize),
    Left(GridTarget),
    Right(GridTarget),
    Copy(GridTarget),
}

impl Waku {
    fn discard_office_preview(&mut self, cx: &mut Context<Self>) {
        // Releasing a large sparse grid can free hundreds of thousands of strings.
        if let Some(CachedPreview {
            state: State::Excel { sheets, .. },
            ..
        }) = self.office_preview.take()
        {
            cx.background_executor()
                .spawn(async move { drop(sheets) })
                .detach();
        }
    }

    pub(super) fn reload_office_preview(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        let matches = self
            .office_preview
            .as_ref()
            .is_some_and(|p| p.key.path == relative_path && !matches!(p.state, State::Loading(_)));
        if !matches {
            return;
        }
        let preferred_index = self.office_preview.as_ref().map_or(0, |p| p.index);
        self.start_office_preview_load(relative_path.to_owned(), preferred_index, cx);
        cx.notify();
    }

    fn start_office_preview_load(
        &mut self,
        path: String,
        preferred_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.selected_workspace_path() else {
            return;
        };
        let host = self.selected_host_key();
        let generation = self.hosts.get(&host).map_or(0, |h| h.generation);
        let key = Rc::new(Key {
            host,
            generation,
            root: root.to_owned(),
            path: path.clone(),
        });
        let token = key.clone();
        self.discard_office_preview(cx);
        let workspace = self.workspace_client();
        let task = cx.spawn(async move |weak, cx| {
            let root = token.root.clone();
            let path = token.path.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let bytes =
                        markdown_images::read_workspace_bytes(&workspace, &root, &path, 24 << 20)?;
                    parse::parse(&bytes, path.to_ascii_lowercase().ends_with(".xlsx"))
                })
                .await;
            weak.update(cx, move |this, cx| {
                let Some(p) = this
                    .office_preview
                    .as_mut()
                    .filter(|p| Rc::ptr_eq(&p.key, &token))
                else {
                    return;
                };
                match result {
                    Ok(data) => {
                        let (state, index) = CachedPreview::ready(data, p.preferred_index);
                        p.state = state;
                        p.index = index;
                    }
                    Err(e) => p.state = State::Failed(format!("{e:#}")),
                }
                cx.notify();
            })
            .ok();
        });
        self.office_preview = Some(CachedPreview {
            key,
            index: 0,
            preferred_index,
            state: State::Loading(task),
        });
        self.file_preview_selection = TranscriptSelection::default();
    }

    fn grid_for_target_mut(&mut self, target: GridTarget) -> Option<(&Sheet, &mut Grid)> {
        match target {
            GridTarget::Office => {
                let preview = self.office_preview.as_mut()?;
                let index = preview.index;
                let State::Excel { sheets, grid, .. } = &mut preview.state else {
                    return None;
                };
                Some((sheets.get(index)?.as_ref(), grid))
            }
            GridTarget::Csv => {
                let csv = self.csv_preview.as_mut()?;
                Some((csv.sheet.as_ref(), &mut csv.grid))
            }
        }
    }

    fn office_action(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Refresh => {
                let path_and_index = self
                    .office_preview
                    .as_ref()
                    .map(|p| (p.key.path.clone(), p.index));
                if let Some((path, preferred_index)) = path_and_index {
                    self.start_office_preview_load(path, preferred_index, cx);
                } else {
                    self.discard_office_preview(cx);
                }
            }
            Action::Previous | Action::Next | Action::SelectSheet(_) => {
                let Some(preview) = self.office_preview.as_mut() else {
                    return;
                };
                let index = &mut preview.index;
                if let State::Excel { sheets, grid, .. } = &mut preview.state {
                    let next = match action {
                        Action::Previous => index.saturating_sub(1),
                        Action::Next => (*index + 1).min(sheets.len() - 1),
                        Action::SelectSheet(i) => i.min(sheets.len() - 1),
                        _ => return,
                    };
                    if next != *index {
                        *index = next;
                        *grid = Grid::new();
                    }
                }
            }
            Action::Left(target) => {
                if let Some((_, grid)) = self.grid_for_target_mut(target) {
                    grid.left = grid.left.saturating_sub(1);
                }
            }
            Action::Right(target) => {
                if let Some((sheet, grid)) = self.grid_for_target_mut(target) {
                    grid.left = (grid.left + 1).min(sheet.cols - 1);
                }
            }
            Action::Copy(target) => {
                if let Some((sheet, grid)) = self.grid_for_target_mut(target) {
                    let value = sheet
                        .cells
                        .get(&(grid.row, grid.col))
                        .map_or("", AsRef::as_ref);
                    cx.write_to_clipboard(ClipboardItem::new_string(value.to_owned()));
                }
            }
        }
        cx.notify();
    }

    fn office_button(
        &self,
        id: &'static str,
        label: String,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus(id, cx);
        div()
            .id(id)
            .track_focus(&focus)
            .tab_index(0)
            .flex_none()
            .min_w(px(26.))
            .h(px(26.))
            .px(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_default()
            .hover(|s| s.bg(theme.overlay))
            .focus_visible(|s| s.border_1().border_color(theme.accent))
            .child(label)
            .on_activation(cx, move |this, _, cx| this.office_action(action, cx))
    }

    pub(super) fn render_delimited_table_preview(
        &mut self,
        relative_path: &str,
        editor_state: &Entity<TextInput>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let content_shared = editor_state.read(cx).content_shared();
        let needs_parse = !self
            .csv_preview
            .as_ref()
            .is_some_and(|cache| cache.path == relative_path && cache.source == content_shared);
        if needs_parse {
            let delimiter = delimiter_for_path(relative_path);
            let name = relative_path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(relative_path)
                .to_owned();
            let (sheet, truncated) = parse::parse_delimited(&content_shared, delimiter, name);
            let grid = self
                .csv_preview
                .take()
                .filter(|cache| cache.path == relative_path)
                .map(|mut cache| {
                    cache.grid.row = cache.grid.row.min(sheet.rows.saturating_sub(1));
                    cache.grid.col = cache.grid.col.min(sheet.cols.saturating_sub(1));
                    cache.grid.left = cache.grid.left.min(sheet.cols.saturating_sub(1));
                    cache.grid
                })
                .unwrap_or_else(Grid::new);
            self.csv_preview = Some(CsvPreview {
                path: relative_path.to_owned(),
                source: content_shared,
                sheet: Arc::new(sheet),
                truncated,
                grid,
            });
        }
        let csv = self.csv_preview.as_ref().unwrap();
        let theme = Theme::current(cx);
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.surface)
            .text_size(sp(12.5))
            .text_color(theme.text)
            .when(csv.truncated, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .py(px(4.))
                        .bg(theme.overlay)
                        .border_b_1()
                        .border_color(theme.border)
                        .text_size(sp(11.5))
                        .text_color(theme.text_secondary)
                        .child(tr!("files.preview_truncated")),
                )
            })
            .child(self.render_sheet(csv.sheet.clone(), &csv.grid, GridTarget::Csv, width, cx))
    }

    pub(super) fn render_office_preview(
        &mut self,
        path: String,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let Some(root) = self.selected_workspace_path() else {
            return div().child(tr!("files.no_project_is_open"));
        };
        let host = self.selected_host_key();
        let generation = self.hosts.get(&host).map_or(0, |h| h.generation);
        if !self.office_preview.as_ref().is_some_and(|p| {
            p.key.host == host
                && p.key.generation == generation
                && p.key.path == path
                && p.key.root == root
        }) {
            self.start_office_preview_load(path.clone(), 0, cx);
        }
        let preview = self.office_preview.as_ref().unwrap();
        let index = preview.index;
        let mut pane = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.surface)
            .text_size(sp(12.5))
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .px(px(16.))
                    .h(px(PANEL_TOOLBAR_HEIGHT))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(file_icon(right_panel::file_icon_for_path(&path), 13.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text_secondary)
                            .child(path.clone()),
                    )
                    .child(self.office_button(
                        "office-refresh",
                        tr!("common.refresh"),
                        Action::Refresh,
                        cx,
                    )),
            );
        match &preview.state {
            State::Loading(_task) => {
                return pane.child(
                    div()
                        .p(px(16.))
                        .text_color(theme.text_secondary)
                        .child(tr!("files.loading_file")),
                );
            }
            State::Failed(error) => {
                let message = format!("{}\n{error}", tr!("files.office_failed"));
                return pane.child(self.render_file_error_placeholder(&path, &message, cx));
            }
            State::Word {
                view,
                list,
                bar,
                truncated,
                images,
            } => {
                if *truncated {
                    pane = pane.child(
                        div()
                            .flex_none()
                            .px(px(12.))
                            .py(px(4.))
                            .bg(theme.overlay)
                            .border_b_1()
                            .border_color(theme.border)
                            .text_size(sp(11.5))
                            .text_color(theme.text_secondary)
                            .child(tr!("files.preview_truncated")),
                    );
                }
                let palette = MarkdownPalette::from_theme(&theme);
                let metrics =
                    MarkdownMetrics::document(self.state.ui_font_size, self.state.code_font_size);
                let content_width = (width - 32.0).max(200.0);
                let row_id: Rc<str> = Rc::from(format!("word-{path}"));
                let selection = self.file_preview_selection.clone();
                let image_handler = Self::image_preview_handler(cx);
                let link_handler = self.markdown_link_handler.clone();
                let images = images.clone();
                let view_ref = view.clone();
                let block_count = view.borrow().block_count();
                let text_color = theme.text;
                let blocks_list = gpui::list(list.clone(), move |ix, _, _| {
                    let view_borrow = view_ref.borrow();
                    let ctx =
                        MarkdownCtx::new(row_id.clone(), &palette, metrics, selection.clone())
                            .with_content_width(content_width)
                            .with_math_enabled(false)
                            .with_image_handler(image_handler.clone())
                            .with_link_handler(link_handler.clone())
                            .with_images(md::image_path::ImageBase::directory("/"), images.clone());
                    let Some(block) = view_borrow.render_top_block(ix, &ctx) else {
                        return div().into_any_element();
                    };
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(16.0))
                        .when(ix == 0, |el| el.pt(px(14.0)))
                        .when(ix + 1 == block_count, |el| el.pb(px(24.0)))
                        .text_color(text_color)
                        .child(block)
                        .into_any_element()
                })
                .size_full();
                let selection_input = {
                    let selection = self.file_preview_selection.clone();
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            md::render::install_selection_input(window, &selection)
                        },
                    )
                    .absolute()
                    .w(px(0.0))
                    .h(px(0.0))
                };
                let focus = self.transcript_control_focus("word-body", cx);
                let focus_click = focus.clone();
                pane.child(
                    div()
                        .id("word-body")
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .track_focus(&focus)
                        .tab_index(0)
                        .focus_visible(|s| s.border_1().border_color(theme.accent))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            window.focus(&focus_click, cx);
                        })
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                            let Some(CachedPreview {
                                state: State::Word { list, .. },
                                ..
                            }) = this.office_preview.as_ref()
                            else {
                                return;
                            };
                            let page = f32::from(list.viewport_bounds().size.height).max(240.0);
                            match event.keystroke.key.as_str() {
                                "up" => list.scroll_by(px(-48.0)),
                                "down" => list.scroll_by(px(48.0)),
                                "pageup" => list.scroll_by(px(-page * 0.85)),
                                "space" if event.keystroke.modifiers.shift => {
                                    list.scroll_by(px(-page * 0.85))
                                }
                                "pagedown" | "space" => list.scroll_by(px(page * 0.85)),
                                "home" => list.scroll_to(gpui::ListOffset {
                                    item_ix: 0,
                                    offset_in_item: px(0.0),
                                }),
                                "end" => list.scroll_to_end(),
                                _ => return,
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(md::render::frame_reset(self.file_preview_selection.clone()))
                        .child(blocks_list)
                        .child(selection_input)
                        .child(scrollbar::vertical(list, bar)),
                )
            }
            State::Excel {
                sheets,
                truncated,
                grid,
            } => {
                let count = sheets.len();
                let sheet_tabs = div()
                    .id("excel-sheet-tabs")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_x_scroll()
                    .children(sheets.iter().enumerate().map(|(i, sheet)| {
                        let active = i == index;
                        div()
                            .id(("excel-sheet-tab", i))
                            .flex_none()
                            .h(px(24.))
                            .px(px(8.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .cursor_default()
                            .text_size(sp(12.))
                            .when(active, |d| {
                                d.bg(theme.surface)
                                    .text_color(theme.text)
                                    .font_weight(FontWeight::MEDIUM)
                                    .border_1()
                                    .border_color(theme.border)
                            })
                            .when(!active, |d| {
                                d.text_color(theme.text_secondary)
                                    .hover(|s| s.bg(theme.surface))
                            })
                            .child(sheet.name.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.office_action(Action::SelectSheet(i), cx);
                            }))
                    }));
                pane = pane.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .h(px(34.))
                        .bg(theme.overlay)
                        .border_b_1()
                        .border_color(theme.border)
                        .when(count > 1 && index > 0, |d| {
                            d.child(self.office_button(
                                "office-prev",
                                "‹".into(),
                                Action::Previous,
                                cx,
                            ))
                        })
                        .child(sheet_tabs)
                        .when(count > 1 && index + 1 < count, |d| {
                            d.child(self.office_button(
                                "office-next",
                                "›".into(),
                                Action::Next,
                                cx,
                            ))
                        })
                        .when(*truncated, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(sp(11.))
                                    .text_color(theme.text_secondary)
                                    .child(tr!("files.preview_truncated")),
                            )
                        }),
                );
                pane.child(self.render_sheet(
                    sheets[index].clone(),
                    grid,
                    GridTarget::Office,
                    width,
                    cx,
                ))
            }
        }
    }

    fn render_sheet(
        &self,
        sheet: Arc<Sheet>,
        grid: &Grid,
        target: GridTarget,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus(
            match target {
                GridTarget::Office => "excel-grid",
                GridTarget::Csv => "csv-grid",
            },
            cx,
        );
        let visible = (((width - 62.) / 112.).floor() as usize)
            .max(1)
            .min(sheet.cols);
        let left = grid.left.min(sheet.cols - visible);
        let selected = (grid.row, grid.col);
        let value = sheet.cells.get(&selected).map_or("", AsRef::as_ref);
        let controls = div()
            .flex()
            .flex_none()
            .h(px(34.))
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("{}{}", column(grid.col), grid.row + 1)),
            )
            .child(div().min_w_0().flex_1().truncate().child(display(value)))
            .child(self.office_button("excel-copy", tr!("common.copy"), Action::Copy(target), cx))
            .when(left > 0, |d| {
                d.child(self.office_button(
                    "excel-left",
                    "←".into(),
                    Action::Left(target),
                    cx,
                ))
            })
            .when(left + visible < sheet.cols, |d| {
                d.child(self.office_button(
                    "excel-right",
                    "→".into(),
                    Action::Right(target),
                    cx,
                ))
            });
        let cell = move || {
            div()
                .min_w_0()
                .flex_1()
                .h(px(26.))
                .px(px(6.))
                .line_height(px(26.))
                .truncate()
                .border_b_1()
                .border_r_1()
                .border_color(theme.border)
        };
        let gutter = move || {
            div()
                .flex_none()
                .w(px(56.))
                .h(px(26.))
                .line_height(px(26.))
                .px(px(6.))
                .bg(theme.overlay)
                .text_color(theme.text_secondary)
                .border_b_1()
                .border_r_1()
                .border_color(theme.border)
        };
        let header = div()
            .flex()
            .flex_none()
            .bg(theme.overlay)
            .child(gutter())
            .children((left..left + visible).map(|col| cell().child(column(col))));
        let weak = cx.weak_entity();
        let row_focus = focus.clone();
        let rows = uniform_list("excel-rows", sheet.rows, move |range, _, _| {
            range
                .map(|r| {
                    let mut row = div()
                        .flex()
                        .w_full()
                        .h(px(26.))
                        .child(gutter().child((r + 1).to_string()));
                    for col in left..left + visible {
                        let weak = weak.clone();
                        let focus = row_focus.clone();
                        let value = sheet.cells.get(&(r, col)).map_or("", AsRef::as_ref);
                        row = row.child(
                            cell()
                                .id(("excel-cell", r * 16384 + col))
                                .when(selected == (r, col), |d| {
                                    d.bg(theme.overlay_strong)
                                        .border_1()
                                        .border_color(theme.accent)
                                        .font_weight(FontWeight::BOLD)
                                })
                                .child(display(value))
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    window.focus(&focus, cx);
                                    weak.update(cx, |this, cx| {
                                        if let Some((_, grid)) = this.grid_for_target_mut(target) {
                                            grid.row = r;
                                            grid.col = col;
                                            cx.notify();
                                        }
                                    })
                                    .ok();
                                }),
                        );
                    }
                    row
                })
                .collect()
        })
        .size_full()
        .track_scroll(&grid.scroll);
        let scroll = grid.scroll.0.borrow().base_handle.clone();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .min_h_0()
            .child(controls)
            .child(
                div()
                    .id("excel-grid")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .track_focus(&focus)
                    .tab_index(0)
                    .focus_visible(|s| s.border_1().border_color(theme.accent))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        let mods = &event.keystroke.modifiers;
                        if event.keystroke.key.as_str() == "c" && (mods.control || mods.platform) {
                            this.office_action(Action::Copy(target), cx);
                            cx.stop_propagation();
                            return;
                        }
                        let Some((sheet, grid)) = this.grid_for_target_mut(target) else {
                            return;
                        };
                        let rows = sheet.rows;
                        let cols = sheet.cols;
                        match event.keystroke.key.as_str() {
                            "up" => grid.row = grid.row.saturating_sub(1),
                            "down" => grid.row = (grid.row + 1).min(rows - 1),
                            "left" => grid.col = grid.col.saturating_sub(1),
                            "right" => grid.col = (grid.col + 1).min(cols - 1),
                            "home" => {
                                grid.col = 0;
                                if mods.control || mods.platform {
                                    grid.row = 0;
                                }
                            }
                            "end" => {
                                grid.col = cols - 1;
                                if mods.control || mods.platform {
                                    grid.row = rows - 1;
                                }
                            }
                            "pageup" => grid.row = grid.row.saturating_sub(20),
                            "pagedown" => grid.row = (grid.row + 20).min(rows - 1),
                            _ => return,
                        }
                        grid.left = left
                            .min(grid.col)
                            .max((grid.col + 1).saturating_sub(visible));
                        grid.scroll.scroll_to_item(grid.row, ScrollStrategy::Center);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .on_scroll_wheel(cx.listener(
                        move |this, event: &gpui::ScrollWheelEvent, _, cx| {
                            let (x, y) = match event.delta {
                                ScrollDelta::Pixels(d) => (f32::from(d.x), f32::from(d.y)),
                                ScrollDelta::Lines(d) => (d.x, d.y),
                            };
                            let delta = if event.modifiers.shift && x == 0. {
                                y
                            } else {
                                x
                            };
                            if delta != 0. && (event.modifiers.shift || x.abs() > y.abs()) {
                                this.office_action(
                                    if delta > 0. {
                                        Action::Left(target)
                                    } else {
                                        Action::Right(target)
                                    },
                                    cx,
                                );
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .child(header)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(rows)
                            .child(scrollbar::vertical(&scroll, &grid.bar)),
                    ),
            )
    }
}
