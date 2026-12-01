use super::*;
use crate::ui::ActivationExt as _;

use anyhow::Context as _;
use base64::Engine as _;

pub(super) type DroidDraftTraits = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    RuntimeMode,
);

pub(super) fn apply_droid_draft_snapshot(
    session: &mut AgentSession,
    account_id: Option<String>,
    traits: Option<DroidDraftTraits>,
) -> bool {
    if session.has_started() {
        return false;
    }
    session.provider = ProviderKind::Droid;
    session.account_id = account_id;
    if let Some((model, reasoning_effort, service_tier, context_window, runtime_mode)) = traits {
        session.model = model;
        session.reasoning_effort = reasoning_effort;
        session.service_tier = service_tier;
        session.context_window = context_window;
        session.runtime_mode = runtime_mode;
    }
    true
}

const COMPUTER_USE_PREVIEW_WIDTH: f32 = 304.0;
const COMPUTER_USE_PREVIEW_HEIGHT: f32 = 172.0;
const COMPUTER_USE_PREVIEW_RADIUS: f32 = 12.0;
const COMPUTER_USE_PREVIEW_INNER_RADIUS: f32 = COMPUTER_USE_PREVIEW_RADIUS - 1.0;

struct ComputerUsePreviewDrag {
    cursor_offset: Cell<gpui::Point<Pixels>>,
}

