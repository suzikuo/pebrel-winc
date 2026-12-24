//! Full-screen image lightbox for chat attachments.
//!
//! Images decode off the UI thread at high resolution ([`LIGHTBOX_MAX_EDGE`]),
//! never through the 640px tooltip thumbnail bound. The overlay owns its focus
//! handle so Esc closes strictly one layer and never leaks to a PTY.

use super::*;

pub(super) enum LightboxLoad {
    Loading,
    Ready { image: Arc<gpui::Image>, width: u32, height: u32 },
    Failed(String),
}

pub(super) struct ImageLightbox {
    pub(super) project_id: String,
    pub(super) paths: Vec<PathBuf>,
    pub(super) index: usize,
    pub(super) load: LightboxLoad,
    pub(super) seq: u64,
    focus: gpui::FocusHandle,
    task: Option<Task<()>>,
}

impl TeamsPanel {
    pub(super) fn open_image_lightbox(
        &mut self,
        project_id: &str,
        paths: Vec<PathBuf>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || index >= paths.len() {
            return;
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let seq = self.image_lightbox.as_ref().map_or(1, |lightbox| lightbox.seq.wrapping_add(1));
        self.image_lightbox = Some(ImageLightbox {
            project_id: project_id.to_owned(),
            paths,
            index,
            load: LightboxLoad::Loading,
            seq,
            focus,
            task: None,
        });
        self.spawn_lightbox_load(cx);
        cx.notify();
    }

    pub(super) fn close_image_lightbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_lightbox.take().is_none() {
            return;
        }
        if let Some(input) = &self.chat_input {
            input.update(cx, |state, cx| state.focus(window, cx));
        } else if self.conversation_visible() && self.chat_detail.is_open() {
            self.detail_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn step_image_lightbox(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(lightbox) = self.image_lightbox.as_mut() else { return };
        if lightbox.paths.len() < 2 {
            return;
        }
        let len = lightbox.paths.len() as i32;
        lightbox.index = (lightbox.index as i32 + delta).rem_euclid(len) as usize;
        lightbox.seq = lightbox.seq.wrapping_add(1);
        self.spawn_lightbox_load(cx);
        cx.notify();
    }

    fn spawn_lightbox_load(&mut self, cx: &mut Context<Self>) {
        let Some(lightbox) = self.image_lightbox.as_mut() else { return };
        let path = lightbox.paths[lightbox.index].clone();
        let seq = lightbox.seq;
        let project_id = lightbox.project_id.clone();
        lightbox.load = LightboxLoad::Loading;
        let task = cx.background_executor().spawn(async move {
            crate::platform::file_preview::load_hd(&path)
        });
        let load = cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                let Some(lightbox) = panel.image_lightbox.as_mut() else { return };
                if lightbox.seq != seq || lightbox.project_id != project_id {
                    return;
                }
                lightbox.load = match result {
                    Ok(preview) => LightboxLoad::Ready {
                        image: Arc::new(gpui::Image::from_bytes(
                            gpui::ImageFormat::Png,
                            preview.png.to_vec(),
                        )),
                        width: preview.width,
                        height: preview.height,
                    },
                    Err(error) => LightboxLoad::Failed(error),
                };
                cx.notify();
            });
        });
        if let Some(lightbox) = self.image_lightbox.as_mut() {
            lightbox.task = Some(load);
        }
    }

    pub(super) fn render_image_lightbox(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let lightbox = self.image_lightbox.as_ref()?;
        let focus = lightbox.focus.clone();
        let index = lightbox.index;
        let total = lightbox.paths.len();
        let multiple = total >= 2;
        let path = lightbox.paths[index].clone();
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let viewport = window.viewport_size();
        let max_w = f32::from((viewport.width - px(96.0)).max(px(160.0)));
        let max_h = f32::from((viewport.height - px(160.0)).max(px(160.0)));

        let media = match &lightbox.load {
            LightboxLoad::Loading => div()
                .debug_selector(|| "teams-image-lightbox-loading".to_owned())
                .text_sm()
                .text_color(gpui::white())
                .child("加载中…")
                .into_any_element(),
            LightboxLoad::Failed(error) => div()
                .debug_selector(|| "teams-image-lightbox-error".to_owned())
                .max_w(px(420.0))
                .text_sm()
                .text_color(gpui::white())
                .child(format!("无法打开图片：{error}"))
                .into_any_element(),
            LightboxLoad::Ready { image, width, height } => {
                let scale = (max_w / (*width).max(1) as f32)
                    .min(max_h / (*height).max(1) as f32)
                    .clamp(0.05, 4.0);
                let display_w = px((*width as f32 * scale).max(1.0));
                let display_h = px((*height as f32 * scale).max(1.0));
                div()
                    .id("teams-image-lightbox-image")
                    .debug_selector(|| "teams-image-lightbox-image".to_owned())
                    .w(display_w)
                    .h(display_h)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        gpui::img(image.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain),
                    )
                    .into_any_element()
            },
        };
        let info = match &lightbox.load {
            LightboxLoad::Ready { width, height, .. } => format!("{width} × {height}"),
            LightboxLoad::Loading => "解码中…".to_owned(),
            LightboxLoad::Failed(_) => "无法解码".to_owned(),
        };
        let counter = if multiple { format!("{} / {}", index + 1, total) } else { String::new() };
        let reveal_path = path.clone();

        let close = div()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("teams-image-lightbox-close")
                    .debug_selector(|| "teams-image-lightbox-close".to_owned())
                    .ghost()
                    .rounded_full()
                    .label("×")
                    .aria_label("关闭图片预览")
                    .tooltip("关闭图片预览")
                    .on_click(cx.listener(|panel, _, window, cx| {
                        cx.stop_propagation();
                        panel.close_image_lightbox(window, cx);
                    })),
            );
        let prev = multiple.then(|| {
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Button::new("teams-image-lightbox-prev")
                        .debug_selector(|| "teams-image-lightbox-prev".to_owned())
                        .ghost()
                        .rounded_full()
                        .label("‹")
                        .aria_label("上一张图片")
                        .tooltip("上一张图片 (←)")
                        .on_click(cx.listener(|panel, _, _, cx| {
                            cx.stop_propagation();
                            panel.step_image_lightbox(-1, cx);
                        })),
                )
        });
        let next = multiple.then(|| {
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Button::new("teams-image-lightbox-next")
                        .debug_selector(|| "teams-image-lightbox-next".to_owned())
                        .ghost()
                        .rounded_full()
                        .label("›")
                        .aria_label("下一张图片")
                        .tooltip("下一张图片 (→)")
                        .on_click(cx.listener(|panel, _, _, cx| {
                            cx.stop_propagation();
                            panel.step_image_lightbox(1, cx);
                        })),
                )
        });

        let toolbar = h_flex()
            .id("teams-image-lightbox-toolbar")
            .debug_selector(|| "teams-image-lightbox-toolbar".to_owned())
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_lg()
            .bg(gpui::black().opacity(0.55))
            .text_color(gpui::white())
            .text_size(px(12.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().min_w_0().max_w(px(360.0)).truncate().child(file_name))
            .child(
                div()
                    .flex_shrink_0()
                    .debug_selector(|| "teams-image-lightbox-dimensions".to_owned())
                    .child(info),
            )
            .when(multiple, |bar| {
                bar.child(
                    div()
                        .flex_shrink_0()
                        .debug_selector(|| "teams-image-lightbox-counter".to_owned())
                        .child(counter),
                )
            })
            .child(
                Button::new("teams-image-lightbox-reveal")
                    .debug_selector(|| "teams-image-lightbox-reveal".to_owned())
                    .small()
                    .ghost()
                    .label("在文件夹中显示")
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        cx.stop_propagation();
                        reveal_in_file_manager(&reveal_path);
                        panel.close_image_lightbox(window, cx);
                    })),
            );

        let overlay = div()
            .id("teams-image-lightbox")
            .debug_selector(|| "teams-image-lightbox".to_owned())
            .absolute()
            .inset_0()
            .occlude()
            .track_focus(&focus)
            .key_context("TeamsImageLightbox")
            .bg(gpui::black().opacity(0.80))
            .on_mouse_down(MouseButton::Left, cx.listener(|panel, _, window, cx| {
                cx.stop_propagation();
                panel.close_image_lightbox(window, cx);
            }))
            .on_action(cx.listener(|panel, _: &gpui_component::input::Escape, window, cx| {
                cx.stop_propagation();
                panel.close_image_lightbox(window, cx);
            }))
            .on_key_down(cx.listener(|panel, event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        panel.close_image_lightbox(window, cx);
                    },
                    "left" => {
                        cx.stop_propagation();
                        panel.step_image_lightbox(-1, cx);
                    },
                    "right" => {
                        cx.stop_propagation();
                        panel.step_image_lightbox(1, cx);
                    },
                    _ => {},
                }
            }))
            .child(
                v_flex()
                    .size_full()
                    .p_6()
                    .items_center()
                    .justify_center()
                    .child(media),
            )
            .child(div().absolute().top_3().right_3().child(close))
            .child(div().absolute().bottom_4().left_0().right_0().flex().justify_center().child(toolbar));
        let mut overlay = overlay;
        if let Some(prev) = prev {
            overlay = overlay.child(
                div()
                    .absolute()
                    .left_3()
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .child(prev),
            );
        }
        if let Some(next) = next {
            overlay = overlay.child(
                div()
                    .absolute()
                    .right_3()
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .child(next),
            );
        }
        Some(
            gpui::deferred(overlay)
                .with_priority(9)
                .into_any_element(),
        )
    }
}
