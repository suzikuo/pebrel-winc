//! Shared choice lists and dialog-compatible anchored pickers for Teams dialogs.
use super::*;
use crate::i18n::UiLanguage;
use gpui_component::input::Input;
use crate::teams::TeamCli;
use std::cell::RefCell;
use std::collections::HashMap;

/// Keep button focus, hover and press handling intact for all Teams choices.
pub(super) fn selectable_chip(id: impl Into<SharedString>, selected: bool) -> Button {
    let id = id.into();
    let button = Button::new(id.clone()).xsmall().border_1();
    if selected {
        button.primary().child(div().debug_selector(move || format!("{id}-checked")).child("✓"))
    } else {
        button.outline()
    }
}

/// Matches plain Enter/Space (and optionally ArrowDown) for custom
/// Role::Button divs. Modified shortcuts such as Ctrl/Alt/Win/Fn+Enter must
/// never activate a row or picker trigger.
pub(super) fn is_activate_key(event: &gpui::KeyDownEvent, allow_down: bool) -> bool {
    let modifiers = event.keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
        return false;
    }
    let key = event.keystroke.key.as_str();
    matches!(key, "enter" | "space" | " ") || (allow_down && key == "down")
}

/// Borderless popup option row with hover fill, keyboard highlight, and a fixed
/// right-column checkmark for the selected value.
pub(super) fn selectable_row(
    label: String,
    selected: bool,
    highlighted: bool,
    check_selector: Option<String>,
    cx: &App,
) -> gpui::Div {
    let theme = cx.theme();
    let highlight_bg = theme.list_active;
    let hover_bg = theme.secondary;
    let check = div()
        .w(px(14.0))
        .flex_shrink_0()
        .flex()
        .justify_end()
        .text_color(theme.primary);
    let check = if selected {
        let check = check.child("✓");
        match check_selector {
            Some(selector) => check.debug_selector(move || selector.clone()),
            None => check,
        }
    } else {
        check
    };
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(theme.radius)
        .border_1()
        .border_color(if highlighted { theme.ring } else { gpui::transparent_black() })
        .when(highlighted || selected, |row| row.bg(highlight_bg))
        .when(!highlighted && !selected, |row| row.hover(move |row| row.bg(hover_bg)))
        .text_color(if selected { theme.primary } else { theme.popover_foreground })
        .child(div().flex_1().min_w_0().truncate().child(label))
        .child(check)
}

pub(super) type Choices = Vec<(String, String)>;
pub(super) type OptionSelectorFn = Rc<dyn Fn(&str) -> String>;
pub(super) type SelectFn = Rc<dyn Fn(String, &mut Window, &mut App)>;

struct ActivePicker {
    id: String,
    choices: Choices,
    selected: String,
    highlight: usize,
    on_select: SelectFn,
    option_selector: OptionSelectorFn,
    trigger_focus: Option<gpui::FocusHandle>,
    ime_input: Option<Entity<InputState>>,
}

struct DialogPickerInner {
    active: Option<ActivePicker>,
    scroll: gpui::ScrollHandle,
    list_focus: gpui::FocusHandle,
    field_bounds: HashMap<String, gpui::Bounds<gpui::Pixels>>,
    popup_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    scroll_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    trigger_focus_handles: HashMap<String, gpui::FocusHandle>,
    protected_inputs: Vec<Entity<InputState>>,
}

/// Per-dialog state owning at most one anchored choice list. Dropped
/// automatically when its parent modal closes.
#[derive(Clone)]
pub(super) struct DialogPickerState(Rc<RefCell<DialogPickerInner>>);

impl DialogPickerState {
    pub(super) fn new(cx: &App) -> Self {
        Self::with_ime_inputs(cx, &[])
    }