fn clamp_computer_use_preview_position(
    position: gpui::Point<Pixels>,
    size: gpui::Size<Pixels>,
    window: &Window,
) -> gpui::Point<Pixels> {
    let inset = window.client_inset().unwrap_or_default() + px(8.0);
    let viewport = window.viewport_size();
    point(
        position
            .x
            .clamp(inset, (viewport.width - size.width - inset).max(inset)),
        position
            .y
            .clamp(inset, (viewport.height - size.height - inset).max(inset)),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ComposerSubmitAction {
    Send,
    Preparing,
    Stop,
}

pub(super) fn composer_submit_action(
    status: Option<SessionStatus>,
    preparing: bool,
) -> ComposerSubmitAction {
    if preparing {
        ComposerSubmitAction::Preparing
    } else if status.is_some_and(SessionStatus::is_busy) {
        ComposerSubmitAction::Stop
    } else {
        ComposerSubmitAction::Send
    }
}

pub(super) fn runtime_mode_description(
    provider: Option<ProviderKind>,
    mode: RuntimeMode,
) -> String {
    if mode == RuntimeMode::Auto {
        match provider {
            Some(ProviderKind::Antigravity) => tr!("mode.auto_description_antigravity"),
            Some(ProviderKind::Droid) => tr!("mode.auto_description_droid"),
            _ => mode.description(),
        }
    } else {
        mode.description()
    }
}

fn permission_detail_viewport_id(request_id: &str) -> Uuid {
    // Deterministic 128-bit FNV-1a pair with domain separation so each
    // permission prompt gets its own stable ScrollHandle/ScrollbarState in
    // `activity_scroll_viewports` without colliding with activity UUIDs.
    let mut lo: u64 = 0xcbf2_9ce4_8422_2325;
    let mut hi: u64 = 0x8422_2325_cbf2_9ce4;
    for byte in b"permission-detail:".iter().chain(request_id.as_bytes()) {
        lo ^= u64::from(*byte);
        lo = lo.wrapping_mul(0x0000_0100_0000_01b3);
        hi ^= u64::from(*byte);
        hi = hi.wrapping_mul(0x0000_0100_0000_01b3).rotate_left(7);
    }
    Uuid::from_u128((u128::from(hi) << 64) | u128::from(lo))
}

impl Waku {
    // ── Permission ─────────────────────────────────────────────────────────

    pub(super) fn render_permission(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if let Some(input) = self
            .selected_runtime()?
            .pending_user_inputs
            .front()
            .cloned()
        {
            return Some(self.render_user_input(input, window, cx));
        }
        if let Some(permission) = self.selected_runtime()?.pending_computer_approval.as_ref() {
            return Some(self.render_computer_permission(permission, cx));
        }
        let session_id = self.state.selected_session?;
        let permission = self.selected_runtime()?.pending_permissions.front()?;
        let theme = Theme::current(cx);
        let request_id = permission.request_id.clone();
        let detail_viewport = self
            .view.activity_scroll_viewports
            .borrow_mut()
            .entry(permission_detail_viewport_id(&permission.request_id))
            .or_default()
            .clone();
        let detail_wheel_scroll = detail_viewport.scroll_handle.clone();
        let mut buttons = div().flex().items_center().gap(px(8.0)).mt(px(10.0));
        for option in &permission.options {
            let request_id = request_id.clone();
            let key_request_id = request_id.clone();
            let option_id = option.id.clone();
            let key_option_id = option.id.clone();
            let allow = option.allow;
            let focus = self.transcript_control_focus(
                format!("permission-{}-{}", permission.request_id, option.id),
                cx,
            );
            buttons = buttons.child(
                div()
                    .id(SharedString::from(format!(
                        "permission-{}-{}",
                        permission.request_id, option.id
                    )))
                    .track_focus(&focus)
                    .tab_index(0)
                    .tab_stop(true)
                    .focus_visible(|style| style.border_color(theme.accent))
                    .h(px(28.0))
                    .px(px(13.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .cursor_default()
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(allow, |element| {
                        element
                            .bg(theme.inverse)
                            .text_color(theme.on_inverse)
                            .hover(|element| element.opacity(0.9))
                    })
                    .when(!allow, |element| {
                        element
                            .border_1()
                            .border_color(theme.border_strong)
                            .text_color(theme.text_secondary)
                            .hover(|element| element.bg(theme.overlay).text_color(theme.text))
                    })
                    .active(|element| element.opacity(0.8))
                    .child(SharedString::from(option.label.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.respond_permission(session_id, &request_id, option_id.clone(), cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.respond_permission(
                                session_id,
                                &key_request_id,
                                key_option_id.clone(),
                                cx,
                            );
                            cx.stop_propagation();
                        }
                    })),
            );
        }
        Some(
            div().px(px(20.0)).pb(px(8.0)).child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_WIDTH))
                    .mx_auto()
                    .tab_index(0)
                    .tab_group()
                    .tab_stop(false)
                    .p(px(12.0))
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.raised)
                    .shadow_md()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon("icons/alert.svg", 13.0, theme.warning))
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(SharedString::from(permission.title.clone())),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .mt(px(8.0))
                            .max_h(px(92.0))
                            .rounded(px(7.0))
                            .bg(theme.inset)
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("permission-detail")
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(92.0))
                                    .overflow_y_scroll()
                                    .track_scroll(&detail_viewport.scroll_handle)
                                    .p(px(8.0))
                                    .pr(px(14.0))
                                    .font_family(crate::md::render::MONO_FAMILY)
                                    .text_size(sp(12.5))
                                    .line_height(sp(16.0))
                                    .text_color(theme.text_secondary)
                                    .whitespace_normal()
                                    .child(SharedString::from(permission.detail.clone()))
                                    .on_scroll_wheel(move |_, _, cx| {
                                        contain_scroll(&detail_wheel_scroll, cx);
                                    }),
                            )
                            .child(scrollbar::edge_fade(
                                detail_viewport.scroll_handle.clone(),
                                scrollbar::FadeEdge::Top,
                                theme.inset,
                            ))
                            .child(scrollbar::edge_fade(
                                detail_viewport.scroll_handle.clone(),
                                scrollbar::FadeEdge::Bottom,
                                theme.inset,
                            ))
                            .child(scrollbar::vertical(
                                &detail_viewport.scroll_handle,
                                &detail_viewport.scrollbar,
                            )),
                    )
                    .child(buttons),
            ),
        )
    }

    fn user_input_field(
        &mut self,
        session_id: Uuid,
        request_id: &str,
        question_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let key = user_input_field_key(session_id, request_id, question_id);
        if let Some(existing) = self.user_input_fields.borrow().get(&key).cloned() {
            return existing;
        }
        let input = cx
            .new(|cx| TextInput::new(window, cx).placeholder(tr!("user_input.other_placeholder")));
        let request_id = request_id.to_owned();
        let question_id = question_id.to_owned();
        cx.subscribe(
            &input,
            move |_this, field, event: &InputEvent, cx| match event {
                InputEvent::Submit(_) => {
                    let waku = cx.weak_entity();
                    let request_id = request_id.clone();
                    cx.defer(move |cx| {
                        let _ = waku.update(cx, |this, cx| {
                            this.submit_user_input_form(session_id, &request_id, cx);
                        });
                    });
                }
                InputEvent::Edited => {
                    let answer = field.read(cx).content().to_owned();
                    let request_id = request_id.clone();
                    let question_id = question_id.clone();
                    let waku = cx.weak_entity();
                    cx.defer(move |cx| {
                        let _ = waku.update(cx, |this, cx| {
                            this.update_user_input_custom_answer(
                                session_id,
                                &request_id,
                                question_id,
                                answer,
                                cx,
                            );
                        });
                    });
                }
                InputEvent::Focus | InputEvent::BackspaceOnEmpty => {}
            },
        )
        .detach();
        self.user_input_fields
            .borrow_mut()
            .insert(key, input.clone());
        input
    }

    fn render_user_input(
        &mut self,
        pending: PendingUserInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let Some(session_id) = self.state.selected_session else {
            return div();
        };
        if pending.questions.is_empty() {
            return div();
        }
        let request_id = pending.request_id.clone();
        let ready = pending.ready_to_submit();
        let mut fields = div().flex().flex_col().gap(px(14.0));
        for question in &pending.questions {
            let selected = pending
                .selections
                .get(&question.id)
                .cloned()
                .unwrap_or_default();
            let has_custom = question.accepts_custom
                && pending
                    .custom_answers
                    .get(&question.id)
                    .is_some_and(|answer| !answer.trim().is_empty());
            let multi_select = question.multi_select;
            let mut options = div().mt(px(8.0)).flex().flex_col().gap(px(4.0));
            // Arrow keys move between the choices of one question.
            let option_focuses = (0..question.options.len())
                .map(|index| {
                    self.transcript_control_focus(
                        format!("user-input-{request_id}-{}-option-{index}", question.id),
                        cx,
                    )
                })
                .collect::<Vec<_>>();
            for (index, option) in question.options.iter().enumerate() {
                let option_focuses = option_focuses.clone();
                let is_selected = selected.iter().any(|answer| answer == &option.label);
                let question_id = question.id.clone();
                let key_question_id = question.id.clone();
                let click_request_id = request_id.clone();
                let key_request_id = request_id.clone();
                let click_label = option.label.clone();
                let key_label = option.label.clone();
                let focus = self.transcript_control_focus(
                    format!("user-input-{request_id}-{}-option-{index}", question.id),
                    cx,
                );
                let indicator = if multi_select {
                    div()
                        .size(px(14.0))
                        .flex_none()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if is_selected {
                            theme.accent
                        } else {
                            theme.border_strong
                        })
                        .bg(if is_selected {
                            theme.accent.opacity(0.16)
                        } else {
                            theme.overlay.opacity(0.0)
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(is_selected, |box_el| {
                            box_el.child(icon("icons/check.svg", 10.0, theme.accent))
                        })
                } else {
                    div()
                        .size(px(14.0))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(if is_selected {
                            theme.accent
                        } else {
                            theme.border_strong
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(is_selected, |circle| {
                            circle.child(div().size(px(6.0)).rounded_full().bg(theme.accent))
                        })
                };
                options = options.child(
                    div()
                        .id(SharedString::from(format!(
                            "user-input-{request_id}-{}-option-{index}",
                            question.id
                        )))
                        .track_focus(&focus)
                        .tab_index(0)
                        .tab_stop(true)
                        .min_h(px(36.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(if is_selected {
                            theme.accent.opacity(0.34)
                        } else {
                            theme.border.opacity(0.0)
                        })
                        .bg(if is_selected {
                            theme.accent.opacity(0.08)
                        } else {
                            theme.overlay
                        })
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .cursor_default()
                        .focus_visible(|style| style.border_color(theme.accent))
                        .when(!is_selected, |row| {
                            row.hover(|style| {
                                style.border_color(theme.border).bg(theme.overlay_strong)
                            })
                        })
                        .active(|style| style.opacity(0.85))
                        .child(indicator)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(sp(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child(SharedString::from(user_input_choice_label(
                                            &option.label,
                                        ))),
                                )
                                .children(option.description.as_ref().map(|description| {
                                    div()
                                        .mt(px(1.0))
                                        .text_size(sp(12.5))
                                        .line_height(sp(15.0))
                                        .text_color(theme.text_secondary)
                                        .whitespace_normal()
                                        .child(SharedString::from(description.clone()))
                                })),
                        )
                        .when(is_selected, |row| {
                            row.child(icon("icons/check.svg", 12.0, theme.accent))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_user_input_option(
                                session_id,
                                &click_request_id,
                                question_id.clone(),
                                click_label.clone(),
                                cx,
                            );
                        }))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.modifiers.modified() {
                                return;
                            }
                            let last = option_focuses.len().saturating_sub(1);
                            let target = match event.keystroke.key.as_str() {
                                "enter" | "space" => {
                                    this.select_user_input_option(
                                        session_id,
                                        &key_request_id,
                                        key_question_id.clone(),
                                        key_label.clone(),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                    return;
                                }
                                "down" | "right" => (index + 1).min(last),
                                "up" | "left" => index.saturating_sub(1),
                                "home" => 0,
                                "end" => last,
                                _ => return,
                            };
                            if let Some(focus) = option_focuses.get(target) {
                                window.focus(focus, cx);
                            }
                            cx.stop_propagation();
                        })),
                );
            }
            let custom = question.accepts_custom.then(|| {
                let field =
                    self.user_input_field(session_id, &request_id, &question.id, window, cx);
                div()
                    .mt(px(if question.options.is_empty() {
                        8.0
                    } else {
                        4.0
                    }))
                    .h(px(34.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if has_custom {
                        theme.accent.opacity(0.34)
                    } else {
                        theme.border.opacity(0.0)
                    })
                    .bg(if has_custom {
                        theme.accent.opacity(0.06)
                    } else {
                        theme.overlay
                    })
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .text_size(sp(12.5))
                    .line_height(sp(16.0))
                    .child(icon(
                        "icons/pencil.svg",
                        11.0,
                        if has_custom {
                            theme.accent
                        } else {
                            theme.text_ghost
                        },
                    ))
                    .child(field)
            });
            fields = fields.child(
                div()
                    .child(
                        div()
                            .text_size(sp(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_tertiary)
                            .child(SharedString::from(question.header.clone())),
                    )
                    .child(
                        div()
                            .mt(px(5.0))
                            .text_size(sp(13.0))
                            .line_height(sp(18.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .whitespace_normal()
                            .child(SharedString::from(question.question.clone())),
                    )
                    .children((!question.options.is_empty()).then_some(options))
                    .children(custom),
            );
        }
        let cancel_focus =
            self.transcript_control_focus(format!("user-input-{request_id}-cancel"), cx);
        let cancel = div()
            .id(SharedString::from(format!(
                "user-input-{request_id}-cancel"
            )))
            .track_focus(&cancel_focus)
            .tab_index(0)
            .tab_stop(true)
            .h(px(26.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .items_center()
            .cursor_default()
            .text_size(sp(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_secondary)
            .focus_visible(|style| style.border_color(theme.accent).text_color(theme.text))
            .hover(|style| style.bg(theme.overlay).text_color(theme.text))
            .active(|style| style.opacity(0.8))
            .on_activation(cx, |this, _, cx| this.cancel_turn(cx))
            .child(tr!("common.cancel"));
        let submit_focus =
            self.transcript_control_focus(format!("user-input-{request_id}-submit"), cx);
        let click_request_id = request_id.clone();
        let key_request_id = request_id.clone();
        let submit = div()
            .id(SharedString::from(format!(
                "user-input-{request_id}-submit"
            )))
            .track_focus(&submit_focus)
            .tab_index(0)
            .tab_stop(ready)
            .h(px(26.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .cursor_default()
            .text_size(sp(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .bg(if ready { theme.inverse } else { theme.overlay })
            .text_color(if ready {
                theme.on_inverse
            } else {
                theme.text_ghost
            })
            .when(ready, |button| {
                button
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .hover(|style| style.opacity(0.9))
                    .active(|style| style.opacity(0.8))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.submit_user_input_form(session_id, &click_request_id, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if !event.keystroke.modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            this.submit_user_input_form(session_id, &key_request_id, cx);
                            cx.stop_propagation();
                        }
                    }))
            })
            .child(tr!("user_input.submit"));

        div().flex_none().px(px(20.0)).pb(px(8.0)).child(
            div()
                .id(SharedString::from(format!("user-input-{request_id}")))
                .w_full()
                .max_w(px(CONTENT_MAX_WIDTH))
                .mx_auto()
                .px(px(14.0))
                .pt(px(12.0))
                .pb(px(10.0))
                .rounded(px(13.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.composer)
                .tab_index(0)
                .tab_group()
                .tab_stop(false)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    // Same as the Cancel button, so the form is never keyboard-only
                    // dismissible through Tab order alone.
                    if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                        this.cancel_turn(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .id("user-input-fields")
                        .max_h(px(420.0))
                        .overflow_y_scroll()
                        .child(fields),
                )
                .child(
                    div()
                        .mt(px(10.0))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(cancel)
                        .child(submit),
                ),
        )
    }

    fn render_computer_permission(
        &self,
        permission: &PendingComputerApproval,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let target = &permission.target;
        let mut buttons = div().mt(px(12.0)).flex().items_center().gap(px(8.0));
        let mut options = vec![
            ("task", tr!("computer_use.allow_for_task"), true),
            ("deny", tr!("common.deny"), false),
        ];
        if target.persistable() {
            options.insert(1, ("always", tr!("computer_use.always_allow_app"), false));
        }
        for (decision, label, primary) in options {
            buttons = buttons.child(
                div()
                    .id(SharedString::from(format!(
                        "computer-permission-{}-{decision}",
                        permission.request.call_id
                    )))
                    .h(px(29.0))
                    .px(px(13.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .cursor_default()
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(primary, |element| {
                        element
                            .bg(theme.inverse)
                            .text_color(theme.on_inverse)
                            .hover(|element| element.opacity(0.9))
                    })
                    .when(!primary, |element| {
                        element
                            .border_1()
                            .border_color(theme.border_strong)
                            .text_color(theme.text_secondary)
                            .hover(|element| element.bg(theme.overlay).text_color(theme.text))
                    })
                    .active(|element| element.opacity(0.8))
                    .tab_index(0)
                    .focus_visible(|element| element.border_1().border_color(theme.accent))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.respond_computer_permission(decision, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if !event.keystroke.modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            this.respond_computer_permission(decision, cx);
                            cx.stop_propagation();
                        }
                    })),
            );
        }

        div().px(px(20.0)).pb(px(8.0)).child(
            div()
                .w_full()
                .max_w(px(CONTENT_MAX_WIDTH))
                .mx_auto()
                .p(px(13.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(theme.warning.opacity(0.5))
                .bg(theme.raised)
                .shadow_md()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .child(icon("icons/globe.svg", 14.0, theme.warning))
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("computer_use.allow_control", app = &target.app_name)),
                        ),
                )
                .child(
                    div()
                        .mt(px(7.0))
                        .text_size(sp(12.5))
                        .line_height(sp(14.0))
                        .text_color(theme.text_secondary)
                        .child(tr!("computer_use.screenshot_shared")),
                )
                .child(
                    div()
                        .mt(px(8.0))
                        .p(px(9.0))
                        .rounded(px(8.0))
                        .bg(theme.inset)
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .truncate()
                                .child(SharedString::from(target.window_title.clone())),
                        )
                        .child(
                            div()
                                .mt(px(4.0))
                                .text_size(sp(12.5))
                                .text_color(theme.text_secondary)
                                .child(SharedString::from(permission.request.summary())),
                        )
                        .when(permission.sensitive, |element| {
                            element.child(
                                div()
                                    .mt(px(5.0))
                                    .text_size(sp(12.5))
                                    .text_color(theme.warning)
                                    .child(tr!("computer_use.sensitive_action")),
                            )
                        }),
                )
                .child(
                    div()
                        .mt(px(7.0))
                        .text_size(sp(12.5))
                        .text_color(theme.text_tertiary)
                        .child(if target.persistable() {
                            tr!("computer_use.bundle_id", id = &target.bundle_id)
                        } else {
                            tr!("computer_use.no_bundle_id")
                        }),
                )
                .child(buttons),
        )
    }

    pub(super) fn render_computer_use_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let previews = self
            .selected_runtime()?
            .computer_use_previews
            .iter()
            .filter(|state| {
                state.visible
                    && state.target.is_some()
                    && state.phase != ComputerUsePhase::AwaitingApproval
            })
            .collect::<Vec<_>>();
        if previews.is_empty() {
            return None;
        }
        let theme = Theme::current(cx);
        let stack_x_offset = 14.0;
        let stack_y_offset = 24.0;
        let deepest_x_offset = (previews.len().saturating_sub(1) as f32) * stack_x_offset;
        let deepest_y_offset = (previews.len().saturating_sub(1) as f32) * stack_y_offset;
        let stack_size = gpui::size(
            px(COMPUTER_USE_PREVIEW_WIDTH + deepest_x_offset),
            px(COMPUTER_USE_PREVIEW_HEIGHT + deepest_y_offset),
        );
        let position = clamp_computer_use_preview_position(
            self.computer_use_preview_position.unwrap_or_else(|| {
                let viewport = window.viewport_size();
                point(
                    viewport.width - px(self.right_panel_rendered_width + 16.0) - stack_size.width,
                    viewport.height - px(82.0) - stack_size.height,
                )
            }),
            stack_size,
            window,
        );
        let top_index = previews.len() - 1;
        let cards = previews
            .into_iter()
            .enumerate()
            .filter_map(|(index, state)| {
                let target = state.target.as_ref()?;
                let window_id = target.window_id;
                let app_name = target.app_name.clone();
                let screenshot = state
                    .frames
                    .current
                    .as_ref()
                    .map(|frame| frame.image.clone());
                let is_top = index == top_index;
                let depth = (top_index - index) as f32;
                let x_offset = depth * stack_x_offset;
                let y_offset = depth * stack_y_offset;
                let card_offset = point(
                    px(deepest_x_offset - x_offset),
                    px(deepest_y_offset - y_offset),
                );
                let focus =
                    self.transcript_control_focus(format!("computer-use-preview-{window_id}"), cx);
                let mouse_focus = focus.clone();
                let close_focus = self.transcript_control_focus(
                    format!("computer-use-preview-close-{window_id}"),
                    cx,
                );
                let group_name = SharedString::from(format!("computer-use-preview-{window_id}"));
                let keyboard_controls = window.last_input_was_keyboard()
                    && (focus.contains_focused(window, cx) || close_focus.is_focused(window));

                Some(
                    div()
                        .id(SharedString::from(format!(
                            "computer-use-preview-{window_id}"
                        )))
                        .track_focus(&focus)
                        .tab_index(0)
                        .tab_stop(true)
                        .group(group_name.clone())
                        .absolute()
                        .right(px(x_offset))
                        .bottom(px(y_offset))
                        .w(px(COMPUTER_USE_PREVIEW_WIDTH))
                        .h(px(COMPUTER_USE_PREVIEW_HEIGHT))
                        .rounded(px(COMPUTER_USE_PREVIEW_RADIUS))
                        .overflow_hidden()
                        .border_1()
                        .border_color(if is_top {
                            theme.border_strong
                        } else {
                            theme.border
                        })
                        .bg(theme.raised)
                        .shadow(vec![
                            gpui::BoxShadow::new(
                                px(0.0),
                                px(4.0),
                                gpui::black().opacity(if theme.is_dark { 0.32 } else { 0.16 }),
                            )
                            .blur_radius(px(16.0)),
                        ])
                        .occlude()
                        .cursor(gpui::CursorStyle::OpenHand)
                        .focus_visible(|style| style.border_color(theme.accent))
                        .on_drag(
                            ComputerUsePreviewDrag {
                                cursor_offset: Cell::default(),
                            },
                            move |drag, offset, _, cx| {
                                drag.cursor_offset.set(offset + card_offset);
                                cx.new(|_| gpui::EmptyView)
                            },
                        )
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            window.focus(&mouse_focus, cx);
                            cx.stop_propagation();
                        })
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            if !focus.is_focused(window) {
                                return;
                            }
                            let step = px(if event.keystroke.modifiers.shift {
                                40.0
                            } else {
                                10.0
                            });
                            let delta = match event.keystroke.key.as_str() {
                                "left" => point(-step, px(0.0)),
                                "right" => point(step, px(0.0)),
                                "up" => point(px(0.0), -step),
                                "down" => point(px(0.0), step),
                                _ => return,
                            };
                            this.computer_use_preview_position =
                                Some(clamp_computer_use_preview_position(
                                    position + delta,
                                    stack_size,
                                    window,
                                ));
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(
                            // GPUI overflow clipping is rectangular. Round
                            // each painted layer inside the card's 1px border.
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(COMPUTER_USE_PREVIEW_INNER_RADIUS))
                                .overflow_hidden()
                                .bg(theme.inset)
                                .when_some(screenshot, |element, screenshot| {
                                    element.child(
                                        img(screenshot)
                                            .w_full()
                                            .h_full()
                                            .rounded(px(COMPUTER_USE_PREVIEW_INNER_RADIUS))
                                            .object_fit(ObjectFit::Contain),
                                    )
                                })
                                .when(state.frames.current.is_none(), |element| {
                                    element.child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(sp(12.0))
                                            .text_color(theme.text_secondary)
                                            .child(tr!("computer_use.preparing_preview")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .w_full()
                                .h(px(64.0))
                                .rounded_t(px(COMPUTER_USE_PREVIEW_INNER_RADIUS))
                                .pt(px(6.0))
                                .pl(px(6.0))
                                .pr(px(10.0))
                                .flex()
                                .items_start()
                                .gap(px(6.0))
                                .opacity(if keyboard_controls { 1.0 } else { 0.0 })
                                .group_hover(group_name, |style| style.opacity(1.0))
                                .bg(linear_gradient(
                                    180.0,
                                    linear_color_stop(gpui::black().opacity(0.65), 0.5),
                                    linear_color_stop(gpui::transparent_black(), 1.0),
                                ))
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "computer-use-preview-close-{window_id}"
                                        )))
                                        .track_focus(&close_focus)
                                        .aria_label(tr!("common.close"))
                                        .tab_index(0)
                                        .tab_stop(true)
                                        .size(px(26.0))
                                        .flex_none()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(gpui::transparent_black())
                                        .focus_visible(|style| style.border_color(gpui::white()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_default()
                                        .hover(|style| style.bg(gpui::white().opacity(0.16)))
                                        .active(|style| style.bg(gpui::white().opacity(0.24)))
                                        .tooltip(Tooltip::text(tr!("common.close")))
                                        .child(icon("icons/x.svg", 11.0, gpui::white()))
                                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                            window.focus(&close_focus, cx);
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.dismiss_computer_use(window_id, cx);
                                            window.focus(&this.composer_focus(cx), cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .pt(px(5.0))
                                        .text_size(sp(12.0))
                                        .line_height(sp(16.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(gpui::white())
                                        .truncate()
                                        .child(SharedString::from(app_name)),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.bring_computer_use_to_front(window_id, cx);
                        })),
                )
            })
            .collect::<Vec<_>>();

        let stack = div()
            .id("computer-use-previews")
            .tab_group()
            .tab_stop(false)
            .relative()
            .w(stack_size.width)
            .h(stack_size.height)
            .children(cards)
            .on_drag_move::<ComputerUsePreviewDrag>(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ComputerUsePreviewDrag>, window, cx| {
                    let position = event.event.position - event.drag(cx).cursor_offset.get();
                    this.computer_use_preview_position = Some(clamp_computer_use_preview_position(
                        position, stack_size, window,
                    ));
                    // Native drag dispatch already refreshes the window; avoid
                    // an additional root notify for every pointer movement.
                },
            ));

        Some(
            gpui::deferred(
                gpui::anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.0))
                    .child(stack),
            )
            .into_any_element(),
        )
    }

    // ── Composer ───────────────────────────────────────────────────────────

    pub(super) fn render_provider_model_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let host_key = self.selected_host_key();
        let session = self.selected_session();
        let provider = session.map(|session| session.provider).unwrap_or_default();
        let session_account_id = session.and_then(|session| {
            self.validated_account_id_for_host(&host_key, provider, session.account_id.as_deref())
        });
        let selected_model = session.and_then(|session| self.catalog_model_id_for_session(session));
        let base_model_name =
            self.model_display_name(provider, session_account_id.as_deref(), selected_model);
        let selected_model_name = if let Some(account) =
            self.account_for_host(&host_key, provider, session_account_id.as_deref())
        {
            format!("{base_model_name} · {}", account.label)
        } else {
            base_model_name
        };
        let picker_enabled = session.is_some_and(|session| session.can_choose_model());

        if !picker_enabled {
            return div()
                .h(px(24.0))
                .px(px(7.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                // Same 12px mark the MenuChip trigger renders, so the control
                // does not visibly resize when a busy session locks the picker.
                .child(provider_mark(
                    provider,
                    12.0,
                    provider_color(&theme, provider).opacity(0.9),
                ))
                .child(
                    div()
                        .max_w(px(210.0))
                        .truncate()
                        .text_color(theme.text_secondary)
                        .child(SharedString::from(selected_model_name)),
                )
                .into_any_element();
        }

        let search_query = self.model_search.read(cx).content().to_owned();
        let normalized_query = search_query.trim().to_ascii_lowercase();
        let searching = !normalized_query.is_empty();
        let selected_tab = self.model_picker_tab;
        let selected_model = selected_model.map(str::to_owned);
        let probes = self.provider_probes().to_vec();
        let disabled_providers = self.disabled_providers_for(&host_key).to_vec();
        let host_accounts = self.provider_accounts_for(&host_key).to_vec();
        let active_accounts = self.model_picker_account.clone();
        let pending_discoveries = self.pending_model_discoveries().clone();
        let favorites = self.state.favorite_models.clone();
        let weak = cx.entity().downgrade();
        let search = self.model_search.clone();
        let search_focus = search.read(cx).focus_handle(cx);
        let empty_focus = self.model_picker_empty_focus.clone();
        let no_providers = self.model_picker_has_no_providers();

        let handle = {
            let reset_weak = weak.clone();
            let reset_search = search.clone();
            let picker_focus = search_focus.clone();
            let empty_picker_focus = empty_focus.clone();
            self.menu_handle_with(MODEL_PICKER_MENU_ID, cx, move |open, window, cx| {
                // The empty state draws no filter field, so the handle the
                // deferred focus below targets depends on which body opened.
                let mut empty = false;
                let _ = reset_weak.update(cx, |this, cx| {
                    if open {
                        empty = this.model_picker_has_no_providers();
                        let open_host = this.selected_host_key();
                        let (session_provider, session_account) = this
                            .selected_session()
                            .map(|session| (session.provider, session.account_id.clone()))
                            .unwrap_or_default();
                        // A task can sit on a provider that was since switched
                        // off; open onto the first usable provider instead of a
                        // tab whose rows the filter would leave empty.
                        let provider = if this
                            .disabled_providers_for(&open_host)
                            .contains(&session_provider)
                        {
                            ProviderKind::ALL
                                .into_iter()
                                .find(|kind| this.provider_enabled(*kind))
                                .unwrap_or(session_provider)
                        } else {
                            session_provider
                        };
                        let open_account = if provider == session_provider {
                            this.validated_account_id_for_host(
                                &open_host,
                                provider,
                                session_account.as_deref(),
                            )
                        } else {
                            None
                        };
                        this.model_picker_tab = ModelPickerTab::Provider(provider);
                        this.model_picker_account.insert(provider, open_account);
                        // Opening re-runs the tab's catalog discovery so models
                        // authored since launch appear without a restart; the
                        // other rails refresh when selected, not all at once.
                        this.refresh_provider_model_discovery(provider);
                        this.model_picker_highlight = None;
                        reset_search.update(cx, |search, cx| search.clear(cx));
                        this.reveal_selected_picker_model();
                    } else {
                        this.model_picker_account.clear();
                        let focus_handle = this.view.composer.read(cx).focus();
                        window.focus(&focus_handle, cx);
                    }
                    cx.notify();
                });
                if open {
                    // The panel is deferred, so its input joins the dispatch
                    // tree only after the deferred draw — same two-frame wait
                    // the menus need before they can take focus. The reveal is
                    // re-issued here too: a parked scroll request resolves
                    // against the viewport bounds of the *previous* paint, so
                    // on the container's first-ever paint it reads a zeroed
                    // viewport, lands wrong, and is consumed. By this frame
                    // the panel has painted real bounds to resolve against.
                    let picker_focus = if empty {
                        empty_picker_focus.clone()
                    } else {
                        picker_focus.clone()
                    };
                    let reveal_weak = reset_weak.clone();
                    window.on_next_frame(move |window, _| {
                        window.on_next_frame(move |window, cx| {
                            window.focus(&picker_focus, cx);
                            let _ = reveal_weak.update(cx, |this, _| {
                                this.reveal_selected_picker_model();
                            });
                        });
                    });
                }
            })
        };

        // Only while the panel is open: this clones every installed provider's
        // model list, and the closed picker is on the composer's every frame.
        // Built out here rather than in the body so the key handler and the
        // rendered rows index one ordering and cannot disagree about what
        // `enter` selects.
        let available_models = Rc::new(if handle.is_open() {
            visible_picker_entries(
                &probes,
                &favorites,
                &disabled_providers,
                &host_accounts,
                &active_accounts,
                (host_key == waku_client::hosts::HostKey::Local)
                    .then_some(&self.local_account_probes),
                selected_tab,
                &normalized_query,
            )
        } else {
            Vec::new()
        });
        let discovery_error = match selected_tab {
            ModelPickerTab::Provider(provider) => self
                .provider_probe_for_account(
                    &host_key,
                    provider,
                    active_accounts.get(&provider).and_then(Option::as_deref),
                )
                .and_then(|probe| probe.discovery_error.clone()),
            ModelPickerTab::Favorites => None,
        };
        let highlight = self
            .model_picker_highlight
            .filter(|index| *index < available_models.len());
        let scroll = self.model_picker_scroll.clone();
        let scrollbar_state = self.model_picker_scrollbar.clone();

        // With nothing to pick from, naming a model the app cannot run would
        // be a lie. The chip says so instead, and stays a trigger because the
        // panel behind it is where the fix lives. Icon plus wording carry the
        // state on their own, so the warning tint is never the only signal.
        let trigger = if no_providers {
            MenuChip::new("composer-provider-model")
                .icon("icons/alert.svg", theme.warning)
                .label(tr!("models.no_providers"))
        } else {
            MenuChip::new("composer-provider-model")
                .provider(provider, provider_color(&theme, provider).opacity(0.9))
                .label(selected_model_name)
        };

        popover(
            trigger.caret(false).selected(handle.is_open()),
            &handle,
            MenuAlign::AboveLeft,
            move |popover, _window, _cx| {
                let popover = popover.clone();
                let available_models = available_models.clone();

                if no_providers {
                    return model_picker_empty_state(&theme, &empty_focus, popover, weak.clone());
                }

                let mut sidebar = div()
                    .w(px(50.0))
                    .h_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.0))
                    .p(px(5.0))
                    .rounded_tl(px(12.0))
                    .rounded_bl(px(12.0))
                    .bg(theme.canvas)
                    .border_r_1()
                    .border_color(theme.border);

                let favorites_selected = selected_tab == ModelPickerTab::Favorites && !searching;
                let favorite_weak = weak.clone();
                sidebar = sidebar
                    .child(
                        div()
                            .id("model-tab-favorites")
                            .w(px(38.0))
                            .h(px(38.0))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_default()
                            .when(favorites_selected, |element| {
                                element.bg(theme.overlay_strong)
                            })
                            .hover(|element| element.bg(theme.overlay))
                            .child(icon(
                                "icons/star.svg",
                                17.0,
                                if favorites_selected {
                                    theme.text
                                } else {
                                    theme.text_tertiary
                                },
                            ))
                            .on_click(move |_, _, cx| {
                                let _ = favorite_weak.update(cx, |this, cx| {
                                    this.select_model_picker_tab_from_rail(
                                        ModelPickerTab::Favorites,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .child(div().w(px(34.0)).h(px(1.0)).my(px(3.0)).bg(theme.border));

                // One predicate with the `tab` cycle, so clicking and cycling
                // agree on which tabs are usable.
                let rail_tabs = visible_picker_tabs(&probes, &disabled_providers);
                for kind in ProviderKind::ALL {
                    // A provider with no CLI on the machine, or one switched
                    // off in the Providers settings, leaves the rail entirely
                    // rather than sitting there dimmed: a tab that can never
                    // open only advertises a choice settings already ruled
                    // out.
                    if !picker_rail_shows_provider(&probes, &disabled_providers, kind) {
                        continue;
                    }
                    let usable = rail_tabs.contains(&ModelPickerTab::Provider(kind));
                    let selected = selected_tab == ModelPickerTab::Provider(kind) && !searching;
                    let tab_weak = weak.clone();
                    sidebar = sidebar.child(
                        div()
                            .id(SharedString::from(format!("model-tab-{}", kind.id())))
                            .w(px(38.0))
                            .h(px(38.0))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_default()
                            .when(selected, |element| element.bg(theme.overlay_strong))
                            .when(!usable, |element| element.opacity(0.35))
                            .when(usable, |element| {
                                element.hover(|element| element.bg(theme.overlay)).on_click(
                                    move |_, _, cx| {
                                        let _ = tab_weak.update(cx, |this, cx| {
                                            this.select_model_picker_tab_from_rail(
                                                ModelPickerTab::Provider(kind),
                                                cx,
                                            );
                                        });
                                    },
                                )
                            })
                            .child(provider_mark(
                                kind,
                                18.0,
                                provider_color(&theme, kind).opacity(if selected {
                                    1.0
                                } else {
                                    0.82
                                }),
                            )),
                    );
                }

                let search_input = div()
                    .h(px(52.0))
                    .px(px(12.0))
                    .pt(px(10.0))
                    .pb(px(8.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .w_full()
                            .h(px(34.0))
                            .px(px(10.0))
                            .rounded(px(9.0))
                            .bg(theme.raised)
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon("icons/search.svg", 15.0, theme.text_secondary))
                            .child(div().flex_1().min_w_0().child(search.clone())),
                    );

                let account_bar = if !searching
                    && let ModelPickerTab::Provider(tab_provider) = selected_tab
                    && tab_provider.supports_multiple_accounts()
                {
                    let tab_accounts = host_accounts
                        .iter()
                        .filter(|account| account.provider == tab_provider)
                        .cloned()
                        .collect::<Vec<_>>();
                    (!tab_accounts.is_empty()).then(|| {
                        let active_account = active_accounts
                            .get(&tab_provider)
                            .and_then(Option::as_deref)
                            .filter(|id| tab_accounts.iter().any(|account| account.id == *id));
                        let mut pills = div()
                            .px(px(12.0))
                            .pb(px(6.0))
                            .flex_none()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(5.0));

                        let default_selected = active_account.is_none();
                        let default_weak = weak.clone();
                        let key_default_weak = weak.clone();
                        pills = pills.child(
                            div()
                                .id(SharedString::from(format!(
                                    "model-picker-account-default-{}",
                                    tab_provider.id()
                                )))
                                .tab_index(0)
                                .focus_visible(|style| style.border_color(theme.accent))
                                .h(px(24.0))
                                .px(px(9.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if default_selected {
                                    theme.border_strong
                                } else {
                                    theme.border
                                })
                                .when(default_selected, |pill| pill.bg(theme.overlay_strong))
                                .when(!default_selected, |pill| {
                                    pill.hover(|pill| pill.bg(theme.overlay))
                                })
                                .flex()
                                .items_center()
                                .cursor_default()
                                .text_size(sp(11.5))
                                .font_weight(if default_selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if default_selected {
                                    theme.text
                                } else {
                                    theme.text_secondary
                                })
                                .child(tr!("providers.default_account"))
                                .on_click(move |_, _, cx| {
                                    let _ = default_weak.update(cx, |this, cx| {
                                        this.select_model_picker_account(tab_provider, None, cx);
                                    });
                                })
                                .on_key_down(move |event: &KeyDownEvent, _, cx| {
                                    if !event.keystroke.modifiers.modified()
                                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                                    {
                                        let _ = key_default_weak.update(cx, |this, cx| {
                                            this.select_model_picker_account(
                                                tab_provider,
                                                None,
                                                cx,
                                            );
                                        });
                                        cx.stop_propagation();
                                    }
                                }),
                        );

                        for account in tab_accounts {
                            let pill_selected = active_account == Some(account.id.as_str());
                            let click_id = account.id.clone();
                            let key_id = account.id.clone();
                            let pill_weak = weak.clone();
                            let key_pill_weak = weak.clone();
                            pills = pills.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "model-picker-account-{}",
                                        account.id
                                    )))
                                    .tab_index(0)
                                    .focus_visible(|style| style.border_color(theme.accent))
                                    .h(px(24.0))
                                    .px(px(9.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(if pill_selected {
                                        theme.border_strong
                                    } else {
                                        theme.border
                                    })
                                    .when(pill_selected, |pill| pill.bg(theme.overlay_strong))
                                    .when(!pill_selected, |pill| {
                                        pill.hover(|pill| pill.bg(theme.overlay))
                                    })
                                    .flex()
                                    .items_center()
                                    .cursor_default()
                                    .text_size(sp(11.5))
                                    .font_weight(if pill_selected {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if pill_selected {
                                        theme.text
                                    } else {
                                        theme.text_secondary
                                    })
                                    .child(SharedString::from(account.label))
                                    .on_click(move |_, _, cx| {
                                        let _ = pill_weak.update(cx, |this, cx| {
                                            this.select_model_picker_account(
                                                tab_provider,
                                                Some(click_id.clone()),
                                                cx,
                                            );
                                        });
                                    })
                                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                                        if !event.keystroke.modifiers.modified()
                                            && matches!(
                                                event.keystroke.key.as_str(),
                                                "enter" | "space"
                                            )
                                        {
                                            let _ = key_pill_weak.update(cx, |this, cx| {
                                                this.select_model_picker_account(
                                                    tab_provider,
                                                    Some(key_id.clone()),
                                                    cx,
                                                );
                                            });
                                            cx.stop_propagation();
                                        }
                                    }),
                            );
                        }
                        pills
                    })
                } else {
                    None
                };

                let mut rows = div()
                    .id("model-picker-list")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .p(px(9.0));
                if available_models.is_empty() {
                    let label = if searching {
                        tr!("models.none_found")
                    } else if selected_tab == ModelPickerTab::Favorites {
                        tr!("models.favorite_hint")
                    } else if matches!(
                        selected_tab,
                        ModelPickerTab::Provider(provider)
                            if pending_discoveries.contains(&provider)
                    ) {
                        tr!("models.loading")
                    } else if let Some(error) = discovery_error.as_deref() {
                        tr!("models.discovery_failed", error = error)
                    } else {
                        tr!("models.none_reported")
                    };
                    rows = rows.child(
                        div()
                            .h_full()
                            .px(px(16.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_center()
                            .text_size(sp(12.5))
                            .text_color(theme.text_ghost)
                            .child(label),
                    );
                }

                for (row_index, entry) in available_models.iter().enumerate() {
                    let kind = entry.provider;
                    let model = &entry.model;
                    let is_selected = kind == provider
                        && entry.account_id == session_account_id
                        && selected_model.as_deref() == Some(model.id.as_str());
                    let is_highlighted = highlight == Some(row_index);
                    let is_favorite = favorites
                        .iter()
                        .any(|favorite| favorite.provider == kind && favorite.model == model.id);
                    let model_id = model.id.clone();
                    let row_account_id = entry.account_id.clone();
                    let select_weak = weak.clone();
                    let select_popover = popover.clone();
                    let favorite_model_id = model.id.clone();
                    let key_favorite_model_id = model.id.clone();
                    let favorite_weak = weak.clone();
                    let key_favorite_weak = weak.clone();
                    let show_account_in_subtitle =
                        searching || selected_tab == ModelPickerTab::Favorites;
                    let subtitle = model_picker_entry_subtitle(
                        kind,
                        show_account_in_subtitle
                            .then_some(entry.account_label.as_deref())
                            .flatten(),
                        model.sub_provider.as_deref(),
                    );
                    let row_suffix = entry.account_id.as_deref().unwrap_or("default");
                    rows = rows.child(
                        div()
                            .id(SharedString::from(format!(
                                "model-row-{}-{}-{}",
                                kind.id(),
                                row_suffix,
                                model.id
                            )))
                            .h(px(58.0))
                            .px(px(12.0))
                            .rounded(px(9.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .cursor_default()
                            // Reserved on every row so highlighting one cannot
                            // resize it and shift the list by a pixel.
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .when(is_selected, |element| element.bg(theme.overlay_strong))
                            // The keyboard cursor reads as a ring rather than a
                            // fill, so it stays legible on the current model's
                            // already-filled row.
                            .when(is_highlighted, |element| {
                                element.bg(theme.overlay).border_color(theme.accent)
                            })
                            .hover(|element| element.bg(theme.overlay))
                            .active(|element| element.opacity(0.85))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(sp(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.text)
                                            .child(SharedString::from(model.name.clone())),
                                    )
                                    .child(
                                        div()
                                            .mt(px(4.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(provider_mark(
                                                kind,
                                                10.5,
                                                provider_color(&theme, kind).opacity(0.85),
                                            ))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(sp(12.5))
                                                    .text_color(theme.text_tertiary)
                                                    .child(SharedString::from(subtitle)),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "favorite-model-{}-{}-{}",
                                        kind.id(),
                                        row_suffix,
                                        model.id
                                    )))
                                    .tab_index(0)
                                    .focus_visible(|style| {
                                        style.border_1().border_color(theme.accent)
                                    })
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(|element| element.bg(theme.overlay_strong))
                                    .child(icon(
                                        if is_favorite {
                                            "icons/star-filled.svg"
                                        } else {
                                            "icons/star.svg"
                                        },
                                        14.0,
                                        if is_favorite {
                                            theme.favorite
                                        } else {
                                            theme.text_ghost
                                        },
                                    ))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let _ = favorite_weak.update(cx, |this, cx| {
                                            this.toggle_favorite_model(
                                                kind,
                                                favorite_model_id.clone(),
                                                cx,
                                            );
                                        });
                                    })
                                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                                        if !event.keystroke.modifiers.modified()
                                            && matches!(
                                                event.keystroke.key.as_str(),
                                                "enter" | "space"
                                            )
                                        {
                                            cx.stop_propagation();
                                            let _ = key_favorite_weak.update(cx, |this, cx| {
                                                this.toggle_favorite_model(
                                                    kind,
                                                    key_favorite_model_id.clone(),
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                            .on_click(move |_, window, cx| {
                                let _ = select_weak.update(cx, |this, cx| {
                                    this.choose_agent_model(
                                        kind,
                                        row_account_id.clone(),
                                        model_id.clone(),
                                        cx,
                                    );
                                });
                                select_popover.close(window, cx);
                            }),
                    );
                }

                let next_models = available_models.clone();
                let previous_models = available_models.clone();
                let confirm_models = available_models.clone();
                let favorite_models = available_models.clone();
                let next_weak = weak.clone();
                let previous_weak = weak.clone();
                let next_tab_weak = weak.clone();
                let previous_tab_weak = weak.clone();
                let confirm_weak = weak.clone();
                let favorite_shortcut_weak = weak.clone();
                let confirm_popover = popover.clone();
                div()
                    .w(px(460.0))
                    .h(px(390.0))
                    .rounded(px(13.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.raised)
                    .shadow_lg()
                    .flex()
                    // The filter field keeps focus and the selected row is only
                    // drawn, never focused — the same split Zed's picker uses.
                    // These arrive as actions bound to `WakuMenu > TextInput`,
                    // which is the only way to claim a key out from under a
                    // focused text field.
                    .on_action(move |_: &SelectNextEntry, _, cx| {
                        let _ = next_weak.update(cx, |this, cx| {
                            this.move_model_picker_highlight("down", &next_models, cx);
                        });
                    })
                    .on_action(move |_: &SelectPreviousEntry, _, cx| {
                        let _ = previous_weak.update(cx, |this, cx| {
                            this.move_model_picker_highlight("up", &previous_models, cx);
                        });
                    })
                    .on_action(move |_: &SelectNextTab, _, cx| {
                        let _ = next_tab_weak.update(cx, |this, cx| {
                            this.cycle_model_picker_tab("down", cx);
                        });
                    })
                    .on_action(move |_: &SelectPreviousTab, _, cx| {
                        let _ = previous_tab_weak.update(cx, |this, cx| {
                            this.cycle_model_picker_tab("up", cx);
                        });
                    })
                    .on_action(move |_: &ConfirmEntry, window, cx| {
                        let _ = confirm_weak.update(cx, |this, cx| {
                            this.choose_highlighted_model(&confirm_models, cx);
                        });
                        confirm_popover.close(window, cx);
                        window.refresh();
                    })
                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                        let primary_only = event.keystroke.modifiers.secondary()
                            && !event.keystroke.modifiers.alt
                            && !event.keystroke.modifiers.shift
                            && !event.keystroke.modifiers.function
                            && if cfg!(target_os = "macos") {
                                !event.keystroke.modifiers.control
                            } else {
                                !event.keystroke.modifiers.platform
                            };
                        if primary_only && event.keystroke.key.eq_ignore_ascii_case("d") {
                            let _ = favorite_shortcut_weak.update(cx, |this, cx| {
                                this.toggle_highlighted_model_favorite(&favorite_models, cx);
                            });
                            cx.stop_propagation();
                        }
                    })
                    .child(sidebar)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .rounded_tr(px(12.0))
                            .rounded_br(px(12.0))
                            .bg(theme.surface)
                            .child(search_input)
                            .when_some(account_bar, |panel, bar| panel.child(bar))
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .relative()
                                    .child(rows)
                                    .child(scrollbar::vertical(&scroll, &scrollbar_state)),
                            ),
                    )
                    .into_any_element()
            },
        )
    }

    fn select_model_picker_account(
        &mut self,
        provider: ProviderKind,
        account_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let host_key = self.selected_host_key();
        let validated =
            self.validated_account_id_for_host(&host_key, provider, account_id.as_deref());
        if self.model_picker_account.get(&provider) == Some(&validated) {
            return;
        }
        self.model_picker_account.insert(provider, validated);
        self.model_picker_highlight = None;
        if provider == ProviderKind::Antigravity
            || (host_key == waku_client::hosts::HostKey::Local
                && provider.supports_multiple_accounts())
        {
            self.refresh_provider_model_discovery(provider);
        }
        self.reveal_selected_picker_model();
        cx.notify();
    }

    /// Move the picker's drawn selection. Nothing is focused: the filter field
    /// keeps focus so typing continues to narrow the list.
    fn move_model_picker_highlight(
        &mut self,
        key: &str,
        models: &[PickerModelEntry],
        cx: &mut Context<Self>,
    ) {
        let current = self
            .model_picker_highlight
            .filter(|index| *index < models.len());
        let Some(next) = next_picker_highlight(current, models.len(), key) else {
            return;
        };
        self.model_picker_highlight = Some(next);
        self.model_picker_scroll.scroll_to_item(next);
        cx.notify();
    }

    /// Step the sidebar rail to the adjacent usable tab, wrapping at both
    /// ends. `tab`/`shift-tab` land here from under the focused filter field,
    /// the same route the arrows take. A live query hides which tab is
    /// selected and searches across all of them, so cycling waits until the
    /// field is cleared.
    fn cycle_model_picker_tab(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.model_search.read(cx).content().trim().is_empty() {
            return;
        }
        let disabled = self
            .disabled_providers_for(&self.selected_host_key())
            .to_vec();
        let tabs = visible_picker_tabs(self.provider_probes(), &disabled);
        let current = tabs.iter().position(|tab| *tab == self.model_picker_tab);
        let Some(next) = next_picker_highlight(current, tabs.len(), key) else {
            return;
        };
        self.select_model_picker_tab(tabs[next], cx);
    }

    /// Bring the current model's row into view whenever the picker shows the
    /// unfiltered list — on open, on a cleared query, and on tab switches.
    ///
    /// The request parks in the scroll handle until the row list next paints,
    /// so it may be issued from the open toggle before the deferred panel
    /// exists, and a tab whose models are still loading reveals the row once
    /// they arrive. Without a row to reveal it falls back to the top, so a
    /// scroll offset from an earlier open never leaks into a fresh list.
    pub(super) fn reveal_selected_picker_model(&self) {
        let host_key = self.selected_host_key();
        let session = self.selected_session();
        let provider = session.map(|session| session.provider).unwrap_or_default();
        let session_account_id = session.and_then(|session| {
            self.validated_account_id_for_host(&host_key, provider, session.account_id.as_deref())
        });
        let selected_model = session.and_then(|session| self.catalog_model_id_for_session(session));
        let disabled = self.disabled_providers_for(&host_key).to_vec();
        let accounts = self.provider_accounts_for(&host_key).to_vec();
        let index = visible_picker_entries(
            self.provider_probes(),
            &self.state.favorite_models,
            &disabled,
            &accounts,
            &self.model_picker_account,
            (host_key == waku_client::hosts::HostKey::Local).then_some(&self.local_account_probes),
            self.model_picker_tab,
            "",
        )
        .iter()
        .position(|entry| {
            entry.provider == provider
                && entry.account_id == session_account_id
                && selected_model == Some(entry.model.id.as_str())
        })
        .unwrap_or(0);
        self.model_picker_scroll.scroll_to_item(index);
    }

    /// Take the row the selection is on, defaulting to the first so `enter`
    /// works the moment the panel opens.
    fn choose_highlighted_model(&mut self, models: &[PickerModelEntry], cx: &mut Context<Self>) {
        let Some(entry) = models.get(self.model_picker_highlight.unwrap_or(0)) else {
            return;
        };
        let (kind, account_id, model_id) = (
            entry.provider,
            entry.account_id.clone(),
            entry.model.id.clone(),
        );
        self.choose_agent_model(kind, account_id, model_id, cx);
    }

    fn toggle_highlighted_model_favorite(
        &mut self,
        models: &[PickerModelEntry],
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = models.get(self.model_picker_highlight.unwrap_or(0)) else {
            return;
        };
        let (kind, model_id) = (entry.provider, entry.model.id.clone());
        self.toggle_favorite_model(kind, model_id, cx);
    }

    pub(super) fn render_model_traits_control(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::current(cx);
        let session = self.selected_session()?;
        let model = self.model_metadata_for_session(session)?;
        if model.reasoning_efforts.is_empty()
            && model.service_tiers.is_empty()
            && model.context_windows.is_empty()
        {
            return None;
        }

        let cursor_suffix = (session.provider == ProviderKind::Cursor)
            .then(|| self.model_for_session(session))
            .flatten()
            .and_then(|requested| {
                self.provider_probe(session.provider).and_then(|probe| {
                    waku_protocol::model_catalog::cursor_catalog_model(&probe.models, requested)
                })
            })
            .map(|matched| matched.suffix)
            .unwrap_or_default();
        let suffix_effort = waku_protocol::model_catalog::cursor_suffix_reasoning_effort(
            &cursor_suffix,
            &model.reasoning_efforts,
        );
        let suffix_tier = waku_protocol::model_catalog::cursor_suffix_service_tier(
            &cursor_suffix,
            &model.service_tiers,
        );

        let selected_effort = session
            .reasoning_effort
            .as_deref()
            .filter(|selected| {
                model
                    .reasoning_efforts
                    .iter()
                    .any(|option| option.id == *selected)
            })
            .or(suffix_effort.as_deref())
            .or(model.default_reasoning_effort.as_deref())
            .or_else(|| {
                model
                    .reasoning_efforts
                    .first()
                    .map(|option| option.id.as_str())
            })
            .map(str::to_owned);
        let effort_label = selected_effort.as_deref().and_then(|selected| {
            model
                .reasoning_efforts
                .iter()
                .find(|option| option.id == selected)
                .map(|option| option.label.clone())
        });

        let selected_tier = session
            .service_tier
            .as_deref()
            .filter(|selected| {
                *selected == "default"
                    || model
                        .service_tiers
                        .iter()
                        .any(|option| option.id == *selected)
            })
            .or(suffix_tier.as_deref())
            .or(model.default_service_tier.as_deref())
            .unwrap_or("default")
            .to_owned();
        let tier_label = if selected_tier == "default" {
            tr!("models.standard")
        } else {
            model
                .service_tiers
                .iter()
                .find(|option| option.id == selected_tier)
                .map(|option| option.label.clone())
                .unwrap_or_else(|| selected_tier.clone())
        };
        let selected_window = session
            .context_window
            .as_deref()
            .filter(|selected| {
                model
                    .context_windows
                    .iter()
                    .any(|option| option.id == *selected)
            })
            .or(model.default_context_window.as_deref())
            .or_else(|| {
                model
                    .context_windows
                    .first()
                    .map(|option| option.id.as_str())
            })
            .map(str::to_owned);
        // A non-default window changes what the session costs and how much it
        // can hold, so it reads on the chip rather than only inside the menu.
        let window_label = selected_window
            .as_deref()
            .filter(|selected| model.default_context_window.as_deref() != Some(selected))
            .and_then(|selected| {
                model
                    .context_windows
                    .iter()
                    .find(|option| option.id == selected)
                    .map(|option| option.label.clone())
            });

        let fast = selected_tier == "fast" || tier_label.eq_ignore_ascii_case("fast");
        let trigger_label = match (
            effort_label.unwrap_or_else(|| tier_label.clone()),
            window_label,
        ) {
            (label, Some(window)) => format!("{label} · {window}"),
            (label, None) => label,
        };
        let reasoning_efforts = model.reasoning_efforts.clone();
        let default_effort = model.default_reasoning_effort.clone();
        let service_tiers = model.service_tiers.clone();
        let context_windows = model.context_windows.clone();
        let default_window = model.default_context_window.clone();
        let default_tier = model
            .default_service_tier
            .clone()
            .unwrap_or_else(|| "default".to_owned());
        let weak = cx.entity().downgrade();
        let handle = self.menu_handle("model-traits", cx);
        Some(dropdown_menu(
            MenuChip::new("model-traits")
                .when(fast, |trigger| {
                    trigger.icon("icons/zap.svg", theme.text_secondary)
                })
                .label(trigger_label)
                .caret(false)
                .selected(handle.is_open()),
            "model-traits-menu",
            &handle,
            MenuAlign::AboveLeft,
            move |_| {
                let mut items = Vec::new();
                if !reasoning_efforts.is_empty() {
                    items.push(MenuItem::Header(tr!("models.reasoning").into()));
                    for option in reasoning_efforts.clone() {
                        let weak = weak.clone();
                        let effort = option.id;
                        let is_default = default_effort.as_deref() == Some(effort.as_str());
                        let selected = selected_effort.as_deref() == Some(effort.as_str());
                        items.push(
                            traits_choice(theme, option.label, is_default, selected).on_click(
                                move |_, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.set_reasoning_effort(effort.clone(), cx);
                                    });
                                },
                            ),
                        );
                    }
                }
                if !service_tiers.is_empty() {
                    if !reasoning_efforts.is_empty() {
                        items.push(MenuItem::Separator);
                    }
                    items.push(MenuItem::Header(tr!("models.service_tier").into()));
                    let weak_standard = weak.clone();
                    items.push(
                        traits_choice(
                            theme,
                            tr!("models.standard"),
                            default_tier == "default",
                            selected_tier == "default",
                        )
                        .on_click(move |_, cx| {
                            let _ = weak_standard.update(cx, |this, cx| {
                                this.set_service_tier("default".to_owned(), cx);
                            });
                        }),
                    );
                    for option in service_tiers.clone() {
                        let weak = weak.clone();
                        let tier = option.id;
                        let is_default = default_tier == tier;
                        let selected = selected_tier == tier;
                        items.push(
                            traits_choice(theme, option.label, is_default, selected).on_click(
                                move |_, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.set_service_tier(tier.clone(), cx);
                                    });
                                },
                            ),
                        );
                    }
                }
                if !context_windows.is_empty() {
                    if !reasoning_efforts.is_empty() || !service_tiers.is_empty() {
                        items.push(MenuItem::Separator);
                    }
                    items.push(MenuItem::Header(tr!("models.context_window").into()));
                    for option in context_windows.clone() {
                        let weak = weak.clone();
                        let window = option.id;
                        let is_default = default_window.as_deref() == Some(window.as_str());
                        let selected = selected_window.as_deref() == Some(window.as_str());
                        items.push(
                            traits_choice(theme, option.label, is_default, selected).on_click(
                                move |_, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.set_context_window(window.clone(), cx);
                                    });
                                },
                            ),
                        );
                    }
                }
                items
            },
        ))
    }

    pub(super) fn render_access_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let session = self.selected_session();
        let selected_mode = session
            .map(|session| session.runtime_mode)
            .unwrap_or_default();
        let selected_provider = session.map(|session| session.provider);
        let is_droid = selected_provider == Some(ProviderKind::Droid);
        let weak = cx.entity().downgrade();
        let handle = self.menu_handle("runtime-mode", cx);
        dropdown_menu(
            MenuChip::new("runtime-mode")
                .icon(selected_mode.icon(), theme.text_tertiary)
                .label(selected_mode.label())
                .caret(false)
                .selected(handle.is_open()),
            "runtime-mode-menu",
            &handle,
            MenuAlign::AboveLeft,
            move |_| {
                RuntimeMode::ACCESS_OPTIONS
                    .into_iter()
                    .map(|option| {
                        let weak = weak.clone();
                        let selected = option == selected_mode;
                        MenuItem::custom(move |_, _| {
                            div()
                                .w(px(288.0))
                                .py(px(4.0))
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(icon(option.icon(), 14.0, theme.text_tertiary))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .w_full()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(sp(12.5))
                                                        .font_weight(if selected {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(theme.text)
                                                        .child(option.label()),
                                                )
                                                .when(is_droid, |header| {
                                                    header.child(
                                                        div()
                                                            .h(px(17.0))
                                                            .px(px(5.0))
                                                            .flex_none()
                                                            .rounded(px(4.0))
                                                            .border_1()
                                                            .border_color(theme.border_strong)
                                                            .bg(theme.overlay)
                                                            .flex()
                                                            .items_center()
                                                            .font_family(md::render::MONO_FAMILY)
                                                            .text_size(sp(11.0))
                                                            .text_color(theme.text_tertiary)
                                                            .child(option.droid_autonomy_level()),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .mt(px(2.0))
                                                .text_size(sp(12.5))
                                                .line_height(sp(14.0))
                                                .whitespace_normal()
                                                .text_color(theme.text_tertiary)
                                                .child(runtime_mode_description(
                                                    selected_provider,
                                                    option,
                                                )),
                                        ),
                                )
                                .when(selected, |element| {
                                    element.child(icon(
                                        "icons/check.svg",
                                        11.0,
                                        theme.text_tertiary,
                                    ))
                                })
                                .into_any_element()
                        })
                        .on_click(move |_, cx| {
                            let _ = weak.update(cx, |this, cx| this.set_runtime_mode(option, cx));
                        })
                    })
                    .collect()
            },
        )
    }

    pub(super) fn render_agent_preset_control(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self
            .selected_session()
            .filter(|session| session.provider == ProviderKind::DeepSeek)?;
        if session.has_started() || session.is_busy() {
            return None;
        }
        let presets = self
            .provider_probe(ProviderKind::DeepSeek)
            .map(|probe| probe.agent_presets.clone())
            .unwrap_or_default();
        if presets.is_empty() {
            return None;
        }
        let selected_id = self.agent_preset_for_session(session)?;
        let selected_label = self.agent_preset_label_for_session(session)?;
        let theme = Theme::current(cx);
        let weak = cx.entity().downgrade();
        let refresh_weak = weak.clone();
        let handle = self.menu_handle_with("agent-preset", cx, move |open, _, cx| {
            if open {
                let _ = refresh_weak.update(cx, |this, _| {
                    this.refresh_provider_model_discovery(ProviderKind::DeepSeek);
                });
            }
        });
        let trigger = MenuChip::new("agent-preset")
            .icon("icons/bot.svg", theme.text_tertiary)
            .label(selected_label)
            .caret(false)
            .selected(handle.is_open());

        Some(dropdown_menu(
            trigger,
            "agent-preset-menu",
            &handle,
            MenuAlign::AboveLeft,
            move |_| {
                presets
                    .clone()
                    .into_iter()
                    .map(|preset| {
                        let weak = weak.clone();
                        let preset_id = preset.id.clone();
                        let selected = preset_id == selected_id;
                        let name = if preset.is_custom {
                            format!("{} · {}", preset.display_name(), tr!("agent_preset.custom"))
                        } else {
                            preset.display_name()
                        };
                        let description = preset
                            .display_description()
                            .unwrap_or_else(|| tr!("agent_preset.no_description"))
                            // GPUI wraps at Unicode line-break opportunities,
                            // but an underscored tool name is otherwise one
                            // indivisible word. The zero-width spaces preserve
                            // its visible spelling while allowing the menu to
                            // keep it inside the card.
                            .replace('_', "_\u{200b}");
                        MenuItem::custom(move |_, _| {
                            div()
                                .w(px(340.0))
                                .py(px(5.0))
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .w_full()
                                                .truncate()
                                                .text_size(sp(12.5))
                                                .font_weight(if selected {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(theme.text)
                                                .child(name.clone()),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .mt(px(2.0))
                                                .text_size(sp(12.5))
                                                .line_height(sp(14.0))
                                                .whitespace_normal()
                                                .overflow_hidden()
                                                .text_color(theme.text_tertiary)
                                                .child(description.clone()),
                                        ),
                                )
                                .when(selected, |element| {
                                    element.child(icon(
                                        "icons/check.svg",
                                        11.0,
                                        theme.text_tertiary,
                                    ))
                                })
                                .into_any_element()
                        })
                        .on_click(move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.set_agent_preset(preset_id.clone(), cx);
                            });
                        })
                    })
                    .collect()
            },
        ))
    }

    /// The thread-goal chip: present only while the provider reports a goal,
    /// it pairs a target icon with the status phrase (and budget consumption)
    /// and opens the goal dialog. `/goal` is the keyboard route to the same
    /// surface.
    pub(super) fn render_goal_control(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.selected_session()?;
        let goal = session.thread_goal.as_ref()?;
        let session_id = session.id;
        let theme = Theme::current(cx);
        let color = super::goal_dialog::goal_status_color(goal.status, &theme);
        // Elapsed pursuit time accrues only while a turn actually runs,
        // matching how the provider accounts it.
        let live_elapsed_seconds = (goal.status == crate::model::ThreadGoalStatus::Active
            && session.is_busy())
        .then(|| self.goal_observed_at.get(&session_id))
        .flatten()
        .map_or(0, |observed| observed.elapsed().as_secs() as i64);
        let label = super::goal_dialog::goal_chip_label(goal, live_elapsed_seconds);
        let objective = goal.objective.clone();
        Some(
            div()
                .id("composer-goal")
                .tab_index(0)
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .h(px(24.0))
                .px(px(7.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .text_size(sp(12.5))
                .line_height(sp(14.0))
                .text_color(color)
                .child(icon("icons/target.svg", 10.5, color))
                .child(div().max_w(px(220.0)).truncate().child(label))
                .hover(|element| element.bg(theme.overlay))
                .tooltip(Tooltip::text(objective))
                .on_activation(cx, move |this, _, cx| {
                    this.request_goal_dialog(session_id, None, false, cx);
                })
                .into_any_element(),
        )
    }

    /// Stage files dropped onto the composer as attachment chips. The mention
    /// each chip will submit takes the autocomplete's form: relative to the
    /// project root when the file is inside it, absolute otherwise,
    /// directories with a trailing slash.
    pub(super) fn stage_dropped_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.stage_attachment_paths(paths.paths(), cx) {
            return;
        }
        let focus = self.view.composer.read(cx).focus();
        window.focus(&focus, cx);
    }

    fn stage_attachment_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) -> bool {
        if paths.is_empty() {
            return false;
        }
        let paths = paths.to_vec();
        let daemon = self.selected_daemon().clone();
        let draft_owner = self.selected_composer_draft_key();
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut stored = Vec::with_capacity(paths.len());
                    for source_path in paths {
                        let (name, upload, image_bytes) =
                            attachment_upload_from_path(&source_path)?;
                        let is_image = image_bytes.is_some();
                        let preview_image = image_bytes.and_then(|bytes| {
                            image_preview::image_format_for_name(&name)
                                .map(|format| Arc::new(gpui::Image::from_bytes(format, bytes)))
                        });
                        let response = daemon.client().request(
                            Uuid::nil(),
                            Uuid::nil(),
                            waku_client::Command::ImportAttachment { name, upload },
                        )?;
                        let waku_client::ResponsePayload::AttachmentStored { attachment } =
                            response
                        else {
                            anyhow::bail!("the daemon returned an invalid attachment response");
                        };
                        stored.push((attachment, preview_image, is_image));
                    }
                    Ok::<_, anyhow::Error>(stored)
                })
                .await;
            let _ = waku.update(cx, |waku, cx| match result {
                Ok(stored) => {
                    if waku.selected_composer_draft_key() == draft_owner {
                        let mut changed = false;
                        for (attachment, preview_image, is_image) in stored {
                            changed |= waku.stage_daemon_attachment(
                                attachment.path,
                                attachment.name,
                                attachment.is_dir,
                                is_image,
                                attachment.reference,
                                preview_image,
                            );
                        }
                        if changed {
                            waku.schedule_composer_draft_save(cx);
                            cx.notify();
                        }
                    } else if waku
                        .with_chat_view(chat_split::ChatPaneRole::Unfocused, |waku| {
                            if waku.selected_composer_draft_key() != draft_owner {
                                return false;
                            }
                            let mut changed = false;
                            for (attachment, preview_image, is_image) in stored {
                                changed |= waku.stage_daemon_attachment(
                                    attachment.path,
                                    attachment.name,
                                    attachment.is_dir,
                                    is_image,
                                    attachment.reference,
                                    preview_image,
                                );
                            }
                            if changed {
                                waku.capture_current_composer_draft(cx);
                            }
                            changed
                        })
                        .unwrap_or(false)
                    {
                        waku.schedule_composer_draft_save(cx);
                        cx.notify();
                    }
                }
                Err(error) => {
                    waku.show_toast(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
        true
    }

    fn stage_daemon_attachment(
        &mut self,
        path: PathBuf,
        name: String,
        is_dir: bool,
        is_image: bool,
        reference: String,
        client_preview_image: Option<Arc<gpui::Image>>,
    ) -> bool {
        if self.view.composer_attachments.iter().any(|attachment| {
            attachment.path == path
                || attachment.blob_reference.as_deref() == Some(reference.as_str())
        }) {
            return false;
        }
        let mut mention = path.display().to_string();
        if is_dir {
            append_directory_mention_separator(&mut mention);
        }
        self.view.composer_attachments.push(ComposerAttachment {
            path,
            client_preview_image,
            mention,
            name: SharedString::from(name),
            is_dir,
            is_image,
            blob_reference: Some(reference),
        });
        true
    }

    /// Stage the clipboard's primary image/file representation. On-disk paths
    /// reuse drop handling immediately; raw image bytes are copied into Waku's
    /// durable blob store on the background executor before their chip appears.
    pub(super) fn stage_pasted_attachments(
        &mut self,
        entries: Vec<ClipboardEntry>,
        cx: &mut Context<Self>,
    ) {
        let images = match pasted_attachment_payload(entries) {
            Some(PastedAttachmentPayload::Paths(paths)) => {
                self.stage_attachment_paths(&paths, cx);
                return;
            }
            Some(PastedAttachmentPayload::Images(images)) => images,
            None => return,
        };

        let daemon = self.selected_daemon().clone();
        let draft_owner = self.selected_composer_draft_key();
        cx.spawn(async move |waku, cx| {
            let stored = cx
                .background_executor()
                .spawn(async move {
                    let image_count = images.len();
                    images
                        .into_iter()
                        .enumerate()
                        .map(|(index, image)| {
                            let preview_image = Arc::new(image);
                            let bytes = preview_image.bytes.clone();
                            let response = daemon
                                .client()
                                .request(
                                    Uuid::nil(),
                                    Uuid::nil(),
                                    waku_client::Command::StoreBlob {
                                        mime_type: preview_image.format.mime_type().to_owned(),
                                        bytes,
                                    },
                                )
                                .map_err(|error| error.to_string())?;
                            let waku_client::ResponsePayload::BlobStored { reference, path } =
                                response
                            else {
                                return Err("the daemon returned an invalid blob response".into());
                            };
                            let extension = path
                                .extension()
                                .and_then(|extension| extension.to_str())
                                .unwrap_or("png");
                            let name = if image_count == 1 {
                                format!("image.{extension}")
                            } else {
                                format!("image-{}.{extension}", index + 1)
                            };
                            Ok::<_, String>((path, name, reference, preview_image))
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .await;
            let _ = waku.update(cx, |waku, cx| match stored {
                Ok(stored) => {
                    if waku.selected_composer_draft_key() != draft_owner {
                        return;
                    }
                    let mut staged = false;
                    for (path, name, reference, preview_image) in stored {
                        staged |= waku.stage_daemon_attachment(
                            path,
                            name,
                            false,
                            true,
                            reference,
                            Some(preview_image),
                        );
                    }
                    if staged {
                        waku.schedule_composer_draft_save(cx);
                        cx.notify();
                    }
                }
                Err(error) => {
                    waku.show_toast(tr!("errors.store_pasted_image", error = error));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The text and attachment presentation accepted from the composer. The
    /// stored prompt keeps its `@` mentions and visible command syntax, while
    /// sent-message UI uses `display_content` and retained attachment metadata.
    pub(super) fn submission_with_attachments(
        &mut self,
        prompt: &str,
        cx: &mut Context<Self>,
    ) -> Option<ComposerSubmission> {
        self.submission_with_attachments_inner(prompt, false, cx)
    }

    pub(super) fn submission_with_attachments_for_steer(
        &mut self,
        prompt: &str,
        cx: &mut Context<Self>,
    ) -> Option<ComposerSubmission> {
        self.submission_with_attachments_inner(prompt, true, cx)
    }

    fn submission_with_attachments_inner(
        &mut self,
        prompt: &str,
        steer: bool,
        cx: &mut Context<Self>,
    ) -> Option<ComposerSubmission> {
        if self.defer_uncached_local_command(prompt, false, steer, cx) {
            return None;
        }
        if self.execute_local_composer_command(prompt, cx) {
            return None;
        }
        // Nothing installed or switched on can run this. Refuse before the
        // draft is consumed, so the text and its attachments survive until a
        // provider is available — every send route lands here, so `enter`,
        // the button, and steering are all covered by this one check.
        if self.model_picker_has_no_providers() {
            return None;
        }
        for attachment in &self.view.composer_attachments {
            if let (Some(reference), Some(image)) = (
                attachment.blob_reference.as_ref(),
                attachment.client_preview_image.as_ref(),
            ) {
                self.remote_images.borrow_mut().insert(
                    (
                        self.selected_host_key(),
                        self.hosts
                            .get(&self.selected_host_key())
                            .map_or(0, |host| host.generation),
                        reference.clone(),
                    ),
                    RemoteImageState::Ready(image.clone()),
                );
            }
        }
        let attachments = self
            .view.composer_attachments
            .drain(..)
            .map(MessageAttachment::from)
            .collect::<Vec<_>>();
        let mentions = attachments
            .iter()
            .map(|attachment| attachment.mention.clone())
            .collect::<Vec<_>>();
        let submission = merged_submission(prompt, &mentions)?;
        let display_content = (!attachments.is_empty()).then(|| prompt.trim().to_owned());
        self.discard_current_composer_draft(cx);
        Some(ComposerSubmission {
            prompt: submission,
            display_content,
            attachments,
        })
    }

    /// Append a terminal excerpt to the draft and focus the composer so the
    /// user can send or adjust it. The excerpt stays editable text: drafts,
    /// transcript rendering, and provider prompts already carry it.
    pub(super) fn add_terminal_context(
        &mut self,
        context: crate::terminal::TerminalSelectionContext,
        cx: &mut Context<Self>,
    ) {
        let block = crate::terminal::terminal_context_block(&context);
        let (insert_at, separator) = {
            let content = self.view.composer.read(cx).content(cx);
            (
                content.len(),
                if content.trim().is_empty() {
                    ""
                } else {
                    "\n\n"
                },
            )
        };
        self.view.composer.update(cx, |composer, cx| {
            composer.replace_range(insert_at..insert_at, &format!("{separator}{block}"), cx);
        });
        self.show_chat_surface(true, cx);
        self.composer_focus_pending = true;
        cx.notify();
    }

    pub(super) fn execute_local_composer_command(
        &mut self,
        prompt: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.execute_local_composer_command_inner(prompt, false, cx)
    }

    pub(super) fn execute_local_composer_command_on_accept(
        &mut self,
        prompt: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.execute_local_composer_command_inner(prompt, true, cx)
    }

    fn execute_local_composer_command_inner(
        &mut self,
        prompt: &str,
        from_autocomplete: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.defer_uncached_local_command(prompt, from_autocomplete, false, cx)
            || self.execute_resume_composer_command(prompt, cx)
            || self.execute_fast_mode_toggle(prompt, cx)
            || self.execute_goal_composer_command(prompt, cx)
            || self.execute_codex_usage_command(prompt, cx)
            || self.execute_antigravity_local_command(prompt, from_autocomplete, cx)
            || self.execute_droid_local_command(prompt, from_autocomplete, cx)
    }

    /// Resolve the entire selected host/workspace/account catalog before a
    /// client-local command can steal a project or user template's name.
    /// This is a submission/accept path, never a render path.
    fn defer_uncached_local_command(
        &mut self,
        prompt: &str,
        from_autocomplete: bool,
        steer: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::composer_complete::{
            is_codex_usage_submission, parse_antigravity_local_command, parse_droid_local_command,
        };
        let (provider, raw_account_id, reported) = self
            .selected_session()
            .map(|session| {
                (
                    session.provider,
                    session.account_id.clone(),
                    session.available_commands.clone(),
                )
            })
            .unwrap_or((
                self.state.last_provider,
                self.state.last_account_id.clone(),
                Vec::new(),
            ));
        let codex_control = provider == ProviderKind::Codex
            && matches!(
                prompt.trim().split_whitespace().next(),
                Some("/fast" | "/goal")
            );
        let candidate = is_codex_usage_submission(provider, prompt, &[])
            || codex_control
            || parse_antigravity_local_command(provider, prompt, &[]).is_some_and(|command| {
                !from_autocomplete || command.executes_on_autocomplete_accept()
            })
            || parse_droid_local_command(provider, prompt, &[]).is_some_and(|command| {
                !from_autocomplete || command.executes_on_autocomplete_accept()
            });
        if !candidate {
            return false;
        }
        let Some(scope) = self.selected_panel_scope() else {
            return false;
        };
        let account_id =
            self.validated_account_id_for_host(&scope.host, provider, raw_account_id.as_deref());
        let binary_override =
            self.effective_binary_override_for_host(&scope.host, provider, account_id.as_deref());
        let config_dir =
            self.effective_config_dir_for_host(&scope.host, provider, account_id.as_deref());
        let key = (
            scope.host.clone(),
            provider,
            scope.workspace.clone(),
            binary_override.clone(),
            account_id,
        );
        let token = match self.slash_commands.read(&key) {
            Query::Ready(commands) => {
                self.slash_command_index = Rc::new(
                    crate::composer_complete::merge_reported_commands(&commands, &reported),
                );
                self.slash_command_index_key = Some(key);
                self.slash_command_index_loading = false;
                return false;
            }
            Query::Missing(token) => token,
            Query::Pending => {
                // Take ownership from an autocomplete-only scan so completion
                // resumes this exact action, guarded by this request's token.
                self.slash_commands.invalidate(&key);
                let Query::Missing(token) = self.slash_commands.read(&key) else {
                    unreachable!("invalidated command catalog must be missing");
                };
                token
            }
        };
        let prompt = prompt.to_owned();
        if !from_autocomplete && self.view.composer.read(cx).content(cx).is_empty() {
            // Keyboard submission has already cleared its field. Retain the
            // editable draft and attachments until discovery succeeds.
            self.view.composer
                .update(cx, |input, cx| input.replace_range(0..0, &prompt, cx));
        }
        let expected_content = self.view.composer.read(cx).content(cx).to_owned();
        let expected_session = self.state.selected_session;
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        let project_root = scope.workspace.clone();
        self.slash_command_index_loading = true;
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match workspace.request(
                        waku_client::WorkspaceOperation::DiscoverSlashCommands {
                            provider,
                            project_root,
                            binary_override,
                            config_dir,
                        },
                    ) {
                        Ok(waku_client::WorkspaceResult::SlashCommands { commands }) => {
                            Ok(commands)
                        }
                        Ok(_) => Err(anyhow::anyhow!(
                            "the daemon returned an invalid command catalog"
                        )),
                        Err(error) => Err(error),
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                let commands = match result {
                    Ok(commands) => commands,
                    Err(error) => {
                        waku.slash_commands.abandon(token);
                        waku.refresh_composer_sources(cx);
                        waku.show_toast(error.to_string());
                        cx.notify();
                        return;
                    }
                };
                if !waku.slash_commands.fulfill(token, commands) {
                    return;
                }
                waku.refresh_composer_sources(cx);
                if waku.state.selected_session != expected_session
                    || waku.selected_panel_scope().as_ref() != Some(&scope)
                    || waku.view.composer.read(cx).content(cx) != expected_content
                {
                    return;
                }
                if from_autocomplete {
                    if !waku.execute_local_composer_command_on_accept(&prompt, cx) {
                        let len = waku.view.composer.read(cx).content(cx).len();
                        waku.view.composer
                            .update(cx, |input, cx| input.replace_range(0..len, &prompt, cx));
                    }
                } else if let Some(submission) =
                    waku.submission_with_attachments_inner(&prompt, steer, cx)
                {
                    waku.view.composer.update(cx, |input, cx| input.clear(cx));
                    if steer {
                        waku.steer_composer_submission(submission, cx);
                    } else {
                        waku.submit_composer_submission(submission, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn execute_provider_model_picker(&mut self, can_choose_model: bool, cx: &mut Context<Self>) {
        self.view.composer.update(cx, |input, cx| input.clear(cx));
        if !can_choose_model {
            self.show_toast(tr!("commands.model_unavailable"));
            cx.notify();
        } else {
            cx.defer(|cx| cx.dispatch_action(&ToggleModelPicker));
        }
    }

    fn execute_provider_set_model(
        &mut self,
        provider: ProviderKind,
        can_choose_model: bool,
        session_account_id: Option<String>,
        account_id: Option<String>,
        query: String,
        cx: &mut Context<Self>,
    ) {
        if !can_choose_model {
            self.view.composer.update(cx, |input, cx| input.clear(cx));
            self.show_toast(tr!("commands.model_unavailable"));
            cx.notify();
            return;
        }
        let models = self
            .selected_session()
            .and_then(|session| self.provider_probe_for_session(session))
            .or_else(|| {
                self.provider_probe_for_account(
                    &self.selected_host_key(),
                    provider,
                    account_id.as_deref(),
                )
            })
            .map(|probe| probe.models.clone())
            .unwrap_or_default();
        if let Some((model_id, model_name)) = resolve_provider_model(&models, &query) {
            // Clear before applying so Edited does not repaint the old choice.
            self.view.composer.update(cx, |input, cx| input.clear(cx));
            if self.selected_session().is_some() {
                self.choose_agent_model(provider, session_account_id, model_id, cx);
            } else {
                let (effort, tier, window) = self.state.model_traits_for(provider, &model_id);
                self.state.last_provider = provider;
                self.state.last_account_id = account_id;
                self.state.last_model = Some(model_id);
                self.state.last_reasoning_effort = effort;
                self.state.last_service_tier = tier;
                self.state.last_context_window = window;
                self.save();
            }
            self.show_success_toast(tr!("commands.model_switched", model = model_name));
            cx.notify();
        } else {
            if models.is_empty() {
                self.refresh_provider_model_discovery(provider);
            }
            self.show_toast(tr!("commands.model_not_found", model = query));
            cx.notify();
        }
    }

    fn execute_provider_effort_show(&mut self, provider: ProviderKind, cx: &mut Context<Self>) {
        self.view.composer.update(cx, |input, cx| input.clear(cx));
        let summary = {
            let (model, active_effort) = match self.selected_session() {
                Some(session) => (
                    self.model_metadata_for_session(session),
                    session.reasoning_effort.as_deref(),
                ),
                None => {
                    let probe = self.provider_probe_for_account(
                        &self.selected_host_key(),
                        provider,
                        self.state.last_account_id.as_deref(),
                    );
                    let model = probe.and_then(|probe| {
                        self.state
                            .last_model
                            .as_deref()
                            .and_then(|id| probe.model(id))
                            .or_else(|| probe.preferred_model())
                    });
                    (model, self.state.last_reasoning_effort.as_deref())
                }
            };
            model.and_then(|model| {
                if model.reasoning_efforts.is_empty() {
                    return None;
                }
                let current_id = active_effort
                    .filter(|selected| {
                        model
                            .reasoning_efforts
                            .iter()
                            .any(|option| option.id == *selected)
                    })
                    .or(model.default_reasoning_effort.as_deref())
                    .or_else(|| {
                        model
                            .reasoning_efforts
                            .first()
                            .map(|option| option.id.as_str())
                    })?;
                let current_label = model
                    .reasoning_efforts
                    .iter()
                    .find(|option| option.id == current_id)
                    .map(|option| option.label.clone())
                    .unwrap_or_else(|| current_id.to_owned());
                let options = model
                    .reasoning_efforts
                    .iter()
                    .map(|option| option.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Some((current_label, options))
            })
        };
        match summary {
            Some((effort, options)) => {
                self.show_success_toast(tr!(
                    "commands.effort_current",
                    effort = effort,
                    options = options
                ));
            }
            None => {
                self.show_toast(tr!("commands.effort_unsupported"));
            }
        }
        cx.notify();
    }

    fn execute_provider_set_effort(
        &mut self,
        provider: ProviderKind,
        query: String,
        cx: &mut Context<Self>,
    ) {
        let efforts = match self.selected_session() {
            Some(session) => self.model_metadata_for_session(session),
            None => self
                .provider_probe_for_account(
                    &self.selected_host_key(),
                    provider,
                    self.state.last_account_id.as_deref(),
                )
                .and_then(|probe| {
                    self.state
                        .last_model
                        .as_deref()
                        .and_then(|id| probe.model(id))
                        .or_else(|| probe.preferred_model())
                }),
        }
        .map(|model| model.reasoning_efforts.clone())
        .unwrap_or_default();
        if efforts.is_empty() {
            self.view.composer.update(cx, |input, cx| input.clear(cx));
            self.show_toast(tr!("commands.effort_unsupported"));
            cx.notify();
            return;
        }
        if let Some((effort_id, effort_label)) = resolve_provider_effort(&efforts, &query) {
            self.view.composer.update(cx, |input, cx| input.clear(cx));
            if self.selected_session().is_some() {
                self.set_reasoning_effort(effort_id, cx);
            } else {
                self.state.last_reasoning_effort = Some(effort_id);
                self.save();
            }
            self.show_success_toast(tr!("commands.effort_switched", effort = effort_label));
            cx.notify();
        } else {
            let options = efforts
                .iter()
                .map(|option| option.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            self.show_toast(tr!(
                "commands.effort_invalid",
                effort = query,
                options = options
            ));
            cx.notify();
        }
    }

    fn execute_codex_usage_command(&mut self, prompt: &str, cx: &mut Context<Self>) -> bool {
        let (provider, session_account_id) = match self.selected_session() {
            Some(session) => (session.provider, session.account_id.as_deref()),
            None => (
                self.state.last_provider,
                self.state.last_account_id.as_deref(),
            ),
        };
        if !crate::composer_complete::is_codex_usage_submission(
            provider,
            prompt,
            &self.slash_command_index,
        ) {
            return false;
        }
        let host = self.selected_host_key();
        let account_id = self.validated_account_id_for_host(&host, provider, session_account_id);
        self.open_composer_usage(host, provider, account_id, cx);
        true
    }

    fn open_composer_usage(
        &mut self,
        host: waku_client::hosts::HostKey,
        provider: ProviderKind,
        account_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.view.composer.update(cx, |input, cx| input.clear(cx));
        self.usage_settings_host = host.clone();
        self.usage_view = UsageViewMode::Daily;
        self.refresh_plan_usage_now(&host, provider, account_id, cx);
        self.open_settings_page(SettingsPage::Usage, cx);
    }

    /// Bridge Antigravity's CLI-local commands (`/usage`, `/quota`, `/credits`,
    /// `/model`, `/effort`, exact `/swarm board`) without starting a turn.
    /// Agent-side commands (`/boost`, `/swarm <task>`, `/plan <task>`, etc.)
    /// return `None` from `parse_antigravity_local_command` and pass through
    /// untouched to `agy acp`.
    fn execute_antigravity_local_command(
        &mut self,
        prompt: &str,
        from_autocomplete: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::composer_complete::AntigravityLocalCommand;

        let (provider, can_choose_model, session_account_id) = match self.selected_session() {
            Some(session) => (
                session.provider,
                session.can_choose_model(),
                session.account_id.clone(),
            ),
            None => (
                self.state.last_provider,
                true,
                self.state.last_account_id.clone(),
            ),
        };
        let Some(command) = crate::composer_complete::parse_antigravity_local_command(
            provider,
            prompt,
            &self.slash_command_index,
        ) else {
            return false;
        };
        if from_autocomplete && !command.executes_on_autocomplete_accept() {
            return false;
        }

        let host = self.selected_host_key();
        let account_id = self.validated_account_id_for_host(
            &host,
            ProviderKind::Antigravity,
            session_account_id.as_deref(),
        );

        match command {
            AntigravityLocalCommand::Usage => {
                self.open_composer_usage(host, ProviderKind::Antigravity, account_id, cx);
            }
            AntigravityLocalCommand::ModelPicker => {
                self.execute_provider_model_picker(can_choose_model, cx);
            }
            AntigravityLocalCommand::SetModel(query) => {
                self.execute_provider_set_model(
                    ProviderKind::Antigravity,
                    can_choose_model,
                    session_account_id,
                    account_id,
                    query,
                    cx,
                );
            }
            AntigravityLocalCommand::EffortShow => {
                self.execute_provider_effort_show(ProviderKind::Antigravity, cx);
            }
            AntigravityLocalCommand::SetEffort(query) => {
                self.execute_provider_set_effort(ProviderKind::Antigravity, query, cx);
            }
            AntigravityLocalCommand::SwarmBoard => {
                self.view.composer.update(cx, |input, cx| input.clear(cx));
                self.open_antigravity_swarm_panel(cx);
            }
        }
        true
    }

    /// Bridge Factory Droid's CLI-local commands (`/model`, `/reasoning`,
    /// `/effort`, `/autonomy`, `/new`, `/clear`) without starting an ACP turn.
    fn execute_droid_local_command(
        &mut self,
        prompt: &str,
        from_autocomplete: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::composer_complete::DroidLocalCommand;

        const DROID_AUTONOMY_OPTIONS: &str = "normal, auto-low, auto-medium, auto-high";

        let (provider, can_choose_model, session_account_id) = match self.selected_session() {
            Some(session) => (
                session.provider,
                session.can_choose_model(),
                session.account_id.clone(),
            ),
            None => (
                self.state.last_provider,
                true,
                self.state.last_account_id.clone(),
            ),
        };
        let Some(command) = crate::composer_complete::parse_droid_local_command(
            provider,
            prompt,
            &self.slash_command_index,
        ) else {
            return false;
        };
        if from_autocomplete && !command.executes_on_autocomplete_accept() {
            return false;
        }

        let host = self.selected_host_key();
        let account_id = self.validated_account_id_for_host(
            &host,
            ProviderKind::Droid,
            session_account_id.as_deref(),
        );

        match command {
            DroidLocalCommand::ModelPicker => {
                self.execute_provider_model_picker(can_choose_model, cx);
            }
            DroidLocalCommand::SetModel(query) => {
                self.execute_provider_set_model(
                    ProviderKind::Droid,
                    can_choose_model,
                    session_account_id,
                    account_id,
                    query,
                    cx,
                );
            }
            DroidLocalCommand::EffortShow => {
                self.execute_provider_effort_show(ProviderKind::Droid, cx);
            }
            DroidLocalCommand::SetEffort(query) => {
                self.execute_provider_set_effort(ProviderKind::Droid, query, cx);
            }
            DroidLocalCommand::AutonomyShow => {
                self.view.composer.update(cx, |input, cx| input.clear(cx));
                let mode = self
                    .selected_session()
                    .map(|session| session.runtime_mode)
                    .unwrap_or(self.state.last_runtime_mode);
                self.show_success_toast(tr!(
                    "commands.autonomy_current",
                    level = mode.droid_autonomy_level(),
                    options = DROID_AUTONOMY_OPTIONS
                ));
                cx.notify();
            }
            DroidLocalCommand::SetAutonomy(query) => {
                if let Some(mode) = crate::composer_complete::resolve_droid_autonomy_mode(&query) {
                    self.view.composer.update(cx, |input, cx| input.clear(cx));
                    if self.selected_session().is_some() {
                        self.set_runtime_mode(mode, cx);
                    } else {
                        self.state.last_runtime_mode = mode;
                        self.save();
                    }
                    self.show_success_toast(tr!(
                        "commands.autonomy_switched",
                        level = mode.droid_autonomy_level()
                    ));
                    cx.notify();
                } else {
                    self.show_toast(tr!(
                        "commands.autonomy_invalid",
                        level = query,
                        options = DROID_AUTONOMY_OPTIONS
                    ));
                    cx.notify();
                }
            }
            DroidLocalCommand::NewSession => {
                self.view.composer.update(cx, |input, cx| input.clear(cx));
                self.settings_page = None;
                let current_project = self
                    .selected_project()
                    .map(|project| (project.id, project.is_projectless()));
                let inherited_traits = self.selected_session().map(|session| {
                    (
                        session.model.clone(),
                        session.reasoning_effort.clone(),
                        session.service_tier.clone(),
                        session.context_window.clone(),
                        session.runtime_mode,
                    )
                });
                self.state.last_provider = ProviderKind::Droid;
                self.state.last_account_id = account_id.clone();
                if let Some((model, reasoning_effort, service_tier, context_window, runtime_mode)) =
                    inherited_traits.clone()
                {
                    self.state.last_model = model;
                    self.state.last_reasoning_effort = reasoning_effort;
                    self.state.last_service_tier = service_tier;
                    self.state.last_context_window = context_window;
                    self.state.last_runtime_mode = runtime_mode;
                }
                match current_project {
                    Some((project_id, false)) => {
                        if let Some(session_id) = self
                            .session_navigation
                            .remembered_new_task(&self.state.sessions, project_id)
                        {
                            self.select_session(session_id, cx);
                        } else {
                            self.create_session_for(project_id, ProviderKind::Droid, cx);
                        }
                    }
                    Some((_, true)) | None => self.create_projectless_session(cx),
                }
                let switched_reused_draft = self.selected_session_mut().is_some_and(|session| {
                    apply_droid_draft_snapshot(session, account_id.clone(), inherited_traits)
                });
                if switched_reused_draft {
                    self.refresh_composer_sources(cx);
                    self.save();
                }
                self.composer_focus_pending = true;
                cx.notify();
            }
        }
        true
    }

    fn execute_resume_composer_command(&mut self, prompt: &str, cx: &mut Context<Self>) -> bool {
        if !crate::composer_complete::is_resume_submission(prompt) {
            return false;
        }
        self.view.composer.update(cx, |input, cx| input.clear(cx));
        // Submission notifications already hold this entity mutably. Dispatch
        // after that effect returns so the window action can safely re-enter
        // Waku and move focus into the Resume picker.
        cx.defer(|cx| cx.dispatch_action(&OpenResumePicker));
        true
    }

    /// Bridge Codex's native `/goal` command without starting a turn. Reads run
    /// against the session's cached goal; mutations go to the app-server and
    /// echo back as `GoalUpdated` events.
    fn execute_goal_composer_command(&mut self, prompt: &str, cx: &mut Context<Self>) -> bool {
        use crate::composer_complete::GoalCommand;
        use crate::model::{GoalOperation, ThreadGoalStatus};
        let Some((session_id, command, current_goal)) =
            self.selected_session().and_then(|session| {
                let command = crate::composer_complete::parse_goal_submission(
                    session.provider,
                    prompt,
                    &self.slash_command_index,
                )?;
                Some((session.id, command, session.thread_goal.clone()))
            })
        else {
            return false;
        };
        match command {
            GoalCommand::Show | GoalCommand::Edit => {
                self.request_goal_dialog(session_id, None, false, cx);
            }
            GoalCommand::Pause => {
                self.dispatch_goal_operation(
                    session_id,
                    GoalOperation::Set {
                        objective: None,
                        status: Some(ThreadGoalStatus::Paused),
                        replace: false,
                    },
                    cx,
                );
            }
            GoalCommand::Resume => {
                self.dispatch_goal_operation(
                    session_id,
                    GoalOperation::Set {
                        objective: None,
                        status: Some(ThreadGoalStatus::Active),
                        replace: false,
                    },
                    cx,
                );
            }
            GoalCommand::Clear => {
                self.dispatch_goal_operation(session_id, GoalOperation::Clear, cx);
            }
            GoalCommand::Set(objective) => match &current_goal {
                // Replacing unfinished work needs a look at what it replaces;
                // the dialog carries the confirmation.
                Some(goal) if !goal.status.is_terminal() => {
                    self.request_goal_dialog(session_id, Some(objective), true, cx);
                }
                Some(_) | None => {
                    self.dispatch_goal_operation(
                        session_id,
                        GoalOperation::Set {
                            objective: Some(objective),
                            status: Some(ThreadGoalStatus::Active),
                            replace: current_goal.is_some(),
                        },
                        cx,
                    );
                }
            },
        }
        self.view.composer.update(cx, |input, cx| input.clear(cx));
        cx.notify();
        true
    }

    fn execute_fast_mode_toggle(&mut self, prompt: &str, cx: &mut Context<Self>) -> bool {
        let Some(next_tier) = self.selected_session().and_then(|session| {
            if !crate::composer_complete::is_fast_mode_toggle_submission(
                session.provider,
                prompt,
                &self.slash_command_index,
            ) {
                return None;
            }
            let model = self.model_metadata_for_session(session)?;
            crate::composer_complete::toggled_fast_service_tier(
                session.service_tier.as_deref(),
                &model.service_tiers,
            )
        }) else {
            return false;
        };
        let enabled = next_tier != "default";
        // Clearing emits an Edited event. Apply the tier afterward so any
        // draft refresh caused by that event cannot repaint the old choice.
        self.view.composer.update(cx, |input, cx| input.clear(cx));
        self.set_service_tier(next_tier, cx);
        self.show_success_toast(tr!(if enabled {
            "commands.fast_enabled"
        } else {
            "commands.fast_disabled"
        }));
        true
    }

    pub(super) fn restore_composer_submission(
        &mut self,
        submission: ComposerSubmission,
        cx: &mut Context<Self>,
    ) {
        self.view.composer_attachments = submission
            .attachments
            .into_iter()
            .map(ComposerAttachment::from)
            .collect();
        let content = submission.display_content.unwrap_or(submission.prompt);
        self.view.composer
            .update(cx, |input, cx| input.set_content(content, cx));
        self.schedule_composer_draft_save(cx);
        cx.notify();
    }

    /// The staged-attachment chips above the input: a thumbnail tile per
    /// image, a file-type icon and basename for everything else, each with a
    /// floating remove button — T3 Code's attachment row in graphite.
    fn render_composer_attachments(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let mut row = div()
            .px(px(14.0))
            .pt(px(2.0))
            .pb(px(8.0))
            .flex()
            .flex_wrap()
            .gap(px(8.0));
        for (index, attachment) in self.view.composer_attachments.iter().enumerate() {
            let menu = self.menu_handle(format!("composer-attachment-{index}-menu"), cx);
            let icon_path = if attachment.is_dir {
                "icons/folder.svg"
            } else {
                super::right_panel::file_icon_for_path(&attachment.mention)
            };
            let mut tile = div()
                .id(SharedString::from(format!("composer-attachment-{index}")))
                .relative()
                .w(px(64.0))
                .h(px(64.0))
                .rounded(px(8.0))
                .overflow_hidden()
                .border_1()
                .border_color(theme.border)
                .bg(theme.inset)
                .track_focus(menu.trigger_focus_handle())
                .tab_index(0)
                .focus_visible(|style| style.border_color(theme.accent))
                .tooltip(Tooltip::text(format!("@{}", attachment.mention)));
            let attachment_image = attachment.client_preview_image.clone().or_else(|| {
                attachment
                    .is_image
                    .then(|| {
                        attachment.blob_reference.as_deref().and_then(|reference| {
                            self.image_for_reference(
                                reference,
                                Some(&attachment.path),
                                Some(attachment.name.as_ref()),
                                cx,
                            )
                        })
                    })
                    .flatten()
            });
            let can_reveal = !self.selected_daemon().is_remote();
            if attachment.is_image {
                if let Some(attachment_image) = attachment_image.as_ref() {
                    let preview_image = attachment_image.clone();
                    let preview_name = attachment.name.clone();
                    tile = tile.child(
                        div()
                            .id(SharedString::from(format!(
                                "composer-attachment-{index}-preview"
                            )))
                            .size_full()
                            .cursor_default()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_image_preview(
                                    preview_image.clone(),
                                    preview_name.clone(),
                                    window,
                                    cx,
                                );
                                cx.stop_propagation();
                            }))
                            .child(
                                img(attachment_image.clone())
                                    .size_full()
                                    .object_fit(ObjectFit::Cover),
                            ),
                    );
                } else {
                    tile = tile.child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("icons/file-types/image.svg", 16.0, theme.text_ghost)),
                    );
                }
            } else {
                tile = tile.child(
                    div()
                        .size_full()
                        .px(px(5.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(5.0))
                        .child(icon(icon_path, 16.0, theme.text_tertiary))
                        .child(
                            div().w_full().flex().justify_center().child(
                                div()
                                    .max_w_full()
                                    .truncate()
                                    .text_size(sp(12.5))
                                    .text_color(theme.text_tertiary)
                                    .child(attachment.name.clone()),
                            ),
                        ),
                );
            }
            let key_menu = menu.clone();
            let key_image = attachment_image.clone();
            let key_name = attachment.name.clone();
            let is_image = attachment.is_image;
            tile = tile.on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if is_image
                    && matches!(key, "enter" | "space")
                    && let Some(key_image) = key_image.as_ref()
                {
                    this.open_image_preview(key_image.clone(), key_name.clone(), window, cx);
                    cx.stop_propagation();
                } else if key == "f10" && event.keystroke.modifiers.shift {
                    key_menu.open_context_menu(window, cx);
                    cx.stop_propagation();
                }
            }));
            let tile = tile.child(
                div()
                    .id(SharedString::from(format!(
                        "composer-attachment-remove-{index}"
                    )))
                    .absolute()
                    .top(px(3.0))
                    .right(px(3.0))
                    .w(px(16.0))
                    .h(px(16.0))
                    .tab_index(0)
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_default()
                    .bg(theme.canvas.opacity(0.8))
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .hover(|element| element.bg(theme.canvas.opacity(0.95)))
                    .active(|element| element.opacity(0.8))
                    .child(icon("icons/x.svg", 9.0, theme.text_secondary))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if index < this.view.composer_attachments.len() {
                            this.view.composer_attachments.remove(index);
                            this.schedule_composer_draft_save(cx);
                            cx.notify();
                        }
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            if index < this.view.composer_attachments.len() {
                                this.view.composer_attachments.remove(index);
                                this.schedule_composer_draft_save(cx);
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }
                    })),
            );
            let reveal_path = attachment.path.clone();
            row = row.child(context_menu(
                tile,
                SharedString::from(format!("composer-attachment-{index}-context-menu")),
                &menu,
                move |_| image_preview::attachment_menu_items(reveal_path.clone(), can_reveal),
            ));
        }
        row
    }

    /// The pending follow-up queue between the transcript and the composer: a
    /// single card tucked against the composer's top edge, one row per queued
    /// message. A row pulls its text back into the composer on click and
    /// carries steer/remove/more controls on the right.
    pub(super) fn render_queued_messages(&self, cx: &mut Context<Self>) -> Option<Div> {
        let session_id = self.state.selected_session?;
        let session = self.selected_session()?;
        if session.queued_messages.is_empty() {
            return None;
        }
        let theme = Theme::current(cx);
        let steerable = self.session_can_steer(session);
        let mut list = div().flex().flex_col().py(px(4.0));
        for message in &session.queued_messages {
            let message_id = message.id;
            let content = if message.visible_content().trim().is_empty() {
                message
                    .attachments
                    .iter()
                    .map(|attachment| attachment.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                message.visible_content().to_owned()
            };
            let steer_control = steerable.then(|| {
                div()
                    .id(SharedString::from(format!(
                        "queued-message-steer-{message_id}"
                    )))
                    .h(px(24.0))
                    .px(px(7.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .cursor_default()
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .hover(|element| element.bg(theme.overlay_strong))
                    .active(|element| element.opacity(0.8))
                    .text_size(sp(12.5))
                    .text_color(theme.text_secondary)
                    .child(icon(
                        "icons/corner-down-right.svg",
                        11.0,
                        theme.text_secondary,
                    ))
                    .child(tr!("composer.steer"))
                    .tooltip(Tooltip::text(tr!("composer.steer_current")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.steer_queued_message(session_id, message_id, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.steer_queued_message(session_id, message_id, cx);
                            cx.stop_propagation();
                        }
                    }))
            });
            let menu_handle = self.menu_handle(format!("queued-message-menu-{message_id}"), cx);
            let menu_open = menu_handle.is_open();
            let weak = cx.entity().downgrade();
            let more_control = dropdown_menu(
                div()
                    .id(SharedString::from(format!(
                        "queued-message-more-{message_id}"
                    )))
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_default()
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .when(menu_open, |element| element.bg(theme.overlay_strong))
                    .hover(|element| element.bg(theme.overlay_strong))
                    .active(|element| element.opacity(0.8))
                    .child(icon("icons/ellipsis.svg", 12.5, theme.text_secondary)),
                SharedString::from(format!("queued-message-more-menu-{message_id}")),
                &menu_handle,
                MenuAlign::BelowRight,
                move |_| {
                    let edit_weak = weak.clone();
                    let remove_weak = weak.clone();
                    vec![
                        MenuItem::new(tr!("composer.edit_in_composer"), move |window, cx| {
                            let _ = edit_weak.update(cx, |this, cx| {
                                this.edit_queued_message(session_id, message_id, window, cx);
                            });
                        })
                        .icon("icons/pencil.svg"),
                        MenuItem::new(tr!("composer.remove_followup"), move |_, cx| {
                            let _ = remove_weak.update(cx, |this, cx| {
                                this.remove_queued_message(session_id, message_id, cx);
                            });
                        })
                        .icon("icons/trash.svg"),
                    ]
                },
            );
            list = list.child(
                div()
                    .id(SharedString::from(format!("queued-message-{message_id}")))
                    .h(px(30.0))
                    .pl(px(12.0))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .cursor_default()
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .hover(|element| element.bg(theme.overlay))
                    .tooltip(Tooltip::text(tr!("composer.edit_in_composer")))
                    .child(icon("icons/queue.svg", 12.0, theme.text_tertiary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(sp(12.5))
                            .text_color(theme.text)
                            .child(SharedString::from(content)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .children(steer_control)
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "queued-message-remove-{message_id}"
                                    )))
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_default()
                                    .tab_index(0)
                                    .focus_visible(|style| {
                                        style.border_1().border_color(theme.accent)
                                    })
                                    .hover(|element| element.bg(theme.overlay_strong))
                                    .active(|element| element.opacity(0.8))
                                    .child(icon("icons/trash.svg", 12.0, theme.text_secondary))
                                    .tooltip(Tooltip::text(tr!("composer.remove_followup")))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_queued_message(session_id, message_id, cx);
                                    }))
                                    .on_key_down(cx.listener(
                                        move |this, event: &KeyDownEvent, _, cx| {
                                            if matches!(
                                                event.keystroke.key.as_str(),
                                                "enter" | "space"
                                            ) {
                                                this.remove_queued_message(
                                                    session_id, message_id, cx,
                                                );
                                                cx.stop_propagation();
                                            }
                                        },
                                    )),
                            )
                            .child(more_control),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_queued_message(session_id, message_id, window, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.edit_queued_message(session_id, message_id, window, cx);
                            cx.stop_propagation();
                        }
                    })),
            );
        }
        Some(
            div().flex_none().px(px(20.0)).child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_WIDTH))
                    .mx_auto()
                    .px(px(14.0))
                    .child(
                        div()
                            .rounded_tl(px(12.0))
                            .rounded_tr(px(12.0))
                            .border_t_1()
                            .border_l_1()
                            .border_r_1()
                            .border_color(theme.border)
                            .bg(theme.composer)
                            // Row hover fills are full-width rectangles; clip
                            // them to the card's rounded corners.
                            .overflow_hidden()
                            .child(list),
                    ),
            ),
        )
    }

    pub(super) fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let side = self.current_chat_pane_side();
        let session = self.selected_session();
        let preparing = session.is_some_and(|session| {
            self.submission_preparations.contains(&session.id)
                || self.response_fork_preparations.contains_key(&session.id)
        });
        let submit_action =
            composer_submit_action(session.map(|session| session.status), preparing);
        let escape_stop_armed = session.is_some_and(|session| {
            self.escape_stop_confirmation
                .is_armed_for(EscapeStopTarget::for_session(session), Instant::now())
        });
        let has_draft = !self.view.composer.read(cx).content(cx).trim().is_empty()
            || !self.view.composer_attachments.is_empty();
        // With no provider to run it, a draft has nowhere to go. The button
        // reads as unavailable and the submission path refuses too, so
        // `enter` cannot slip past a disabled control.
        let no_providers = self.model_picker_has_no_providers();
        let can_send = has_draft && !no_providers;
        let (autocomplete, autocomplete_actionable) =
            match self.render_composer_autocomplete(window, cx) {
                Some((element, actionable)) => (Some(element), actionable),
                None => (None, false),
            };
        let autocomplete_loading = autocomplete.is_some() && !autocomplete_actionable;
        // Files dragged in from the OS light the card up as a drop target and
        // stage as attachment chips. The wash arrives pre-blended because a
        // drag-over refinement replaces the card's fill rather than
        // compositing over it.
        let drop_wash = theme.composer.blend(theme.overlay_strong);
        let drop_ring = theme.accent.opacity(0.7);
        div().flex_none().px(px(20.0)).child(
            div()
                .w_full()
                .max_w(px(CONTENT_MAX_WIDTH))
                .mx_auto()
                .rounded(px(13.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.composer)
                // Horizontal insets live on each row (and inside the field's
                // scroll viewport, via `padding_x`) rather than on the card,
                // so the field's overlay scrollbar can hug the card's edge.
                .py(px(10.0))
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(drop_wash).border_color(drop_ring)
                })
                .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                    this.focus_chat_pane(side, cx);
                    this.stage_dropped_files(paths, window, cx);
                }))
                // Anchor for the bounds probe the autocomplete popup aligns to.
                .relative()
                .child(super::autocomplete::composer_card_bounds_probe(
                    self.view.composer_autocomplete.card_bounds_cell(),
                ))
                // Only while the popup has selectable rows: the key context
                // routes arrows, `enter`, `tab` and `escape` here as actions,
                // out from under the focused field. The loading state takes
                // only Escape, so it can dismiss without swallowing input.
                .when(autocomplete_actionable, |card| {
                    card.key_context("ComposerAutocomplete")
                        .on_action(cx.listener(|this, _: &SelectNextEntry, window, cx| {
                            this.move_autocomplete_highlight("down", window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &SelectPreviousEntry, window, cx| {
                            this.move_autocomplete_highlight("up", window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &ConfirmEntry, window, cx| {
                            this.accept_autocomplete(None, window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &DismissMenu, _, cx| {
                            this.dismiss_autocomplete(cx);
                        }))
                })
                .when(autocomplete_loading, |card| {
                    card.key_context("ComposerAutocompleteLoading")
                        .on_action(cx.listener(|this, _: &DismissMenu, _, cx| {
                            this.dismiss_autocomplete(cx);
                        }))
                })
                .children(autocomplete)
                .when(!self.view.composer_attachments.is_empty(), |card| {
                    card.child(self.render_composer_attachments(cx))
                })
                .child(div().pt(px(2.0)).child(self.view.composer.clone()))
                .child(
                    div()
                        .mt(px(8.0))
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(sp(12.5))
                        .line_height(sp(14.0))
                        .child(self.render_provider_model_control(cx))
                        .children(self.render_model_traits_control(cx))
                        .children(self.render_agent_preset_control(cx))
                        .child(self.render_access_control(cx))
                        .children(self.render_goal_control(cx))
                        .child(div().flex_1())
                        .child(match submit_action {
                            ComposerSubmitAction::Preparing => div()
                                .id("send-or-stop")
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_default()
                                .bg(theme.overlay_strong)
                                .child(motion::spin(icon(
                                    "icons/loader-circle.svg",
                                    15.0,
                                    theme.text_secondary,
                                )))
                                .tooltip(Tooltip::text(tr!("composer.preparing_task"))),
                            ComposerSubmitAction::Stop => div()
                                .id("working-actions")
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id("send-or-stop")
                                        .tab_index(0)
                                        .focus_visible(|style| {
                                            style.border_1().border_color(theme.accent)
                                        })
                                        .w(px(26.0))
                                        .h(px(26.0))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_default()
                                        .bg(theme.overlay_strong)
                                        .hover(|element| element.bg(theme.danger_soft))
                                        .active(|element| element.opacity(0.8))
                                        .when(escape_stop_armed, |element| {
                                            element.child(
                                                div()
                                                    .text_size(sp(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.text)
                                                    .child("Esc"),
                                            )
                                        })
                                        .when(!escape_stop_armed, |element| {
                                            element.child(icon("icons/stop.svg", 18.0, theme.text))
                                        })
                                        .on_activation(cx, |this, _, cx| {
                                            this.cancel_turn(cx);
                                        }),
                                )
                                .when(can_send, |element| {
                                    element.child(
                                        div()
                                            .id("queue-follow-up")
                                            .tab_index(0)
                                            .focus_visible(|style| {
                                                style.border_1().border_color(theme.accent)
                                            })
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_default()
                                            .bg(theme.inverse)
                                            .hover(|element| element.opacity(0.9))
                                            .active(|element| element.opacity(0.8))
                                            .child(icon(
                                                "icons/arrow-up.svg",
                                                16.0,
                                                theme.on_inverse,
                                            ))
                                            .tooltip(Tooltip::text(tr!("composer.queue_followup")))
                                            .on_activation(cx, |this, _, cx| {
                                                let prompt =
                                                    this.view.composer.read(cx).content(cx).to_owned();
                                                if let Some(submission) =
                                                    this.submission_with_attachments(&prompt, cx)
                                                {
                                                    this.view.composer
                                                        .update(cx, |input, cx| input.clear(cx));
                                                    this.submit_composer_submission(submission, cx);
                                                }
                                            }),
                                    )
                                }),
                            ComposerSubmitAction::Send => div()
                                .id("send-or-stop")
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(if can_send {
                                    theme.inverse
                                } else {
                                    theme.overlay_strong
                                })
                                .focus_visible(|style| style.border_1().border_color(theme.accent))
                                .when(can_send, |element| {
                                    element
                                        .tab_index(0)
                                        .cursor_default()
                                        .hover(|element| element.opacity(0.9))
                                        .active(|element| element.opacity(0.8))
                                        .on_activation(cx, |this, _, cx| {
                                            let prompt =
                                                this.view.composer.read(cx).content(cx).to_owned();
                                            if let Some(submission) =
                                                this.submission_with_attachments(&prompt, cx)
                                            {
                                                this.view.composer
                                                    .update(cx, |input, cx| input.clear(cx));
                                                this.submit_composer_submission(submission, cx);
                                            }
                                        })
                                })
                                .child(icon(
                                    "icons/arrow-up.svg",
                                    16.0,
                                    if can_send {
                                        theme.on_inverse
                                    } else {
                                        theme.text_ghost
                                    },
                                ))
                                // Says why the button is dead, for the case
                                // the draft is ready and the machine is not.
                                .when(no_providers, |element| {
                                    element.tooltip(Tooltip::text(tr!("composer.no_providers")))
                                }),
                        }),
                ),
        )
    }

    fn render_branch_selector(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::current(cx);
        let session = self.selected_session()?;
        let workspace = session.workspace.clone();
        let workspace_path = self.workspace_path_for_session(session)?.to_path_buf();
        self.selected_project()
            .filter(|project| !project.is_projectless())?;
        let terminal_primary = self.is_terminal_primary_active();
        let planned_worktree =
            !terminal_primary && matches!(workspace, SessionWorkspace::NewWorktree { .. });
        let host = self.selected_host_key();
        let branch_enabled = !self.branch_operation_pending
            && if planned_worktree {
                !session.is_busy()
            } else {
                !self.checkout_has_busy_session(&host, &workspace_path)
            };
        let snapshot = self.branch_snapshot_for_workspace(&workspace_path, cx)?;
        let selected_branch = match &workspace {
            SessionWorkspace::Local => snapshot.display_branch().map(str::to_owned),
            SessionWorkspace::NewWorktree { .. } if terminal_primary => {
                snapshot.display_branch().map(str::to_owned)
            }
            SessionWorkspace::NewWorktree { base_branch } => base_branch
                .clone()
                .or_else(|| snapshot.default_branch.clone())
                .or_else(|| snapshot.display_branch().map(str::to_owned)),
            SessionWorkspace::Worktree { branch, .. } => snapshot
                .current
                .clone()
                .or_else(|| Some(branch.clone()))
                .or_else(|| snapshot.detached_head.clone()),
        }
        .unwrap_or_else(|| tr!("branches.detached_head"));

        let weak = cx.entity().downgrade();
        let search = self.branch_search.clone();
        let create_input = self.branch_create_input.clone();
        let search_focus = search.read(cx).focus_handle(cx);
        let handle = {
            let toggle_weak = weak.clone();
            let reset_search = search.clone();
            let reset_create = create_input.clone();
            let picker_focus = search_focus.clone();
            self.menu_handle_with(BRANCH_PICKER_MENU_ID, cx, move |open, window, cx| {
                let _ = toggle_weak.update(cx, |this, cx| {
                    if open {
                        this.branch_picker_mode = BranchPickerMode::Browse;
                        this.branch_picker_highlight = None;
                        let project_name = this
                            .selected_project()
                            .map(Project::display_name)
                            .unwrap_or_else(|| tr!("project.project_lower"));
                        reset_search.update(cx, |input, cx| {
                            input.set_placeholder(
                                tr!("branches.search_project", project = project_name),
                                cx,
                            );
                            input.clear(cx);
                        });
                        reset_create.update(cx, |input, cx| input.clear(cx));
                        this.refresh_selected_branch_snapshot(cx);
                    } else {
                        this.branch_picker_mode = BranchPickerMode::Browse;
                        this.focus_primary_workspace(window, cx);
                    }
                    cx.notify();
                });
                if open {
                    let picker_focus = picker_focus.clone();
                    window.on_next_frame(move |window, _| {
                        window.on_next_frame(move |window, cx| window.focus(&picker_focus, cx));
                    });
                }
            })
        };

        let trigger = MenuChip::new("workspace-branch")
            .icon("icons/git-branch.svg", theme.text_tertiary)
            .label(if self.branch_operation_pending {
                tr!("branches.switching")
            } else {
                selected_branch.clone()
            })
            .caret(false)
            .disabled(!branch_enabled)
            .selected(branch_enabled && handle.is_open())
            .max_w(px(210.0));
        if !branch_enabled {
            return Some(trigger.into_any_element());
        }

        let normalized_query = self
            .branch_search
            .read(cx)
            .content()
            .trim()
            .to_ascii_lowercase();
        let visible_branches = Rc::new(
            if handle.is_open() && self.branch_picker_mode == BranchPickerMode::Browse {
                visible_branch_entries(&snapshot.branches, &selected_branch, &normalized_query)
            } else {
                Vec::new()
            },
        );
        let allow_create = !planned_worktree;
        let actions = Rc::new(
            visible_branches
                .iter()
                .filter(|branch| planned_worktree || !branch.checked_out_elsewhere)
                .map(|branch| BranchPickerAction::Checkout(branch.name.clone()))
                .chain(allow_create.then_some(BranchPickerAction::Create))
                .collect::<Vec<_>>(),
        );
        let highlight = self
            .branch_picker_highlight
            .filter(|index| *index < actions.len());
        let mode = self.branch_picker_mode;
        if handle.is_open() && mode == BranchPickerMode::Browse {
            self.sync_branch_picker_rows(&visible_branches);
        }
        let branch_list = self.branch_picker_list_state.clone();

        Some(popover(
            trigger,
            &handle,
            MenuAlign::AboveLeft,
            move |popover, _window, _cx| {
                let popover = popover.clone();
                let next_actions = actions.clone();
                let previous_actions = actions.clone();
                let confirm_actions = actions.clone();
                let dismiss_weak = weak.clone();
                let next_weak = weak.clone();
                let previous_weak = weak.clone();
                let confirm_weak = weak.clone();
                let confirm_popover = popover.clone();

                let body = if mode == BranchPickerMode::Create {
                    div()
                        .w_full()
                        .p(px(14.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(sp(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(icon("icons/plus.svg", 14.0, theme.text_secondary))
                                .child(tr!("branches.create_and_checkout")),
                        )
                        .child(
                            div()
                                .mt(px(12.0))
                                .h(px(36.0))
                                .px(px(10.0))
                                .rounded(px(9.0))
                                .border_1()
                                .border_color(theme.border_strong)
                                .bg(theme.surface)
                                .flex()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(create_input.clone())),
                        )
                        .child(
                            div()
                                .mt(px(9.0))
                                .text_size(sp(12.5))
                                .text_color(theme.text_tertiary)
                                .child(tr!("branches.create_hint")),
                        )
                        .into_any_element()
                } else {
                    let rows = if visible_branches.is_empty() {
                        div()
                            .id("branch-picker-list-empty")
                            .h(px(64.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(sp(12.5))
                            .text_color(theme.text_ghost)
                            .child(tr!("branches.none_found"))
                            .into_any_element()
                    } else {
                        let list_branches = visible_branches.clone();
                        let list_actions = actions.clone();
                        let list_selected_branch = selected_branch.clone();
                        let list_weak = weak.clone();
                        let list_popover = popover.clone();
                        let height =
                            (visible_branches.len() as f32 * BRANCH_PICKER_ROW_HEIGHT).min(260.0);
                        div()
                            .id("branch-picker-list")
                            .w_full()
                            .h(px(height))
                            .flex_none()
                            .px(px(4.0))
                            .child(
                                list(branch_list.clone(), move |index, _window, _cx| {
                                    let Some(branch) = list_branches.get(index) else {
                                        return div().into_any_element();
                                    };
                                    let selected = branch.name == list_selected_branch;
                                    let disabled =
                                        branch.checked_out_elsewhere && !planned_worktree;
                                    let highlighted = highlight
                                        .and_then(|index| list_actions.get(index))
                                        .is_some_and(|action| {
                                            matches!(
                                                action,
                                                BranchPickerAction::Checkout(name)
                                                    if name == &branch.name
                                            )
                                        });
                                    let color = if disabled {
                                        theme.text_ghost
                                    } else {
                                        theme.text
                                    };
                                    let row = div()
                                        .id(SharedString::from(format!(
                                            "branch-row-{}",
                                            branch.name
                                        )))
                                        .w_full()
                                        .h(px(BRANCH_PICKER_ROW_HEIGHT))
                                        .px(px(8.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .cursor_default()
                                        .when(highlighted, |element| {
                                            element.bg(theme.overlay_strong)
                                        })
                                        .when(!disabled, |element| {
                                            element
                                                .hover(|element| element.bg(theme.overlay))
                                                .active(|element| element.opacity(0.85))
                                        })
                                        .child(icon("icons/git-branch.svg", 12.0, color))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .text_size(sp(12.5))
                                                .line_height(sp(15.0))
                                                .text_color(color)
                                                .child(SharedString::from(branch.name.clone())),
                                        )
                                        .when(selected, |element| {
                                            element.child(icon(
                                                "icons/check.svg",
                                                11.0,
                                                theme.text_secondary,
                                            ))
                                        });
                                    if disabled {
                                        row.into_any_element()
                                    } else {
                                        let branch_name = branch.name.clone();
                                        let select_weak = list_weak.clone();
                                        let select_popover = list_popover.clone();
                                        row.on_click(move |_, window, cx| {
                                            let should_close = select_weak
                                                .update(cx, |this, cx| {
                                                    this.choose_workspace_branch(
                                                        branch_name.clone(),
                                                        cx,
                                                    )
                                                })
                                                .unwrap_or(false);
                                            if should_close {
                                                select_popover.close(window, cx);
                                                window.refresh();
                                            }
                                        })
                                        .into_any_element()
                                    }
                                })
                                .size_full(),
                            )
                            .into_any_element()
                    };

                    let create_row = allow_create.then(|| {
                        let create_weak = weak.clone();
                        div()
                            .id("create-workspace-branch")
                            .mx(px(4.0))
                            .h(px(BRANCH_PICKER_ROW_HEIGHT))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .cursor_default()
                            .when(
                                highlight.and_then(|index| actions.get(index))
                                    == Some(&BranchPickerAction::Create),
                                |element| element.bg(theme.overlay_strong),
                            )
                            .hover(|element| element.bg(theme.overlay))
                            .active(|element| element.opacity(0.85))
                            .child(icon("icons/plus.svg", 12.0, theme.text_secondary))
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .line_height(sp(15.0))
                                    .text_color(theme.text)
                                    .child(tr!("branches.create_and_checkout_ellipsis")),
                            )
                            .on_click(move |_, window, cx| {
                                let _ = create_weak.update(cx, |this, cx| {
                                    this.begin_branch_creation(window, cx);
                                });
                            })
                    });

                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .h(px(52.0))
                                .px(px(12.0))
                                .pt(px(10.0))
                                .pb(px(8.0))
                                .flex_none()
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(34.0))
                                        .px(px(10.0))
                                        .rounded(px(9.0))
                                        .bg(theme.surface)
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(icon("icons/search.svg", 15.0, theme.text_secondary))
                                        .child(div().flex_1().min_w_0().child(search.clone())),
                                ),
                        )
                        .child(
                            div()
                                .px(px(14.0))
                                .pt(px(3.0))
                                .pb(px(7.0))
                                .text_size(sp(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text_tertiary)
                                .child(tr!("branches.title")),
                        )
                        .child(rows)
                        .when_some(create_row, |element, create_row| {
                            element
                                .child(div().mx(px(6.0)).my(px(4.0)).h(px(1.0)).bg(theme.border))
                                .child(create_row)
                                .child(div().h(px(4.0)))
                        })
                        .into_any_element()
                };

                div()
                    .w(px(360.0))
                    .max_h(px(390.0))
                    .rounded(px(13.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.raised)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .on_action(move |_: &SelectNextEntry, _, cx| {
                        let _ = next_weak.update(cx, |this, cx| {
                            this.move_branch_picker_highlight("down", &next_actions, cx);
                        });
                    })
                    .on_action(move |_: &SelectPreviousEntry, _, cx| {
                        let _ = previous_weak.update(cx, |this, cx| {
                            this.move_branch_picker_highlight("up", &previous_actions, cx);
                        });
                    })
                    .on_action(move |_: &ConfirmEntry, window, cx| {
                        let should_close = confirm_weak
                            .update(cx, |this, cx| {
                                this.confirm_branch_picker_action(&confirm_actions, window, cx)
                            })
                            .unwrap_or(false);
                        if should_close {
                            confirm_popover.close(window, cx);
                            window.refresh();
                        }
                    })
                    // Escape backs the create form out to browsing. The rest
                    // of the peel is the fields' own clear-on-escape: a
                    // non-empty filter (or typed branch name) clears before
                    // this handler ever sees the keystroke, and an empty
                    // browse view propagates on to the menu's own dismiss.
                    .on_action(move |_: &DismissMenu, window, cx| {
                        let handled = dismiss_weak
                            .update(cx, |this, cx| {
                                if this.branch_picker_mode == BranchPickerMode::Create {
                                    this.cancel_branch_creation(window, cx);
                                    return true;
                                }
                                false
                            })
                            .unwrap_or(false);
                        if !handled {
                            cx.propagate();
                        }
                    })
                    .child(body)
                    .into_any_element()
            },
        ))
    }

    pub(super) fn render_workspace_footer(&mut self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let terminal_primary = self.is_terminal_primary_active();
        let projectless_selected = self.selected_project().is_some_and(Project::is_projectless);
        let project_name = self
            .selected_project()
            .map(|project| {
                if project.is_projectless() {
                    tr!("project.choose_project")
                } else {
                    project.display_name()
                }
            })
            .unwrap_or_else(|| tr!("project.choose_project"));
        let can_configure_workspace = self
            .selected_session()
            .is_some_and(|session| !session.has_started() && !session.is_busy());
        let can_pick_project = terminal_primary || can_configure_workspace;

        let project_handle = self.project_picker_handle(ProjectPickerSite::Composer, cx);
        let project_trigger = MenuChip::new("workspace-project")
            .icon("icons/folder.svg", theme.text_tertiary)
            .label(project_name)
            .caret(false)
            .disabled(!can_pick_project)
            .selected(can_pick_project && project_handle.is_open())
            .max_w(px(190.0));
        let project_selector = if can_pick_project {
            self.render_project_picker(
                project_trigger,
                &project_handle,
                ProjectPickerSite::Composer,
                cx,
            )
        } else {
            project_trigger.into_any_element()
        };

        let workspace = self
            .selected_session()
            .map(|session| session.workspace.clone())
            .unwrap_or_default();
        // In a WSL or SSH window "Local" would read as this computer, so the
        // in-place choice names the host instead.
        let local_label = self
            .remote_connection_name()
            .clone()
            .unwrap_or_else(|| SharedString::from(tr!("workspace.local")));
        let local_icon = if self.remote_connection_name().is_some() {
            "icons/server.svg"
        } else {
            "icons/laptop.svg"
        };
        let worktree_selector = if terminal_primary {
            match &workspace {
                SessionWorkspace::Worktree { branch, .. } => Some(
                    MenuChip::new("workspace-worktree")
                        .icon("icons/fork.svg", theme.text_tertiary)
                        .label(SharedString::from(branch.clone()))
                        .caret(false)
                        .disabled(true)
                        .max_w(px(180.0))
                        .into_any_element(),
                ),
                _ if self.remote_connection_name().is_some() => Some(
                    MenuChip::new("workspace-worktree")
                        .icon(local_icon, theme.text_tertiary)
                        .label(local_label)
                        .caret(false)
                        .disabled(true)
                        .max_w(px(180.0))
                        .into_any_element(),
                ),
                _ => None,
            }
        } else {
            let workspace_label = match &workspace {
                SessionWorkspace::Local => local_label.clone(),
                SessionWorkspace::NewWorktree { .. } => {
                    SharedString::from(tr!("workspace.new_worktree"))
                }
                SessionWorkspace::Worktree { branch, .. } => SharedString::from(branch.clone()),
            };
            let workspace_icon = if workspace.is_local() {
                local_icon
            } else {
                "icons/fork.svg"
            };
            let worktree_handle = self.menu_handle("workspace-worktree", cx);
            let worktree_trigger = MenuChip::new("workspace-worktree")
                .icon(workspace_icon, theme.text_tertiary)
                .label(workspace_label)
                .caret(false)
                .disabled(!can_configure_workspace)
                .selected(can_configure_workspace && worktree_handle.is_open())
                .max_w(px(180.0));
            Some(if can_configure_workspace {
                let local_selected = workspace.is_local();
                let worktree_selected = workspace.is_worktree();
                let weak = cx.entity().downgrade();
                dropdown_menu(
                    worktree_trigger,
                    "workspace-worktree-menu",
                    &worktree_handle,
                    MenuAlign::AboveLeft,
                    move |_| {
                        let local = weak.clone();
                        let worktree = weak.clone();
                        vec![
                            MenuItem::Header(tr!("workspace.work_in").into()),
                            MenuItem::new(local_label.clone(), move |_, cx| {
                                let _ = local.update(cx, |this, cx| {
                                    this.select_workspace(SessionWorkspace::Local, cx);
                                });
                            })
                            .icon(local_icon)
                            .selected(local_selected),
                            MenuItem::new(tr!("workspace.new_worktree"), move |_, cx| {
                                let _ = worktree.update(cx, |this, cx| {
                                    this.select_workspace(
                                        SessionWorkspace::NewWorktree { base_branch: None },
                                        cx,
                                    );
                                });
                            })
                            .icon("icons/fork.svg")
                            .selected(worktree_selected)
                            .disabled(projectless_selected),
                        ]
                    },
                )
            } else {
                worktree_trigger.into_any_element()
            })
        };

        let branch_selector = self.render_branch_selector(cx);

        let usage_meter = (!terminal_primary)
            .then(|| self.render_usage_meter(cx))
            .flatten();
        div()
            .flex_none()
            .px(px(if terminal_primary { 12.0 } else { 20.0 }))
            .pb(px(8.0))
            .pt(px(4.0))
            .child(
                div()
                    .w_full()
                    .when(!terminal_primary, |bar| {
                        // The chip contributes 7px, lining its icon up with the
                        // composer's 10px padding plus the controls' 7px inset.
                        bar.max_w(px(CONTENT_MAX_WIDTH))
                            .mx_auto()
                            .pl(px(10.0))
                            .pr(px(10.0))
                    })
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .tab_index(0)
                    .tab_group()
                    .tab_stop(false)
                    .text_size(sp(12.5))
                    .line_height(sp(14.0))
                    .child(project_selector)
                    .children(worktree_selector)
                    .children(branch_selector)
                    .child(div().flex_1())
                    .children(usage_meter),
            )
    }
}

/// Branches matching the search, with the selected branch pinned first and
/// every other row sorted by name. Disabled worktree-owned rows stay in the
/// result; the UI needs to explain why Git cannot switch to them.
pub(super) fn visible_branch_entries(
    branches: &[crate::git_branch::BranchEntry],
    selected_branch: &str,
    normalized_query: &str,
) -> Vec<crate::git_branch::BranchEntry> {
    let normalized_query = normalized_query.to_ascii_lowercase();
    let mut visible = branches
        .iter()
        .filter(|branch| {
            normalized_query
                .split_whitespace()
                .all(|token| branch.name.to_ascii_lowercase().contains(token))
        })
        .cloned()
        .collect::<Vec<_>>();
    visible.sort_by(|left, right| {
        let left_selected = left.name == selected_branch;
        let right_selected = right.name == selected_branch;
        right_selected
            .cmp(&left_selected)
            .then_with(|| left.name.cmp(&right.name))
    });
    visible
}

/// The mention a dropped file submits: relative to the project root when the
/// file is inside it, absolute otherwise, directories with a trailing slash —
/// the same form the `@` autocomplete inserts. Dropping the root itself keeps
/// the absolute path rather than producing an empty mention.
// Base64 keeps the authenticated JSON transport browser-compatible but adds
// one third of wire overhead. Stay comfortably below tungstenite's default
// message limit until uploads move to a streaming content endpoint.
const MAX_ATTACHMENT_BYTES: u64 = waku_client::attachments::MAX_ATTACHMENT_BYTES as u64;

/// Reads a client-local drop into an upload payload. This is the explicit
/// client/daemon boundary: none of these source paths are persisted or handed
/// to a provider.
pub(crate) fn attachment_upload_from_path(
    source: &Path,
) -> anyhow::Result<(
    String,
    waku_client::attachments::AttachmentUpload,
    Option<Vec<u8>>,
)> {
    let metadata = std::fs::symlink_metadata(source)
        .with_context(|| format!("could not read attachment {}", source.display()))?;
    if metadata.file_type().is_symlink() {
        anyhow::bail!(
            "symbolic-link attachments are not supported: {}",
            source.display()
        );
    }
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow::anyhow!("attachment has no file name: {}", source.display()))?
        .to_owned();
    if metadata.is_file() {
        if metadata.len() > MAX_ATTACHMENT_BYTES {
            anyhow::bail!("attachment is larger than 32 MB: {}", source.display());
        }
        let bytes = std::fs::read(source)
            .with_context(|| format!("could not read attachment {}", source.display()))?;
        let is_image = is_image_attachment_path(source);
        return Ok((
            name,
            waku_client::attachments::AttachmentUpload::File {
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            },
            is_image.then_some(bytes),
        ));
    }
    if !metadata.is_dir() {
        anyhow::bail!(
            "attachment is not a file or directory: {}",
            source.display()
        );
    }

    let mut pending = vec![source.to_path_buf()];
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).with_context(|| {
            format!(
                "could not read attachment directory {}",
                directory.display()
            )
        })? {
            let entry = entry?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push(path);
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            if entries.len() >= waku_client::attachments::MAX_ATTACHMENT_FILES {
                anyhow::bail!(
                    "attachment directory contains more than {} files",
                    waku_client::attachments::MAX_ATTACHMENT_FILES
                );
            }
            total_bytes = total_bytes.saturating_add(metadata.len());
            if total_bytes > MAX_ATTACHMENT_BYTES {
                anyhow::bail!("attachment directory is larger than 32 MB");
            }
            let stripped = path
                .strip_prefix(source)
                .context("attachment entry escaped its source directory")?;
            let relative_path = normalize_upload_relative_path(stripped)?;
            let bytes = std::fs::read(&path)
                .with_context(|| format!("could not read attachment {}", path.display()))?;
            entries.push(waku_client::attachments::AttachmentUploadEntry {
                relative_path,
                data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            });
        }
    }
    Ok((
        name,
        waku_client::attachments::AttachmentUpload::Directory { entries },
        None,
    ))
}

fn normalize_upload_relative_path(path: &Path) -> anyhow::Result<PathBuf> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(
                part.to_str()
                    .context("attachment entry path is not valid UTF-8")?,
            ),
            std::path::Component::CurDir => {}
            _ => anyhow::bail!("attachment entry escaped its source directory"),
        }
    }
    if parts.is_empty() {
        anyhow::bail!("attachment entry escaped its source directory");
    }
    Ok(PathBuf::from(parts.join("/")))
}

