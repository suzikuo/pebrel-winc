//! Team activity journal (B12): the quiet top-bar broadcast capsule, the
//! drawer timeline with the current/all-teams scope toggle, and the five
//! per-category reminder toggles.
//!
//! Reminder toggles only gate the capsule broadcast and its warning state;
//! the backend keeps recording every category and the timeline always shows
//! the full page, so unchecked events are never lost.

use super::*;
use crate::teams::{ActivityCategory, ActivityEvent};

pub(super) use super::fetch::ACTIVITY_PAGE_LIMIT;

/// How long one gentle broadcast line stays before the capsule goes quiet.
const BROADCAST_DISMISS_AFTER: Duration = Duration::from_millis(4000);
/// At or below this available header width the capsule collapses to its dot.
const CAPSULE_COMPACT_BELOW_PX: f32 = 560.0;

/// Which activity source the drawer timeline shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ActivityScope {
    /// Events of the team bound to this panel (rides the `/snapshot` poll).
    #[default]
    Current,
    /// Aggregate page across every team (`GET /api/activity`).
    All,
}

/// One gentle broadcast: the newest checked-category event's single summary.
/// The category lets a reminder toggle retire the line immediately instead of
/// letting it ride out its dismiss timer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActivityBroadcast {
    pub(super) summary: String,
    pub(super) category: Option<ActivityCategory>,
}

/// The unresolved-blocking warning the capsule shows. The count is
/// backend-authoritative (`snapshot.active_alerts` covers blocking alerts that
/// already scrolled out of the recent page); the summary comes from the newest
/// visible event when one is still on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActiveWarning {
    pub(super) count: usize,
    pub(super) summary: Option<String>,
}

/// Combine the backend `active_alerts` counter (gated by the `alert` toggle)
/// with the checked-category active events still visible on the page. Returns
/// `None` when nothing should warn.
pub(super) fn active_warning(
    events: &[ActivityEvent],
    toggles: &pebrel_settings::ActivityReminderToggles,
    backend_alerts: u32,
) -> Option<ActiveWarning> {
    let visible = active_alert_events(events, toggles);
    let alert_visible = visible
        .iter()
        .filter(|event| event.category() == Some(ActivityCategory::Alert))
        .count();
    let other_visible = visible.len() - alert_visible;
    // Backend counts every unresolved `alert`-category blocking event, on or
    // off the page; visible non-alert actives can only add to it.
    let count =
        (if toggles.alert { backend_alerts as usize } else { 0 }).max(alert_visible)
            + other_visible;
    (count > 0).then(|| ActiveWarning {
        count,
        summary: visible.first().map(|event| event.summary.clone()),
    })
}

/// Capsule copy: the visible line (empty on narrow headers) and the always
/// informative tooltip. Compact icons must keep the current broadcast or
/// blocking summary instead of a generic hint.
pub(super) fn capsule_texts(
    language: crate::i18n::UiLanguage,
    warning: Option<&ActiveWarning>,
    broadcast: Option<&ActivityBroadcast>,
    compact: bool,
) -> (String, String) {
    if let Some(warning) = warning {
        let count = warning.count.to_string();
        let tip = match &warning.summary {
            Some(summary) => language.format(
                Message::WorkspaceTeamsActivityActive,
                &[("count", &count), ("summary", summary)],
            ),
            None => language.format(Message::WorkspaceTeamsActivityActiveCount, &[("count", &count)]),
        }
        .to_owned();
        let line = if compact { String::new() } else { tip.clone() };
        return (line, tip);
    }
    if let Some(broadcast) = broadcast {
        let summary = broadcast.summary.clone();
        let line = if compact { String::new() } else { summary.clone() };
        return (line, summary);
    }
    (String::new(), language.text(Message::WorkspaceTeamsActivityHint).to_owned())
}

/// Persist one reminder-toggles change; the returned error is shown inline.
pub(super) type ActivitySaveFn = Arc<
    dyn Fn(&pebrel_settings::ActivityReminderToggles) -> Result<(), String> + Send + Sync,
>;

/// Panel-owned B12 UI state: reminder toggles, drawer scope/filter state,
/// expanded rows and the gentle top-bar broadcast with its journal cursor.
pub(super) struct ActivityUiState {
    pub(super) reminders: pebrel_settings::ActivityReminderToggles,
    pub(super) scope: ActivityScope,
    pub(super) filter_open: bool,
    pub(super) filter_focus: gpui::FocusHandle,
    pub(super) filter_bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    pub(super) expanded: std::collections::HashSet<String>,
    pub(super) broadcast: Option<ActivityBroadcast>,
    pub(super) broadcast_epoch: u64,
    pub(super) seen_seq: Option<u64>,
    /// Persist hook so tests never touch the real settings file.
    pub(super) save_fn: ActivitySaveFn,
}