    pub(super) fn with_ime_inputs(cx: &App, inputs: &[&Entity<InputState>]) -> Self {
        Self(Rc::new(RefCell::new(DialogPickerInner {
            active: None,
            scroll: gpui::ScrollHandle::new(),
            list_focus: cx.focus_handle(),
            field_bounds: HashMap::new(),
            popup_bounds: None,
            scroll_bounds: None,
            trigger_focus_handles: HashMap::new(),
            protected_inputs: inputs.iter().map(|input| (*input).clone()).collect(),
        })))
    }

    pub(super) fn is_open(&self, id: &str) -> bool {
        self.0.borrow().active.as_ref().is_some_and(|active| active.id == id)
    }

    pub(super) fn any_open(&self) -> bool {
        self.0.borrow().active.is_some()
    }

    pub(super) fn is_list_focused(&self, window: &Window) -> bool {
        let inner = self.0.borrow();
        inner.active.is_some() && inner.list_focus.is_focused(window)
    }

    pub(super) fn trigger_focus(&self, id: &str, cx: &App) -> gpui::FocusHandle {
        self.0
            .borrow_mut()
            .trigger_focus_handles
            .entry(id.to_owned())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub(super) fn set_scroll_bounds(&self, bounds: gpui::Bounds<gpui::Pixels>, window: &mut Window) {
        let mut inner = self.0.borrow_mut();
        let changed = inner.scroll_bounds != Some(bounds);
        inner.scroll_bounds = Some(bounds);
        let needs_refresh = changed && inner.active.is_some();
        drop(inner);
        if needs_refresh {
            window.on_next_frame(|window, _| window.refresh());
        }
    }

    pub(super) fn set_field_bounds(
        &self,
        id: &str,
        bounds: gpui::Bounds<gpui::Pixels>,
        window: &mut Window,
    ) {
        let mut inner = self.0.borrow_mut();
        let changed = inner.field_bounds.get(id) != Some(&bounds);
        inner.field_bounds.insert(id.to_owned(), bounds);
        let needs_refresh = changed && inner.active.as_ref().is_some_and(|active| active.id == id);
        drop(inner);
        if needs_refresh {
            window.on_next_frame(|window, _| window.refresh());
        }
    }

    pub(super) fn toggle(
        &self,
        id: String,
        choices: Choices,
        selected: String,
        on_select: SelectFn,
        option_selector: OptionSelectorFn,
        trigger_focus: Option<gpui::FocusHandle>,
        ime_input: Option<Entity<InputState>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.is_open(&id) {
            self.close(true, window, cx);
            return;
        }
        let highlight = choices.iter().position(|(value, _)| value == &selected).unwrap_or(0);
        let list_focus = {
            let mut inner = self.0.borrow_mut();
            inner.scroll = gpui::ScrollHandle::new();
            inner.active = Some(ActivePicker {
                id,
                choices,
                selected,
                highlight,
                on_select,
                option_selector,
                trigger_focus,
                ime_input,
            });
            inner.list_focus.clone()
        };
        list_focus.focus(window, cx);
        let state = self.clone();
        let defer_focus = list_focus.clone();
        window.on_next_frame(move |window, cx| {
            if state.any_open() {
                defer_focus.focus(window, cx);
            }
        });
        window.refresh();
    }

    pub(super) fn set_popup_bounds(&self, bounds: gpui::Bounds<gpui::Pixels>) {
        self.0.borrow_mut().popup_bounds = Some(bounds);
    }

    pub(super) fn dismiss_if_outside(
        &self,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let should_close = {
            let inner = self.0.borrow();
            let Some(active) = inner.active.as_ref() else { return };
            let in_popup = inner.popup_bounds.is_some_and(|bounds| bounds.contains(&position));
            let in_anchor =
                inner.field_bounds.get(&active.id).is_some_and(|bounds| bounds.contains(&position));
            !in_popup && !in_anchor
        };
        if should_close {
            self.close(false, window, cx);
        }
    }

    pub(super) fn close(&self, restore_focus: bool, window: &mut Window, cx: &mut App) {
        let trigger = {
            let mut inner = self.0.borrow_mut();
            inner.popup_bounds = None;
            inner.active.take().and_then(|active| active.trigger_focus)
        };
        if restore_focus && let Some(handle) = trigger {
            handle.focus(window, cx);
        }
        window.refresh();
    }

    /// Dismiss active IME composition on any protected input before closing
    /// either the picker or the modal. Returns true if composition was consumed.
    pub(super) fn consume_protected_ime_escape(&self, window: &mut Window, cx: &mut App) -> bool {
        use gpui::EntityInputHandler as _;
        let mut inputs = self.0.borrow().protected_inputs.clone();
        if let Some(active_ime) =
            self.0.borrow().active.as_ref().and_then(|active| active.ime_input.clone())
            && !inputs.iter().any(|input| input == &active_ime)
        {
            inputs.push(active_ime);
        }
        for input in inputs {
            let handled = input.update(cx, |state, cx| {
                if state.marked_text_range(window, cx).is_none() {
                    return false;
                }
                state.unmark_text(window, cx);
                true
            });
            if handled {
                return true;
            }
        }
        false
    }

    pub(super) fn close_if_ime_inactive(&self, window: &mut Window, cx: &mut App) -> bool {
        if self.consume_protected_ime_escape(window, cx) {
            return true;
        }
        if self.any_open() {
            self.close(true, window, cx);
            return true;
        }
        false
    }

    fn move_highlight(&self, delta: isize, window: &mut Window) {
        let mut inner = self.0.borrow_mut();
        let Some(active) = inner.active.as_mut() else { return };
        if active.choices.is_empty() {
            return;
        }
        let last = active.choices.len() - 1;
        let next = if delta < 0 {
            active.highlight.saturating_sub(1)
        } else {
            (active.highlight + 1).min(last)
        };
        active.highlight = next;
        inner.scroll.scroll_to_item(next);
        window.refresh();
    }

    pub(super) fn select_highlighted(&self, window: &mut Window, cx: &mut App) {
        let chosen = {
            let mut inner = self.0.borrow_mut();
            let Some(active) = inner.active.take() else { return };
            active
                .choices
                .get(active.highlight)
                .map(|(value, _)| (value.clone(), active.on_select, active.trigger_focus))
        };
        if let Some((value, on_select, trigger)) = chosen {
            on_select(value, window, cx);
            if let Some(handle) = trigger {
                handle.focus(window, cx);
            }
            window.refresh();
        }
    }

    /// Paint the active selector on priority 11 (strictly above the modal layer
    /// at priority 10 and strictly below toasts at priority 12).
    pub(super) fn render_layer(&self, window: &mut Window, cx: &App) -> Option<gpui::AnyElement> {
        let (id, choices, selected, highlight, on_select, option_selector, anchor, scroll_bounds, scroll, list_focus) = {
            let inner = self.0.borrow();
            let active = inner.active.as_ref()?;
            let anchor = inner.field_bounds.get(&active.id).copied()?;
            (
                active.id.clone(),
                active.choices.clone(),
                active.selected.clone(),
                active.highlight,
                active.on_select.clone(),
                active.option_selector.clone(),
                anchor,
                inner.scroll_bounds,
                inner.scroll.clone(),
                inner.list_focus.clone(),
            )
        };
        // Auto-close immediately when the anchor field scrolls outside the modal body.
        if let Some(sb) = scroll_bounds
            && (anchor.bottom() <= sb.top()
                || anchor.top() >= sb.bottom()
                || anchor.right() <= sb.left()
                || anchor.left() >= sb.right())
        {
            let mut inner = self.0.borrow_mut();
            inner.popup_bounds = None;
            let closed = inner.active.take().is_some();
            drop(inner);
            // Flip the trigger's open/closed chevron on the very next frame;
            // once active is None this branch cannot refresh again.
            if closed {
                window.on_next_frame(|window, _| window.refresh());
            }
            return None;
        }
        let viewport = window.viewport_size();
        let margin = px(8.0);
        let gap = px(4.0);
        let max_cap = px(280.0);
        let desired_h = px((choices.len() as f32 * 30.0 + 8.0).min(280.0));
        let space_below = (viewport.height - anchor.bottom() - gap - margin).max(px(0.0));
        let space_above = (anchor.top() - gap - margin).max(px(0.0));
        let open_upward = space_below < desired_h && space_above > space_below;
        let max_h = (if open_upward { space_above } else { space_below }).min(max_cap).max(px(44.0));
        let width = anchor.size.width.min((viewport.width - margin * 2.0).max(px(80.0)));
        let max_left = (viewport.width - width - margin).max(margin);
        let left = anchor.left().clamp(margin, max_left);
        let (position, corner) = if open_upward {
            (gpui::point(left, anchor.top() - gap), gpui::Anchor::BottomLeft)
        } else {
            (gpui::point(left, anchor.bottom() + gap), gpui::Anchor::TopLeft)
        };

        let theme = cx.theme();
        let popover_bg = theme.popover;
        let popover_fg = theme.popover_foreground;
        let border = theme.border;
        let close_state = self.clone();
        let key_state = self.clone();
        let out_state = self.clone();

        let mut list = v_flex()
            .id(SharedString::from(format!("{id}-popup")))
            .debug_selector({
                let id = id.clone();
                move || format!("{id}-popup")
            })
            .track_focus(&list_focus)
            .tab_index(0)
            .key_context("TeamsDialogPicker")
            .occlude()
            .w(width)
            .max_h(max_h)
            .p_1()
            .gap_0p5()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(border)
            .bg(popover_bg)
            .text_color(popover_fg)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(move |event, window, cx| {
                out_state.dismiss_if_outside(event.position, window, cx);
            })
            .child(
                gpui::canvas(
                    {
                        let state = self.clone();
                        move |bounds, _, _| state.set_popup_bounds(bounds)
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .capture_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "down" => {
                        cx.stop_propagation();
                        key_state.move_highlight(1, window);
                    },
                    "up" => {
                        cx.stop_propagation();
                        key_state.move_highlight(-1, window);
                    },
                    "enter" => {
                        cx.stop_propagation();
                        key_state.select_highlighted(window, cx);
                    },
                    "escape" => {
                        cx.stop_propagation();
                        key_state.close_if_ime_inactive(window, cx);
                    },
                    _ => {},
                }
            });

        for (index, (value, label)) in choices.into_iter().enumerate() {
            let selector = option_selector(&value);
            let selector_copy = selector.clone();
            let row_value = value.clone();
            let row_tip = label.clone();
            let is_selected = value == selected;
            let is_highlighted = index == highlight;
            let on_select = on_select.clone();
            let state = close_state.clone();
            list = list.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .role(gpui::Role::Button)
                    .aria_label(row_tip.clone())
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(row_tip.clone()).build(window, cx)
                    })
                    .debug_selector(move || selector_copy.clone())
                    .child(selectable_row(
                        label,
                        is_selected,
                        is_highlighted,
                        Some(format!("{selector}-check")),
                        cx,
                    ))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        on_select(row_value.clone(), window, cx);
                        state.close(true, window, cx);
                    }),
            );
        }

        Some(
            gpui::deferred(gpui::anchored().position(position).anchor(corner).child(list))
                .with_priority(11)
                .into_any_element(),
        )
    }
}

