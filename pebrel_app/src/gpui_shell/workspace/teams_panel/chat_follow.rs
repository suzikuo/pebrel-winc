//! Team following and per-(team, channel) draft memory for the group chat.
//!
//! Removing a team switch must not drop an unsent draft: drafts live keyed by
//! team and channel and are restored when switching back. While a draft is
//! present the panel defers automatic following of the terminal's project and
//! lists the projects that can be switched to instead.

use super::route::PANE_SNAPSHOT_TTL;
use super::*;

impl TeamsPanel {
    /// Workspace context for start requests (focused pane and tab group).
    pub(in crate::gpui_shell::workspace) fn set_context(
        &mut self,
        pane_id: Option<i64>,
        pane_instance: Option<gpui::EntityId>,
        group: Option<String>,
    ) {
        let pane_changed = (self.active_pane_id, self.active_pane_instance) != (pane_id, pane_instance);
        if pane_changed {
            self.pane_owner_snapshot = None;
        }
        if pane_changed || self.active_group != group {
            self.resolve_pending = true;
        }
        self.group_changed |= self.active_group != group;
        self.active_pane_id = pane_id;
        self.active_pane_instance = pane_instance;
        self.active_group = group;
    }

    /// Explicit selection intent sent to the fetch layer: a manual pin or a
    /// draft-deferred team. Auto-follow sends `None` so polls re-evaluate
    /// evidence instead of treating the previous project id as intent.
    pub(super) fn explicit_project_id(&self) -> Option<String> {
        if self.wide_chat || self.project_pinned || self.follow_deferred {
            self.selected_project.clone()
        } else {
            None
        }
    }

    /// Keep the explicit selection intent when its project vanished, otherwise
    /// mirror the routed project. Returns whether visible state changed.
    pub(super) fn apply_selection_state(&mut self) -> bool {
        let mut changed = false;
        if let Some(missing) = self.data.missing_project.clone() {
            if self.selected_project.as_deref() != Some(missing.as_str()) {
                self.selected_project = Some(missing);
                changed = true;
            }
            return changed;
        }
        let selected = self.data.project.as_ref().map(|project| project.id.clone());
        if self.selected_project != selected {
            self.selected_project = selected;
            changed = true;
        }
        if self.selected_project.is_none() {
            if self.project_pinned {
                self.project_pinned = false;
                changed = true;
            }
            if self.project_picker_open {
                self.project_picker_open = false;
                changed = true;
            }
        }
        changed
    }

    /// Only an observed registry binding can start or renew the snapshot.
    /// Legacy responses may retain a snapshot for the same pane instance.
    pub(super) fn remember_pane_owner(&mut self, snapshot: &TeamsSnapshot) {
        let (Some(pane_id), Some(pane_instance)) =
            (self.active_pane_id.filter(|pane| *pane > 0), self.active_pane_instance)
        else {
            return;
        };
        let owner = super::route::unique_pane_owner(&snapshot.all_projects, pane_id);
        let Some(project) = &snapshot.project else {
            self.pane_owner_snapshot = None;
            return;
        };
        if owner == super::route::PaneBinding::Unique(project.id.as_str()) {
            self.pane_owner_snapshot = Some(PaneOwnerSnapshot {
                project_id: project.id.clone(),
                pane_id,
                pane_instance,
                captured_at: std::time::Instant::now(),
            });
        } else if owner != super::route::PaneBinding::None || project.member_bindings.is_some()
            || self.pane_owner_snapshot.as_ref().is_some_and(|previous| previous.project_id != project.id)
        {
            self.pane_owner_snapshot = None;
        }
    }

    pub(super) fn pane_owner_for_fetch(&self) -> Option<PaneOwnerSnapshot> {
        self.pane_owner_snapshot.as_ref()
            .filter(|snapshot| self.active_pane_instance == Some(snapshot.pane_instance)
                && snapshot.captured_at.elapsed() <= PANE_SNAPSHOT_TTL)
            .cloned()
    }

    /// Current composer text, whether or not an Input entity already exists.
    pub(super) fn current_draft_text(&self, cx: &Context<Self>) -> String {
        self.pending_draft_restore.clone().or_else(|| {
            self.chat_input.as_ref().map(|input| input.read(cx).value().to_string())
        })
            .unwrap_or_default()
    }

