//! Full-screen image lightbox for chat attachments.
//!
//! Images decode off the UI thread at high resolution ([`LIGHTBOX_MAX_EDGE`]),
//! never through the 640px tooltip thumbnail bound. The overlay owns its focus
//! handle so Esc closes strictly one layer and never leaks to a PTY.

use super::*;

const LIGHTBOX_MIN_ZOOM: f32 = 0.25;
const LIGHTBOX_MAX_ZOOM: f32 = 32.0;
const LIGHTBOX_ZOOM_STEP: f32 = 1.25;

pub(super) enum LightboxLoad {
    Loading,
    Ready { image: Arc<gpui::Image>, width: u32, height: u32 },
    Failed(String),
}

#[derive(Clone, Copy)]
struct LightboxDrag {
    start: gpui::Point<gpui::Pixels>,
    pan: (f32, f32),
}

pub(super) struct ImageLightbox {
    pub(super) project_id: String,
    pub(super) paths: Vec<PathBuf>,
    pub(super) index: usize,
    pub(super) load: LightboxLoad,
    pub(super) seq: u64,
    pub(super) wsl_distro: Option<String>,
    /// Magnification relative to the fit-to-container scale.
    pub(super) zoom: f32,
    /// Offset in logical pixels from the centered fitted position.
    pub(super) pan: (f32, f32),
    pub(super) media_size: Option<(f32, f32)>,
    drag: Option<LightboxDrag>,
    focus: gpui::FocusHandle,
    task: Option<Task<()>>,
}

fn fit_scale(width: u32, height: u32, media: Option<(f32, f32)>) -> f32 {
    let Some((max_w, max_h)) = media else { return 0.05 };
    let width = width.max(1) as f32;
    let height = height.max(1) as f32;
    (max_w / width).min(max_h / height).min(1.0).max(0.05)
}

fn clamped_pan(
    pan: (f32, f32),
    width: u32,
    height: u32,
    fit: f32,
    zoom: f32,
    media: Option<(f32, f32)>,
) -> (f32, f32) {
    let Some((max_w, max_h)) = media else { return (0.0, 0.0) };
    let scale = fit * zoom;
    let display_w = width.max(1) as f32 * scale;
    let display_h = height.max(1) as f32 * scale;
    let max_x = ((display_w - max_w.max(1.0)) / 2.0).max(0.0);
    let max_y = ((display_h - max_h.max(1.0)) / 2.0).max(0.0);
    (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
}

fn toggled_zoom(zoom: f32, fit: f32) -> f32 {
    if (zoom - 1.0).abs() <= 0.001 {
        (1.0 / fit.max(0.05)).clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM)
    } else {
        1.0
    }
}

impl ImageLightbox {
    fn ready_dimensions(&self) -> Option<(u32, u32)> {
        match &self.load {
            LightboxLoad::Ready { width, height, .. } => Some((*width, *height)),
            _ => None,
        }
    }

    fn clamped_pan_value(&self, pan: (f32, f32)) -> (f32, f32) {
        self.ready_dimensions().map_or((0.0, 0.0), |(width, height)| {
            let fit = fit_scale(width, height, self.media_size);
            clamped_pan(pan, width, height, fit, self.zoom, self.media_size)
        })
    }

    fn clamp_pan(&mut self) {
        self.pan = self.clamped_pan_value(self.pan);
    }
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
        let wsl_distro = self
            .data
            .project
            .as_ref()
            .and_then(|project| project.wsl_distro.as_deref())
            .map(str::trim)
            .filter(|distro| !distro.is_empty())
            .map(str::to_owned);
        self.image_lightbox = Some(ImageLightbox {
            project_id: project_id.to_owned(),
            paths,
            index,
            load: LightboxLoad::Loading,
            seq,
            wsl_distro,
            zoom: 1.0,
            pan: (0.0, 0.0),
            media_size: None,
            drag: None,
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
        lightbox.zoom = 1.0;
        lightbox.pan = (0.0, 0.0);
        lightbox.drag = None;
        self.spawn_lightbox_load(cx);
        cx.notify();
    }

    pub(super) fn zoom_image_lightbox(&mut self, factor: f32, cx: &mut Context<Self>) {
        let Some(lightbox) = self.image_lightbox.as_mut() else { return };
        if !factor.is_finite() || factor <= 0.0 || lightbox.ready_dimensions().is_none() {
            return;
        }
        lightbox.zoom = (lightbox.zoom * factor).clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM);
        lightbox.clamp_pan();
        cx.notify();
    }