fn append_directory_mention_separator(mention: &mut String) {
    if mention.ends_with('/') || mention.ends_with('\\') {
        return;
    }
    let is_windows_path = waku_protocol::lexical_path::is_windows_absolute(mention);
    mention.push(if is_windows_path { '\\' } else { '/' });
}

#[cfg(test)]
pub(super) fn dropped_file_mention(
    root: Option<&std::path::Path>,
    path: &std::path::Path,
    is_dir: bool,
) -> String {
    let mut mention = root
        .and_then(|root| path.strip_prefix(root).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(path)
        .display()
        .to_string();
    if is_dir {
        append_directory_mention_separator(&mut mention);
    }
    mention
}

fn is_image_attachment_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "bmp"
                    | "svg"
                    | "tif"
                    | "tiff"
                    | "ico"
                    | "pnm"
                    | "pbm"
                    | "pgm"
                    | "ppm"
            )
        })
}

/// Mutually exclusive media payload extracted from a clipboard paste.
/// Non-empty `ExternalPaths` takes precedence over raw `Image` bytes so a
/// dual-format clipboard item is never staged as both an attachment and a blob.
#[derive(Debug, PartialEq)]
pub(super) enum PastedAttachmentPayload {
    Paths(Vec<PathBuf>),
    Images(Vec<gpui::Image>),
}