    pub(super) fn chat_input_has_text(&self, cx: &Context<Self>) -> bool {
        !self.current_draft_text(cx).trim().is_empty()
    }

    /// Save the unsent composer text under the current (team, channel) before
    /// the panel switches away from it.
    pub(super) fn stash_current_draft(&mut self, cx: &Context<Self>) {
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let thread_id = self.active_thread_id();
        let text = self.current_draft_text(cx);
        let key = (project_id, thread_id);
        if text.trim().is_empty() {
            self.drafts.remove(&key);
        } else {
            self.drafts.insert(key, text);
        }
    }

    pub(super) fn remember_channel(&mut self) {
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let thread_id = self.active_thread_id();
        self.last_channels.insert(project_id, thread_id);
    }

    /// Stash the leaving team's draft and last channel; call before replacing
    /// `self.data` with the new team's snapshot.
    pub(super) fn begin_team_switch(&mut self, cx: &Context<Self>) {
        self.stash_current_draft(cx);
        self.stash_channel_view();
        self.remember_channel();
    }

    /// Restore the last channel and its draft for the team now bound to the
    /// panel. Runs after a team snapshot (or explicit switch) is installed.
    pub(super) fn restore_team_channel_draft(&mut self, reset_input: bool, cx: &mut Context<Self>) {
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let saved = self.last_channels.get(&project_id).cloned().unwrap_or_default();
        let thread_id = if saved.is_empty() {
            "general".to_owned()
        } else if saved == "general"
            || self.data.threads.is_empty()
            || self.data.threads.iter().any(|thread| thread.id == saved)
        {
            // Threads may still be loading after an explicit switch; keep the
            // remembered channel until the snapshot can confirm or reject it.
            saved
        } else {
            "general".to_owned()
        };
        self.selected_thread_id = thread_id.clone();
        let text = self.drafts.get(&(project_id, thread_id)).cloned().unwrap_or_default();
        self.pending_draft_restore = Some(text);
        self.restore_channel_view(cx);
        if reset_input {
            self.reset_chat_input();
        }
    }

    /// After a team switch: restore the target team's channel and draft, or
    /// reset the composer when no team is bound anymore.
    pub(super) fn finish_team_switch(&mut self, has_team: bool, cx: &mut Context<Self>) {
        if has_team {
            self.restore_team_channel_draft(true, cx);
        } else {
            self.reset_chat_input();
            self.selected_thread_id = "general".to_owned();
        }
    }

    /// Stop pinning the manual team and follow the terminal's project again.
    /// With an unsent draft the current team stays until the draft is sent or
    /// cleared, and the chat view lists the projects available to switch to.
    pub(super) fn resume_terminal_follow(&mut self, cx: &mut Context<Self>) {
        self.project_pinned = false;
        self.resolve_pending = true;
        self.matches.clear();
        self.data.hub_matches.clear();
        if self.chat_input_has_text(cx) && self.data.project.is_some() {
            self.follow_deferred = true;
            self.selected_project = self.data.project.as_ref().map(|project| project.id.clone());
        } else {
            self.follow_deferred = false;
            self.selected_project = None;
        }
        self.start_fetch(cx);
        cx.notify();
    }
    pub(super) fn enter_team_chat(&mut self) {
        self.segment = Segment::Messages;
        self.in_conversation = true;
        self.project_picker_open = false;
    }