/// Measure an entire field's window bounds for an anchored dialog picker.
pub(super) fn measure_field(
    id: String,
    picker: &DialogPickerState,
    child: impl IntoElement,
) -> gpui::Div {
    let state = picker.clone();
    div()
        .relative()
        .w_full()
        .min_w_0()
        .child(child)
        .child(
            gpui::canvas(
                move |bounds, window, _| state.set_field_bounds(&id, bounds, window),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
}

pub(super) fn roles(language: UiLanguage) -> Choices {
    [
        Message::WorkspaceTeamsRoleDevelopment,
        Message::WorkspaceTeamsRoleTesting,
        Message::WorkspaceTeamsRoleProductLead,
        Message::WorkspaceTeamsRoleDesigner,
        Message::WorkspaceTeamsRoleArchitect,
    ]
    .into_iter()
    .map(|id| {
        let role = language.text(id);
        (role.to_owned(), role.to_owned())
    })
    .collect()
}

pub(super) fn clis(catalog: &[TeamCli]) -> Choices {
    let mut choices = Choices::new();
    for cli in catalog {
        let id = cli.id.trim();
        if !id.is_empty() && !choices.iter().any(|(key, _)| key.eq_ignore_ascii_case(id)) {
            choices.push((id.to_owned(), id.to_owned()));
        }
    }
    if choices.is_empty() {
        choices
            .extend(["agy", "pi", "codex", "claude", "qodercli"].map(|id| (id.into(), id.into())));
    }
    choices
}

pub(super) fn models(catalog: &[TeamCli], cli: &str, language: UiLanguage) -> Choices {
    let mut choices = vec![(
        "default".to_owned(),
        language.text(Message::WorkspaceTeamsParamsDefaultModel).to_owned(),
    )];
    if let Some(entry) =
        catalog.iter().find(|entry| entry.id.trim().eq_ignore_ascii_case(cli.trim()))
    {
        for model in &entry.models {
            let id = model.trim();
            if !id.is_empty() && !choices.iter().any(|(key, _)| key == id) {
                choices.push((id.to_owned(), id.to_owned()));
            }
        }
    }
    choices
}

/// Neutral single-value field trigger opening the dialog-compatible anchored
/// list. Collapsed state shows only the current label and a trailing chevron.
pub(super) fn field_picker(
    id: String,
    picker: &DialogPickerState,
    current_value: String,
    display_label: String,
    choices: Choices,
    disabled: bool,
    on_select: SelectFn,
    option_selector: OptionSelectorFn,
    ime_input: Option<Entity<InputState>>,
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let open = picker.is_open(&id);
    let focus = picker.trigger_focus(&id, cx);
    let state = picker.clone();
    let toggle_id = id.clone();
    let debug_id = id.clone();
    let aria = display_label.clone();
    let tip = display_label.clone();
    let trigger = h_flex()
        .id(SharedString::from(id.clone()))
        .track_focus(&focus)
        .tab_index(0)
        .role(gpui::Role::Button)
        .aria_label(aria)
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
        })
        .debug_selector(move || debug_id.clone())
        .w_full()
        .min_w_0()
        .h(px(32.0))
        .px_2()
        .gap_2()
        .items_center()
        .rounded(theme.radius)
        .border_1()
        .border_color(if open { theme.ring } else { theme.input })
        .bg(theme.popover)
        .text_color(if disabled { theme.muted_foreground } else { theme.popover_foreground })
        .when(!disabled && !choices.is_empty(), |row| {
            let hover_bg = theme.secondary.opacity(0.6);
            let ring = theme.ring;
            let key_state = state.clone();
            let key_id = toggle_id.clone();
            let key_choices = choices.clone();
            let key_value = current_value.clone();
            let key_select = on_select.clone();
            let key_option = option_selector.clone();
            let key_focus = focus.clone();
            let key_ime = ime_input.clone();
            row.cursor_pointer()
                .hover(move |style| style.bg(hover_bg))
                .focus(move |style| style.border_color(ring))
                .on_key_down(move |event, window, cx| {
                    if is_activate_key(event, true) {
                        cx.stop_propagation();
                        key_state.toggle(
                            key_id.clone(),
                            key_choices.clone(),
                            key_value.clone(),
                            key_select.clone(),
                            key_option.clone(),
                            Some(key_focus.clone()),
                            key_ime.clone(),
                            window,
                            cx,
                        );
                    }
                })
                .on_click(move |_, window, cx| {
                    state.toggle(
                        toggle_id.clone(),
                        choices.clone(),
                        current_value.clone(),
                        on_select.clone(),
                        option_selector.clone(),
                        Some(focus.clone()),
                        ime_input.clone(),
                        window,
                        cx,
                    );
                })
        })
        .child(div().flex_1().min_w_0().truncate().text_sm().child(display_label))
        .child(
            Icon::new(if open { IconName::ChevronUp } else { IconName::ChevronDown })
                .xsmall()
                .flex_shrink_0()
                .text_color(theme.muted_foreground),
        );
    measure_field(id, picker, trigger).into_any_element()
}

