//! 公网代理配置抽屉：草稿与运行连接分离，校验公网域名后才保存和启用，并内嵌安装配置教程。

use super::*;

impl SettingsPane {
    pub(super) fn mobile_open_proxy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preferences = self.mobile.preferences();
        let url = connection::effective_proxy_url(&preferences).unwrap_or_default();
        let port = connection::effective_proxy_port(&preferences).to_string();
        self.mobile.proxy_open = true;
        self.mobile.proxy_result = None;
        self.mobile.failure = None;
        self.mobile.syncing = true;
        self.mobile.proxy_url_input.update(cx, |input, cx| input.set_value(url, window, cx));
        self.mobile.proxy_port_input.update(cx, |input, cx| input.set_value(port, window, cx));
        self.mobile.syncing = false;
        window.focus(&self.mobile.proxy_url_input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn mobile_close_proxy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mobile.proxy_open = false;
        self.mobile.proxy_result = None;
        if let Some(generation) = self.mobile.generation.take() {
            connection::cancel(generation);
            self.mobile.sequence = self.mobile.sequence.wrapping_add(1);
            self.mobile.operation = false;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn mobile_save_proxy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw_url = self.mobile.proxy_url_input.read(cx).value().to_string();
        let raw_port = self.mobile.proxy_port_input.read(cx).value().to_string();
        let url = match connection::normalize_proxy_url(&raw_url) {
            Ok(url) => url,
            Err(_) => {
                self.mobile.proxy_result = Some(Message::MobileProxyInvalid);
                cx.notify();
                return;
            },
        };
        let port = if raw_port.trim().is_empty() {
            connection::DEFAULT_PROXY_PORT
        } else {
            match raw_port.trim().parse::<u16>() {
                Ok(port) if port > 0 => port,
                _ => {
                    self.mobile.proxy_result = Some(Message::MobileProxyInvalid);
                    cx.notify();
                    return;
                },
            }
        };
        let mut preferences = self.mobile.preferences();
        preferences.enabled = true;
        preferences.proxy_enabled = true;
        preferences.proxy_url = Some(url);
        preferences.proxy_port = port;
        self.mobile.mode = Mode::Proxy;
        self.mobile.proxy_result = None;
        self.mobile_apply(preferences, None, Some(Mode::Proxy), true, window, cx);
    }

    pub(in crate::gpui_shell::settings_pane) fn mobile_proxy_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if self.active_section != MOBILE_SECTION || !self.mobile.proxy_open {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let text = |message| language.text(message);
        let busy = self.mobile.operation;
        let fields = v_flex()
            .w_full()
            .gap(px(18.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(text(Message::MobileProxyUrl)),
                    )
                    .child(Input::new(&self.mobile.proxy_url_input).w_full().disabled(busy))
                    .child(view::description(text(Message::MobileProxyUrlHint), cx)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(text(Message::MobileProxyPort)),
                    )
                    .child(Input::new(&self.mobile.proxy_port_input).w_full().disabled(busy))
                    .child(view::description(text(Message::MobileProxyPortHint), cx)),
            );

        let guide = v_flex()
            .w_full()
            .p(px(16.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .gap(px(10.0))
            .child(view::group_heading(text(Message::MobileProxyGuideTitle), cx))
            .child(view::description(text(Message::MobileProxyGuideStep1), cx))
            .child(view::description(text(Message::MobileProxyGuideStep2), cx))
            .child(view::description(text(Message::MobileProxyGuideStep3), cx))
            .child(view::description(text(Message::MobileProxyGuideStep4), cx))
            .child(
                div()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(view::description(text(Message::MobileProxyGuideSecurity), cx)),
            );

        let drawer = v_flex()
            .id("mobile-proxy-drawer")
            .debug_selector(|| "mobile-proxy-drawer".into())
            .track_focus(&self.mobile.proxy_focus)
            .w(px(520.0))
            .max_w_full()
            .h_full()
            .bg(crate::gpui_shell::theme::settings_panel_bg(cx))
            .border_l_1()
            .border_color(cx.theme().border)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .px(px(28.0))
                    .py(px(24.0))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(18.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(text(Message::MobileProxy)),
                            )
                            .child(view::description(text(Message::MobileProxyDrawerSubtitle), cx)),
                    )
                    .child(
                        Button::new("mobile-proxy-close")
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip(text(Message::MobileClose))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.mobile_close_proxy(window, cx)
                            })),
                    ),
            )
            .child(
                v_flex().flex_1().min_h_0().overflow_y_scrollbar().child(
                    v_flex()
                        .w_full()
                        .px(px(28.0))
                        .py(px(24.0))
                        .gap(px(24.0))
                        .child(fields)
                        .when_some(self.mobile.proxy_result, |body, result| {
                            body.child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(cx.theme().danger)
                                    .child(text(result)),
                            )
                        })
                        .when_some(self.mobile.failure, |body, failure| {
                            body.child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(cx.theme().danger)
                                    .child(text(view::failure_message(failure))),
                            )
                        })
                        .child(guide),
                ),
            )
            .child(
                h_flex()
                    .w_full()
                    .px(px(28.0))
                    .py(px(18.0))
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("mobile-proxy-disable")
                            .ghost()
                            .label(text(Message::MobileDisableProxy))
                            .disabled(busy || !self.mobile.preferences().proxy_enabled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let mut preferences = this.mobile.preferences();
                                preferences.proxy_enabled = false;
                                this.mobile_apply(
                                    preferences,
                                    None,
                                    Some(Mode::Proxy),
                                    true,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("mobile-proxy-cancel")
                            .ghost()
                            .label(text(Message::CommonCancel))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.mobile_close_proxy(window, cx)
                            })),
                    )
                    .child(
                        Button::new("mobile-proxy-save")
                            .primary()
                            .label(text(if self.mobile.operation {
                                Message::MobileChecking
                            } else {
                                Message::MobileCheckSave
                            }))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.mobile_save_proxy(window, cx)
                            })),
                    ),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .justify_end()
                .bg(cx.theme().background.opacity(0.5))
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.mobile_close_proxy(window, cx);
                    }),
                )
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key.eq_ignore_ascii_case("escape") {
                        cx.stop_propagation();
                        this.mobile_close_proxy(window, cx);
                    }
                }))
                .child(drawer)
                .into_any_element(),
        )
    }
}
