//! Image viewer with pan, zoom, and optional transparency checkerboard.
//!
//! Used in two places: as a window-sized modal lightbox (for Markdown and Word
//! images, or expanded from a file tab) and inline inside the right panel's
//! file tab (for standalone raster images and SVG previews). Pan and zoom only
//! invalidate this view, never the outer workspace.
use super::*;
use gpui::{PaintQuad, Point, StyledImage, fill, relative, rgba};

impl Waku {
    pub(super) fn open_image_viewer(
        &mut self,
        source: gpui::ImageSource,
        checkerboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let buttons = std::array::from_fn(|_| cx.focus_handle());
        let previous = window.focused(cx);
        window.focus(&buttons[1], cx);
        self.image_viewer = Some(cx.new(|cx| ImageViewer {
            owner,
            source,
            mode: ViewerMode::Modal { previous },
            viewport_focus: cx.focus_handle(),
            buttons,
            bounds: Rc::default(),
            drag: None,
            transform: Transform::default(),
            checkerboard,
        }));
        cx.notify();
    }

    pub(super) fn image_preview_handler(cx: &Context<Self>) -> md::render::ImageHandler {
        let owner = cx.entity().downgrade();
        Rc::new(move |source, window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.open_image_viewer(source, false, window, cx);
            });
        })
    }
}

// Coordinates are fractions of the viewport, so resizing preserves the focal point.
#[derive(Clone, Copy)]
struct Transform {
    zoom: f32,
    origin: Point<f32>,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            zoom: 1.,
            origin: Point::default(),
        }
    }
}

impl Transform {
    fn zoom_at(&mut self, factor: f32, anchor: Point<f32>) {
        let next = (self.zoom * factor).clamp(1., 16.);
        self.origin = anchor + (self.origin - anchor) * (next / self.zoom);
        self.zoom = next;
        self.pan(Point::default());
    }

    fn pan(&mut self, delta: Point<f32>) {
        self.origin = (self.origin + delta).map(|v| v.clamp(1. - self.zoom, 0.));
    }
}

enum ViewerMode {
    Modal { previous: Option<FocusHandle> },
    Inline,
}

const CONTROL_COUNT: usize = 5;

pub(crate) struct ImageViewer {
    owner: WeakEntity<Waku>,
    source: gpui::ImageSource,
    mode: ViewerMode,
    viewport_focus: FocusHandle,
    buttons: [FocusHandle; CONTROL_COUNT],
    bounds: Rc<Cell<Bounds<Pixels>>>,
    drag: Option<Point<Pixels>>,
    transform: Transform,
    checkerboard: bool,
}