/// Editable text field with a trailing chevron that opens the same dialog-owned
/// anchored picker as `field_picker`. The collapsed trigger never shows a
/// checkmark; the selected check stays in the expanded option list.
pub(super) fn combo_field_picker(
    id: String,
    picker: &DialogPickerState,
    input: &Entity<InputState>,
    accessibility_id: &'static str,
    choices: Choices,
    on_select: SelectFn,
    option_selector: OptionSelectorFn,
    aria_label: String,
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let open = picker.is_open(&id);
    let focus = picker.trigger_focus(&id, cx);
    let state = picker.clone();
    let key_state = picker.clone();
    let close_state = picker.clone();
    let toggle_id = id.clone();
    let key_id = id.clone();
    let debug_id = id.clone();
    let close_id = id.clone();
    let current_value = input.read(cx).value().to_string();
    let key_current = current_value.clone();
    let click_current = current_value.clone();
    let key_choices = choices.clone();
    let key_select = on_select.clone();
    let key_option = option_selector.clone();
    let key_focus = focus.clone();
    let input_entity = input.clone();
    let key_ime = input_entity.clone();
    let toggle_enabled = !choices.is_empty();
    let hover_bg = theme.secondary.opacity(0.6);
    let ring = theme.ring;
    let border = if open { theme.ring } else { theme.input };
    let bg = theme.popover;
    let icon_color = theme.muted_foreground;
    let field = h_flex()
        .w_full()
        .min_w_0()
        .h(px(32.0))
        .items_center()
        .rounded(theme.radius)
        .border_1()
        .border_color(border)
        .bg(bg)
        .in_focus(move |style| style.border_color(ring))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .capture_any_mouse_down(move |_, window, cx| {
                    if close_state.is_open(&close_id) {
                        close_state.close(false, window, cx);
                    }
                })
                .child(
                    Input::new(input)
                        .appearance(false)
                        .w_full()
                        .accessibility_id(accessibility_id),
                ),
        )
        .child(
            h_flex()
                .id(SharedString::from(id.clone()))
                .track_focus(&focus)
                .tab_index(0)
                .role(gpui::Role::Button)
                .aria_label(aria_label.clone())
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(aria_label.clone()).build(window, cx)
                })
                .debug_selector(move || debug_id.clone())
                .h_full()
                .w(px(28.0))
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .rounded_r_md()
                .border_l_1()
                .border_color(theme.border)
                .when(toggle_enabled, |btn| {
                    btn.cursor_pointer()
                        .hover(move |style| style.bg(hover_bg))
                        .on_key_down(move |event, window, cx| {
                            if is_activate_key(event, true) {
                                cx.stop_propagation();
                                key_state.toggle(
                                    key_id.clone(),
                                    key_choices.clone(),
                                    key_current.clone(),
                                    key_select.clone(),
                                    key_option.clone(),
                                    Some(key_focus.clone()),
                                    Some(key_ime.clone()),
                                    window,
                                    cx,
                                );
                            }
                        })
                        .on_click(move |_, window, cx| {
                            state.toggle(
                                toggle_id.clone(),
                                choices.clone(),
                                click_current.clone(),
                                on_select.clone(),
                                option_selector.clone(),
                                Some(focus.clone()),
                                Some(input_entity.clone()),
                                window,
                                cx,
                            );
                        })
                })
                .child(
                    Icon::new(if open { IconName::ChevronUp } else { IconName::ChevronDown })
                        .xsmall()
                        .text_color(icon_color),
                ),
        );
    measure_field(id, picker, field).into_any_element()
}