pub(super) fn pasted_attachment_payload(
    entries: Vec<ClipboardEntry>,
) -> Option<PastedAttachmentPayload> {
    let mut paths = Vec::new();
    let mut images = Vec::new();
    for entry in entries {
        match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => images.push(image),
            ClipboardEntry::ExternalPaths(external) => {
                paths.extend(external.paths().iter().cloned())
            }
            ClipboardEntry::String(_) | ClipboardEntry::Image(_) => {}
        }
    }
    if !paths.is_empty() {
        Some(PastedAttachmentPayload::Paths(paths))
    } else if !images.is_empty() {
        Some(PastedAttachmentPayload::Images(images))
    } else {
        None
    }
}

/// The prompt a submission sends: the typed text plus one `@` mention per
/// staged attachment, appended at the end the way T3 Code appends dropped
/// files. `None` means there is nothing to send.
pub(super) fn merged_submission(prompt: &str, mentions: &[String]) -> Option<String> {
    let mentions = mentions
        .iter()
        .map(|mention| format!("@{mention}"))
        .collect::<Vec<_>>()
        .join(" ");
    let prompt = prompt.trim();
    match (prompt.is_empty(), mentions.is_empty()) {
        (true, true) => None,
        (false, true) => Some(prompt.to_owned()),
        (true, false) => Some(mentions),
        (false, false) => Some(format!("{prompt} {mentions}")),
    }
}