    pub(super) fn switch_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        let project = self.data.all_projects.iter().find(|p| p.id == project_id);
        if project.is_none() && !self.matches.iter().any(|m| m.project_id == project_id) {
            return;
        }
        self.terminal_route = None;
        let running = self.wide_chat || project.is_some_and(|p| p.ephemeral || p.state == "running");
        if self.data.project.as_ref().is_some_and(|p| p.id == project_id) {
            self.project_picker_open = false;
            self.project_pinned = true;
            self.follow_deferred = false;
            self.selected_project = Some(project_id);
        } else {
            self.show_project(project_id, cx);
        }
        if running {
            self.enter_team_chat();
        } else {
            self.segment = Segment::Overview;
        }
        cx.notify();
    }

    pub(super) fn show_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        self.reset_for_project(project_id, cx);
        self.start_fetch(cx);
    }

    /// Reset per-project panel state without starting the network poll, so a
    /// targeted channel jump can install its pending destination first.
    pub(super) fn reset_for_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        self.project_picker_open = false;
        self.project_pinned = true;
        self.follow_deferred = false;
        self.begin_team_switch(cx);
        let all_projects = std::mem::take(&mut self.data.all_projects);
        self.data = TeamsSnapshot {
            project: all_projects.iter().find(|p| p.id == project_id).cloned(),
            all_projects,
            hub_matches: std::mem::take(&mut self.data.hub_matches),
            workspace_approvals: std::mem::take(&mut self.data.workspace_approvals),
            ..TeamsSnapshot::default()
        };
        self.selected_project = Some(project_id);
        self.reports.clear();
        self.reports_error = None;
        self.reports_loading = false;
        self.reports_task = None;
        self.expanded_job = None;
        self.in_conversation = false;
        self.chat_files.clear();
        self.local_preview = None;
        self.report_preview = None;
        self.preview_media = None;
        self.report_task = None;
        self.reply = None;
        self.agent_stream = None;
        self.chat_detail = Default::default();
        self.sidebar_member_detail = None;
        self.chat_anchor_rowid = None;
        self.chat_anchor_scroll_pending = false;
        self.pending_anchor_refetch = false;
        self.chat_read_retry_pending = false;
        self.chat_read_inflight = None;
        self.chat_read_tail = None;
        self.pending_reminder_jump = None;
        self.card_ui = Default::default();
        self.restore_team_channel_draft(true, cx);
        self.decide_dialog_error = None;
        self.offline_members_expanded = false;
        self.settings_feedback = None;
        self.report_run_toggled.clear();
        self.approvals_expanded = false;
        self.watchers_toggled = false;
        self.feedback = None;
        self.sync_chat_feed(cx);
    }

    /// Resolve a pending reminder jump after its project snapshot (including
    /// channel metadata such as `first_unread_rowid`) has arrived and after the
    /// project-switch reset in `apply` has run. Returns whether state changed.
    pub(super) fn resolve_pending_reminder_jump(&mut self) -> bool {
        let Some(jump) = self.pending_reminder_jump.clone() else { return false };
        if !self.data.project.as_ref().is_some_and(|project| project.id == jump.project_id) {
            return false;
        }
        let Some(thread) =
            self.data.threads.iter().find(|thread| thread.id == jump.thread_id).cloned()
        else {
            return false;
        };
        self.selected_thread_id = jump.thread_id.clone();
        self.in_conversation = true;
        self.segment = Segment::Messages;
        self.chat_detail = Default::default();
        self.sidebar_member_detail = None;
        self.agent_stream = None;
        self.pending_reminder_jump = None;
        self.chat_read_tail = None;
        self.chat_read_inflight = None;
        self.chat_read_retry_pending = false;
        let draft = self
            .drafts
            .get(&(jump.project_id.clone(), jump.thread_id.clone()))
            .cloned()
            .unwrap_or_default();
        self.pending_draft_restore = Some(draft);
        if let Some(rowid) = thread.first_unread_rowid.filter(|rowid| *rowid > 0) {
            self.chat_anchor_rowid = Some(rowid);
            self.chat_anchor_scroll_pending = true;
            self.pending_chat_bottom = false;
            self.chat_at_tail = false;
            self.pending_anchor_refetch = true;
        } else {
            self.chat_anchor_rowid = None;
            self.pending_chat_bottom = true;
        }
        true
    }

    /// Arm the top-of-page reveal once for a newly arrived anchored page, not
    /// on every poll while the user reads it.
    pub(super) fn arm_anchored_page(&mut self, previous_anchor: Option<u64>) -> bool {
        if self.chat_anchor_rowid.is_none()
            || self.data.thread_anchor_rowid != self.chat_anchor_rowid
            || previous_anchor == self.chat_anchor_rowid
            || self.data.active_thread_id.as_deref() != Some(self.selected_thread_id.as_str())
        {
            return false;
        }
        self.chat_anchor_scroll_pending = true;
        self.pending_chat_bottom = false;
        self.chat_at_tail = false;
        true
    }
}
