//! Teams side panel: the chosen team or the active pane's match, its pending
//! approvals and members.
//!
//! The panel owns its polling loop and runs while either Teams surface is visible. Network calls always execute on the background executor; GPUI
//! updates are guarded by a generation so a late answer cannot overwrite a newer
//! snapshot. Pane navigation is emitted as [`FocusPaneRequested`] and handled by
//! the workspace, which owns the private pane focus path.
//!
//! Layout skeleton: fixed chrome (status bar, team picker, hero card, pinned
//! approvals, segment row) followed by a scrollable body. The chrome lives in
//! [`header`]; the four body views live in `teams_views`.

use super::*;
use crate::gpui_shell::theme::{card_divider_color, settings_panel_bg};
use crate::i18n::Message;
use crate::teams::{
    Approval, ApprovalConfig, ApprovalDecision, ApprovalRecoveryOutcome, ApprovalRecoveryResolution,
    DisbandOptions, DisbandResult, HubClient, HubEndpoint, Job, Member,
    Message as TeamMessage, ProjectMatch, ProjectSummary, RecoverySummary, ReportFile, ReportRun,
    Run, ScriptItem, ScriptsSummary, StartOptions, ThreadChange,
};
use gpui::{Anchor, DismissEvent, Point, Task, anchored, deferred};
use pebrel_settings::MultiMentionDefault;
use gpui_component::dialog::CancelDialog;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Listener for elements built outside this entity's render pass (the cached
/// chat feed). Behaviour matches `Context::listener`, which needs a
/// `Context<Self>` that a sibling view cannot borrow.
pub(super) fn chat_listener<E: ?Sized>(
    panel: &gpui::WeakEntity<TeamsPanel>,
    f: impl Fn(&mut TeamsPanel, &E, &mut Window, &mut Context<'_, TeamsPanel>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let panel = panel.clone();
    move |event, window, cx| {
        panel.update(cx, |panel, cx| f(panel, event, window, cx)).ok();
    }
}

mod actions;
mod activity;
mod approvals;
mod agent_stream;
mod cards;
mod chat;
pub(in crate::gpui_shell::workspace) mod chat_details;
mod chat_dialogs;
mod chat_feed;
mod chat_fold;
mod chat_follow;
mod chat_files;
mod chat_manage;
mod chat_workspace;
mod discussion_sidebar;
mod member_editor;
mod pending;
mod rail_spinner;
mod clear_history;
mod chat_mentions;
mod chat_joint;
mod cold_start;
mod chat_undo;
mod command_center;
mod create;
mod dialog;
#[cfg(all(test, feature = "gpui-test-support"))]
#[path = "../teams_panel_tests/mod.rs"]
mod tests;
#[path = "../teams_views.rs"]
mod views;
use dialog::teams_dialog;
mod ephemeral;
mod feedback;
mod fetch;
mod format;
mod header;
mod image_lightbox;
mod member_identity;
mod member_ops;
mod route;
mod selectors;
mod settings_dialog;
mod workspace_chat;

use feedback::{Feedback, FeedbackKind, FeedbackSource, feedback_text};
use route::PaneOwnerSnapshot;
pub(super) use route::terminal_wsl_path;
pub(super) use fetch::{
    ScriptAction, TeamsAddMember, TeamsBindCurrentMember, TeamsBindMember, TeamsCreateThread,
    TeamsDecide, TeamsFetch, TeamsFetchQuery, TeamsFetchResult, TeamsOverrideThread,
    TeamsRecover, TeamsReportContent, TeamsReports, TeamsResetRecovery, TeamsRestartMember,
    TeamsRevokeMessage, TeamsSendThreadMessage, TeamsSnapshot, TeamsStart, TeamsStop,
    TeamsStopMember, TeamsSubmitCard, TeamsUpdateMember, TeamsTemplates,
    TeamsToggleRecovery, TeamsToggleScript, TeamsUpdateApproval, default_fetch,
};
use fetch::{
    TeamsMarkThreadRead, default_add_member, default_bind_member, default_bind_member_current,
    default_create_thread, default_decide, default_mark_thread_read,
    default_override_thread, default_recover, default_report_content, default_reports,
    default_reset_recovery, default_restart_member, default_revoke_message,
    default_send_thread_message, default_start, default_stop, default_stop_member,
    default_update_member, default_templates, default_toggle_recovery,
    default_toggle_script, default_update_approval, is_wsl_unc,
};
use format::{
    StationState, approval_mode_label, disband_partial_detail, disband_success_detail,
    is_active_state, is_terminal_state, member_channel_label, message_kind_label,
    participant_label, progress_summary, risk_state, sanitize_message_body, script_state_key,
    script_toggle_action, select_active_run, short_time, state_color, station_state,
    station_state_label,
};

/// Load the saved per-user "多人 @ 时默认" preference.
pub(super) type TeamsLoadChatPreference =
    Arc<dyn Fn() -> MultiMentionDefault + Send + Sync>;
/// Persist one user preference change; the returned error is shown inline.
pub(super) type TeamsSaveChatPreference =
    Arc<dyn Fn(MultiMentionDefault) -> Result<(), String> + Send + Sync>;

/// Disband one project; `Err` is a transport/HTTP failure, while a `502 partial`
/// is an `Ok` result with `partial = true` so the panel can show closeErrors.
pub(in crate::gpui_shell::workspace) type TeamsDisband =
    Arc<dyn Fn(&HubEndpoint, &str, DisbandOptions) -> Result<DisbandResult, String> + Send + Sync>;

const POLL_INTERVAL: Duration = Duration::from_millis(2500);
const HUB_START_GRACE: Duration = Duration::from_millis(700);

/// Read-only identity of the team currently bound to the panel. The workspace
/// uses it to route directory launchers and temporary terminals without going
/// through a terminal pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gpui_shell::workspace) struct TeamContext {
    pub id: String,
    pub root: String,
    pub runtime: Option<String>,
    pub wsl_distro: Option<String>,
}

/// Effective WSL distro for a team context. Local projects ignore any stale
/// `wsl_distro` field so attachment resolution keeps host semantics.
pub(super) fn wsl_distro_for<'a>(
    runtime: Option<&str>,
    wsl_distro: Option<&'a str>,
) -> Option<&'a str> {
    if runtime != Some("wsl") {
        return None;
    }
    wsl_distro.map(str::trim).filter(|distro| !distro.is_empty())
}

/// Guest path for a team root, accepting both POSIX guest paths (`/home/...`)
/// and WSL UNC roots (`\\wsl.localhost\<distro>\home\...`).
pub(super) fn wsl_guest_root_for(root: &str, distro: &str) -> Option<String> {
    let distro = distro.trim();
    let raw = root.trim();
    if raw.is_empty() || distro.is_empty() {
        return None;
    }
    if raw.starts_with('/') && !raw.starts_with("//") {
        let guest = crate::display::side_panel::normalize_wsl_guest_path(raw);
        return guest.starts_with('/').then_some(guest);
    }
    let slashed = raw.replace('\\', "/");
    let rest = slashed.strip_prefix("//")?;
    let mut parts = rest.splitn(3, '/');
    let host = parts.next()?.to_ascii_lowercase();
    if host != "wsl.localhost" && host != "wsl$" {
        return None;
    }
    let embedded = parts.next()?;
    if !embedded.eq_ignore_ascii_case(distro) {
        return None;
    }
    let tail = parts.next().unwrap_or_default();
    let guest = crate::display::side_panel::normalize_wsl_guest_path(&format!("/{tail}"));
    Some(guest)
}

impl TeamContext {
    pub(in crate::gpui_shell::workspace) fn wsl_distribution(&self) -> Option<&str> {
        wsl_distro_for(self.runtime.as_deref(), self.wsl_distro.as_deref())
    }

    /// Guest path for the team's WSL root, accepting both POSIX guest paths
    /// (`/home/...`) and WSL UNC roots (`\\wsl.localhost\<distro>\home\...`).
    pub(in crate::gpui_shell::workspace) fn wsl_guest_root(&self) -> Option<String> {
        wsl_guest_root_for(&self.root, self.wsl_distribution()?)
    }
}

/// Emitted when a member row is clicked; the workspace resolves the pane.
pub(super) struct FocusPaneRequested {
    pub pane_id: i64,
    pub window_id: Option<i64>,
}