/// Where the picker's keyboard cursor lands, wrapping at both ends.
///
/// `None` for `current` means the cursor has not moved yet, so `down` opens on
/// the first row and `up` on the last. `None` in the result means the key does
/// not navigate.
pub(super) fn next_picker_highlight(
    current: Option<usize>,
    len: usize,
    key: &str,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match key {
        "down" => Some(current.map_or(0, |index| (index + 1) % len)),
        "up" => Some(current.map_or(len - 1, |index| (index + len - 1) % len)),
        _ => None,
    }
}

/// The sidebar tabs the picker can land on, in rail order: favorites first,
/// then every installed provider a new session may use.
///
/// Shared by the rail's click gating and by `tab`'s cycle handler so the two
/// agree on which tabs are usable. A task may change agents between turns, so
/// there is no locked provider: every installed, switched-on agent is offered.
pub(super) fn visible_picker_tabs(
    probes: &[ProviderProbe],
    disabled_providers: &[ProviderKind],
) -> Vec<ModelPickerTab> {
    let mut tabs = vec![ModelPickerTab::Favorites];
    tabs.extend(ProviderKind::ALL.into_iter().filter_map(|kind| {
        picker_rail_shows_provider(probes, disabled_providers, kind)
            .then_some(ModelPickerTab::Provider(kind))
    }));
    tabs
}

