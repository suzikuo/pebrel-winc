//! Team following and per-(team, channel) draft memory for the group chat.
//!
//! Removing a team switch must not drop an unsent draft: drafts live keyed by
//! team and channel and are restored when switching back. While a draft is
//! present the panel defers automatic following of the terminal's project and
//! lists the projects that can be switched to instead.

use super::route::PANE_SNAPSHOT_TTL;
use super::*;

pub(super) type DraftKey = (String, String);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SavedDraft {
    pub(super) text: String,
    pub(super) files: Vec<String>,
    pub(super) reply: Option<(String, String)>,
    pub(super) joint_override: Option<MultiMentionDefault>,
}

impl SavedDraft {
    fn has_content(&self) -> bool {
        !self.text.trim().is_empty() || !self.files.is_empty() || self.reply.is_some()
    }
}

pub(super) const REVOKED_REPLY: &str = "原消息已撤回";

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

    pub(super) fn draft_key(&self) -> Option<DraftKey> {
        self.data.project.as_ref().map(|project| (project.id.clone(), self.active_thread_id()))
    }

    pub(super) fn draft_snapshot(&self, cx: &Context<Self>) -> SavedDraft {
        SavedDraft {
            text: self.current_draft_text(cx),
            files: self.chat_files.clone(),
            reply: self.reply.clone(),
            joint_override: self.draft_joint_override,
        }
    }

    pub(super) fn has_chat_draft(&self, cx: &Context<Self>) -> bool {
        !self.chat_files.is_empty() || self.reply.is_some() || !self.current_draft_text(cx).trim().is_empty()
    }

    pub(super) fn release_deferred_follow(&mut self, cx: &Context<Self>) -> bool {
        if self.follow_deferred && !self.project_pinned && !self.has_chat_draft(cx) {
            self.follow_deferred = false;
            self.selected_project = None;
            return true;
        }
        false
    }

    pub(super) fn stash_current_draft(&mut self, cx: &Context<Self>) {
        let Some(key) = self.draft_key() else { return };
        let draft = self.draft_snapshot(cx);
        if draft.has_content() {
            // An active draft keeps its hosted pastes inside the GC retention
            // window even when the user switches channels/teams for a while.
            if let Some(project) = &self.data.project {
                chat_files::touch_draft_attachments(Path::new(&project.root), &draft.files);
            }
            self.drafts.insert(key, draft);
        } else {
            self.drafts.remove(&key);
        }
    }

    pub(super) fn load_current_draft(&mut self) {
        // The draft becomes live in the composer, so it leaves the stashed map:
        // only drafts of other channels remain there as references.
        let draft = self
            .draft_key()
            .and_then(|key| self.drafts.remove(&key))
            .unwrap_or_default();
        if let Some(project) = &self.data.project {
            chat_files::touch_draft_attachments(Path::new(&project.root), &draft.files);
        }
        self.apply_draft(draft);
    }

    fn apply_draft(&mut self, draft: SavedDraft) {
        self.pending_draft_restore = Some(draft.text);
        self.chat_files = draft.files;
        self.reply = draft.reply;
        self.draft_joint_override = draft.joint_override;
        self.mention_index = 0;
        self.mention_dismissed = None;
        self.update_revoked_reply();
    }

    pub(super) fn acknowledge_draft_send(
        &mut self,
        key: &DraftKey,
        sent: &SavedDraft,
        cx: &Context<Self>,
    ) {
        if self.draft_key().as_ref() == Some(key) {
            if &self.draft_snapshot(cx) == sent {
                self.drafts.remove(key);
                self.apply_draft(SavedDraft::default());
            }
        } else if self.drafts.get(key) == Some(sent) {
            self.drafts.remove(key);
        }
    }

    pub(super) fn update_revoked_reply(&mut self) {
        let Some((id, _)) = self.reply.as_ref() else { return };
        let thread_id = self.active_thread_id();
        if self.messages(&thread_id).any(|message| &message.id == id && chat_undo::is_revoked(message))
            && let Some((_, summary)) = self.reply.as_mut()
        {
            *summary = REVOKED_REPLY.to_owned();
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
        self.stash_channel_view(cx);
        self.remember_channel();
    }

    /// Restore the last channel and its draft for the team now bound to the
    /// panel. Runs after a team snapshot (or explicit switch) is installed.
    fn restore_team_channel_draft(&mut self, destination: Option<String>, cx: &mut Context<Self>) {
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let saved = destination
            .or_else(|| self.last_channels.get(&project_id).cloned())
            .unwrap_or_default();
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
        self.selected_thread_id = thread_id;
        self.reset_chat_input();
        self.load_current_draft();
        self.restore_channel_view(cx);
    }

    /// After a team switch: restore the target team's channel and draft, or
    /// reset the composer when no team is bound anymore.
    pub(super) fn finish_team_switch(
        &mut self,
        has_team: bool,
        destination: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if has_team {
            self.restore_team_channel_draft(destination, cx);
        } else {
            self.reset_chat_input();
            self.selected_thread_id = "general".to_owned();
            self.load_current_draft();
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
        if self.has_chat_draft(cx) && self.data.project.is_some() {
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
        self.reset_for_project_channel(project_id, None, cx);
    }

    pub(super) fn reset_for_project_channel(
        &mut self,
        project_id: String,
        destination: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.discussion_sidebar.new_discussion_project = None;
        if self.wide_chat {
            self.discussion_sidebar.bind(&project_id);
        }
        self.project_picker_open = false;
        self.project_pinned = true;
        self.follow_deferred = false;
        self.begin_team_switch(cx);
        let all_projects = std::mem::take(&mut self.data.all_projects);
        self.data = TeamsSnapshot {
            project_snapshot_unavailable: true,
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
        self.local_preview = None;
        self.report_preview = None;
        self.preview_media = None;
        self.report_task = None;
        self.release_agent_stream(cx);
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
        let targeted = destination.is_some();
        self.finish_team_switch(self.data.project.is_some(), destination, cx);
        if targeted {
            self.remember_channel();
        }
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
    pub(super) fn resolve_pending_reminder_jump(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(jump) = self.pending_reminder_jump.clone() else { return false };
        if !self.data.project.as_ref().is_some_and(|project| project.id == jump.project_id) {
            return false;
        }
        let Some(thread) = self.data.threads.iter().find(|thread| thread.id == jump.thread_id)
        else {
            return false;
        };
        let anchor = thread.first_unread_rowid.filter(|rowid| *rowid > 0);
        if self.selected_thread_id != jump.thread_id {
            self.select_channel(jump.thread_id, cx);
        }
        self.enter_team_chat();
        self.pending_reminder_jump = None;
        self.chat_anchor_rowid = anchor;
        self.chat_anchor_scroll_pending = anchor.is_some();
        if anchor.is_some() {
            self.pending_chat_bottom = false;
            self.chat_at_tail = false;
            self.pending_anchor_refetch = true;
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