impl ActivityUiState {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            reminders: pebrel_settings::ActivityReminderToggles::load(),
            scope: ActivityScope::default(),
            filter_open: false,
            filter_focus: cx.focus_handle(),
            filter_bounds: Default::default(),
            expanded: std::collections::HashSet::new(),
            broadcast: None,
            broadcast_epoch: 0,
            seen_seq: None,
            save_fn: Arc::new(|toggles| {
                toggles.persist().map_err(|error| error.to_string())
            }),
        }
    }

    /// The cursor, broadcast and expanded rows belong to one team.
    pub(super) fn reset_for_team_switch(&mut self) {
        self.broadcast = None;
        self.seen_seq = None;
        self.expanded.clear();
        self.filter_open = false;
    }
}

/// Narrow headers collapse the capsule to a clickable dot.
pub(super) fn capsule_is_compact(available: gpui::Pixels) -> bool {
    available < gpui::px(CAPSULE_COMPACT_BELOW_PX)
}

/// Reminder toggles gate only the capsule; unknown categories stay silent.
pub(super) fn reminders_allow(
    toggles: &pebrel_settings::ActivityReminderToggles,
    category: Option<ActivityCategory>,
) -> bool {
    match category {
        Some(ActivityCategory::Alert) => toggles.alert,
        Some(ActivityCategory::Cache) => toggles.cache,
        Some(ActivityCategory::ResetCompact) => toggles.reset_compact,
        Some(ActivityCategory::Keepalive) => toggles.keepalive,
        Some(ActivityCategory::Agent) => toggles.agent,
        None => false,
    }
}

/// Unresolved blocking events the capsule must keep warning about. Unchecked
/// categories stay visible in the timeline but never drive this state.
pub(super) fn active_alert_events<'a>(
    events: &'a [ActivityEvent],
    toggles: &pebrel_settings::ActivityReminderToggles,
) -> Vec<&'a ActivityEvent> {
    events
        .iter()
        .filter(|event| event.active && reminders_allow(toggles, event.category()))
        .collect()
}

/// The newest checked-category event the user has not seen yet, plus the
/// largest seq on the page (unchecked events still advance the cursor so a
/// late toggle does not replay old history).
pub(super) fn broadcast_candidate<'a>(
    events: &'a [ActivityEvent],
    toggles: &pebrel_settings::ActivityReminderToggles,
    seen: Option<u64>,
) -> (Option<&'a ActivityEvent>, Option<u64>) {
    let max_seq = events.iter().map(|event| event.seq).max();
    let seen = seen.unwrap_or(0);
    let candidate = events
        .iter()
        .find(|event| event.seq > seen && reminders_allow(toggles, event.category()));
    (candidate, max_seq)
}

/// A poll whose project snapshot failed still arrives as `Ok` with
/// `project_snapshot_unavailable` and an empty activity page. For the same
/// team, keep the last successful page and blocking count so unresolved
/// alerts keep warning; for a team switch, zero the old team's page so it
/// cannot leak into the new one. Successful pages pass through untouched.
///
/// The all-teams aggregate page is owned by the independent
/// `GET /api/activity` read, which succeeds even when the team snapshot
/// fails, so it always passes through untouched — including an empty page
/// clearing stale entries.
pub(super) fn merge_degraded_snapshot(
    snapshot: &mut TeamsSnapshot,
    previous: &TeamsSnapshot,
) {
    if !snapshot.project_snapshot_unavailable {
        return;
    }
    let same_team = snapshot.project.as_ref().map(|project| project.id.clone())
        == previous.project.as_ref().map(|project| project.id.clone());
    if same_team {
        snapshot.activity_events = previous.activity_events.clone();
        snapshot.active_alerts = previous.active_alerts;
    } else {
        snapshot.activity_events = Vec::new();
        snapshot.active_alerts = 0;
    }
}

/// The page the drawer timeline shows for one scope.
pub(super) fn timeline_events<'a>(
    data: &'a TeamsSnapshot,
    scope: ActivityScope,
) -> &'a [ActivityEvent] {
    match scope {
        ActivityScope::Current => &data.activity_events,
        ActivityScope::All => &data.all_activity_events,
    }
}