/// The picker's whole body when nothing can back a session: no agent CLI
/// found on this machine, and none left switched on.
///
/// A rail holding a lone star above an empty filter field would invite the
/// user to search a list that cannot have rows, so the panel names what is
/// missing and offers the page that fixes it. Its one button also carries the
/// panel's focus, which is what `escape` dispatches up from.
fn model_picker_empty_state(
    theme: &Theme,
    focus: &FocusHandle,
    popover: ContextMenuHandle,
    waku: WeakEntity<Waku>,
) -> AnyElement {
    let click_popover = popover.clone();
    let click_waku = waku.clone();
    div()
        .w(px(320.0))
        .rounded(px(13.0))
        .overflow_hidden()
        .border_1()
        .border_color(theme.border_strong)
        .bg(theme.raised)
        .shadow_lg()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(9.0))
        .px(px(24.0))
        .py(px(22.0))
        .child(
            div()
                .w(px(40.0))
                .h(px(40.0))
                .rounded(px(10.0))
                .bg(theme.overlay)
                .flex()
                .items_center()
                .justify_center()
                .child(icon("icons/bot.svg", 19.0, theme.text_tertiary)),
        )
        .child(
            div()
                .text_size(sp(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(tr!("models.no_providers_title")),
        )
        .child(
            div()
                .text_size(sp(12.5))
                .line_height(sp(17.0))
                .text_center()
                .text_color(theme.text_secondary)
                .child(tr!("models.no_providers_description")),
        )
        .child(
            div()
                .id("model-picker-open-providers")
                .track_focus(focus)
                .tab_index(0)
                .tab_stop(true)
                .focus_visible(|style| style.border_color(theme.accent))
                .mt(px(3.0))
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
                .hover(|element| element.bg(theme.overlay))
                .child(icon("icons/settings.svg", 11.0, theme.text_tertiary))
                .child(tr!("models.open_provider_settings"))
                .on_click(move |_, window, cx| {
                    open_provider_settings_from_picker(&click_waku, &click_popover, window, cx);
                })
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        open_provider_settings_from_picker(&waku, &popover, window, cx);
                        cx.stop_propagation();
                    }
                }),
        )
        .into_any_element()
}

