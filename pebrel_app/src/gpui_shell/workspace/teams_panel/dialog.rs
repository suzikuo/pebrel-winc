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