    pub(super) fn wheel_image_lightbox(&mut self, delta_y: f32, cx: &mut Context<Self>) {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return;
        }
        let steps = (delta_y / 120.0).clamp(-6.0, 6.0);
        self.zoom_image_lightbox(1.1_f32.powf(steps), cx);
    }

    pub(super) fn toggle_image_lightbox_zoom(&mut self, cx: &mut Context<Self>) {
        let Some(lightbox) = self.image_lightbox.as_mut() else { return };
        let Some((width, height)) = lightbox.ready_dimensions() else { return };
        let fit = fit_scale(width, height, lightbox.media_size);
        lightbox.zoom = toggled_zoom(lightbox.zoom, fit);
        lightbox.clamp_pan();
        cx.notify();
    }

    fn begin_lightbox_pan(&mut self, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(lightbox) = self.image_lightbox.as_mut() else { return };
        if lightbox.ready_dimensions().is_none() {
            return;
        }
        lightbox.drag = Some(LightboxDrag { start: position, pan: lightbox.pan });
        cx.notify();
    }

    fn move_lightbox_pan(&mut self, event: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(lightbox) = self.image_lightbox.as_mut() else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            if lightbox.drag.take().is_some() {
                cx.notify();
            }
            return;
        }
        let Some(drag) = lightbox.drag else { return };
        let delta = event.position - drag.start;
        let target = (drag.pan.0 + f32::from(delta.x), drag.pan.1 + f32::from(delta.y));
        let next = lightbox.clamped_pan_value(target);
        if lightbox.pan != next {
            lightbox.pan = next;
            cx.notify();
        }
    }

    fn finish_lightbox_pan(&mut self, cx: &mut Context<Self>) {
        let Some(lightbox) = self.image_lightbox.as_mut() else { return };
        if lightbox.drag.take().is_some() {
            cx.notify();
        }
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
                lightbox.clamp_pan();
                cx.notify();
            });
        });
        if let Some(lightbox) = self.image_lightbox.as_mut() {
            lightbox.task = Some(load);
        }
    }

    pub(super) fn render_image_lightbox(
        &self,
        _window: &Window,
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
        let zoom = lightbox.zoom;
        let pan = lightbox.pan;
        let media_size = lightbox.media_size;
        let zoom_label = match &lightbox.load {
            LightboxLoad::Ready { width, height, .. } => {
                let scale = fit_scale(*width, *height, media_size) * zoom;
                format!("{}%", (scale * 100.0).round() as i32)
            },
            LightboxLoad::Loading | LightboxLoad::Failed(_) => "100%".to_owned(),
        };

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
                let fit = fit_scale(*width, *height, media_size);
                let scale = fit * zoom;
                let display_w = (*width as f32 * scale).max(1.0);
                let display_h = (*height as f32 * scale).max(1.0);
                let can_pan = media_size.is_some_and(|(max_w, max_h)| {
                    display_w > max_w + 0.5 || display_h > max_h + 0.5
                });
                div()
                    .id("teams-image-lightbox-image")
                    .debug_selector(|| "teams-image-lightbox-image".to_owned())
                    .relative()
                    .left(px(pan.0))
                    .top(px(pan.1))
                    .w(px(display_w))
                    .h(px(display_h))
                    .when(can_pan, |image| image.cursor_grab())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, event: &gpui::MouseDownEvent, _, cx| {
                            panel.begin_lightbox_pan(event.position, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_double_click(cx.listener(|panel, _, _, cx| {
                        cx.stop_propagation();
                        panel.toggle_image_lightbox_zoom(cx);
                    }))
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
        let reveal_distro = lightbox.wsl_distro.clone();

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

        let zoom_controls = h_flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new("teams-image-lightbox-zoom-out")
                    .debug_selector(|| "teams-image-lightbox-zoom-out".to_owned())
                    .small()
                    .ghost()
                    .label("-")
                    .aria_label("缩小")
                    .tooltip("缩小")
                    .on_click(cx.listener(|panel, _, _, cx| {
                        cx.stop_propagation();
                        panel.zoom_image_lightbox(1.0 / LIGHTBOX_ZOOM_STEP, cx);
                    })),
            )
            .child(
                div()
                    .debug_selector(|| "teams-image-lightbox-zoom".to_owned())
                    .min_w(px(44.0))
                    .flex()
                    .justify_center()
                    .child(zoom_label),
            )
            .child(
                Button::new("teams-image-lightbox-zoom-in")
                    .debug_selector(|| "teams-image-lightbox-zoom-in".to_owned())
                    .small()
                    .ghost()
                    .label("+")
                    .aria_label("放大")
                    .tooltip("放大")
                    .on_click(cx.listener(|panel, _, _, cx| {
                        cx.stop_propagation();
                        panel.zoom_image_lightbox(LIGHTBOX_ZOOM_STEP, cx);
                    })),
            );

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
            .child(zoom_controls)
            .child(
                Button::new("teams-image-lightbox-reveal")
                    .debug_selector(|| "teams-image-lightbox-reveal".to_owned())
                    .small()
                    .ghost()
                    .label("在文件夹中显示")
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        cx.stop_propagation();
                        reveal_in_file_manager_with_distro(&reveal_path, reveal_distro.as_deref());
                        panel.close_image_lightbox(window, cx);
                    })),
            );

        let owner = cx.entity().downgrade();
        let previous_media = lightbox.media_size;
        let measure = gpui::canvas(
            move |bounds, window, _| {
                let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                if previous_media != Some(size) {
                    let owner = owner.clone();
                    window.on_next_frame(move |_, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| {
                                let Some(lightbox) = panel.image_lightbox.as_mut() else { return };
                                if lightbox.media_size != Some(size) {
                                    lightbox.media_size = Some(size);
                                    lightbox.clamp_pan();
                                    cx.notify();
                                }
                            });
                        }
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let media_area = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(measure)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(media),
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
            .on_mouse_move(cx.listener(|panel, event, _, cx| {
                panel.move_lightbox_pan(event, cx);
                if panel.image_lightbox.as_ref().is_some_and(|lightbox| lightbox.drag.is_some()) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|panel, _, _, cx| panel.finish_lightbox_pan(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|panel, _, _, cx| panel.finish_lightbox_pan(cx)),
            )
            .on_scroll_wheel(
                cx.listener(|panel, event: &gpui::ScrollWheelEvent, _, cx| {
                    let delta_y = f32::from(event.delta.pixel_delta(px(20.0)).y);
                    panel.wheel_image_lightbox(delta_y, cx);
                    cx.stop_propagation();
                }),
            )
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
            .child(div().size_full().p_6().overflow_hidden().child(media_area))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_scale_fits_large_images_and_never_enlarges_small_ones() {
        assert!((fit_scale(1600, 800, Some((800.0, 800.0))) - 0.5).abs() < 0.001);
        assert_eq!(fit_scale(160, 100, Some((800.0, 800.0))), 1.0);
        assert_eq!(fit_scale(1600, 800, None), 0.05);
    }

    #[test]
    fn clamped_pan_is_zero_until_the_image_overflows_the_container() {
        let fit = fit_scale(1600, 800, Some((800.0, 800.0)));
        assert_eq!(clamped_pan((40.0, -20.0), 1600, 800, fit, 1.0, Some((800.0, 800.0))), (0.0, 0.0));
        assert_eq!(
            clamped_pan((900.0, -900.0), 1600, 800, fit, 2.0, Some((800.0, 800.0))),
            (400.0, 0.0)
        );
    }

    #[test]
    fn toggled_zoom_switches_between_fit_and_absolute_100_percent() {
        let absolute = toggled_zoom(1.0, 0.5);
        assert!((absolute - 2.0).abs() < 0.001);
        assert_eq!(toggled_zoom(absolute, 0.5), 1.0);
        assert_eq!(toggled_zoom(0.5, 1.0), 1.0);
    }
}