/// Emitted by "start Hub": the workspace opens the background hub terminal tab.
/// The panel does not spawn a process itself, so the hub is owned by Pebrel.
pub(super) struct OpenHubTabRequested;

/// Emitted by "open task board": the workspace opens a foreground terminal tab
/// running the project's TUI board. The panel resolves the launch identity; the
/// workspace owns tab insertion and focus.
pub(super) struct OpenBoardTabRequested {
    pub launch: crate::session::LaunchSession,
    pub name: String,
}

/// Emitted when the user opens a brief/report/team.json; the workspace routes
/// the path through its native document tabs.
pub(super) struct OpenDocumentRequested {
    pub path: PathBuf,
}

/// Read-only Markdown shown when a report could not be opened from disk (WSL
/// 9P down): the hub proxies the read, the panel renders the text.
pub(super) struct ReportPreview {
    pub title: String,
    pub body: String,
    pub error: Option<String>,
}

use views::Segment;

/// Context menu of one member row, anchored where the hover `⋯`/right click
/// happened. Dropping the state (or dismissing the popup) closes it.
pub(super) struct MemberContextMenu {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReminderJump {
    pub(super) project_id: String,
    pub(super) thread_id: String,
}

pub(super) struct SidebarMemberDetail {
    pub(super) member_id: String,
    pub(super) previous_segment: Segment,
}

/// Tail of the per-channel newest message page already counted while the
/// transcript is pinned to a historical anchor page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AnchorLiveBaseline {
    pub(super) tail: Option<String>,
}

pub(super) struct TeamsPanel {
    pub(super) data: TeamsSnapshot,
    pub(super) endpoint: Option<HubEndpoint>,
    clear_history_task: Option<Task<()>>,
    pub(super) online: bool,
    create_team: Option<create::CreateTeamPanel>,
    agent_stream: Option<agent_stream::AgentStream>,
    invalidated_stream_focus: Option<(gpui::FocusHandle, gpui::FocusHandle)>,
    #[cfg(all(test, feature = "gpui-test-support"))]
    agent_stream_response_gate: Option<futures::channel::oneshot::Receiver<()>>,
    agent_stream_drafts: std::collections::HashMap<agent_stream::StreamDraftKey, SharedString>,
    command_center: Option<command_center::CommandCenter>,
    pub(super) loading: bool,
    /// Whether the last rendered frame showed `loading`; completion must notify
    /// when it changes the refresh button/loading hint back to idle.
    loading_painted: bool,
    #[cfg(all(test, feature = "gpui-test-support"))]
    pub(super) test_render_count: u64,
    pub(super) active: bool,
    pub(super) generation: u64,
    pub(super) cwd: Option<PathBuf>,
    pub(super) poll_task: Option<Task<()>>,
    pub(super) fetch_task: Option<Task<()>>,
    pub(super) deciding: std::collections::HashSet<(String, String)>,
    /// Approvals whose decision delivery recovery is in flight (re-entry guard).
    pub(super) recovering: std::collections::HashSet<(String, String)>,
    /// Member ids whose restart request is in flight (re-entry guard).
    pub(super) restarting: std::collections::HashSet<String>,
    /// Member ids whose bind request is in flight (re-entry guard).
    pub(super) binding: std::collections::HashSet<String>,
    /// Member ids whose stop request is in flight (re-entry guard).
    pub(super) stopping: std::collections::HashSet<String>,
    pub(super) member_menu: Option<MemberContextMenu>,
    pub(super) feedback: Option<Feedback>,
    feedback_seq: u64,
    project_picker_open: bool,
    project_pinned: bool,
    /// Legacy same-pane owner snapshot (only used when the hub omits bindings).
    pane_owner_snapshot: Option<PaneOwnerSnapshot>,
    group_changed: bool,
    ephemeral: ephemeral::Ephemeral,
    /// Focused pane / tab group of the workspace, refreshed every frame so a
    /// start request can reuse the pane the user is looking at.
    pub(super) active_pane_id: Option<i64>,
    active_pane_instance: Option<gpui::EntityId>,
    pub(super) pane_choices: Option<Box<dyn Fn(&App) -> Vec<(String, String)>>>,
    pub(super) active_group: Option<String>,
    /// Set while the cwd changed; the next fetch resolves it once.
    pub(super) resolve_pending: bool,
    /// Repos resolved from the active cwd.
    pub(super) matches: Vec<ProjectMatch>,
    /// Project the panel currently shows or is fetching.
    pub(super) selected_project: Option<String>,
    /// Project id whose start/stop request is in flight (re-entry guard).
    pub(super) controlling: Option<String>,
    pub(super) control_starting: bool,
    /// Project id whose disband request is in flight; disables the hero actions.
    pub(super) disbanding: Option<String>,
    /// Focus target of the open disband dialog's cancel area (default focus).
    pub(super) disband_cancel_focus: Option<gpui::FocusHandle>,
    pub(super) hub_starting: bool,
    pub(super) history_expanded: bool,
    pub(super) segment: Segment,
    workspace_bounds: Option<gpui::Size<gpui::Pixels>>,
    workspace_team_list_open: bool,
    discussion_sidebar: discussion_sidebar::DiscussionSidebar,
    workspace_team_toggle_focus: gpui::FocusHandle,
    workspace_team_search_pending: bool,
    workspace_conversation_focus_pending: bool,
    workspace_team_search: Option<Entity<InputState>>,
    /// Pending-approval strip shows every card instead of the first one.
    pub(super) approvals_expanded: bool,
    expanded_approval_command: Option<(String, String)>,
    approval_command_scroll: gpui::ScrollHandle,
    approval_command_focus: gpui::FocusHandle,
    pending_approval_focus: Option<String>,
    /// Job id whose detail block is expanded in the Jobs segment.
    pub(super) expanded_job: Option<String>,
    /// Report runs the user flipped away from the default (first run open).
    pub(super) report_run_toggled: std::collections::HashSet<String>,
    /// Explicit per-team fold state for the scripts & self-healing section.
    pub(super) watchers_fold: format::WatchersFoldState,
    /// Script ids whose lifecycle request is in flight (re-entry guard).
    pub(super) toggling_scripts: std::collections::HashSet<String>,
    /// Self-healing toggle/reset request in flight.
    pub(super) recovery_busy: bool,
    pub(super) reports: Vec<ReportRun>,
    pub(super) reports_loading: bool,
    pub(super) reports_error: Option<String>,
    pub(super) reports_task: Option<Task<()>>,
    /// Read-only fallback preview of a report the host could not open.
    pub(super) report_preview: Option<ReportPreview>,
    pub(super) report_loading: Option<String>,
    report_task: Option<Task<()>>,
    pub(super) fetch: TeamsFetch,
    pub(super) decide_fn: TeamsDecide,
    pub(super) recover_fn: TeamsRecover,
    pub(super) start_fn: TeamsStart,
    pub(super) stop_fn: TeamsStop,
    pub(super) restart_member_fn: TeamsRestartMember,
    pub(super) bind_member_fn: TeamsBindMember,
    pub(super) bind_current_member_fn: TeamsBindCurrentMember,
    pub(super) stop_member_fn: TeamsStopMember,
    /// Direct chat composer input, created when the Messages segment opens.
    chat_placeholder: String,
    chat_draft: chat::DraftState,
    pub(super) chat_height: f32,
    pub(super) chat_input: Option<gpui::Entity<InputState>>,
    pub(super) reply: Option<(String, String)>,
    pub(super) mention_index: usize,
    /// `@term` the user explicitly closed with Esc; the picker stays closed
    /// until that token changes or the caret enters a different one.
    pub(super) mention_dismissed: Option<(usize, String)>,
    /// Direct chat send request in flight (re-entry guard).
    chat_files: Vec<String>,
    local_preview: Option<PathBuf>,
    preview_media: Option<Entity<crate::gpui_shell::file_preview::FilePreview>>,
    pub(super) image_lightbox: Option<image_lightbox::ImageLightbox>,
    pub(super) chat_sending: bool,
    /// Approval config update in flight (re-entry guard).
    pub(super) approval_saving: bool,
    pending_mode: Option<String>,
    /// Add/adopt member request in flight (re-entry guard).
    pub(super) adding_member: bool,
    /// Selected discussion thread in the Group Chat segment (`"general"` by default).
    pub(super) selected_thread_id: String,
    pub(super) wide_chat: bool,
    pub(super) in_conversation: bool,
    pub(super) chat_scroll: gpui::ScrollHandle,
    pub(super) pending_chat_bottom: bool,
    /// Tail render state + read cursor: only an active, visible, tail-parked
    /// conversation advances personal unread.
    pub(super) chat_at_tail: bool,
    pub(super) window_active: bool,
    pub(super) chat_read_inflight: Option<String>,
    pub(super) chat_read_tail: Option<String>,
    /// Set when a tail read failed; the next poll triggers one retry render.
    pub(super) chat_read_retry_pending: bool,
    /// Active anchored page (first unread) and the snapshot that triggered it.
    pub(super) chat_anchor_rowid: Option<u64>,
    pub(super) pending_reminder_jump: Option<ReminderJump>,
    pub(super) chat_anchor_scroll_pending: bool,
    pub(super) pending_anchor_refetch: bool,
    pub(super) chat_anchor_live: Option<AnchorLiveBaseline>,
    /// Floating "jump to bottom" visibility and unread counter accumulated
    /// while the transcript is scrolled off the tail.
    pub(super) chat_jump_visible: bool,
    pub(super) chat_unseen_count: u32,
    /// Right-sidebar Overview member detail and its focus restoration.
    pub(super) sidebar_member_detail: Option<SidebarMemberDetail>,
    pub(super) sidebar_detail_focus: gpui::FocusHandle,
    member_row_focus: std::cell::RefCell<std::collections::HashMap<String, gpui::FocusHandle>>,
    /// Unsent draft per (team, channel), last channel per team and the text
    /// waiting to be loaded into the composer.
    drafts: std::collections::HashMap<chat_follow::DraftKey, chat_follow::SavedDraft>,
    last_channels: std::collections::HashMap<String, String>,
    channel_views: std::collections::HashMap<(String, String), workspace_chat::ChannelView>,
    terminal_route: Option<workspace_chat::TerminalRoute>,
    pending_draft_restore: Option<String>,
    pub(super) follow_deferred: bool,
    /// Main-chat member/task detail stack and its focus owner.
    chat_detail: chat_details::ChatDetailState,
    pub(super) detail_focus: gpui::FocusHandle,
    /// B12 activity journal UI state (capsule, timeline scope, toggles).
    pub(super) activity: activity::ActivityUiState,
    rendered_chat_tail: Option<String>,
    chat_folds: chat_fold::ChatFoldState,
    /// Message stream cached independently of the composer so composer
    /// repaints do not rebuild the transcript.
    chat_feed: Option<gpui::Entity<chat_feed::ChatFeed>>,
    /// A feed model change is pending the next transcript prepaint; the scroll
    /// handle can only consume a scroll-to-bottom request on that frame.
    chat_feed_dirty: bool,
    rail_spinner: rail_spinner::RailSpinner,
    /// New discussion group creation in flight.
    pub(super) creating_thread: bool,
    /// Protocol human_override request in flight.
    pub(super) overriding_thread: bool,
    /// Inline error shown inside the decision confirmation dialog on failure.
    pub(super) decide_dialog_error: Option<String>,
    /// Offline/on-leave group expansion toggle in the Overview station roster.
    pub(super) offline_members_expanded: bool,
    /// Feedback shown inside the Team Settings dialog (`(ok, text)`).
    pub(super) settings_feedback: Option<(bool, String)>,
    /// Cached CLI/model catalog from `/api/templates` for the settings dialog.
    pub(super) cli_catalog: Option<Vec<crate::teams::TeamCli>>,
    pub(super) cli_catalog_loading: bool,
    /// Member ids whose model switch/save is in flight.
    switching_models: std::collections::HashSet<(String, String)>,
    member_editor_feedback: Option<member_editor::MemberEditorFeedback>,
    member_editor_page: u64,
    pub(super) create_thread_fn: TeamsCreateThread,
    pub(super) send_thread_message_fn: TeamsSendThreadMessage,
    pub(super) cold_start_preference: cold_start::ColdStartPreference,
    pub(super) reset_chat_session_fn: cold_start::ResetChatSession,
    pub(super) card_ui: cards::CardUiStore,
    pub(super) mark_thread_read_fn: TeamsMarkThreadRead,
    pub(super) revoke_message_fn: TeamsRevokeMessage,
    /// Own message ids whose recall request is in flight (re-entry guard).
    pub(super) revoking_messages: std::collections::HashSet<String>,
    /// Revoked content waiting for the user to merge or discard because the
    /// composer already holds an unsent draft.
    pub(super) undo_merge: Option<chat_undo::PendingRestore>,
    /// Saved per-user default for messages with two or more explicit recipients.
    pub(super) multi_mention_default: MultiMentionDefault,
    /// Temporary choice for the current draft only; never saved.
    pub(super) draft_joint_override: Option<MultiMentionDefault>,
    pub(super) load_multi_mention_default_fn: TeamsLoadChatPreference,
    pub(super) save_multi_mention_default_fn: TeamsSaveChatPreference,
    pub(super) patch_thread_fn: fetch::TeamsPatchThread,
    pub(super) override_thread_fn: TeamsOverrideThread,
    pub(super) update_member_fn: TeamsUpdateMember,
    pub(super) templates_fn: TeamsTemplates,
    pub(super) update_approval_fn: TeamsUpdateApproval,
    pub(super) add_member_fn: TeamsAddMember,
    pub(super) reports_fn: TeamsReports,
    pub(super) report_content_fn: TeamsReportContent,
    pub(super) toggle_script_fn: TeamsToggleScript,
    pub(super) toggle_recovery_fn: TeamsToggleRecovery,
    pub(super) reset_recovery_fn: TeamsResetRecovery,
    pub(super) disband_fn: TeamsDisband,
}

