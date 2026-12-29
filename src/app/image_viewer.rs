//! Window-sized viewer for Markdown images. Pan and zoom only invalidate this view.
use super::*;
use gpui::{Point, StyledImage, relative};

impl Waku {
    pub(super) fn image_preview_handler(cx: &Context<Self>) -> md::render::ImageHandler {
        let owner = cx.entity().downgrade();
        Rc::new(move |source, window, cx| {
            let _ = owner.update(cx, |this, cx| {
                let buttons = std::array::from_fn(|_| cx.focus_handle());
                let previous = window.focused(cx);
                window.focus(&buttons[1], cx);
                this.image_viewer = Some(cx.new(|_| ImageViewer {
                    owner: owner.clone(),
                    source,
                    previous,
                    buttons,
                    bounds: Rc::default(),
                    drag: None,
                    transform: Transform::default(),
                }));
                cx.notify();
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

pub(super) struct ImageViewer {
    owner: WeakEntity<Waku>,
    source: gpui::ImageSource,
    previous: Option<FocusHandle>,
    buttons: [FocusHandle; 4],
    bounds: Rc<Cell<Bounds<Pixels>>>,
    drag: Option<Point<Pixels>>,
    transform: Transform,
}

impl ImageViewer {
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
            _ => {
                let _ = self.owner.update(cx, |app, cx| {
                    app.image_viewer = None;
                    if let Some(focus) = &self.previous {
                        window.focus(focus, cx);
                    } else {
                        app.focus_primary_workspace(window, cx);
                    }
                    cx.notify();
                });
                return;
            }
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .buttons
            .iter()
            .position(|f| f.is_focused(window))
            .unwrap_or(1);
        let key = event.keystroke.key.as_str();
        match key {
            "tab" => {
                let step = if event.keystroke.modifiers.shift {
                    3
                } else {
                    1
                };
                window.focus(&self.buttons[(current + step) % 4], cx);
            }
            "enter" | "space" => self.activate(current, window, cx),
            "-" => self.activate(0, window, cx),
            "=" | "+" => self.activate(1, window, cx),
            "0" => self.activate(2, window, cx),
            "escape" => self.activate(3, window, cx),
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

impl Render for ImageViewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx);
        let bounds = self.bounds.clone();
        let Transform { zoom, origin } = self.transform;
        let controls = [
            ("icons/minus.svg", tr!("files.zoom_out"), "-"),
            ("icons/plus.svg", tr!("files.zoom_in"), "+"),
            ("icons/maximize.svg", tr!("files.fit_image"), "0"),
            ("icons/x.svg", tr!("common.close"), "Esc"),
        ];
        div()
            .id("image-viewer")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.canvas)
            .tab_group()
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                // Keep the document's window-level text selection handler out of the viewer.
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_end()
                    .p(px(6.))
                    .gap(px(4.))
                    .bg(theme.surface)
                    .text_color(theme.text)
                    .text_size(px(13.))
                    .child(format!("{:.0}%", zoom * 100.))
                    .children(
                        controls
                            .into_iter()
                            .enumerate()
                            .map(|(i, (path, label, key))| {
                                icon_button(("image-action", i), path, theme)
                                    .size(px(32.))
                                    .track_focus(&self.buttons[i])
                                    .tab_index(0)
                                    .focus_visible(move |s| s.border_1().border_color(theme.accent))
                                    .tooltip(Tooltip::with_shortcut(label, key))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.activate(i, window, cx)
                                    }))
                            }),
                    ),
            )
            .child(
                div()
                    .id("image-viewport")
                    .when(zoom > 1., |view| view.cursor(gpui::CursorStyle::OpenHand))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    )
                    .child(
                        img(self.source.clone())
                            .id("preview")
                            .absolute()
                            .left(relative(origin.x))
                            .top(relative(origin.y))
                            .w(relative(zoom))
                            .h(relative(zoom))
                            .object_fit(gpui::ObjectFit::Contain)
                            .with_fallback(move || {
                                div()
                                    .text_color(theme.text)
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
                        cx.listener(|this, event: &MouseDownEvent, _, _| {
                            this.drag = Some(event.position);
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