/// Dismiss the picker and land on the Providers page, for both the empty
/// state's click and its keyboard activation. Closing first matters: the
/// picker returns focus to the composer as it closes, which would otherwise
/// pull focus straight back out of the settings view.
fn open_provider_settings_from_picker(
    waku: &WeakEntity<Waku>,
    popover: &ContextMenuHandle,
    window: &mut Window,
    cx: &mut App,
) {
    popover.close(window, cx);
    let _ = waku.update(cx, |this, cx| {
        this.open_settings_action(&OpenSettings, window, cx);
        this.open_settings_page(SettingsPage::Providers, cx);
    });
}

/// Whether the rail draws a tab for the provider at all, usable or not.
///
/// Installed on this machine and not switched off in the Providers settings.
/// Both of those are settings-level facts the user has already decided, so the
/// tab is absent rather than dimmed — the rail offers what could be picked,
/// not a catalog of everything Waku can speak to.
pub(super) fn picker_rail_shows_provider(
    probes: &[ProviderProbe],
    disabled_providers: &[ProviderKind],
    kind: ProviderKind,
) -> bool {
    let installed = probes
        .iter()
        .any(|probe| probe.provider == kind && probe.installed);
    installed && !disabled_providers.contains(&kind)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PickerModelEntry {
    pub(super) provider: ProviderKind,
    pub(super) account_id: Option<String>,
    pub(super) account_label: Option<String>,
    pub(super) model: ProviderModel,
}

#[cfg(test)]
pub(super) fn model_picker_subtitle(provider: ProviderKind, sub_provider: Option<&str>) -> String {
    model_picker_entry_subtitle(provider, None, sub_provider)
}

pub(super) fn model_picker_entry_subtitle(
    provider: ProviderKind,
    account_label: Option<&str>,
    sub_provider: Option<&str>,
) -> String {
    let provider_name = provider.short_name();
    let base = match sub_provider.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) if name.eq_ignore_ascii_case(provider_name) => provider_name.to_owned(),
        Some(name) => format!("{name} · {provider_name}"),
        None => provider_name.to_owned(),
    };
    match account_label
        .map(str::trim)
        .filter(|label| !label.is_empty())
    {
        Some(label) => format!("{base} · {label}"),
        None => base,
    }
}

