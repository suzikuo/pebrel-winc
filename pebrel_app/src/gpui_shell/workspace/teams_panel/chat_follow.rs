//! Team following and per-(team, channel) draft memory for the group chat.
//!
//! Removing a team switch must not drop an unsent draft: drafts live keyed by
//! team and channel and are restored when switching back. While a draft is
//! present the panel defers automatic following of the terminal's project and
//! lists the projects that can be switched to instead.

use super::*;

impl TeamsPanel {
    /// Current composer text, whether or not an Input entity already exists.
    pub(super) fn current_draft_text(&self, cx: &Context<Self>) -> String {
        self.chat_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .or_else(|| self.pending_draft_restore.clone())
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
        self.remember_channel();
    }

    /// Restore the last channel and its draft for the team now bound to the
    /// panel. Runs after a team snapshot (or explicit switch) is installed.
    pub(super) fn restore_team_channel_draft(&mut self, reset_input: bool) {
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
        if reset_input {
            self.reset_chat_input();
        }
    }

    /// After a team switch: restore the target team's channel and draft, or
    /// reset the composer when no team is bound anymore.
    pub(super) fn finish_team_switch(&mut self, has_team: bool) {
        if has_team {
            self.restore_team_channel_draft(true);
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
}