impl gpui::EventEmitter<FocusPaneRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenHubTabRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenBoardTabRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenDocumentRequested> for TeamsPanel {}

impl TeamsPanel {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let load_multi_mention_default_fn: TeamsLoadChatPreference =
            Arc::new(MultiMentionDefault::load);
        let save_multi_mention_default_fn: TeamsSaveChatPreference =
            Arc::new(|mode| mode.persist().map_err(|error| error.to_string()));
        let multi_mention_default = (load_multi_mention_default_fn)();
        Self {
            data: TeamsSnapshot::default(),
            endpoint: None,
            clear_history_task: None,
            online: false,
            create_team: None,
            agent_stream: None,
            invalidated_stream_focus: None,
            #[cfg(all(test, feature = "gpui-test-support"))]
            agent_stream_response_gate: None,
            agent_stream_drafts: Default::default(),
            command_center: None,
            loading: false,
            loading_painted: false,
            #[cfg(all(test, feature = "gpui-test-support"))]
            test_render_count: 0,
            active: false,
            generation: 0,
            cwd: None,
            poll_task: None,
            fetch_task: None,
            deciding: std::collections::HashSet::new(),
            recovering: std::collections::HashSet::new(),
            restarting: std::collections::HashSet::new(),
            binding: std::collections::HashSet::new(),
            stopping: std::collections::HashSet::new(),
            member_menu: None,
            feedback: None,
            feedback_seq: 0,
            project_picker_open: false,
            project_pinned: false,
            pane_owner_snapshot: None,
            group_changed: false,
            ephemeral: Default::default(),
            active_pane_id: None,
            active_pane_instance: None,
            pane_choices: None,
            active_group: None,
            resolve_pending: false,
            matches: Vec::new(),
            selected_project: None,
            controlling: None,
            control_starting: false,
            disbanding: None,
            disband_cancel_focus: None,
            hub_starting: false,
            history_expanded: false,
            segment: Segment::Messages,
            workspace_bounds: None,
            workspace_team_list_open: false,
            discussion_sidebar: Default::default(),
            workspace_team_toggle_focus: cx.focus_handle(),
            workspace_team_search_pending: false,
            workspace_conversation_focus_pending: false,
            workspace_team_search: None,
            approvals_expanded: false,
            expanded_approval_command: None,
            approval_command_scroll: Default::default(),
            approval_command_focus: cx.focus_handle(),
            pending_approval_focus: None,
            expanded_job: None,
            report_run_toggled: std::collections::HashSet::new(),
            watchers_fold: format::WatchersFoldState::default(),
            toggling_scripts: std::collections::HashSet::new(),
            recovery_busy: false,
            reports: Vec::new(),
            reports_loading: false,
            reports_error: None,
            reports_task: None,
            report_preview: None,
            report_loading: None,
            report_task: None,
            fetch: Arc::new(default_fetch),
            decide_fn: Arc::new(default_decide),
            recover_fn: Arc::new(default_recover),
            start_fn: Arc::new(default_start),
            stop_fn: Arc::new(default_stop),
            restart_member_fn: Arc::new(default_restart_member),
            bind_member_fn: Arc::new(default_bind_member),
            bind_current_member_fn: Arc::new(default_bind_member_current),
            stop_member_fn: Arc::new(default_stop_member),
            chat_placeholder: String::new(),
            chat_draft: Default::default(),
            chat_height: 72.,
            chat_input: None,
            reply: None,
            mention_index: 0,
            mention_dismissed: None,
            chat_files: Vec::new(),
            local_preview: None,
            preview_media: None,
            image_lightbox: None,
            chat_sending: false,
            approval_saving: false,
            pending_mode: None,
            adding_member: false,
            selected_thread_id: "general".to_owned(),
            wide_chat: false,
            in_conversation: false,
            chat_scroll: gpui::ScrollHandle::new(),
            pending_chat_bottom: true,
            chat_at_tail: false,
            window_active: false,
            chat_read_inflight: None,
            chat_read_tail: None,
            chat_read_retry_pending: false,
            chat_anchor_rowid: None,
            pending_reminder_jump: None,
            chat_anchor_scroll_pending: false,
            pending_anchor_refetch: false,
            chat_anchor_live: None,
            chat_jump_visible: false,
            chat_unseen_count: 0,
            sidebar_member_detail: None,
            sidebar_detail_focus: cx.focus_handle(),
            member_row_focus: std::cell::RefCell::new(std::collections::HashMap::new()),
            drafts: std::collections::HashMap::new(),
            last_channels: std::collections::HashMap::new(),
            channel_views: Default::default(),
            terminal_route: None,
            pending_draft_restore: None,
            follow_deferred: false,
            chat_detail: Default::default(),
            detail_focus: cx.focus_handle(),
            activity: activity::ActivityUiState::new(cx),
            rendered_chat_tail: None,
            chat_folds: Default::default(),
            chat_feed: None,
            chat_feed_dirty: false,
            rail_spinner: rail_spinner::RailSpinner::new(cx.background_executor().now()),
            creating_thread: false,
            overriding_thread: false,
            decide_dialog_error: None,
            offline_members_expanded: false,
            settings_feedback: None,
            cli_catalog: None,
            cli_catalog_loading: false,
            switching_models: std::collections::HashSet::new(),
            member_editor_feedback: None,
            member_editor_page: 0,
            create_thread_fn: Arc::new(default_create_thread),
            send_thread_message_fn: Arc::new(default_send_thread_message),
            cold_start_preference: cold_start::ColdStartPreference::load(),
            reset_chat_session_fn: Arc::new(cold_start::reset_chat_session),
            card_ui: Default::default(),
            mark_thread_read_fn: Arc::new(default_mark_thread_read),
            revoke_message_fn: Arc::new(default_revoke_message),
            revoking_messages: Default::default(),
            undo_merge: None,
            multi_mention_default,
            draft_joint_override: None,
            load_multi_mention_default_fn,
            save_multi_mention_default_fn,
            patch_thread_fn: Arc::new(fetch::default_patch_thread),
            override_thread_fn: Arc::new(default_override_thread),
            update_member_fn: Arc::new(default_update_member),
            templates_fn: Arc::new(default_templates),
            update_approval_fn: Arc::new(default_update_approval),
            add_member_fn: Arc::new(default_add_member),
            reports_fn: Arc::new(default_reports),
            report_content_fn: Arc::new(default_report_content),
            toggle_script_fn: Arc::new(default_toggle_script),
            toggle_recovery_fn: Arc::new(default_toggle_recovery),
            reset_recovery_fn: Arc::new(default_reset_recovery),
            disband_fn: Arc::new(default_disband),
        }
    }

    /// Current team as seen by the workspace chrome. Read-only: the panel still
    /// owns selection and polling.
    pub(in crate::gpui_shell::workspace) fn active_team_context(&self) -> Option<TeamContext> {
        let project = self.data.project.as_ref()?;
        let id = project.id.trim();
        if id.is_empty() {
            return None;
        }
        Some(TeamContext {
            id: id.to_owned(),
            root: project.root.trim().to_owned(),
            runtime: project.runtime.clone(),
            wsl_distro: project.wsl_distro.clone(),
        })
    }

    /// The workspace keeps polling while the drawer or the chat tab is visible.
    pub(super) fn set_active(
        &mut self,
        active: bool,
        cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if active {
            let moved = std::mem::take(&mut self.group_changed) || cwd != self.cwd;
            let context_changed = moved || (self.resolve_pending && self.command_center.is_none());
            if context_changed {
                if moved
                    && self.project_pinned
                    && let Some(path) = cwd.as_deref()
                {
                    self.project_pinned =
                        self.data.project.as_ref().is_none_or(|project| {
                            fetch::match_project_roots(path, project).is_some()
                        });
                }
                self.cwd = cwd;
                self.resolve_pending = true;
                self.matches.clear();
                self.data.hub_matches.clear();
                if !self.project_pinned {
                    if self.has_chat_draft(cx) && self.data.project.is_some() {
                        // Keep the draft's team; the chat lists switchable projects.
                        self.follow_deferred = true;
                        self.selected_project =
                            self.data.project.as_ref().map(|project| project.id.clone());
                    } else {
                        self.follow_deferred = false;
                        self.selected_project = None;
                    }
                }
            }
            if !self.active {
                self.active = true;
                self.pending_chat_bottom = true;
                self.start_polling(cx);
                self.start_fetch(cx);
                match self.chat_detail.top().cloned() {
                    Some(chat_details::ChatDetailView::Report(target)) if self.chat_detail.report_loading =>
                        self.start_chat_report_load(target, cx),
                    Some(chat_details::ChatDetailView::RunReports) if self.reports.is_empty() =>
                        self.load_reports(cx),
                    _ => {},
                }
            } else if context_changed {
                self.start_fetch(cx);
            }
        } else if self.active {
            self.active = false;
            self.ephemeral.pending = None;
            self.ephemeral.bounds.set(None);
            self.generation = self.generation.wrapping_add(1);
            self.poll_task = None;
            self.fetch_task = None;
            self.discussion_sidebar.new_discussion_project = None;
            self.discussion_sidebar.pause();
            self.chat_detail.report_task = None;
            self.reports_task = None;
            self.reports_loading = false;
            self.loading = false;
            self.loading_painted = false;
            self.member_menu = None;
            self.create_team = None;
            self.project_picker_open = false;
            if let Some(center) = &mut self.command_center {
                center.fetching = false;
            }
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_expanded_discussions(cx);
        self.start_fetch(cx);
        if self.segment == Segment::Reports {
            self.load_reports(cx);
        }
    }

    /// Applies one poll result and reports whether any visible state changed.
    /// Equivalent polls leave the panel untouched so the cached chat subtree can
    /// skip repaint; task/request lifecycle fields stay here for all callers.
    pub(super) fn apply(&mut self, outcome: TeamsFetchResult, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        if let Some(endpoint) = outcome.endpoint {
            if self.endpoint.as_ref() != Some(&endpoint) {
                self.data.project_snapshot_unavailable = true;
                self.discussion_sidebar.pause();
                self.endpoint = Some(endpoint);
                changed = true;
            }
        }
        if self.online != outcome.online {
            self.online = outcome.online;
            if !self.online {
                self.data.project_snapshot_unavailable = true;
                self.discussion_sidebar.pause();
            }
            changed = true;
        }
        if self.wide_chat && !self.online {
            return self.reconcile_agent_stream(cx) || changed;
        }
        match outcome.snapshot {
            Ok(mut snapshot) => {
                let previous = self.data.project.as_ref().map(|project| project.id.clone());
                if self.online {
                    self.remember_pane_owner(&snapshot);
                }
                snapshot.sort_projects();
                if !snapshot.discussion_list_failed {
                    fetch::normalize_discussions(&mut snapshot.threads, &mut snapshot.protocols);
                }
                // Degraded polls carry no fresh activity page (see activity.rs).
                activity::merge_degraded_snapshot(&mut snapshot, &self.data);
                // Stash the leaving team's draft before the snapshot swaps it out.
                if snapshot.project.as_ref().map(|project| project.id.clone()) != previous {
                    self.begin_team_switch(cx);
                } else if !snapshot.discussion_list_failed
                    && !snapshot.threads.is_empty()
                    && self.selected_thread_id != "general"
                    && !snapshot.threads.iter().any(|thread| thread.id == self.selected_thread_id)
                {
                    self.select_channel("general".to_owned(), cx);
                    changed = true;
                }
                let previous_anchor = self.data.thread_anchor_rowid;
                if self.data != snapshot {
                    self.data = snapshot;
                    changed = true;
                }
                let next = self.data.project.as_ref().map(|project| project.id.clone());
                if self.wide_chat && self.online {
                    changed |= self.update_discussion_sidebar();
                }
                // Reports and expanded details belong to one project; drop them
                // when the bound team changes so no stale report is shown.
                if next != previous {
                    self.reports.clear();
                    self.reports_error = None;
                    self.reports_loading = false;
                    self.reports_task = None;
                    self.expanded_job = None;
                    self.in_conversation = false;
                    self.local_preview = None;
                    self.preview_media = None;
                    self.image_lightbox = None;
                    self.report_preview = None;
                    self.report_task = None;
                    self.card_ui = Default::default();
                    self.release_agent_stream(cx);
                    self.pending_chat_bottom = true;
                    self.chat_at_tail = false;
                    self.chat_read_inflight = None;
                    self.chat_read_tail = None;
                    self.chat_read_retry_pending = false;
                    self.chat_anchor_rowid = None;
                    self.chat_anchor_scroll_pending = false;
                    self.pending_anchor_refetch = false;
                    self.chat_anchor_live = None;
                    self.chat_jump_visible = false;
                    self.chat_unseen_count = 0;
                    // The journal cursor and broadcast belong to one team.
                    self.activity.reset_for_team_switch();
                    if self
                        .pending_reminder_jump
                        .as_ref()
                        .is_some_and(|jump| Some(&jump.project_id) != next.as_ref())
                    {
                        self.pending_reminder_jump = None;
                    }
                    self.chat_detail = Default::default();
                    self.sidebar_member_detail = None;
                    self.decide_dialog_error = None;
                    self.offline_members_expanded = false;
                    self.settings_feedback = None;
                    self.report_run_toggled.clear();
                    self.approvals_expanded = false;
                    self.watchers_fold.reset();
                    self.finish_team_switch(next.is_some(), None, cx);
                    changed = true;
                }
                // Journal cursor + gentle broadcast refresh on every snapshot,
                // after the team-switch reset so a new team baselines quietly.
                self.observe_activity(cx);
                changed |= self.reconcile_agent_stream(cx);
                self.sync_watchers_fold();
                if self.resolve_pending_reminder_jump(cx) {
                    changed = true;
                }
                if self.arm_anchored_page(previous_anchor) {
                    changed = true;
                }
                self.update_revoked_reply();
                if self
                    .feedback
                    .as_ref()
                    .is_some_and(|feedback| feedback.source == FeedbackSource::Snapshot)
                {
                    self.feedback = None;
                    changed = true;
                }
                // A resolve result is authoritative; polls between resolves keep
                // the cached list (the hub may match by group, which a local
                // prefix scan cannot reproduce). With no path evidence at all,
                // keep the current team selectable in the deferred-follow list.
                if !outcome.matches.is_empty() {
                    if self.matches != outcome.matches {
                        self.matches = outcome.matches;
                        changed = true;
                    }
                } else if self.matches.is_empty() {
                    if let Some(project) = &self.data.project {
                        self.matches.push(ProjectMatch {
                            project_id: project.id.clone(),
                            name: project.name.clone(),
                            root: project.root.clone(),
                            matched_root: None,
                        });
                        changed = true;
                    }
                }
                // An offline response has no registry and cannot revoke a manual selection.
                if self.online || !self.project_pinned {
                    changed |= self.apply_selection_state();
                }
            },
            Err(message) => {
                changed |= !self.data.project_snapshot_unavailable;
                self.data.project_snapshot_unavailable = true;
                changed |= self.reconcile_agent_stream(cx);
                self.sync_watchers_fold();
                // Keep the previous lists so a transient outage does not erase
                // approvals or members the user was looking at.
                if !self.online {
                    if self
                        .feedback
                        .as_ref()
                        .is_some_and(|feedback| feedback.source == FeedbackSource::Snapshot)
                    {
                        self.feedback = None;
                        changed = true;
                    }
                } else {
                    let same = self.feedback.as_ref().is_some_and(|feedback| {
                        feedback.kind == FeedbackKind::Error
                            && feedback.source == FeedbackSource::Snapshot
                            && feedback.notice.is_none()
                            && feedback.detail == message
                    });
                    if !same {
                        self.feedback = Some(self.new_feedback(
                            FeedbackKind::Error,
                            FeedbackSource::Snapshot,
                            message,
                            None,
                        ));
                        changed = true;
                    }
                }
            },
        }
        if self.chat_read_retry_pending {
            // One render per poll retries a failed tail read without spinning.
            self.chat_read_retry_pending = false;
            changed = true;
        }
        changed
    }

    fn request_focus(&mut self, pane_id: i64, window_id: Option<i64>, cx: &mut Context<Self>) {
        cx.emit(FocusPaneRequested { pane_id, window_id });
    }

    /// Open the member row's context menu at `position` (hover `⋯` or right
    /// click). Online rows only focus; offline workers restart, and the offline
    /// coordinator binds the current pane instead of ever spawning a new Tab.
    fn open_member_menu(
        &mut self,
        member: Member,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_id = self.data.project.as_ref().map(|project| project.id.clone());
        let restarting = self.restarting.contains(&member.id);
        let binding = self.binding.contains(&member.id);
        let stopping = self.stopping.contains(&member.id);
        let offline = member.state == "offline";
        let daemon_offline = self.data.daemon_offline;
        let coordinator = format::is_coordinator(&member);
        let pane_id = member.pane_id;
        // The approver is a daemon-owned built-in engine, not a shift seat: it
        // is never stoppable, restartable or dismissible, and its row is managed
        // from the approval engine strip instead.
        let approver = member.is_approver || member.id == "approver";
        let stoppable = !coordinator && !approver;
        let member_name = format::member_name(&member);
        let language = crate::gpui_shell::config::ui_language(cx);
        let stop_label = language.text(if stopping {
            Message::WorkspaceTeamsStopMemberStopping
        } else {
            Message::WorkspaceTeamsStopMember
        });
        let quota_paused = member.quota_paused();
        let restart_label = language.text(if quota_paused {
            if restarting {
                Message::WorkspaceTeamsQuotaRetrying
            } else {
                Message::WorkspaceTeamsQuotaRetry
            }
        } else if restarting {
            Message::WorkspaceTeamsRestarting
        } else {
            Message::WorkspaceTeamsRestartMember
        });
        let bind_label = language.text(if binding {
            Message::WorkspaceTeamsBinding
        } else {
            Message::WorkspaceTeamsBindCurrentPane
        });
        let bind_specified_label = language.text(Message::WorkspaceTeamsBindSpecifiedPane);
        let on_leave = member.on_leave;
        let engine_note = language.text(Message::WorkspaceTeamsApprovalEngineNote);
        let leave_label = language.text(Message::WorkspaceTeamsFreezeMember);
        let dismiss_label = language.text(Message::WorkspaceTeamsRemoveMember);
        let weak = cx.entity().downgrade();
        let menu = PopupMenu::build(window, cx, {
            let weak = weak.clone();
            let member_id = member.id.clone();
            move |menu, _, _| {
                let mut menu = menu.external_link_icon(false);
                if approver {
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            div()
                                .max_w(px(240.0))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .debug_selector(|| "teams-member-menu-engine".to_owned())
                                .child(engine_note)
                        })
                        .disabled(true),
                    );
                }
                // Already-offline seats without a pane have nothing left to
                // stop, so the item is hidden rather than shown disabled.
                if stoppable && (pane_id.is_some() || !offline) {
                    if let Some(project_id) = project_id.clone() {
                        let stop_entity = weak.clone();
                        let stop_id = member_id.clone();
                        let dialog_member = member_id.clone();
                        let dialog_name = member_name.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = stop_id.clone();
                                div()
                                    .debug_selector(move || format!("teams-member-menu-stop-{id}"))
                                    .child(stop_label)
                            })
                            .disabled(stopping)
                            .on_click(move |_, window, cx| {
                                if let Some(panel) = stop_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.open_stop_dialog(
                                            project_id.clone(),
                                            dialog_member.clone(),
                                            dialog_name.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                // Leave closes the pane and persists on_leave through the online
                // daemon, so the read-only offline overview must not offer it.
                if stoppable && !on_leave && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let leave_entity = weak.clone();
                        let leave_id = member_id.clone();
                        let action_member = member_id.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = leave_id.clone();
                                div()
                                    .debug_selector(move || format!("teams-member-menu-leave-{id}"))
                                    .child(leave_label)
                            })
                            .disabled(stopping)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = leave_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.leave_or_dismiss_member(
                                            project_id.clone(),
                                            action_member.clone(),
                                            false,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                if stoppable {
                    if let Some(project_id) = project_id.clone() {
                        let dismiss_entity = weak.clone();
                        let dismiss_id = member_id.clone();
                        let dialog_member = member_id.clone();
                        let dialog_name = member_name.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, cx| {
                                let id = dismiss_id.clone();
                                div()
                                    .text_color(cx.theme().danger)
                                    .debug_selector(move || {
                                        format!("teams-member-menu-dismiss-{id}")
                                    })
                                    .child(dismiss_label)
                            })
                            .disabled(stopping)
                            .on_click(move |_, window, cx| {
                                if let Some(panel) = dismiss_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.open_dismiss_dialog(
                                            project_id.clone(),
                                            dialog_member.clone(),
                                            dialog_name.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                if (quota_paused || (offline && !coordinator && !approver)) && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let restart_entity = weak.clone();
                        let restart_id = member_id.clone();
                        let action_member = member_id.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = restart_id.clone();
                                div()
                                    .debug_selector(move || format!("teams-restart-member-{id}"))
                                    .child(restart_label)
                            })
                            .disabled(restarting)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = restart_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        if quota_paused {
                                            panel.resume_member(
                                                project_id.clone(),
                                                action_member.clone(),
                                                true,
                                                cx,
                                            );
                                        } else {
                                            panel.restart_member(
                                                project_id.clone(),
                                                action_member.clone(),
                                                cx,
                                            );
                                        }
                                    });
                                }
                            }),
                        );
                    }
                }
                if !approver && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let bind_entity = weak.clone();
                        let bind_id = member_id.clone();
                        let legacy_id = member_id.clone();
                        let action_member = member_id.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = bind_id.clone();
                                let legacy = legacy_id.clone();
                                // The pre-menu `teams-bind-member-*` selector
                                // stays nested so older UI checks still find it.
                                div()
                                    .debug_selector(move || format!("teams-member-menu-bind-{id}"))
                                    .child(
                                        div()
                                            .debug_selector(move || {
                                                format!("teams-bind-member-{legacy}")
                                            })
                                            .child(bind_label),
                                    )
                            })
                            .disabled(binding)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = bind_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.bind_member(
                                            project_id.clone(),
                                            action_member.clone(),
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                if !approver && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let bind_entity = weak.clone();
                        let bind_id = member_id.clone();
                        let action_member = member_id.clone();
                        let dialog_name = member_name.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = bind_id.clone();
                                div()
                                    .debug_selector(move || {
                                        format!("teams-member-menu-bind-specified-{id}")
                                    })
                                    .child(bind_specified_label)
                            })
                            .disabled(binding)
                            .on_click(move |_, window, cx| {
                                if let Some(panel) = bind_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.open_bind_pane_dialog(
                                            project_id.clone(),
                                            action_member.clone(),
                                            dialog_name.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                menu
            }
        });
        self.show_context_menu(menu, position, window, cx);
    }

    fn show_context_menu(
        &mut self,
        menu: Entity<PopupMenu>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        menu.focus_handle(cx).focus(window, cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _window, cx| {
                this.member_menu = None;
                cx.notify();
            });
        self.member_menu = Some(MemberContextMenu { menu, position, _subscription: subscription });
        cx.notify();
    }

    /// Confirmation before stopping a member: stopping kills the agent in that
    /// pane, so it is never one click away. `Enter` is a deliberate no-op; only
    /// the danger button acts, and Esc/outside just closes the dialog.
    fn open_stop_dialog(
        &mut self,
        project_id: String,
        member_id: String,
        member_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let title =
            language.format(Message::WorkspaceTeamsStopConfirmTitle, &[("name", &member_name)]);
        let body = language.text(Message::WorkspaceTeamsStopConfirmBody).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsStopConfirmAction).to_owned();
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let confirm_owner = owner.clone();
            let confirm_project = project_id.clone();
            let confirm_member = member_id.clone();
            teams_dialog(dialog, window, cx, 200.0, &scroll, div()
                        .debug_selector(|| "teams-member-stop-dialog".to_owned())
                        .text_sm()
                        .child(body.clone()))
                .overlay_closable(true)
                .title(title.clone())
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-member-stop-cancel")
                                .debug_selector(|| "teams-member-stop-cancel".to_owned())
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-member-stop-confirm")
                                .debug_selector(|| "teams-member-stop-confirm".to_owned())
                                .danger()
                                .label(confirm_label.clone())
                                .on_click(move |_, window, cx| {
                                    if let Some(owner) = confirm_owner.upgrade() {
                                        owner.update(cx, |panel, cx| {
                                            panel.stop_member(
                                                confirm_project.clone(),
                                                confirm_member.clone(),
                                                cx,
                                            );
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                // Enter must never stop a member.
                .on_ok(|_, _, _| false)
        });
    }

    /// Floating layer for the row menu; the panel root appends it last so the
    /// popup paints above the scrolling body.
    fn render_member_menu(&self) -> Option<gpui::AnyElement> {
        let state = self.member_menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(state.position)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(8.0))
                    .child(
                        div()
                            .id("teams-member-menu")
                            .debug_selector(|| "teams-member-menu".to_owned())
                            .max_w(px(220.0))
                            .child(state.menu.clone()),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn start_team(&mut self, cx: &mut Context<Self>) {
        if self.controlling.is_some() || self.hub_starting {
            return;
        }
        let Some(project) = self.data.project.as_ref() else { return };
        let project_id = project.id.clone();
        let Some(endpoint) = self.endpoint.clone() else {
            self.feedback_error(FeedbackSource::Control, "团队服务未连接".to_owned());
            cx.notify();
            return;
        };
        // A global pick can belong to a different folder or runtime. Never
        // bind that team's coordinator to the unrelated foreground terminal.
        let separate = self.project_pinned
            && (self.active_pane_id.is_none()
                || self
                    .cwd
                    .as_deref()
                    .and_then(|cwd| fetch::match_project_roots(cwd, project))
                    .is_none());
        if !separate && self.active_pane_id.is_none() {
            let detail = crate::gpui_shell::config::ui_language(cx)
                .text(Message::WorkspaceTeamsBindNoPane)
                .to_owned();
            self.feedback_error(FeedbackSource::Control, detail);
            cx.notify();
            return;
        }
        let options = StartOptions {
            coordinator_pane_id: self.active_pane_id.filter(|_| !separate),
            group: if separate { project.group.clone() } else { self.active_group.clone() },
            spawn_coordinator: separate,
        };
        self.controlling = Some(project_id.clone());
        self.control_starting = true;
        if self.feedback.as_ref().is_some_and(|feedback| {
            matches!(feedback.source, FeedbackSource::Control | FeedbackSource::Notice)
        }) {
            self.feedback = None;
        }
        let start = self.start_fn.clone();
        let generation = self.generation;
        let lookup = project_id.clone();
        let task =
            cx.background_executor().spawn(async move { (start)(&endpoint, &project_id, options) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.controlling.as_deref() == Some(lookup.as_str()) {
                    panel.controlling = None;
                }
                if panel.generation != generation
                    || panel.selected_project.as_ref() != Some(&lookup)
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.enter_team_chat();
                        panel.feedback_success(Message::WorkspaceTeamsStarted, cx);
                        panel.start_fetch(cx);
                    },
                    Err(message) => panel.feedback_error(FeedbackSource::Control, message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn stop_team(&mut self, cx: &mut Context<Self>) {
        if self.controlling.is_some() {
            return;
        }
        let project_id = match self.data.project.as_ref() {
            Some(project) => project.id.clone(),
            None => return,
        };
        let Some(endpoint) = self.endpoint.clone() else {
            self.feedback_error(FeedbackSource::Control, "hub endpoint unknown".to_owned());
            cx.notify();
            return;
        };
        self.controlling = Some(project_id.clone());
        self.control_starting = false;
        if self.feedback.as_ref().is_some_and(|feedback| {
            matches!(feedback.source, FeedbackSource::Control | FeedbackSource::Notice)
        }) {
            self.feedback = None;
        }
        let stop = self.stop_fn.clone();
        let generation = self.generation;
        let lookup = project_id.clone();
        let task = cx.background_executor().spawn(async move { (stop)(&endpoint, &project_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.controlling.as_deref() == Some(lookup.as_str()) {
                    panel.controlling = None;
                }
                if panel.generation != generation
                    || panel.data.project.as_ref().is_none_or(|project| project.id != lookup)
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsStopped, cx);
                        panel.start_fetch(cx);
                    },
                    Err(message) => panel.feedback_error(FeedbackSource::Control, message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Disband the project after the modal was confirmed. The hub closes member
    /// panes and removes the registry entry; a 502 partial keeps the registry so
    /// the user can retry, which is why the panel never sends `force`.
    pub(super) fn start_disband(
        &mut self,
        project_id: String,
        delete_bus: bool,
        cx: &mut Context<Self>,
    ) {
        if self.disbanding.is_some() || self.controlling.is_some() || self.hub_starting {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else {
            self.feedback_error(FeedbackSource::Notice, "hub endpoint unknown".to_owned());
            cx.notify();
            return;
        };
        self.disbanding = Some(project_id.clone());
        self.feedback = None;
        let disband = self.disband_fn.clone();
        let options = DisbandOptions { delete_bus, origin_pane_id: self.active_pane_id };
        let generation = self.generation;
        let lookup = project_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (disband)(&endpoint, &project_id, options) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.disbanding.as_deref() == Some(lookup.as_str()) {
                    panel.disbanding = None;
                }
                if panel.generation != generation {
                    return;
                }
                let language = crate::gpui_shell::config::ui_language(cx);
                let name = panel.disbanded_project_name(&lookup).unwrap_or_else(|| lookup.clone());
                match result {
                    Ok(report) if report.disbanded => {
                        let detail = disband_success_detail(language, &name, &report);
                        panel.after_disband(&lookup);
                        panel.feedback_success_detail(detail, cx);
                        panel.start_fetch(cx);
                    },
                    Ok(report) if report.already => {
                        panel.after_disband(&lookup);
                        panel.feedback_success_detail(
                            language.text(Message::WorkspaceTeamsDisbandAlready).to_owned(),
                            cx,
                        );
                        panel.start_fetch(cx);
                    },
                    Ok(report) => {
                        let detail = disband_partial_detail(language, &report);
                        panel.feedback_error(FeedbackSource::Notice, detail);
                        panel.start_fetch(cx);
                    },
                    Err(message) => {
                        let detail = language
                            .format(Message::WorkspaceTeamsDisbandFailed, &[("error", &message)]);
                        panel.feedback_error(FeedbackSource::Notice, detail);
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn disbanded_project_name(&self, project_id: &str) -> Option<String> {
        let project = self.data.project.as_ref().filter(|project| project.id == project_id)?;
        Some(if project.name.is_empty() { project.id.clone() } else { project.name.clone() })
    }

    /// Drop everything bound to a disbanded project so the panel falls back to
    /// the next matched repo (or the empty state) after the refresh.
    fn after_disband(&mut self, project_id: &str) {
        self.discussion_sidebar.remove(project_id);
        self.last_channels.remove(project_id);
        self.matches.retain(|matched| matched.project_id != project_id);
        self.selected_project = None;
        self.project_pinned = false;
        self.project_picker_open = false;
        self.data = TeamsSnapshot::default();
        self.reports.clear();
        self.reports_error = None;
        self.reports_loading = false;
        self.reports_task = None;
        self.expanded_job = None;
        self.approvals_expanded = false;
        self.disband_cancel_focus = None;
    }

    /// Success banner with an already-formatted step summary (disband). It
    /// fades out exactly like the static success notices.
    pub(super) fn feedback_success_detail(&mut self, detail: String, cx: &mut Context<Self>) {
        let key = detail.clone();
        let feedback =
            self.new_feedback(FeedbackKind::Success, FeedbackSource::Notice, detail, None);
        self.feedback = Some(feedback);
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(3000)).await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                // Same text still on screen: replace only this banner, never a
                // newer action's feedback.
                if panel.feedback.as_ref().is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Success && feedback.detail == key
                }) {
                    panel.feedback = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Ask the workspace to open the background hub terminal tab. The tab — not
    /// a detached child of this process — owns the hub, so no external console
    /// window is ever created and the log stays visible inside Pebrel.
    pub(super) fn start_hub(&mut self, cx: &mut Context<Self>) {
        if self.hub_starting {
            return;
        }
        self.hub_starting = true;
        self.feedback = None;
        cx.emit(OpenHubTabRequested);
        // Recover the button and refetch after the hub has had time to boot,
        // even if no workspace handled the event (e.g. a standalone panel).
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HUB_START_GRACE).await;
            let _ = this.update(cx, |panel, cx| {
                panel.hub_starting = false;
                if panel.generation == generation {
                    panel.start_fetch(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The workspace could not open the hub tab (e.g. orch.mjs is missing).
    pub(super) fn hub_tab_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.hub_starting = false;
        self.ephemeral.pending = None;
        self.feedback_warn(message, cx);
    }

    /// Open the project's TUI task board in a foreground tab. The launch is
    /// resolved here so a missing script surfaces as a banner instead of a dead
    /// tab; the workspace owns insertion and focus.
    pub(super) fn open_task_board(&mut self, project: &ProjectSummary, cx: &mut Context<Self>) {
        match crate::teams::board_tab_launch(project, crate::teams::default_home().as_deref()) {
            Ok(launch) => {
                let label =
                    if project.name.is_empty() { project.id.clone() } else { project.name.clone() };
                cx.emit(OpenBoardTabRequested { launch, name: format!("board/{label}") });
            },
            Err(message) => {
                self.feedback_warn(message, cx);
            },
        }
    }

    fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.history_expanded = !self.history_expanded;
        cx.notify();
    }

    pub(super) fn toggle_approvals_expanded(&mut self, cx: &mut Context<Self>) {
        self.approvals_expanded = !self.approvals_expanded;
        cx.notify();
    }

    pub(super) fn set_segment(
        &mut self,
        segment: Segment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.segment == segment {
            if segment == Segment::Messages {
                self.ensure_chat_input(window, cx);
                cx.notify();
            }
            return;
        }
        self.clear_chat_details(cx);
        self.sidebar_member_detail = None;
        self.in_conversation = false;
        self.segment = segment;
        match segment {
            Segment::Reports => self.load_reports(cx),
            Segment::Messages => self.ensure_chat_input(window, cx),
            _ => {},
        }
        cx.notify();
    }

    fn toggle_job(&mut self, job_id: String, cx: &mut Context<Self>) {
        self.expanded_job =
            if self.expanded_job.as_deref() == Some(job_id.as_str()) { None } else { Some(job_id) };
        cx.notify();
    }

    pub(super) fn toggle_offline_members(&mut self, cx: &mut Context<Self>) {
        self.offline_members_expanded = !self.offline_members_expanded;
        cx.notify();
    }

    fn toggle_report_run(&mut self, run_key: String, cx: &mut Context<Self>) {
        if !self.report_run_toggled.remove(&run_key) {
            self.report_run_toggled.insert(run_key);
        }
        cx.notify();
    }

    /// Start/stop one managed script. A circuit-open script is reset first so
    /// the single click can bring it back up; the guard keeps repeat clicks out
    /// until the hub answers.
    fn toggle_script(&mut self, project_id: String, script: ScriptItem, cx: &mut Context<Self>) {
        if !self.toggling_scripts.insert(script.id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let action = script_toggle_action(&script);
        let toggle = self.toggle_script_fn.clone();
        let script_id = script.id.clone();
        let generation = self.generation;
        let lookup = script_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (toggle)(&project_id, &script_id, action) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.toggling_scripts.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let message = match action {
                            ScriptAction::Start => Message::WorkspaceTeamsWatchersStarted,
                            ScriptAction::Stop => Message::WorkspaceTeamsWatchersStopped,
                            ScriptAction::ResetThenStart => {
                                Message::WorkspaceTeamsWatchersScriptReset
                            },
                        };
                        panel.feedback_success(message, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Control, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_recovery(&mut self, project_id: String, enabled: bool, cx: &mut Context<Self>) {
        if self.recovery_busy {
            return;
        }
        self.recovery_busy = true;
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let toggle = self.toggle_recovery_fn.clone();
        let generation = self.generation;
        let task = cx.background_executor().spawn(async move { (toggle)(&project_id, enabled) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.recovery_busy = false;
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let message = if enabled {
                            Message::WorkspaceTeamsWatchersRecoveryEnabled
                        } else {
                            Message::WorkspaceTeamsWatchersRecoveryDisabled
                        };
                        panel.feedback_success(message, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Control, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reset_recovery(&mut self, project_id: String, cx: &mut Context<Self>) {
        if self.recovery_busy {
            return;
        }
        self.recovery_busy = true;
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let reset = self.reset_recovery_fn.clone();
        let generation = self.generation;
        let task = cx.background_executor().spawn(async move { (reset)(&project_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.recovery_busy = false;
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsWatchersRecoveryReset, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Control, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Reports live outside the snapshot poll: fetch them on demand when the
    /// Reports segment is opened or explicitly refreshed.
    pub(super) fn load_reports(&mut self, cx: &mut Context<Self>) {
        if self.reports_loading {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        self.reports_loading = true;
        self.reports_error = None;
        let reports = self.reports_fn.clone();
        let generation = self.generation;
        let thread = self.chat_detail.is_open().then(|| self.active_thread_id());
        let request_project = project_id.clone();
        let task = cx.background_executor().spawn(async move { (reports)(&request_project) });
        self.reports_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation
                    || panel.data.project.as_ref().is_none_or(|project| project.id != project_id)
                    || thread.as_ref().is_some_and(|thread| &panel.active_thread_id() != thread)
                {
                    return;
                }
                panel.reports_loading = false;
                match result {
                    Ok(runs) => {
                        panel.reports = runs;
                        panel.reports_error = None;
                    },
                    Err(message) => panel.reports_error = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn open_document(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.emit(OpenDocumentRequested { path });
    }

    /// Open one report row. A plain Windows path keeps the existing native tab;
    /// a `\\wsl.localhost\` path is probed off the UI thread and falls back to a
    /// hub-proxied read-only preview when 9P is unreachable (spec §3.6.4).
    pub(super) fn open_report(&mut self, run_id: &str, file: &ReportFile, cx: &mut Context<Self>) {
        self.report_preview = None;
        self.report_loading = None;
        let Some(path) = report_host_path(file) else {
            self.report_preview = Some(ReportPreview {
                title: report_label(run_id, &file.name),
                body: String::new(),
                error: Some("report carries no openable path".to_owned()),
            });
            cx.notify();
            return;
        };
        if !is_wsl_unc(&path.to_string_lossy()) {
            // Windows-local (or hub-local) path: unchanged behaviour, no stat.
            cx.emit(OpenDocumentRequested { path });
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let name = file.name.clone();
        let run_id = run_id.to_owned();
        let label = report_label(&run_id, &name);
        let content = self.report_content_fn.clone();
        self.start_report_read(label, project_id, run_id, name, path, content, cx);
    }

    /// Background probe + hub proxy for one report. `host_path` is the WSL UNC
    /// path tried first; when 9P answers, the native document tab still opens.
    fn start_report_read(
        &mut self,
        label: String,
        project_id: String,
        run_id: String,
        name: String,
        host_path: PathBuf,
        content: TeamsReportContent,
        cx: &mut Context<Self>,
    ) {
        self.report_loading = Some(label.clone());
        let probe_label = label.clone();
        let task = cx.background_executor().spawn(async move {
            if host_path.is_file() {
                return ReportRead {
                    label: probe_label,
                    path: Some(host_path),
                    body: None,
                    error: None,
                };
            }
            match (content)(&project_id, &run_id, &name) {
                Ok(body) => {
                    ReportRead { label: probe_label, path: None, body: Some(body), error: None }
                },
                Err(error) => {
                    ReportRead { label: probe_label, path: None, body: None, error: Some(error) }
                },
            }
        });
        self.report_task = Some(cx.spawn(async move |this, cx| {
            let read = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.report_loading = None;
                match read {
                    ReportRead { path: Some(path), .. } => {
                        cx.emit(OpenDocumentRequested { path });
                    },
                    ReportRead { label, body, error, .. } => {
                        panel.report_preview = Some(ReportPreview {
                            title: label,
                            body: body.unwrap_or_default(),
                            error,
                        });
                    },
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// `project.bus/team.json`; `None` (buttons disabled) without a bus path.
    pub(super) fn team_json_path(&self) -> Option<PathBuf> {
        let project = self.data.project.as_ref()?;
        if project.bus.is_empty() {
            return None;
        }
        Some(Path::new(&project.bus).join("team.json"))
    }

    fn job_title(&self, member: &Member) -> Option<&str> {
        let id = member.current_job_id.as_deref()?;
        self.data.jobs.iter().find(|job| job.id == id).map(|job| job.title.as_str())
    }

    /// Pending approvals plus recoverable delivered-failed/blocked permission
    /// cards for the bound team. The fetcher already filters; the second pass
    /// keeps an injected fetcher from leaking another queue.
    fn pending_approvals(&self, project: &ProjectSummary) -> Vec<Approval> {
        self.data
            .approvals
            .iter()
            .filter(|approval| {
                approval.project_id == project.id && approval.is_actionable()
            })
            .cloned()
            .collect()
    }
}

/// One report open attempt, resolved off the UI thread: `path` means the host
/// file answered (native document tab), `body` means the hub proxied the text.
struct ReportRead {
    label: String,
    path: Option<PathBuf>,
    body: Option<String>,
    error: Option<String>,
}

/// `host_path` first: WSL reports carry the `\\wsl.localhost\…` form there and
/// keep the raw guest path in `path`. Both empty means the row is unopenable.
fn report_host_path(file: &ReportFile) -> Option<PathBuf> {
    let candidate = [file.host_path.as_deref(), Some(file.path.as_str())]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|path| !path.is_empty())?;
    Some(PathBuf::from(candidate))
}

fn report_label(run_id: &str, name: &str) -> String {
    match name.trim() {
        "" => run_id.to_owned(),
        name => name.to_owned(),
    }
}

/// Pane ids are non-negative integers; whether the pane exists is the hub's
/// call (the Runtime verifies the target before rewriting the binding).
pub(super) fn parse_pane_id(value: &str) -> Option<i64> {
    value.trim().parse::<i64>().ok().filter(|pane| *pane >= 0)
}

fn default_disband(
    endpoint: &HubEndpoint,
    project_id: &str,
    options: DisbandOptions,
) -> Result<DisbandResult, String> {
    HubClient::new(endpoint.clone())
        .disband_project(project_id, options)
        .map_err(|error| error.to_string())
}

// `state_color`/`is_active_state`/`is_terminal_state`/`risk_state`/`short_time`
// live in `format.rs`; `Feedback` and its banner text live in `feedback.rs`.