/// Whether the picker has nothing left to offer, so the composer's trigger
/// and the panel behind it both swap to their empty state.
///
/// `detection_settled` gates the whole answer. Every probe is seeded as "not
/// installed" and detection answers off the UI thread, so a pass that has
/// never completed means "not known yet", never "nothing here" — otherwise
/// the trigger would flash an empty state during every launch.
pub(super) fn picker_has_no_providers(
    probes: &[ProviderProbe],
    disabled_providers: &[ProviderKind],
    detection_settled: bool,
) -> bool {
    detection_settled
        && !ProviderKind::ALL
            .into_iter()
            .any(|kind| picker_rail_shows_provider(probes, disabled_providers, kind))
}

/// The models the picker lists, in display order.
///
/// Shared by the panel body and by `enter`'s handler so a keyboard cursor index
/// always means the same row in both.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn visible_picker_models(
    probes: &[ProviderProbe],
    favorites: &[FavoriteModel],
    disabled_providers: &[ProviderKind],
    selected_tab: ModelPickerTab,
    normalized_query: &str,
) -> Vec<(ProviderKind, ProviderModel)> {
    visible_picker_entries(
        probes,
        favorites,
        disabled_providers,
        &[],
        &HashMap::new(),
        None,
        selected_tab,
        normalized_query,
    )
    .into_iter()
    .map(|entry| (entry.provider, entry.model))
    .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn visible_picker_entries(
    probes: &[ProviderProbe],
    favorites: &[FavoriteModel],
    disabled_providers: &[ProviderKind],
    accounts: &[waku_client::ProviderAccount],
    active_accounts: &HashMap<ProviderKind, Option<String>>,
    account_probes: Option<&HashMap<ProviderKind, HashMap<String, ProviderProbe>>>,
    selected_tab: ModelPickerTab,
    normalized_query: &str,
) -> Vec<PickerModelEntry> {
    let searching = !normalized_query.is_empty();
    let default_label = tr!("providers.default_account");
    let mut entries = Vec::new();

    for probe in probes.iter().filter(|probe| probe.installed) {
        let kind = probe.provider;
        if disabled_providers.contains(&kind) {
            continue;
        }
        let kind_accounts = if kind.supports_multiple_accounts() {
            accounts
                .iter()
                .filter(|account| account.provider == kind)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let has_extra_accounts = !kind_accounts.is_empty();

        let account_targets: Vec<(Option<String>, Option<String>)> = if searching {
            let mut targets = vec![(None, has_extra_accounts.then(|| default_label.clone()))];
            for account in &kind_accounts {
                targets.push((Some(account.id.clone()), Some(account.label.clone())));
            }
            targets
        } else {
            match selected_tab {
                ModelPickerTab::Provider(tab_provider) if tab_provider != kind => continue,
                ModelPickerTab::Provider(_) | ModelPickerTab::Favorites => {
                    let chosen = active_accounts
                        .get(&kind)
                        .and_then(Option::as_deref)
                        .and_then(|id| {
                            kind_accounts
                                .iter()
                                .find(|account| account.id == id)
                                .copied()
                        });
                    match chosen {
                        Some(account) => {
                            vec![(Some(account.id.clone()), Some(account.label.clone()))]
                        }
                        None => vec![(
                            None,
                            (selected_tab == ModelPickerTab::Favorites && has_extra_accounts)
                                .then(|| default_label.clone()),
                        )],
                    }
                }
            }
        };

        for (account_id, account_label) in account_targets {
            let account_probe = match (account_id.as_deref(), account_probes) {
                // A local named account has its own config/model inventory.
                // An unprobed account must not inherit the Default label's
                // catalog and advertise those models as verified for it.
                (Some(id), Some(probes)) => {
                    let Some(probe) = probes.get(&kind).and_then(|probes| probes.get(id)) else {
                        continue;
                    };
                    probe
                }
                _ => probe,
            };
            if !account_probe.installed {
                continue;
            }
            for model in &account_probe.models {
                if searching {
                    let searchable = format!(
                        "{} {} {} {} {}",
                        model.name,
                        model.id,
                        kind.short_name(),
                        model.sub_provider.as_deref().unwrap_or(""),
                        account_label.as_deref().unwrap_or("")
                    )
                    .to_ascii_lowercase();
                    if !normalized_query
                        .split_whitespace()
                        .all(|token| searchable.contains(token))
                    {
                        continue;
                    }
                } else if selected_tab == ModelPickerTab::Favorites
                    && !favorites
                        .iter()
                        .any(|favorite| favorite.provider == kind && favorite.model == model.id)
                {
                    continue;
                }
                entries.push(PickerModelEntry {
                    provider: kind,
                    account_id: account_id.clone(),
                    account_label: account_label.clone(),
                    model: model.clone(),
                });
            }
        }
    }

    if !searching && selected_tab == ModelPickerTab::Favorites {
        entries.sort_by_key(|entry| {
            favorites
                .iter()
                .position(|favorite| {
                    favorite.provider == entry.provider && favorite.model == entry.model.id
                })
                .unwrap_or(usize::MAX)
        });
    }
    entries
}

pub(super) fn resolve_provider_model(
    models: &[ProviderModel],
    query: &str,
) -> Option<(String, String)> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    if let Some(model) = models
        .iter()
        .find(|model| model.id.eq_ignore_ascii_case(query))
    {
        return Some((model.id.clone(), model.name.clone()));
    }
    if let Some(model) = models
        .iter()
        .find(|model| model.name.eq_ignore_ascii_case(query))
    {
        return Some((model.id.clone(), model.name.clone()));
    }
    let lower = query.to_ascii_lowercase();
    if let Some(model) = models.iter().find(|model| {
        model
            .name
            .to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            == lower
    }) {
        return Some((model.id.clone(), model.name.clone()));
    }
    let mut matches = models.iter().filter(|model| {
        model.id.to_ascii_lowercase().contains(&lower)
            || model.name.to_ascii_lowercase().contains(&lower)
    });
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some((first.id.clone(), first.name.clone()))
}

pub(super) fn resolve_provider_effort(
    options: &[crate::model::ProviderModelOption],
    query: &str,
) -> Option<(String, String)> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    if let Some(option) = options
        .iter()
        .find(|option| option.id.eq_ignore_ascii_case(query))
    {
        return Some((option.id.clone(), option.label.clone()));
    }
    if let Some(option) = options
        .iter()
        .find(|option| option.label.eq_ignore_ascii_case(query))
    {
        return Some((option.id.clone(), option.label.clone()));
    }
    if query.eq_ignore_ascii_case("extra")
        && let Some(option) = options
            .iter()
            .find(|option| option.id.eq_ignore_ascii_case("xhigh"))
    {
        return Some((option.id.clone(), option.label.clone()));
    }
    None
}

#[cfg(test)]
mod provider_command_tests {
    use super::*;

    #[test]
    fn resolve_provider_model_prefers_exact_then_unique_match() {
        let models = vec![
            ProviderModel::new("gemini-3.1-pro", "Gemini 3.1 Pro"),
            ProviderModel::new("gemini-3.8-flash", "Gemini 3.8 Flash"),
            ProviderModel::new("claude-sonnet-4-6", "Claude Sonnet 4.6"),
        ];
        assert_eq!(
            resolve_provider_model(&models, "GEMINI-3.1-PRO"),
            Some(("gemini-3.1-pro".into(), "Gemini 3.1 Pro".into()))
        );
        assert_eq!(
            resolve_provider_model(&models, "gemini-3.8-flash"),
            Some(("gemini-3.8-flash".into(), "Gemini 3.8 Flash".into()))
        );
        assert_eq!(
            resolve_provider_model(&models, "sonnet"),
            Some(("claude-sonnet-4-6".into(), "Claude Sonnet 4.6".into()))
        );
        // Ambiguous substring does not guess.
        assert_eq!(resolve_provider_model(&models, "gemini"), None);
        assert_eq!(resolve_provider_model(&models, "nonexistent"), None);
    }

    #[test]
    fn resolve_provider_effort_matches_id_label_and_extra_alias() {
        let options = vec![
            crate::model::ProviderModelOption::new("low", "Low"),
            crate::model::ProviderModelOption::new("medium", "Medium"),
            crate::model::ProviderModelOption::new("high", "High"),
            crate::model::ProviderModelOption::new("xhigh", "Extra"),
        ];
        assert_eq!(
            resolve_provider_effort(&options, "HIGH"),
            Some(("high".into(), "High".into()))
        );
        assert_eq!(
            resolve_provider_effort(&options, "xhigh"),
            Some(("xhigh".into(), "Extra".into()))
        );
        assert_eq!(
            resolve_provider_effort(&options, "extra"),
            Some(("xhigh".into(), "Extra".into()))
        );
        assert_eq!(resolve_provider_effort(&options, "max"), None);
    }

    #[test]
    fn antigravity_auto_runtime_mode_description_uses_antigravity_copy() {
        use crate::model::RuntimeMode;

        let antigravity_auto =
            runtime_mode_description(Some(ProviderKind::Antigravity), RuntimeMode::Auto);
        let default_auto = runtime_mode_description(None, RuntimeMode::Auto);

        assert_eq!(antigravity_auto, tr!("mode.auto_description_antigravity"));
        assert_ne!(antigravity_auto, default_auto);
        for mode in [
            RuntimeMode::Ask,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::FullAccess,
        ] {
            assert_eq!(
                runtime_mode_description(Some(ProviderKind::Antigravity), mode),
                mode.description()
            );
        }
    }
}