/// `{"idle_ms":4200,"prev_ctx":51000,"curr_ctx":98000}` → one compact line for
/// the expanded row; nulls and empty lists are skipped.
pub(super) fn detail_text(detail: &serde_json::Map<String, serde_json::Value>) -> String {
    const MAX_CHARS: usize = 240;
    let mut text = String::new();
    for (key, value) in detail {
        let rendered = match value {
            serde_json::Value::Null => continue,
            serde_json::Value::String(raw) => Some(raw.clone()),
            serde_json::Value::Bool(raw) => Some(raw.to_string()),
            serde_json::Value::Number(raw) => Some(raw.to_string()),
            serde_json::Value::Array(items) if !items.is_empty() => Some(
                items
                    .iter()
                    .map(|item| match item {
                        serde_json::Value::String(raw) => raw.clone(),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            serde_json::Value::Array(_) => continue,
            serde_json::Value::Object(_) => Some(value.to_string()),
        };
        let Some(rendered) = rendered else { continue };
        if !text.is_empty() {
            text.push_str(" · ");
        }
        text.push_str(key);
        text.push('=');
        text.push_str(&rendered);
        if text.chars().count() >= MAX_CHARS {
            break;
        }
    }
    if text.chars().count() > MAX_CHARS {
        text = text.chars().take(MAX_CHARS).collect::<String>();
        text.push('…');
    }
    text
}

/// Full label for the reminder toggles popover.
pub(super) fn category_message(category: ActivityCategory) -> Message {
    match category {
        ActivityCategory::Alert => Message::WorkspaceTeamsActivityCategoryAlert,
        ActivityCategory::Cache => Message::WorkspaceTeamsActivityCategoryCache,
        ActivityCategory::ResetCompact => Message::WorkspaceTeamsActivityCategoryResetCompact,
        ActivityCategory::Keepalive => Message::WorkspaceTeamsActivityCategoryKeepalive,
        ActivityCategory::Agent => Message::WorkspaceTeamsActivityCategoryAgent,
    }
}

/// Compact badge label for a timeline row.
pub(super) fn category_badge_message(category: Option<ActivityCategory>) -> Message {
    match category {
        Some(ActivityCategory::Alert) => Message::WorkspaceTeamsActivityBadgeAlert,
        Some(ActivityCategory::Cache) => Message::WorkspaceTeamsActivityBadgeCache,
        Some(ActivityCategory::ResetCompact) => Message::WorkspaceTeamsActivityBadgeResetCompact,
        Some(ActivityCategory::Keepalive) => Message::WorkspaceTeamsActivityBadgeKeepalive,
        Some(ActivityCategory::Agent) => Message::WorkspaceTeamsActivityBadgeAgent,
        None => Message::WorkspaceTeamsActivityBadgeOther,
    }
}

pub(super) fn category_color(
    theme: &gpui_component::Theme,
    category: Option<ActivityCategory>,
) -> gpui::Hsla {
    match category {
        Some(ActivityCategory::Alert) => theme.warning,
        Some(ActivityCategory::Cache) => theme.primary,
        Some(ActivityCategory::ResetCompact) => theme.secondary_foreground,
        Some(ActivityCategory::Keepalive) => theme.success,
        Some(ActivityCategory::Agent) => theme.info,
        None => theme.muted_foreground,
    }
}

impl TeamsPanel {
    /// Advance the journal cursor on every snapshot and refresh the gentle
    /// broadcast when a new checked-category event arrives.
    pub(super) fn observe_activity(&mut self, cx: &mut Context<Self>) {
        if self.data.project_snapshot_unavailable {
            // Degraded poll: no fresh journal read happened, so the cursor
            // stays untouched (a first-open failure must not baseline early).
            return;
        }
        let toggles = self.activity.reminders;
        let (candidate, max_seq) =
            broadcast_candidate(&self.data.activity_events, &toggles, self.activity.seen_seq);
        let Some(seen) = self.activity.seen_seq else {
            // First successful read baselines quietly. An empty journal starts
            // at seq 0 so the team's very first event still broadcasts; a page
            // that already holds history stays history. Failed reads never
            // touch the cursor, so the next successful page baselines.
            self.activity.seen_seq = Some(max_seq.unwrap_or(0));
            return;
        };
        let Some(max_seq) = max_seq else { return };
        if max_seq <= seen {
            return;
        }
        self.activity.seen_seq = Some(max_seq);
        let Some(event) = candidate else { return };
        self.activity.broadcast_epoch = self.activity.broadcast_epoch.wrapping_add(1);
        let epoch = self.activity.broadcast_epoch;
        self.activity.broadcast = Some(ActivityBroadcast {
            summary: event.summary.clone(),
            category: event.category(),
        });
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BROADCAST_DISMISS_AFTER).await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                if panel.activity.broadcast_epoch == epoch {
                    panel.activity.broadcast = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Whether this poll should also read the aggregate all-teams page.
    pub(super) fn activity_drawer_all_open(&self) -> bool {
        self.chat_detail.top() == Some(&chat_details::ChatDetailView::Activity)
            && self.activity.scope == ActivityScope::All
    }

    fn set_activity_scope(&mut self, scope: ActivityScope, cx: &mut Context<Self>) {
        if self.activity.scope == scope {
            return;
        }
        self.activity.scope = scope;
        if scope == ActivityScope::All
            && self.data.all_activity_events.is_empty()
            && !self.loading
        {
            // Immediate refetch so the scope flip does not wait one poll.
            self.start_fetch(cx);
        }
        cx.notify();
    }

    fn toggle_activity_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activity.filter_open = !self.activity.filter_open;
        if self.activity.filter_open {
            self.activity.filter_focus.focus(window, cx);
        } else {
            self.detail_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn close_activity_filter(&mut self, cx: &mut Context<Self>) {
        if self.activity.filter_open {
            self.activity.filter_open = false;
            cx.notify();
        }
    }

    fn toggle_activity_row(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.activity.expanded.remove(key) {
            self.activity.expanded.insert(key.to_owned());
        }
        cx.notify();
    }

    pub(super) fn set_activity_reminders(
        &mut self,
        category: ActivityCategory,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        match category {
            ActivityCategory::Alert => self.activity.reminders.alert = enabled,
            ActivityCategory::Cache => self.activity.reminders.cache = enabled,
            ActivityCategory::ResetCompact => self.activity.reminders.reset_compact = enabled,
            ActivityCategory::Keepalive => self.activity.reminders.keepalive = enabled,
            ActivityCategory::Agent => self.activity.reminders.agent = enabled,
        }
        // A toggle applies to the capsule immediately: retiring the category of
        // an in-flight broadcast drops that line now instead of letting it ride
        // out the dismiss timer. The event stays on the timeline either way.
        let stale = self
            .activity
            .broadcast
            .as_ref()
            .is_some_and(|broadcast| !reminders_allow(&self.activity.reminders, broadcast.category));
        if stale {
            self.activity.broadcast = None;
            // Retire the pending dismiss timer with the old epoch.
            self.activity.broadcast_epoch = self.activity.broadcast_epoch.wrapping_add(1);
        }
        if let Err(error) = (self.activity.save_fn)(&self.activity.reminders) {
            self.feedback_error(
                FeedbackSource::Notice,
                format!("提醒开关保存失败：{error}"),
            );
        }
        cx.notify();
    }

    /// The single-line capsule beside the top-bar 「详情」 trigger. Warning
    /// (unresolved checked alerts, backend-counted so blocked events that
    /// scrolled off the recent page still warn) beats the gentle broadcast
    /// beats quiet. Narrow headers hide the line but keep the full tooltip.
    pub(super) fn render_activity_capsule(
        &self,
        available: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let language = crate::gpui_shell::config::ui_language(cx);
        let warning = active_warning(
            &self.data.activity_events,
            &self.activity.reminders,
            self.data.active_alerts,
        );
        let broadcast = self.activity.broadcast.clone();
        let compact = capsule_is_compact(available);
        let (line, tip) =
            capsule_texts(language, warning.as_ref(), broadcast.as_ref(), compact);
        let (dot, wash) = if warning.is_some() {
            (theme.warning, theme.warning.opacity(0.14))
        } else if broadcast.is_some() {
            (theme.primary, theme.primary.opacity(0.12))
        } else {
            (theme.muted_foreground, gpui::transparent_black())
        };
        let open_tip = tip.clone();
        h_flex()
            .id("teams-activity-capsule")
            .debug_selector(|| "teams-activity-capsule".into())
            .flex_shrink_0()
            .h(px(24.0))
            .px(if compact { px(6.0) } else { px(8.0) })
            .gap_1()
            .items_center()
            .justify_center()
            .rounded(px(12.0))
            .cursor_pointer()
            .min_w_0()
            .when(wash.a > 0.0, |capsule| capsule.bg(wash))
            .aria_label(tip.clone())
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(open_tip.clone()).build(window, cx)
            })
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.open_chat_detail(chat_details::ChatDetailView::Activity, window, cx);
            }))
            .child(
                div()
                    .id("teams-activity-dot")
                    .size(px(7.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(dot),
            )
            .when(!compact && !line.is_empty(), |capsule| {
                capsule.child(
                    div()
                        .max_w(px(220.0))
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.secondary_foreground)
                        .child(line),
                )
            })
            .into_any_element()
    }

    /// Drawer body for `ChatDetailView::Activity`: scope chips, reminder
    /// popover trigger and the compact event rows.
    pub(super) fn render_activity_timeline(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let language = crate::gpui_shell::config::ui_language(cx);
        let font = theme.font_size;
        let meta_size = font * (12. / 14.);
        let meta_line = font * (16. / 14.);
        let current = self.activity.scope == ActivityScope::Current;
        let filter_open = self.activity.filter_open;
        let scope_chips = h_flex()
            .min_w_0()
            .gap_1()
            .child(
                selectors::selectable_chip("teams-activity-scope-current", current)
                    .debug_selector(|| "teams-activity-scope-current".into())
                    .label(language.text(Message::WorkspaceTeamsActivityScopeCurrent))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.set_activity_scope(ActivityScope::Current, cx);
                    })),
            )
            .child(
                selectors::selectable_chip("teams-activity-scope-all", !current)
                    .debug_selector(|| "teams-activity-scope-all".into())
                    .label(language.text(Message::WorkspaceTeamsActivityScopeAll))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.set_activity_scope(ActivityScope::All, cx);
                    })),
            );
        let filter_label = language.text(Message::WorkspaceTeamsActivityReminders);
        let filter_trigger = Button::new("teams-activity-filter")
            .xsmall()
            .ghost()
            .icon(IconName::Settings)
            .aria_label(filter_label)
            .tooltip(filter_label)
            .debug_selector(|| "teams-activity-filter".into())
            .when(filter_open, |button| button.primary())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.toggle_activity_filter(window, cx);
            }));
        let bounds_sink = self.activity.filter_bounds.clone();
        let trigger = h_flex()
            .relative()
            .flex_shrink_0()
            .child(filter_trigger)
            .child(
                gpui::canvas(move |bounds, _, _| bounds_sink.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            );
        let bar = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(scope_chips)
            .child(div().flex_1())
            .child(trigger);
        let filter_popover =
            filter_open.then(|| self.render_activity_filter_popover(cx));
        // Rows clone out of the snapshot so row rendering can borrow the panel.
        let events = timeline_events(&self.data, self.activity.scope).to_vec();
        let mut list = v_flex()
            .w_full()
            .min_w_0()
            .gap_0p5()
            .child(bar)
            .children(filter_popover);
        if events.is_empty() {
            let hint = match self.activity.scope {
                ActivityScope::Current => {
                    language.text(Message::WorkspaceTeamsActivityEmpty).to_owned()
                },
                ActivityScope::All if self.loading => {
                    language.text(Message::WorkspaceTeamsActivityAllLoading).to_owned()
                },
                ActivityScope::All => {
                    language.text(Message::WorkspaceTeamsActivityAllEmpty).to_owned()
                },
            };
            return list
                .child(
                    div()
                        .id("teams-activity-empty")
                        .debug_selector(|| "teams-activity-empty".into())
                        .pt_2()
                        .text_size(meta_size)
                        .line_height(meta_line)
                        .text_color(theme.muted_foreground)
                        .child(hint),
                )
                .into_any_element();
        }
        for event in events.iter().take(ACTIVITY_PAGE_LIMIT as usize) {
            list = list.child(self.render_activity_row(event, meta_size, meta_line, cx));
        }
        list.into_any_element()
    }

    fn render_activity_row(
        &self,
        event: &ActivityEvent,
        meta_size: gpui::Pixels,
        meta_line: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let key = event.row_key();
        let expanded = self.activity.expanded.contains(&key);
        let category = event.category();
        let dot_color = if event.active {
            theme.warning
        } else {
            category_color(&theme, category)
        };
        let time = short_time(&event.ts);
        let member = event
            .member_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(|id| {
                self.data
                    .members
                    .iter()
                    .find(|member| member.id == id)
                    .map(|member| format::member_name(member).to_owned())
                    .unwrap_or_else(|| id.to_owned())
            });
        // The all-teams view names the source team; the current-team view
        // omits it because every row belongs to the bound team.
        let team = match self.activity.scope {
            ActivityScope::Current => None,
            ActivityScope::All => Some(
                self.data
                    .all_projects
                    .iter()
                    .find(|project| project.id == event.project_id)
                    .map(|project| project.name.clone())
                    .unwrap_or_else(|| event.project_id.clone()),
            ),
        };
        let detail = detail_text(&event.detail);
        let tip = if detail.is_empty() {
            event.summary.clone()
        } else {
            format!("{}\n{}", event.summary, detail)
        };
        let is_active = event.active;
        let badge = language_pick_badge(cx, category);
        let badge_color = category_color(&theme, category);
        let summary = event.summary.clone();
        let show_detail = expanded && !detail.is_empty();
        let selector = format!("teams-activity-row-{}", key);
        let row_selector = selector.clone();
        let key_for_click = key.clone();
        div()
            .id(SharedString::from(selector))
            .debug_selector(move || row_selector.clone())
            .w_full()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .cursor_pointer()
            .hover(|row| row.bg(theme.secondary))
            .when(is_active && expanded, |row| row.bg(theme.warning.opacity(0.10)))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .on_click(cx.listener(move |panel, _, _, cx| {
                panel.toggle_activity_row(&key_for_click, cx);
            }))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .size(px(7.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .when(is_active, |dot| dot.border_1().border_color(theme.warning))
                            .bg(dot_color),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(meta_size)
                            .line_height(meta_line)
                            .text_color(theme.muted_foreground)
                            .child(time),
                    )
                    .children(team.map(|team| {
                        div()
                            .flex_shrink_0()
                            .max_w(px(96.0))
                            .truncate()
                            .text_size(meta_size)
                            .line_height(meta_line)
                            .text_color(theme.muted_foreground)
                            .child(team)
                    }))
                    .children(member.map(|member| {
                        div()
                            .flex_shrink_0()
                            .max_w(px(96.0))
                            .truncate()
                            .text_size(meta_size)
                            .line_height(meta_line)
                            .text_color(theme.secondary_foreground)
                            .child(member)
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .rounded_full()
                            .border_1()
                            .border_color(badge_color.opacity(0.5))
                            .text_size(meta_size)
                            .line_height(meta_line)
                            .text_color(badge_color)
                            .child(badge),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(meta_size)
                            .line_height(meta_line)
                            .child(summary),
                    ),
            )
            .when(show_detail, |row| {
                row.child(
                    div()
                        .id(SharedString::from(format!("teams-activity-detail-{}", key)))
                        .debug_selector(|| "teams-activity-detail".into())
                        .pl(px(20.0))
                        .pb_1()
                        .min_w_0()
                        .text_size(meta_size)
                        .line_height(meta_line)
                        .text_color(theme.muted_foreground)
                        .child(detail),
                )
            })
            .into_any_element()
    }

    /// The reminder-toggles popover. Interactive popovers stay 100% opaque
    /// (`theme.popover`, `a == 1.0`); the toggles never touch the timeline.
    fn render_activity_filter_popover(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let language = crate::gpui_shell::config::ui_language(cx);
        let font = theme.font_size;
        let meta_size = font * (12. / 14.);
        let meta_line = font * (16. / 14.);
        let focus = self.activity.filter_focus.clone();
        let out_bounds = self.activity.filter_bounds.clone();
        let toggles = self.activity.reminders;
        let panel = cx.entity().downgrade();
        let rows = ActivityCategory::ALL
            .into_iter()
            .map(|category| {
                let enabled = reminders_allow(&toggles, Some(category));
                let label = language.text(category_message(category)).to_owned();
                let aria = label.clone();
                let dot = category_color(&theme, Some(category));
                let row_panel = panel.clone();
                h_flex()
                    .id(SharedString::from(format!(
                        "teams-activity-toggle-{}",
                        category.as_str()
                    )))
                    .debug_selector(move || format!("teams-activity-toggle-{}", category.as_str()))
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_0p5()
                    .child(
                        h_flex()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(div().size(px(6.0)).rounded_full().flex_shrink_0().bg(dot))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(meta_size)
                                    .line_height(meta_line)
                                    .child(label),
                            ),
                    )
                    .child(
                        crate::gpui_shell::widgets::NebulaSwitch::new(category.as_str())
                            .small()
                            .aria_label(aria)
                            .checked(enabled)
                            .on_click(move |enabled, _, cx| {
                                if let Some(panel) = row_panel.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.set_activity_reminders(category, *enabled, cx);
                                    });
                                }
                            }),
                    )
            })
            .collect::<Vec<_>>();
        let hint = language.text(Message::WorkspaceTeamsActivityRemindersHint).to_owned();
        v_flex()
            .id("teams-activity-filter-popover")
            .debug_selector(|| "teams-activity-filter-popover".into())
            .track_focus(&focus)
            .tab_index(0)
            .key_context("TeamsActivityFilter")
            .absolute()
            .top(px(30.0))
            .right_0()
            .w(px(248.0))
            .occlude()
            .p_2()
            .gap_1()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .shadow_lg()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |panel, event: &gpui::MouseDownEvent, _, cx| {
                if out_bounds.get().contains(&event.position) {
                    return;
                }
                panel.close_activity_filter(cx);
            }))
            // Esc layering: the drawer binds `escape` to `BackChatDetail` via
            // its key context, and bindings match before key listeners. While
            // the reminder popover holds focus, capture its back action so Esc
            // closes only the popover (never the drawer, never a PTY Esc).
            .capture_action(cx.listener(|panel, _: &BackChatDetail, window, cx| {
                cx.stop_propagation();
                panel.activity.filter_open = false;
                panel.detail_focus.focus(window, cx);
                cx.notify();
            }))
            .child(
                div()
                    .text_size(meta_size)
                    .line_height(meta_line)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(language.text(Message::WorkspaceTeamsActivityReminders).to_owned()),
            )
            .child(
                div()
                    .text_size(meta_size)
                    .line_height(meta_line)
                    .text_color(theme.muted_foreground)
                    .child(hint),
            )
            .children(rows)
            .into_any_element()
    }
}

