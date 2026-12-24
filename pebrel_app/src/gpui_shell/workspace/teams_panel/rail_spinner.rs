//! Collapsed team rail activity halo: a shared 15 FPS spinner whose frame
//! scheduling stops as soon as no team is busy.

use std::cell::Cell;
use std::time::{Duration, Instant};

use super::*;
use gpui::{Bounds, Context, TransformationMatrix, Window, canvas, point, px, size};

use crate::teams::ProjectSummary;

pub(super) const HALO_SIZE: f32 = 40.0;
const PERIOD_SECS: f32 = 1.0;
const INTERVAL: Duration = Duration::from_millis(66);

pub(super) struct RailSpinner {
    pub(super) phase: f32,
    last: Instant,
    frame_pending: Cell<bool>,
    pub(super) visible: Cell<bool>,
}

impl RailSpinner {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            phase: 0.0,
            last: now,
            frame_pending: Cell::new(false),
            visible: Cell::new(false),
        }
    }

    pub(super) fn arm(&self, window: &mut Window, cx: &mut Context<TeamsPanel>) {
        if self.frame_pending.get() || !self.visible.get() {
            return;
        }
        self.frame_pending.set(true);
        let executor = cx.background_executor().clone();
        let elapsed = executor.now().saturating_duration_since(self.last);
        let wait = if elapsed >= INTERVAL { INTERVAL } else { INTERVAL - elapsed };
        cx.spawn_in(window, async move |panel, cx| {
            executor.timer(wait).await;
            let _ = panel.update_in(cx, |panel, _, cx| {
                panel.rail_spinner.frame_pending.set(false);
                if !panel.rail_spinner.visible.get() {
                    return;
                }
                let now = cx.background_executor().now();
                let delta = now.saturating_duration_since(panel.rail_spinner.last);
                panel.rail_spinner.last = now;
                panel.rail_spinner.phase =
                    (panel.rail_spinner.phase + delta.as_secs_f32() / PERIOD_SECS).rem_euclid(1.0);
                cx.notify();
            });
        })
        .detach();
    }
}

/// A team is busy when its summary reports active members/running jobs, or when
/// it is the selected team carrying live task/member state that the summary
/// has not yet caught up with.
pub(super) fn project_busy(
    project: &ProjectSummary,
    selected: bool,
    data: &super::fetch::TeamsSnapshot,
) -> bool {
    if project.members_active > 0 || !project.running_jobs.is_empty() {
        return true;
    }
    if !selected {
        return false;
    }
    let active_job = |state: &str| matches!(state, "running" | "assigned" | "reviewing");
    data.jobs.iter().any(|job| active_job(&job.state))
        || data.members.iter().any(|member| active_job(&member.state))
}

pub(super) fn halo(
    phase: f32,
    track: gpui::Rgba,
    head: gpui::Rgba,
    panel: gpui::WeakEntity<TeamsPanel>,
    selector: String,
) -> impl IntoElement {
    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size(px(HALO_SIZE))
        .debug_selector(move || selector.clone())
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    if bounds.intersect(&window.content_mask().bounds).is_empty() {
                        return;
                    }
                    let _ = panel.update(cx, |panel, cx| {
                        panel.rail_spinner.visible.set(true);
                        panel.rail_spinner.arm(window, cx);
                    });
                    let side = window.pixel_snap(bounds.size.width.min(bounds.size.height));
                    let origin =
                        window.pixel_snap_point(bounds.center() - point(side / 2.0, side / 2.0));
                    let bounds = Bounds::new(origin, size(side, side));
                    let center = bounds.center();
                    let scale = window.scale_factor();
                    let transform = TransformationMatrix::unit()
                        .translate(center.scale(scale))
                        .rotate(gpui::radians(phase * std::f32::consts::TAU))
                        .translate(center.scale(-scale));
                    for (path, matrix, color) in [
                        ("icons/nebula-spinner-track.svg", TransformationMatrix::unit(), track),
                        ("icons/nebula-spinner-arc.svg", transform, head),
                    ] {
                        if let Err(error) =
                            window.paint_svg(bounds, path.into(), None, matrix, color.into(), cx)
                        {
                            log::warn!("cannot draw collapsed team spinner: {error}");
                        }
                    }
                },
            )
            .size(px(HALO_SIZE)),
        )
}
