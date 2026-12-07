//! Skills settings state: background scan/sync, hub probe and feedback.
//!
//! Rendering lives in `skills_view.rs`; this module only owns data and the
//! background tasks. A generation guards every async answer so an old scan or
//! sync cannot overwrite newer state after the user navigates away.

use super::*;
use crate::skills::{SkillCli, SkillSummary, SyncOutcome};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(super) struct ScannedSkills {
    pub skills: Vec<SkillSummary>,
    pub warnings: Vec<String>,
    pub targets: Vec<(SkillCli, PathBuf)>,
}

pub(super) type SkillsScan = Arc<dyn Fn() -> ScannedSkills + Send + Sync>;
pub(super) type SkillsSync = Arc<dyn Fn(&Path, &Path) -> Result<SyncOutcome, String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SyncFeedback {
    Copied { target: String },
    Unchanged { target: String },
    BackedUp { target: String, backup: String },
    Failed(String),
}

pub(super) struct SkillsState {
    pub skills: Vec<SkillSummary>,
    pub warnings: Vec<String>,
    pub targets: Vec<(SkillCli, PathBuf)>,
    pub loading: bool,
    pub loaded: bool,
    pub error: Option<String>,
    pub sequence: u64,
    pub scan_task: Option<Task<()>>,
    pub hub_online: bool,
    pub hub_loading: bool,
    pub hub_checked: bool,
    pub hub_url: Option<String>,
    pub hub_sequence: u64,
    pub hub_task: Option<Task<()>>,
    pub syncing: std::collections::HashSet<String>,
    pub feedback: Vec<(String, SyncFeedback)>,
    pub scan: SkillsScan,
    pub sync: SkillsSync,
}

impl SkillsState {
    pub(super) fn new() -> Self {
        Self {
            skills: Vec::new(),
            warnings: Vec::new(),
            targets: Vec::new(),
            loading: false,
            loaded: false,
            error: None,
            sequence: 0,
            scan_task: None,
            hub_online: false,
            hub_loading: false,
            hub_checked: false,
            hub_url: None,
            hub_sequence: 0,
            hub_task: None,
            syncing: std::collections::HashSet::new(),
            feedback: Vec::new(),
            scan: Arc::new(default_scan),
            sync: Arc::new(default_sync),
        }
    }

    pub(super) fn feedback_for(&self, key: &str) -> Option<&SyncFeedback> {
        self.feedback.iter().find(|(existing, _)| existing == key).map(|(_, feedback)| feedback)
    }

    pub(super) fn set_feedback(&mut self, key: String, feedback: SyncFeedback) {
        match self.feedback.iter_mut().find(|(existing, _)| *existing == key) {
            Some(entry) => entry.1 = feedback,
            None => self.feedback.push((key, feedback)),
        }
    }
}

impl Default for SkillsState {
    fn default() -> Self {
        Self::new()
    }
}

fn default_scan() -> ScannedSkills {
    let roots = match crate::platform::dirs::home_dir() {
        Some(home) => crate::skills::default_skill_roots(&home),
        None => return ScannedSkills { skills: Vec::new(), warnings: Vec::new(), targets: Vec::new() },
    };
    let report = crate::skills::scan_skills(&roots);
    let mut skills = report.skills;
    sort_skills(&mut skills);
    ScannedSkills { skills, warnings: report.warnings, targets: roots.optional }
}

fn default_sync(source: &Path, target_root: &Path) -> Result<SyncOutcome, String> {
    crate::skills::sync_skill(source, target_root).map_err(|error| format!("{error:?}"))
}

/// Official skills first, then a stable name/id order.
pub(super) fn sort_skills(skills: &mut [SkillSummary]) {
    skills.sort_by(|left, right| {
        right
            .official
            .cmp(&left.official)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.id.cmp(&right.id))
    });
}

pub(super) fn sync_key(id: &str, cli: SkillCli) -> String {
    format!("{id}:{cli:?}")
}

impl SettingsPane {
    pub(super) fn ensure_skills_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.skills.loaded && !self.skills.loading {
            self.refresh_skills(cx);
        }
        if !self.skills.hub_checked && !self.skills.hub_loading {
            self.refresh_skills_hub(cx);
        }
    }

    pub(super) fn refresh_skills(&mut self, cx: &mut Context<Self>) {
        self.skills.sequence = self.skills.sequence.wrapping_add(1);
        let sequence = self.skills.sequence;
        self.skills.loading = true;
        self.skills.error = None;
        let scan = self.skills.scan.clone();
        let task = cx.background_executor().spawn(async move { (scan)() });
        self.skills.scan_task = Some(cx.spawn(async move |this, cx| {
            let scanned = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.skills.sequence != sequence {
                    return;
                }
                this.skills.loading = false;
                this.skills.loaded = true;
                let mut skills = scanned.skills;
                sort_skills(&mut skills);
                this.skills.skills = skills;
                this.skills.warnings = scanned.warnings;
                this.skills.targets = scanned.targets;
                if this.skills.skills.is_empty() && !this.skills.warnings.is_empty() {
                    this.skills.error = Some(this.skills.warnings.join("\n"));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn refresh_skills_hub(&mut self, cx: &mut Context<Self>) {
        self.skills.hub_sequence = self.skills.hub_sequence.wrapping_add(1);
        let sequence = self.skills.hub_sequence;
        self.skills.hub_loading = true;
        let task = cx.background_executor().spawn(async {
            let endpoint = crate::teams::discover_hub(crate::teams::default_home().as_deref())
                .unwrap_or_else(|| crate::teams::HubEndpoint {
                    url: "http://127.0.0.1:4318".to_owned(),
                });
            let online = crate::teams::HubClient::new(endpoint.clone()).probe();
            (endpoint.url, online)
        });
        self.skills.hub_task = Some(cx.spawn(async move |this, cx| {
            let (url, online) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.skills.hub_sequence != sequence {
                    return;
                }
                this.skills.hub_loading = false;
                this.skills.hub_checked = true;
                this.skills.hub_online = online;
                this.skills.hub_url = Some(url);
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn sync_skill_to(
        &mut self,
        skill: SkillSummary,
        cli: SkillCli,
        target_root: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let key = sync_key(&skill.id, cli);
        let Some(source) = skill.path.parent().map(Path::to_path_buf) else {
            self.skills.set_feedback(
                key,
                SyncFeedback::Failed("skill path has no parent directory".to_owned()),
            );
            cx.notify();
            return;
        };
        if !self.skills.syncing.insert(key.clone()) {
            return;
        }
        let sync = self.skills.sync.clone();
        let target = target_root.clone();
        let display_target = target.clone();
        let sequence = self.skills.sequence;
        let task = cx.background_executor().spawn(async move { (sync)(&source, &target) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.skills.syncing.remove(&key);
                if this.skills.sequence != sequence {
                    return;
                }
                this.skills.set_feedback(key, feedback_for_sync(result, &display_target));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

pub(super) fn feedback_for_sync(
    result: Result<SyncOutcome, String>,
    target_root: &Path,
) -> SyncFeedback {
    let target = target_root.display().to_string();
    match result {
        Ok(SyncOutcome::Copied) => SyncFeedback::Copied { target },
        Ok(SyncOutcome::Unchanged) => SyncFeedback::Unchanged { target },
        Ok(SyncOutcome::BackedUp { backup }) => {
            SyncFeedback::BackedUp { target, backup: backup.display().to_string() }
        },
        Err(error) => SyncFeedback::Failed(error),
    }
}