/// Badge labels need the active language at render time.
fn language_pick_badge(
    cx: &Context<'_, TeamsPanel>,
    category: Option<ActivityCategory>,
) -> &'static str {
    crate::gpui_shell::config::ui_language(cx).text(category_badge_message(category))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, category: &str, active: bool) -> ActivityEvent {
        ActivityEvent {
            id: format!("e{seq}"),
            seq,
            ts: format!("2026-12-24T1{}:00:00Z", seq % 10),
            project_id: "proj".into(),
            member_id: Some("dev".into()),
            category: category.into(),
            kind: "kind".into(),
            severity: if active { "warning" } else { "info" }.into(),
            active,
            summary: format!("s{seq}"),
            detail: Default::default(),
        }
    }

    fn toggles(
        alert: bool,
        cache: bool,
        reset_compact: bool,
        keepalive: bool,
        agent: bool,
    ) -> pebrel_settings::ActivityReminderToggles {
        pebrel_settings::ActivityReminderToggles { alert, cache, reset_compact, keepalive, agent }
    }

    #[test]
    fn compact_threshold_collapses_the_capsule_on_narrow_headers() {
        assert!(capsule_is_compact(gpui::px(400.0)));
        assert!(capsule_is_compact(gpui::px(559.0)));
        assert!(!capsule_is_compact(gpui::px(560.0)));
        assert!(!capsule_is_compact(gpui::px(900.0)));
    }

    #[test]
    fn category_filter_gates_capsule_but_keeps_timeline_rows() {
        let toggles = toggles(true, false, false, false, false);
        let events = [
            event(3, "cache", false),
            event(2, "reset_compact", false),
            event(1, "alert", true),
        ];
        // Unchecked categories stay in the timeline page untouched.
        assert_eq!(events.len(), 3);
        // …but only the checked alert drives broadcast and warning.
        let (candidate, max_seq) = broadcast_candidate(&events, &toggles, Some(0));
        assert_eq!(max_seq, Some(3));
        assert_eq!(candidate.map(|event| event.seq), Some(1));
        assert_eq!(active_alert_events(&events, &toggles).len(), 1);
        // An unknown future category never drives the capsule either.
        let unknown = [event(9, "quantum", true)];
        assert!(active_alert_events(&unknown, &toggles).is_empty());
        let (candidate, _) = broadcast_candidate(&unknown, &toggles, Some(0));
        assert!(candidate.is_none());
    }

    #[test]
    fn broadcast_cursor_advances_past_unchecked_events() {
        let toggles = toggles(true, false, false, false, false);
        let events = [event(5, "alert", false), event(4, "cache", false), event(3, "agent", false)];
        // After seeing the page only strictly newer events broadcast; the
        // unchanged page fires nothing even though a checked category exists.
        let (candidate, max_seq) = broadcast_candidate(&events, &toggles, Some(5));
        assert_eq!(max_seq, Some(5));
        assert!(candidate.is_none());
        // A newer unchecked event advances the cursor without broadcasting.
        let with_cache = [
            event(7, "cache", false),
            event(5, "alert", false),
            event(4, "cache", false),
            event(3, "agent", false),
        ];
        let (candidate, max_seq) = broadcast_candidate(&with_cache, &toggles, Some(5));
        assert_eq!(max_seq, Some(7));
        assert!(candidate.is_none());
        // A newer checked event broadcasts.
        let with_alert = [event(8, "alert", false), event(7, "cache", false)];
        let (candidate, _) = broadcast_candidate(&with_alert, &toggles, Some(7));
        assert_eq!(candidate.map(|event| event.seq), Some(8));
    }

    #[test]
    fn warning_persists_until_the_blocking_event_resolves() {
        let toggles = pebrel_settings::ActivityReminderToggles::default();
        let blocked = [event(1, "alert", true)];
        assert_eq!(active_alert_events(&blocked, &toggles).len(), 1);
        let resolved = [event(2, "agent", false), event(1, "alert", false)];
        assert!(active_alert_events(&resolved, &toggles).is_empty());
        // A newer unrelated event does not clear an older unresolved one.
        let mixed = [event(2, "agent", false), event(1, "alert", true)];
        assert_eq!(active_alert_events(&mixed, &toggles).len(), 1);
    }

    #[test]
    fn active_warning_uses_the_backend_counter_beyond_the_recent_page() {
        let all_on = toggles(true, true, true, true, true);
        let quiet_page = [event(5, "agent", false), event(4, "cache", false)];
        // Both blocking alerts already scrolled out of the recent page: the
        // backend counter keeps the warning alive with no visible summary.
        let warning = active_warning(&quiet_page, &all_on, 2).expect("warning");
        assert_eq!(warning.count, 2);
        assert_eq!(warning.summary, None);
        // A visible active alert keeps its summary alongside the count.
        let with_visible = [event(6, "alert", true), event(5, "agent", false)];
        let warning = active_warning(&with_visible, &all_on, 2).expect("warning");
        assert_eq!(warning.count, 2);
        assert_eq!(warning.summary.as_deref(), Some("s6"));
        // Resolution clears the warning.
        assert!(active_warning(&quiet_page, &all_on, 0).is_none());
        // Disabling the alert toggle drops even backend-counted alerts.
        let alert_off = toggles(false, true, true, true, true);
        assert!(active_warning(&quiet_page, &alert_off, 3).is_none());
        // …but checked non-alert actives still warn on their own.
        let cache_active = [event(7, "cache", true)];
        let warning = active_warning(&cache_active, &alert_off, 3).expect("warning");
        assert_eq!(warning.count, 1);
        assert_eq!(warning.summary.as_deref(), Some("s7"));
        // Visible checked actives never lower the backend count.
        let warning = active_warning(&with_visible, &all_on, 5).expect("warning");
        assert_eq!(warning.count, 5);
    }

    #[test]
    fn capsule_texts_keep_summaries_on_narrow_icons() {
        let language = crate::i18n::UiLanguage::ZhCn;
        let warning = ActiveWarning { count: 2, summary: Some("m1 等待权限审批".into()) };
        // Narrow warning icon: tooltip and aria keep count and summary.
        let (line, tip) = capsule_texts(language, Some(&warning), None, true);
        assert!(line.is_empty());
        assert!(tip.contains('2'), "tip={tip}");
        assert!(tip.contains("m1 等待权限审批"), "tip={tip}");
        // No visible summary: count-only warning text.
        let warning = ActiveWarning { count: 3, summary: None };
        let (line, tip) = capsule_texts(language, Some(&warning), None, false);
        assert!(line.contains('3'));
        assert!(tip.contains("3 项阻塞待解除"), "tip={tip}");
        assert!(!tip.contains('·'));
        // Narrow broadcast icon: tooltip carries the broadcast summary.
        let broadcast = ActivityBroadcast {
            summary: "dev 触发卡顿恢复".into(),
            category: Some(ActivityCategory::Alert),
        };
        let (line, tip) = capsule_texts(language, None, Some(&broadcast), true);
        assert!(line.is_empty());
        assert_eq!(tip, "dev 触发卡顿恢复");
        // Quiet state keeps the generic hint.
        let (line, tip) = capsule_texts(language, None, None, true);
        assert!(line.is_empty());
        assert_eq!(tip, "团队动态与提醒");
    }

    #[test]
    fn detail_text_renders_scalars_and_skips_nulls() {
        let detail: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            r#"{"idle_ms":4200,"prev_ctx":51000,"curr_ctx":98000,"note":"warm","tags":["a","b"],"skip":null,"empty":[]}"#,
        )
        .unwrap();
        let text = detail_text(&detail);
        assert!(text.contains("idle_ms=4200"));
        assert!(text.contains("prev_ctx=51000"));
        assert!(text.contains("curr_ctx=98000"));
        assert!(text.contains("note=warm"));
        assert!(text.contains("tags=a, b"));
        assert!(!text.contains("skip"));
        assert!(!text.contains("empty"));
        assert_eq!(detail_text(&Default::default()), "");
    }

    #[test]
    fn degraded_polls_keep_the_last_page_only_for_the_same_team() {
        let mut healthy = TeamsSnapshot::default();
        healthy.project = Some(crate::teams::ProjectSummary {
            id: "proj".into(),
            root: "/work/proj".into(),
            ..Default::default()
        });
        healthy.activity_events = vec![event(3, "alert", true), event(2, "agent", false)];
        healthy.active_alerts = 1;
        healthy.all_activity_events = vec![event(9, "cache", false)];

        // Same team: the degraded poll inherits the last successful page.
        let mut degraded = TeamsSnapshot::default();
        degraded.project = Some(crate::teams::ProjectSummary {
            id: "proj".into(),
            root: "/work/proj".into(),
            ..Default::default()
        });
        degraded.project_snapshot_unavailable = true;
        // A fresh aggregate page rode the same degraded poll (the independent
        // `GET /api/activity` read succeeded while the snapshot failed).
        degraded.all_activity_events = vec![event(8, "cache", false)];
        merge_degraded_snapshot(&mut degraded, &healthy);
        assert_eq!(degraded.activity_events.len(), 2);
        assert_eq!(degraded.active_alerts, 1);
        // The fresh aggregate page passes through; the stale one is not
        // inherited over it.
        assert_eq!(degraded.all_activity_events.len(), 1);
        assert_eq!(degraded.all_activity_events[0].id, "e8");

        // Team switch: the old per-team journal never leaks into the new
        // team, and the fresh aggregate page survives the switch.
        let mut degraded = TeamsSnapshot::default();
        degraded.project = Some(crate::teams::ProjectSummary {
            id: "beta".into(),
            root: "/work/beta".into(),
            ..Default::default()
        });
        degraded.project_snapshot_unavailable = true;
        degraded.all_activity_events = vec![event(8, "cache", false)];
        merge_degraded_snapshot(&mut degraded, &healthy);
        assert!(degraded.activity_events.is_empty());
        assert_eq!(degraded.active_alerts, 0);
        assert_eq!(degraded.all_activity_events.len(), 1);

        // A successful but empty aggregate read clears stale entries.
        let mut degraded = TeamsSnapshot::default();
        degraded.project = Some(crate::teams::ProjectSummary {
            id: "proj".into(),
            root: "/work/proj".into(),
            ..Default::default()
        });
        degraded.project_snapshot_unavailable = true;
        merge_degraded_snapshot(&mut degraded, &healthy);
        assert!(degraded.all_activity_events.is_empty());

        // Healthy polls pass through untouched.
        let mut ok = TeamsSnapshot::default();
        ok.project_snapshot_unavailable = false;
        ok.active_alerts = 7;
        merge_degraded_snapshot(&mut ok, &healthy);
        assert_eq!(ok.active_alerts, 7);
        assert!(ok.activity_events.is_empty());
    }

    #[test]
    fn scope_selects_the_matching_page() {
        let mut data = TeamsSnapshot::default();
        data.activity_events = vec![event(1, "alert", false)];
        data.all_activity_events = vec![event(2, "cache", false), event(1, "alert", false)];
        assert_eq!(timeline_events(&data, ActivityScope::Current).len(), 1);
        assert_eq!(timeline_events(&data, ActivityScope::All).len(), 2);
    }

    #[test]
    fn row_keys_fall_back_to_seq_without_an_id() {
        let mut unnamed = event(8, "cache", false);
        unnamed.id = String::new();
        assert_eq!(unnamed.row_key(), "seq:8");
        assert_eq!(event(8, "cache", false).row_key(), "e8");
        // All five categories stay parseable and badge-mapped.
        for category in ActivityCategory::ALL {
            assert_eq!(ActivityCategory::parse(category.as_str()), Some(category));
        }
    }
}
