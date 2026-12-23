//! Keep dialog actions outside the scrolling region. Each open dialog owns its handle.
use super::*;

pub(super) fn teams_dialog(
    dialog: Dialog,
    window: &Window,
    estimated: f32,
    scroll: &gpui::ScrollHandle,
    content: impl IntoElement,
) -> Dialog {
    // Reserve the centered top margin as well as the header, actions and padding.
    let height = f32::from(window.viewport_size().height);
    let margin = ((height - estimated) * 0.5).max(16.);
    let limit = (height - margin - 160.).clamp(40., 560.);
    let body = div()
        .relative()
        .w_full()
        .min_h_0()
        .child(
            div()
                .id("teams-dialog-scroll")
                .debug_selector(|| "teams-dialog-scroll".to_owned())
                .max_h(px(limit))
                .w_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(div().w_full().pr_3().child(content)),
        )
        .child(
            div()
                .absolute()
                .right_0()
                .top_0()
                .bottom_0()
                .w(px(12.))
                .child(gpui_component::scroll::Scrollbar::vertical(scroll)),
        );
    center_modal_dialog(dialog, window, estimated).close_button(false).keyboard(true).child(body)
}

/// Teams modal with an opaque `popover` surface and optional dialog-owned
/// anchored picker layer (painted at priority 11, above the modal at 10).
pub(super) fn teams_dialog_with_picker(
    dialog: Dialog,
    window: &Window,
    cx: &App,
    estimated: f32,
    scroll: &gpui::ScrollHandle,
    picker: Option<&selectors::DialogPickerState>,
    content: impl IntoElement,
) -> Dialog {
    let theme = cx.theme();
    let popover = theme.popover;
    let popover_fg = theme.popover_foreground;
    let height = f32::from(window.viewport_size().height);
    let margin = ((height - estimated) * 0.5).max(16.);
    let limit = (height - margin - 160.).clamp(40., 560.);
    let scroll_bounds_canvas = picker.cloned().map(|picker| {
        gpui::canvas(
            move |bounds, window, _| picker.set_scroll_bounds(bounds, window),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    });
    let popup_layer = picker.and_then(|picker| picker.render_layer(window, cx));
    let body_picker = picker.cloned();
    let body = div()
        .relative()
        .w_full()
        .min_h_0()
        .when_some(body_picker, |body, picker| {
            body.capture_any_mouse_down(move |event, window, cx| {
                picker.dismiss_if_outside(event.position, window, cx);
            })
        })
        .child(
            div()
                .id("teams-dialog-scroll")
                .debug_selector(|| "teams-dialog-scroll".to_owned())
                .max_h(px(limit))
                .w_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(div().w_full().pr_3().child(content)),
        )
        .children(scroll_bounds_canvas)
        .child(
            div()
                .absolute()
                .right_0()
                .top_0()
                .bottom_0()
                .w(px(12.))
                .child(gpui_component::scroll::Scrollbar::vertical(scroll)),
        )
        .children(popup_layer);
    let cancel_picker = picker.cloned();
    let ok_picker = picker.cloned();
    center_modal_dialog(dialog, window, estimated)
        .bg(popover)
        .text_color(popover_fg)
        .close_button(false)
        .keyboard(true)
        .when_some(cancel_picker, |dialog, cancel_picker| {
            dialog.on_cancel(move |_, window, cx| !cancel_picker.close_if_ime_inactive(window, cx))
        })
        .when_some(ok_picker, |dialog, ok_picker| {
            dialog.on_ok(move |_, window, cx| {
                if ok_picker.any_open() {
                    ok_picker.select_highlighted(window, cx);
                }
                false
            })
        })
        .child(body)
}
