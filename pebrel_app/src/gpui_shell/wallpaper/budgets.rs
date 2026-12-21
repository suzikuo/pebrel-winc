//! GIF 与视频共用解码、CPU 和 GPU 预算。
use gpui::{App, StreamImageBudget};
use std::sync::Arc;
pub(in crate::gpui_shell::wallpaper) struct GlobalBudgets {
    pub(in crate::gpui_shell::wallpaper) cpu: Arc<StreamImageBudget>,
    pub(in crate::gpui_shell::wallpaper) gpu: Arc<StreamImageBudget>,
    pub(in crate::gpui_shell::wallpaper) decoder: Arc<StreamImageBudget>,
}
impl gpui::Global for GlobalBudgets {}

pub(in crate::gpui_shell::wallpaper) fn gpu_budget(cx: &mut App) -> Arc<StreamImageBudget> {
    if !cx.has_global::<GlobalBudgets>() {
        cx.set_global(GlobalBudgets {
            cpu: StreamImageBudget::with_allocation_limit(96 * 1024 * 1024, 16),
            gpu: StreamImageBudget::new(64 * 1024 * 1024),
            decoder: StreamImageBudget::with_allocation_limit(1, 1),
        });
    }
    cx.global::<GlobalBudgets>().gpu.clone()
}