impl ImageViewer {
    pub(super) fn new_inline(
        owner: WeakEntity<Waku>,
        source: gpui::ImageSource,
        checkerboard: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            owner,
            source,
            mode: ViewerMode::Inline,
            viewport_focus: cx.focus_handle(),
            buttons: std::array::from_fn(|_| cx.focus_handle()),
            bounds: Rc::default(),
            drag: None,
            transform: Transform::default(),
            checkerboard,
        }
    }

    pub(super) fn set_source(&mut self, source: gpui::ImageSource, cx: &mut Context<Self>) {
        self.source = source;
        cx.notify();
    }

    fn is_modal(&self) -> bool {
        matches!(self.mode, ViewerMode::Modal { .. })
    }

    fn fraction(&self, delta: Point<Pixels>) -> Point<f32> {
        let size = self.bounds.get().size;
        point(
            delta.x / size.width.max(px(1.)),
            delta.y / size.height.max(px(1.)),
        )
    }

    fn zoom(&mut self, factor: f32, position: Point<Pixels>, cx: &mut Context<Self>) {
        let anchor = self.fraction(position - self.bounds.get().origin);
        self.transform.zoom_at(factor, anchor);
        cx.stop_propagation();
        cx.notify();
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match index {
            0 => self.transform.zoom_at(0.8, point(0.5, 0.5)),
            1 => self.transform.zoom_at(1.25, point(0.5, 0.5)),
            2 => self.transform = Transform::default(),
            3 => self.checkerboard = !self.checkerboard,
            _ => match &self.mode {
                ViewerMode::Modal { previous } => {
                    let previous = previous.clone();
                    let _ = self.owner.update(cx, |app, cx| {
                        app.image_viewer = None;
                        if let Some(focus) = &previous {
                            window.focus(focus, cx);
                        } else {
                            app.focus_primary_workspace(window, cx);
                        }
                        cx.notify();
                    });
                    return;
                }
                ViewerMode::Inline => {
                    let source = self.source.clone();
                    let checkerboard = self.checkerboard;
                    let _ = self.owner.update(cx, |app, cx| {
                        app.open_image_viewer(source, checkerboard, window, cx);
                    });
                    return;
                }
            },
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.buttons.iter().position(|f| f.is_focused(window));
        let key = event.keystroke.key.as_str();
        match key {
            "tab" if self.is_modal() => {
                let current = current.unwrap_or(1);
                let step = if event.keystroke.modifiers.shift {
                    CONTROL_COUNT - 1
                } else {
                    1
                };
                window.focus(&self.buttons[(current + step) % CONTROL_COUNT], cx);
            }
            "enter" | "space" => {
                if let Some(index) = current {
                    self.activate(index, window, cx);
                } else {
                    return;
                }
            }
            "-" => self.activate(0, window, cx),
            "=" | "+" => self.activate(1, window, cx),
            "0" => self.activate(2, window, cx),
            "escape" if self.is_modal() => self.activate(4, window, cx),
            "left" | "right" | "up" | "down" => {
                let delta = match key {
                    "left" => point(0.1, 0.),
                    "right" => point(-0.1, 0.),
                    "up" => point(0., 0.1),
                    _ => point(0., -0.1),
                };
                self.transform.pan(delta);
                cx.notify();
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

/// Paints a neutral mid-tone checkerboard directly onto the canvas without
/// allocating per-tile layout nodes, so both black-stroke and white-stroke
/// transparent PNG/SVG images remain legible in light and dark themes.
fn paint_checkerboard(bounds: Bounds<Pixels>, window: &mut Window) {
    let tile = px(12.);
    let light = rgba(0x9a9a9aff);
    let dark = rgba(0x7c7c7cff);
    window.paint_quad(fill(bounds, light));
    let cols = (f32::from(bounds.size.width) / f32::from(tile)).ceil().max(0.) as usize;
    let rows = (f32::from(bounds.size.height) / f32::from(tile)).ceil().max(0.) as usize;
    for row in 0..rows {
        let y = bounds.origin.y + tile * row as f32;
        let h = (bounds.bottom() - y).min(tile);
        if h <= Pixels::ZERO {
            break;
        }
        let mut col = row % 2;
        while col < cols {
            let x = bounds.origin.x + tile * col as f32;
            let w = (bounds.right() - x).min(tile);
            if w > Pixels::ZERO {
                let quad: PaintQuad = fill(Bounds::new(point(x, y), gpui::size(w, h)), dark);
                window.paint_quad(quad);
            }
            col += 2;
        }
    }
}

impl Render for ImageViewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx);
        let bounds = self.bounds.clone();
        let Transform { zoom, origin } = self.transform;
        let is_modal = self.is_modal();
        let checkerboard = self.checkerboard;
        let last_control = if is_modal {
            ("icons/x.svg", tr!("common.close"), "Esc")
        } else {
            ("icons/maximize.svg", tr!("files.expand_image"), "")
        };
        let controls = [
            ("icons/minus.svg", tr!("files.zoom_out"), "-"),
            ("icons/plus.svg", tr!("files.zoom_in"), "+"),
            ("icons/target.svg", tr!("files.fit_image"), "0"),
            (
                "icons/appearance.svg",
                tr!("files.toggle_checkerboard"),
                "",
            ),
            last_control,
        ];
        let button_size = if is_modal { px(32.) } else { px(26.) };
        let viewport_focus = self.viewport_focus.clone();
        div()
            .id(if is_modal {
                "image-viewer"
            } else {
                "inline-image-viewer"
            })
            .size_full()
            .flex()
            .flex_col()
            .bg(if is_modal { theme.canvas } else { theme.surface })
            .tab_group()
            .when(is_modal, |el| {
                el.on_mouse_down(MouseButton::Left, |_, window, cx| {
                    // Keep the document's window-level text selection handler out of the viewer.
                    window.prevent_default();
                    cx.stop_propagation();
                })
            })
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_end()
                    .px(px(8.))
                    .py(if is_modal { px(6.) } else { px(4.) })
                    .gap(px(4.))
                    .bg(theme.surface)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_color(theme.text_secondary)
                    .text_size(px(12.))
                    .child(format!("{:.0}%", zoom * 100.))
                    .children(
                        controls
                            .into_iter()
                            .enumerate()
                            .map(|(i, (path, label, key))| {
                                icon_button(("image-action", i), path, theme)
                                    .size(button_size)
                                    .when(i == 3 && checkerboard, |s| s.bg(theme.overlay_strong))
                                    .track_focus(&self.buttons[i])
                                    .tab_index(0)
                                    .focus_visible(move |s| s.border_1().border_color(theme.accent))
                                    .tooltip(move |window, cx| {
                                        if key.is_empty() {
                                            Tooltip::new(label.clone()).build(window, cx)
                                        } else {
                                            Tooltip::new(label.clone())
                                                .shortcut(key)
                                                .build(window, cx)
                                        }
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.activate(i, window, cx)
                                    }))
                            }),
                    ),
            )
            .child(
                div()
                    .id(if is_modal {
                        "image-viewport"
                    } else {
                        "inline-image-viewport"
                    })
                    .track_focus(&viewport_focus)
                    .tab_index(0)
                    .focus_visible(move |s| s.border_1().border_color(theme.accent))
                    .when(zoom > 1., |view| view.cursor(gpui::CursorStyle::OpenHand))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        canvas(
                            move |rect, _, _| bounds.set(rect),
                            move |rect, _, window, _| {
                                if checkerboard {
                                    paint_checkerboard(rect, window);
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        img(self.source.clone())
                            .id(if is_modal { "preview" } else { "inline-preview" })
                            .absolute()
                            .left(relative(origin.x))
                            .top(relative(origin.y))
                            .w(relative(zoom))
                            .h(relative(zoom))
                            .object_fit(gpui::ObjectFit::Contain)
                            .with_loading(move || {
                                div()
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(theme.text_secondary)
                                    .child(tr!("files.loading_file"))
                                    .into_any_element()
                            })
                            .with_fallback(move || {
                                div()
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(theme.text_secondary)
                                    .child(tr!("files.image_unavailable"))
                                    .into_any_element()
                            }),
                    )
                    .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                        let delta = f32::from(event.delta.pixel_delta(px(32.)).y);
                        this.zoom(1.25_f32.powf(delta / 96.), event.position, cx);
                    }))
                    .on_pinch(cx.listener(|this, event: &gpui::PinchEvent, _, cx| {
                        this.zoom(1. + event.delta, event.position, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            if !this.is_modal() {
                                window.focus(&this.viewport_focus, cx);
                            }
                            if event.click_count == 2 {
                                if this.transform.zoom > 1.05 {
                                    this.transform = Transform::default();
                                    cx.notify();
                                } else {
                                    this.zoom(2.0, event.position, cx);
                                }
                                this.drag = None;
                            } else {
                                this.drag = Some(event.position);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.drag = None),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if this.transform.zoom > 1.
                            && event.dragging()
                            && let Some(last) = this.drag
                        {
                            this.drag = Some(event.position);
                            this.transform.pan(this.fraction(event.position - last));
                            cx.notify();
                        }
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_preserves_pointer_and_fit_recenters() {
        let mut view = Transform::default();
        let anchor = point(0.25, 0.75);
        view.zoom_at(2., anchor);
        view.zoom_at(2., anchor);
        assert_eq!(view.origin + anchor * view.zoom, anchor);
        view.pan(point(99., -99.));
        assert_eq!(view.origin, point(0., -3.));
        view.zoom_at(0.01, anchor);
        assert_eq!(view.zoom, 1.);
        assert_eq!(view.origin, point(0., 0.));
    }
}
