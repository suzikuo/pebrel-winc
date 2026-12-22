//! Unified terminal-follow routing for the Teams panel.
//!
//! One selection function answers "which team does this terminal belong to?"
//! for active resolves, cached polls and no-resolve polls alike. Every layer
//! contributes evidence; API order and historical project ids are never used
//! as evidence.
//!
//! Layers, in order:
//! 1. explicit project id (missing id keeps the intent instead of falling through),
//! 2. unique valid member binding for the focused pane (legacy hubs without the
//!    bindings field may briefly reuse a fresh same-pane snapshot),
//! 3. deepest registered member worktree containing the cwd,
//! 4. deepest valid project root containing the cwd (exact root first, multi-root
//!    and hub-recognised worktree aliases included; a same-root tie prefers the
//!    unique running team, otherwise the options are shown),
//! 5. group fallback only when path evidence is empty and unambiguous: the unique
//!    running team whose root is confirmed valid, otherwise the group options.
//!
//! Root health is background data supplied by [`probe_root_health`]. Selection
//! itself is pure and never touches the filesystem, so render paths stay
//! non-blocking.

use crate::teams::{ProjectMatch, ProjectSummary};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long a legacy same-pane owner snapshot may stand in for a missing
/// `member_bindings` field. Once expired the snapshot is cleared.
pub(super) const PANE_SNAPSHOT_TTL: Duration = Duration::from_secs(20);

/// Background health of one registered root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RootHealth {
    /// Background probe confirmed the root directory exists.
    Valid,
    /// Background probe confirmed the root is gone or is not a directory.
    Invalid,
    /// Cannot be verified from this host (WSL/UNC/remote or another runtime).
    /// Such roots keep their manual-selection and path-following eligibility.
    Unverifiable,
}

/// Root health keyed by the raw registry root and by its canonical path key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RootHealthMap {
    entries: BTreeMap<String, RootHealth>,
}

impl RootHealthMap {
    pub(super) fn insert(&mut self, root: &str, health: RootHealth) {
        let trimmed = root.trim();
        if trimmed.is_empty() {
            return;
        }
        self.entries.insert(trimmed.to_owned(), health);
        self.entries.insert(root_key(trimmed), health);
    }

    /// Unknown roots default to [`RootHealth::Unverifiable`]: path evidence may
    /// use them, but group fallback only auto-selects a confirmed-valid root.
    fn get(&self, root: &str) -> RootHealth {
        let trimmed = root.trim();
        self.entries
            .get(trimmed)
            .copied()
            .or_else(|| self.entries.get(&root_key(trimmed)).copied())
            .unwrap_or(RootHealth::Unverifiable)
    }
}

fn root_key(raw: &str) -> String {
    match path_signature(raw) {
        Some(signature) => format!(
            "{:?}|{}|{}",
            signature.kind,
            signature.distro.unwrap_or_default(),
            signature.canonical
        ),
        None => format!("raw|{}", raw.trim().to_ascii_lowercase()),
    }
}

/// Probe root health off the render path. WSL/UNC/remote and cross-runtime
/// roots are never touched: they stay [`RootHealth::Unverifiable`] so the
/// renderer never wakes a distro or waits on 9P/network filesystems.
pub(super) fn probe_root_health(
    projects: &[ProjectSummary],
    matches: &[ProjectMatch],
) -> RootHealthMap {
    let mut health = RootHealthMap::default();
    for project in projects {
        let roots = project_roots(project);
        let worktrees = project
            .member_bindings
            .iter()
            .flatten()
            .filter_map(|member| member.worktree.as_deref());
        let aliases = matches
            .iter()
            .filter(|matched| matched.project_id == project.id)
            .filter_map(|matched| matched.matched_root.as_deref());
        for root in roots.iter().map(String::as_str).chain(worktrees).chain(aliases) {
            // Guest POSIX paths can point to unrelated local directories on a
            // Linux host. Only a host path can supply local health evidence.
            if project_path_signature(project, root).is_some_and(|sig| sig.kind != PathKind::Wsl) {
                health.insert(root, probe_one_root(root));
            }
        }
    }
    health
}

fn probe_one_root(root: &str) -> RootHealth {
    let trimmed = root.trim();
    if trimmed.is_empty() || is_wsl_unc(trimmed) {
        return RootHealth::Unverifiable;
    }
    let slashed = trimmed.replace('\\', "/");
    if slashed.starts_with("//") {
        return RootHealth::Unverifiable;
    }
    let windows_drive = slashed.as_bytes();
    let is_drive_path = windows_drive.len() >= 2
        && windows_drive[0].is_ascii_alphabetic()
        && windows_drive[1] == b':';
    if is_drive_path {
        if !cfg!(windows) {
            return RootHealth::Unverifiable;
        }
        return probe_local(Path::new(trimmed));
    }
    if slashed.starts_with('/') {
        if !cfg!(unix) {
            return RootHealth::Unverifiable;
        }
        return probe_local(Path::new(trimmed));
    }
    RootHealth::Unverifiable
}

fn probe_local(path: &Path) -> RootHealth {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => RootHealth::Valid,
        Ok(_) => RootHealth::Invalid,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => RootHealth::Invalid,
        Err(_) => RootHealth::Unverifiable,
    }
}

/// Snapshot of the pane's previous owner, used only while a legacy hub omits
/// `member_bindings`. Carries the pane identity and capture time so a pane
/// switch, reuse or timeout clears it.
#[derive(Clone, Debug)]
pub(in crate::gpui_shell::workspace) struct PaneOwnerSnapshot {
    pub project_id: String,
    pub pane_id: i64,
    pub pane_instance: gpui::EntityId,
    pub captured_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RouteSource {
    Explicit,
    PaneBinding,
    PaneSnapshot,
    MemberWorktree,
    ProjectRoot,
    GroupFallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RouteLevel {
    Worktree,
    ProjectRoot,
    Group,
}

/// One team offered to the user when evidence stays ambiguous.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RouteCandidate {
    pub project_id: String,
    pub name: String,
    pub root: String,
    pub state: String,
    pub group: Option<String>,
    pub health: RootHealth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RouteOutcome {
    Selected {
        project_id: String,
        source: RouteSource,
    },
    /// The explicitly selected project id vanished from the registry: keep the
    /// intent and ask the user to pick again.
    ExplicitMissing {
        project_id: String,
    },
    /// Evidence is tied (or group fallback cannot auto-pick): show options.
    Ambiguous {
        level: RouteLevel,
        candidates: Vec<RouteCandidate>,
    },
    Unresolved,
}

pub(super) struct RouteInput<'a> {
    pub cwd: Option<&'a Path>,
    pub pane_id: Option<i64>,
    pub pane_instance: Option<gpui::EntityId>,
    pub group: Option<&'a str>,
    pub explicit_project_id: Option<&'a str>,
    pub pane_snapshot: Option<&'a PaneOwnerSnapshot>,
    pub projects: &'a [ProjectSummary],
    /// Hub path evidence: the active resolve result or the cached matches from
    /// the last resolve. Group-fallback matches (`matched_root == None`) are
    /// ignored here; group fallback is re-evaluated locally with health data.
    pub hub_matches: &'a [ProjectMatch],
    pub health: &'a RootHealthMap,
    pub now: Instant,
}

/// One routed query result: the selection outcome plus the path evidence list
/// returned to the panel for cached polls and switch options.
pub(super) struct RoutedEvidence {
    pub outcome: RouteOutcome,
    pub matches: Vec<ProjectMatch>,
}

/// Resolve one fetch query from active-resolve matches, cached matches or local
/// evidence. Active resolve, cached polls and no-resolve polls all end in the
/// same [`select_terminal_project`] call.
pub(super) fn route_query(
    query: &super::fetch::TeamsFetchQuery,
    hub_matches: &[ProjectMatch],
    projects: &[ProjectSummary],
    health: &RootHealthMap,
    now: Instant,
) -> RoutedEvidence {
    let outcome = select_terminal_project(&RouteInput {
        cwd: query.cwd.as_deref(),
        pane_id: query.pane_id,
        pane_instance: query.pane_instance,
        group: query.group.as_deref(),
        explicit_project_id: query.project_id.as_deref(),
        pane_snapshot: query.pane_snapshot.as_ref(),
        projects,
        hub_matches,
        health,
        now,
    });
    let matches = path_matches(query.cwd.as_deref(), projects, hub_matches, health);
    RoutedEvidence { outcome, matches }
}

/// The single selection entry point shared by active resolve, cached polling
/// and no-resolve polling. D1's terminal menu can call this with the same
/// inputs to get the selected team or the ambiguity options.
pub(super) fn select_terminal_project(input: &RouteInput<'_>) -> RouteOutcome {
    // 1. Explicit selection always wins; a vanished id keeps its intent.
    if let Some(id) = input.explicit_project_id.map(str::trim).filter(|id| !id.is_empty()) {
        if input.projects.iter().any(|project| project.id == id) {
            return RouteOutcome::Selected {
                project_id: id.to_owned(),
                source: RouteSource::Explicit,
            };
        }
        return RouteOutcome::ExplicitMissing { project_id: id.to_owned() };
    }

    // 2. Focused pane binding, then the legacy same-pane snapshot.
    if let Some(pane) = input.pane_id.filter(|pane| *pane > 0) {
        match unique_pane_owner(input.projects, pane) {
            PaneBinding::Unique(project_id) => {
                return RouteOutcome::Selected {
                    project_id: project_id.to_owned(),
                    source: RouteSource::PaneBinding,
                };
            },
            PaneBinding::Ambiguous => {
                // Duplicate bindings are ambiguous: fall through to path evidence.
            },
            PaneBinding::None => {
                if let Some(snapshot) = input.pane_snapshot {
                    if snapshot_applies(input, snapshot, pane) {
                        return RouteOutcome::Selected {
                            project_id: snapshot.project_id.clone(),
                            source: RouteSource::PaneSnapshot,
                        };
                    }
                }
            },
        }
    }

    // 3 + 4. Path evidence, pure string work.
    let cwd_signature = input.cwd.and_then(|cwd| path_signature(&cwd.to_string_lossy()));
    let mut worktree_ambiguity: Option<Vec<RouteCandidate>> = None;
    if let Some(cwd_signature) = &cwd_signature {
        match worktree_route(input, cwd_signature) {
            WorktreeRoute::Selected(project_id) => {
                return RouteOutcome::Selected { project_id, source: RouteSource::MemberWorktree };
            },
            WorktreeRoute::Ambiguous(candidates) => worktree_ambiguity = Some(candidates),
            WorktreeRoute::None => {},
        }
        match root_route(input, cwd_signature) {
            RootRoute::Selected(project_id) => {
                return RouteOutcome::Selected { project_id, source: RouteSource::ProjectRoot };
            },
            RootRoute::Ambiguous(candidates) => {
                return RouteOutcome::Ambiguous { level: RouteLevel::ProjectRoot, candidates };
            },
            RootRoute::None => {},
        }
    }
    if let Some(candidates) = worktree_ambiguity {
        return RouteOutcome::Ambiguous { level: RouteLevel::Worktree, candidates };
    }

    // 5. Group fallback only without path candidates or unresolved path ambiguity.
    group_route(input)
}

/// Path evidence list for one cwd: every team whose root or hub-recognised
/// alias contains it, most specific root first. Deterministic by depth then
/// name/id, never by API order.
pub(super) fn path_matches(
    cwd: Option<&Path>,
    projects: &[ProjectSummary],
    hub_matches: &[ProjectMatch],
    health: &RootHealthMap,
) -> Vec<ProjectMatch> {
    let Some(cwd) = cwd else { return Vec::new() };
    let Some(cwd_signature) = path_signature(&cwd.to_string_lossy()) else {
        return Vec::new();
    };
    let candidates = cwd_candidates(&cwd_signature);
    let mut matched: Vec<(usize, ProjectMatch)> = projects
        .iter()
        .filter_map(|project| {
            let evidence =
                best_path_evidence(project, &cwd_signature, &candidates, hub_matches, health)?;
            Some((
                evidence.depth,
                ProjectMatch {
                    project_id: project.id.clone(),
                    name: project.name.clone(),
                    root: project.root.clone(),
                    matched_root: Some(evidence.root),
                },
            ))
        })
        .collect();
    matched.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.name.cmp(&right.1.name))
            .then_with(|| left.1.project_id.cmp(&right.1.project_id))
    });
    matched.into_iter().map(|(_, matched)| matched).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneBinding<'a> {
    Unique(&'a str),
    Ambiguous,
    None,
}

pub(super) fn unique_pane_owner(projects: &[ProjectSummary], pane: i64) -> PaneBinding<'_> {
    let mut owners = projects.iter().flat_map(|project| {
        project
            .member_bindings
            .iter()
            .flatten()
            .filter(move |binding| binding.pane_id == Some(pane))
            .map(move |_| project.id.as_str())
    });
    match (owners.next(), owners.next()) {
        (None, _) => PaneBinding::None,
        (Some(owner), None) => PaneBinding::Unique(owner),
        _ => PaneBinding::Ambiguous,
    }
}

fn snapshot_applies(input: &RouteInput<'_>, snapshot: &PaneOwnerSnapshot, pane: i64) -> bool {
    if snapshot.pane_id != pane || input.pane_instance != Some(snapshot.pane_instance) {
        return false;
    }
    let Some(project) = input.projects.iter().find(|project| project.id == snapshot.project_id)
    else {
        return false;
    };
    // Only a missing bindings field may borrow the previous snapshot. An
    // explicit list (including an empty one) clears it.
    if project.member_bindings.is_some() {
        return false;
    }
    input.now.saturating_duration_since(snapshot.captured_at) <= PANE_SNAPSHOT_TTL
}

enum WorktreeRoute {
    Selected(String),
    Ambiguous(Vec<RouteCandidate>),
    None,
}

fn worktree_route(input: &RouteInput<'_>, cwd_signature: &PathSignature) -> WorktreeRoute {
    let mut best_depth = 0usize;
    let mut best: Vec<usize> = Vec::new();
    for (index, project) in input.projects.iter().enumerate() {
        let Some(bindings) = project.member_bindings.as_ref() else { continue };
        let mut project_depth: Option<usize> = None;
        for binding in bindings {
            let Some(worktree) =
                binding.worktree.as_deref().map(str::trim).filter(|worktree| !worktree.is_empty())
            else {
                continue;
            };
            if root_health(input.health, project, worktree) == RootHealth::Invalid {
                continue;
            }
            let Some(signature) = project_path_signature(project, worktree) else { continue };
            if !signature_contains(&signature, cwd_signature) {
                continue;
            }
            let depth = signature.canonical.len();
            if project_depth.is_none_or(|current| depth > current) {
                project_depth = Some(depth);
            }
        }
        let Some(depth) = project_depth else { continue };
        if depth > best_depth {
            best_depth = depth;
            best.clear();
            best.push(index);
        } else if depth == best_depth {
            best.push(index);
        }
    }
    match best.len() {
        0 => WorktreeRoute::None,
        1 => WorktreeRoute::Selected(input.projects[best[0]].id.clone()),
        _ => WorktreeRoute::Ambiguous(sorted_candidates(
            best.into_iter().map(|index| candidate(&input.projects[index], input.health)).collect(),
        )),
    }
}

enum RootRoute {
    Selected(String),
    Ambiguous(Vec<RouteCandidate>),
    None,
}

fn root_route(input: &RouteInput<'_>, cwd_signature: &PathSignature) -> RootRoute {
    let candidates = cwd_candidates(cwd_signature);
    let mut ranked: Vec<(usize, PathEvidence)> = Vec::new();
    for (index, project) in input.projects.iter().enumerate() {
        let Some(evidence) = best_path_evidence(
            project,
            cwd_signature,
            &candidates,
            input.hub_matches,
            input.health,
        ) else {
            continue;
        };
        ranked.push((index, evidence));
    }
    let Some(best_rank) = ranked.iter().map(|(_, evidence)| (evidence.exact, evidence.depth)).max()
    else {
        return RootRoute::None;
    };
    let tied: Vec<_> = ranked
        .into_iter()
        .filter(|(_, evidence)| (evidence.exact, evidence.depth) == best_rank)
        .collect();
    let (first, evidence) = &tied[0];
    if tied.len() == 1 {
        return RootRoute::Selected(input.projects[*first].id.clone());
    }
    // Running state can disambiguate teams registered on the same root.
    let signature = project_path_signature(&input.projects[*first], &evidence.root);
    let same_root = tied.iter().all(|(index, evidence)| {
        project_path_signature(&input.projects[*index], &evidence.root) == signature
    });
    if same_root {
        let mut running = tied.iter().filter(|(index, _)| is_running(&input.projects[*index]));
        if let (Some((index, _)), None) = (running.next(), running.next()) {
            return RootRoute::Selected(input.projects[*index].id.clone());
        }
    }
    RootRoute::Ambiguous(sorted_candidates(
        tied.into_iter().map(|(index, _)| candidate(&input.projects[index], input.health)).collect(),
    ))
}

fn group_route(input: &RouteInput<'_>) -> RouteOutcome {
    let wanted = normalize_group(input.group.unwrap_or(""));
    if wanted.is_empty() {
        return RouteOutcome::Unresolved;
    }
    let same_group: Vec<usize> = input
        .projects
        .iter()
        .enumerate()
        .filter(|(_, project)| {
            project.group.as_deref().is_some_and(|group| normalize_group(group) == wanted)
        })
        .map(|(index, _)| index)
        .collect();
    if same_group.is_empty() {
        return RouteOutcome::Unresolved;
    }
    let eligible: Vec<usize> = same_group
        .iter()
        .copied()
        .filter(|&index| {
            let project = &input.projects[index];
            is_running(project)
                && project_roots(project)
                    .iter()
                    .any(|root| root_health(input.health, project, root) == RootHealth::Valid)
        })
        .collect();
    if eligible.len() == 1 {
        RouteOutcome::Selected {
            project_id: input.projects[eligible[0]].id.clone(),
            source: RouteSource::GroupFallback,
        }
    } else {
        RouteOutcome::Ambiguous {
            level: RouteLevel::Group,
            candidates: sorted_candidates(
                same_group
                    .into_iter()
                    .map(|index| candidate(&input.projects[index], input.health))
                    .collect(),
            ),
        }
    }
}

fn sorted_candidates(mut candidates: Vec<RouteCandidate>) -> Vec<RouteCandidate> {
    candidates.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.project_id.cmp(&b.project_id)));
    candidates
}

fn candidate(project: &ProjectSummary, health: &RootHealthMap) -> RouteCandidate {
    RouteCandidate {
        project_id: project.id.clone(),
        name: project.name.clone(),
        root: project.root.clone(),
        state: project.state.clone(),
        group: project.group.clone(),
        health: root_health(health, project, &project.root),
    }
}

fn is_running(project: &ProjectSummary) -> bool {
    project.ephemeral || project.state == "running"
}

fn normalize_group(raw: &str) -> String {
    raw.trim().to_lowercase()
}

fn root_health(health: &RootHealthMap, project: &ProjectSummary, root: &str) -> RootHealth {
    match project_path_signature(project, root) {
        Some(signature) if signature.kind != PathKind::Wsl => health.get(root),
        _ => RootHealth::Unverifiable,
    }
}

fn project_roots(project: &ProjectSummary) -> Vec<String> {
    let mut roots: Vec<_> = project.roots.iter()
        .map(|root| root.trim())
        .filter(|root| !root.is_empty())
        .map(str::to_owned)
        .collect();
    if roots.is_empty() && !project.root.trim().is_empty() {
        roots.push(project.root.trim().to_owned());
    }
    roots
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RegistryPathEvidence {
    root: String,
    roots: Vec<String>,
    bus: String,
    runtime: Option<String>,
    distro: Option<String>,
}

impl From<&ProjectSummary> for RegistryPathEvidence {
    fn from(project: &ProjectSummary) -> Self {
        let mut roots = project_roots(project);
        roots.sort_unstable();
        roots.dedup();
        Self {
            root: project.root.clone(),
            roots,
            bus: project.bus.clone(),
            runtime: project.runtime.clone(),
            distro: project.wsl_distro.clone(),
        }
    }
}

/// Resolve evidence includes aliases not listed verbatim in the registry.
/// Cache it only as long as the corresponding project's path inputs agree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gpui_shell::workspace) struct CachedHubMatch {
    pub(super) path: ProjectMatch,
    registry: RegistryPathEvidence,
}

pub(super) fn current_hub_matches(
    resolved: Option<Vec<ProjectMatch>>,
    cached: &[CachedHubMatch],
    projects: &[ProjectSummary],
) -> Vec<CachedHubMatch> {
    if let Some(matches) = resolved {
        return matches
            .into_iter()
            .filter_map(|path| {
                let project = projects.iter().find(|project| project.id == path.project_id)?;
                let matched_root = project_path_signature(project, path.matched_root.as_deref()?)?;
                let candidates = cwd_candidates(&matched_root);
                let registry = RegistryPathEvidence::from(project);
                // Resolve runs before the registry list. Bind the hit only if
                // its root (or the main checkout of its alias) is still registered.
                let still_registered = registry
                    .roots
                    .iter()
                    .filter_map(|root| project_path_signature(project, root))
                    .any(|root| candidates.contains(&root));
                still_registered.then_some(CachedHubMatch { path, registry })
            })
            .collect();
    }
    cached.iter()
        .filter(|entry| {
            projects.iter().find(|project| project.id == entry.path.project_id)
                .is_some_and(|project| RegistryPathEvidence::from(project) == entry.registry)
        })
        .cloned()
        .collect()
}

struct PathEvidence {
    root: String,
    exact: bool,
    depth: usize,
}

fn best_path_evidence(
    project: &ProjectSummary,
    cwd_signature: &PathSignature,
    cwd_candidates: &[PathSignature],
    hub_matches: &[ProjectMatch],
    health: &RootHealthMap,
) -> Option<PathEvidence> {
    let mut best: Option<PathEvidence> = None;
    let mut consider = |evidence: PathEvidence| {
        let better = match &best {
            None => true,
            Some(current) => (evidence.exact, evidence.depth) > (current.exact, current.depth),
        };
        if better {
            best = Some(evidence);
        }
    };

    // Local registry roots (multi-root aware, worktree sibling alias aware).
    for root in project_roots(project) {
        if root_health(health, project, &root) == RootHealth::Invalid {
            continue;
        }
        let Some(signature) = project_path_signature(project, &root) else { continue };
        if !cwd_candidates.iter().any(|candidate| signature_contains(&signature, candidate)) {
            continue;
        }
        consider(PathEvidence {
            exact: same_location(&signature, cwd_signature),
            depth: signature.canonical.len(),
            root,
        });
    }

    // Hub-returned root/alias evidence: active resolve or the cached matches.
    for matched in hub_matches.iter().filter(|matched| matched.project_id == project.id) {
        let Some(root) =
            matched.matched_root.as_deref().map(str::trim).filter(|root| !root.is_empty())
        else {
            // Group-fallback evidence (`matched_root == None`) is re-evaluated
            // by `group_route`, never used as a path match.
            continue;
        };
        if root_health(health, project, root) == RootHealth::Invalid {
            continue;
        }
        let Some(signature) = project_path_signature(project, root) else { continue };
        if !cwd_candidates.iter().any(|candidate| signature_contains(&signature, candidate)) {
            continue;
        }
        consider(PathEvidence {
            exact: same_location(&signature, cwd_signature),
            depth: signature.canonical.len(),
            root: root.to_owned(),
        });
    }
    best
}

fn cwd_candidates(cwd: &PathSignature) -> Vec<PathSignature> {
    let mut candidates = vec![cwd.clone()];
    if let Some(main) = worktree_main_canonical(&cwd.canonical) {
        candidates.push(cwd.with_canonical(main));
    }
    candidates
}

/// One cwd/root decomposed the same way `orch-hub`'s `wslPathKey` does, so the
/// panel and the hub agree on what "same repo" means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PathKind {
    Windows,
    Unc,
    Wsl,
    Posix,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PathSignature {
    pub(super) kind: PathKind,
    /// Lower-cased WSL distro; `None` for Windows and distro-less POSIX paths.
    pub(super) distro: Option<String>,
    /// Windows paths are lower-cased (NTFS is case-insensitive); WSL/POSIX keep
    /// their case because the Linux filesystem does not fold it.
    pub(super) canonical: String,
}

impl PathSignature {
    fn with_canonical(&self, canonical: String) -> Self {
        Self { kind: self.kind.clone(), distro: self.distro.clone(), canonical }
    }

    fn with_distro(&self, distro: Option<&str>) -> Self {
        match (self.kind.clone(), distro) {
            (PathKind::Posix, Some(distro)) => Self {
                kind: PathKind::Wsl,
                distro: Some(distro.to_ascii_lowercase()),
                canonical: self.canonical.clone(),
            },
            _ => self.clone(),
        }
    }
}

/// `true` for `\\wsl.localhost\<distro>\…` and `\\wsl$\<distro>\…`.
pub(super) fn is_wsl_unc(raw: &str) -> bool {
    let slashed = raw.trim().replace('\\', "/");
    let Some(rest) = slashed.strip_prefix("//") else { return false };
    let host = rest.split('/').next().unwrap_or_default().to_ascii_lowercase();
    host == "wsl.localhost" || host == "wsl$"
}

/// Decompose one raw path into its signature (spec §3.5 forms 1–5). Pure string
/// work: the whole point is that matching never touches the 9P redirect, which
/// is unreachable on some Win11 machines.
pub(super) fn path_signature(raw: &str) -> Option<PathSignature> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let slashed = text.replace('\\', "/");
    if let Some(rest) = slashed.strip_prefix("//") {
        let mut parts = rest.splitn(2, '/');
        let host = parts.next().unwrap_or_default().to_ascii_lowercase();
        if host != "wsl.localhost" && host != "wsl$" {
            let tail = parts.next()?;
            let (share, suffix) = tail.split_once('/').unwrap_or((tail, ""));
            if !valid_namespace_component(&host) || !valid_namespace_component(share) {
                return None;
            }
            let path = canonical_posix(suffix).to_lowercase();
            return Some(PathSignature {
                kind: PathKind::Unc,
                distro: None,
                canonical: format!(
                    "//{host}/{}{}",
                    share.to_lowercase(),
                    path.trim_end_matches('/')
                ),
            });
        }
        let mut tail = parts.next().unwrap_or_default().splitn(2, '/');
        let distro = tail.next().unwrap_or_default();
        if !valid_namespace_component(distro) {
            return None;
        }
        let guest = tail.next().unwrap_or_default();
        return Some(PathSignature {
            kind: PathKind::Wsl,
            distro: Some(distro.to_ascii_lowercase()),
            canonical: canonical_posix(guest),
        });
    }
    let bytes = slashed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &slashed[2..];
        // `F:relative` is drive-relative, not a root we can compare.
        if rest.is_empty() || rest.starts_with('/') {
            let drive = (bytes[0] as char).to_ascii_lowercase();
            return Some(PathSignature {
                kind: PathKind::Windows,
                distro: None,
                canonical: canonical_windows(drive, rest),
            });
        }
        return None;
    }
    if !slashed.starts_with('/') {
        return None;
    }
    // `/mnt/<盘>/…` is the Windows drive it automounts (spec §3.5 form 3).
    if let Some((drive, rest)) = wsl_mount_split(&slashed) {
        return Some(PathSignature {
            kind: PathKind::Windows,
            distro: None,
            canonical: canonical_windows(drive, rest),
        });
    }
    Some(PathSignature { kind: PathKind::Posix, distro: None, canonical: canonical_posix(text) })
}

pub(in crate::gpui_shell::workspace) fn terminal_wsl_path(
    distro: &str,
    guest: &str,
) -> std::path::PathBuf {
    if let Some((drive, rest)) = wsl_mount_split(guest) {
        if cfg!(windows) {
            return format!("{drive}:/{}", rest.trim_start_matches('/')).into();
        }
        return guest.into();
    }
    crate::shell_detect::wsl_unc_path(distro, guest)
}

fn wsl_mount_split(slashed: &str) -> Option<(char, &str)> {
    let suffix = slashed.strip_prefix("/mnt/")?;
    let bytes = suffix.as_bytes();
    let drive = *bytes.first()?;
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let rest = &suffix[1..];
    if rest.is_empty() || rest.starts_with('/') {
        Some(((drive as char).to_ascii_lowercase(), rest))
    } else {
        None
    }
}

fn canonical_windows(drive: char, rest: &str) -> String {
    format!("{drive}:{}", canonical_posix(rest).to_lowercase())
}

/// Collapse repeated separators and trailing slashes; the root stays `/`.
fn canonical_posix(path: &str) -> String {
    let mut components = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {},
            ".." => {
                components.pop();
            },
            segment => components.push(segment),
        }
    }
    format!("/{}", components.join("/"))
}

fn valid_namespace_component(component: &str) -> bool {
    !matches!(component, "" | "." | ".." | "?")
}

/// Match within a path namespace, including a WSL distribution or UNC share.
pub(super) fn signature_contains(parent: &PathSignature, child: &PathSignature) -> bool {
    parent.kind == child.kind
        && parent.distro == child.distro
        && canonical_contains(&parent.canonical, &child.canonical)
}

fn same_location(left: &PathSignature, right: &PathSignature) -> bool {
    left == right
}

fn canonical_contains(parent: &str, child: &str) -> bool {
    if parent == "/" {
        return child.starts_with('/');
    }
    if parent.ends_with('/') {
        return child.starts_with(parent);
    }
    child == parent
        || child.starts_with(parent) && child.as_bytes().get(parent.len()) == Some(&b'/')
}

/// `…/app-worktrees/dev` (or `…/app-wt/dev`) → the main repo's canonical path.
/// Worker tabs live in sibling worktrees, so without this the panel would lose
/// the team the moment a worker tab is focused (spec §3.5.3, R9).
fn worktree_main_canonical(canonical: &str) -> Option<String> {
    let parts: Vec<&str> = canonical.split('/').collect();
    let start = if canonical.starts_with("//") { 4 } else { 1 };
    for index in start..parts.len().saturating_sub(1) {
        let part = parts[index];
        let marker = part.strip_suffix("-worktrees").or_else(|| part.strip_suffix("-wt"));
        let Some(base) = marker.filter(|base| !base.is_empty()) else { continue };
        let mut rebuilt: Vec<&str> = parts[..index].to_vec();
        rebuilt.push(base);
        // Drop the worktree name that follows the marker component.
        rebuilt.extend(parts.iter().skip(index + 2));
        return Some(rebuilt.join("/"));
    }
    None
}

/// A root path as seen by one project: WSL projects may list guest-side POSIX
/// roots, so attach the project's distro for namespace isolation.
fn project_path_signature(project: &ProjectSummary, raw: &str) -> Option<PathSignature> {
    let signature = path_signature(raw)?;
    let distro = project.wsl_distro.as_deref().map(str::trim).filter(|distro| !distro.is_empty());
    Some(signature.with_distro(distro))
}

/// Longest registry root of `project` containing `cwd`, plus that root's
/// canonical length for the longest-prefix ordering. Kept for the pin/start
/// checks that only need to ask "does this cwd belong to this team?".
pub(super) fn match_project_roots(cwd: &Path, project: &ProjectSummary) -> Option<(String, usize)> {
    let child = path_signature(&cwd.to_string_lossy())?;
    let candidates = cwd_candidates(&child);
    let mut best: Option<(String, usize)> = None;
    for root in project_roots(project) {
        let Some(signature) = project_path_signature(project, &root) else { continue };
        if !candidates.iter().any(|candidate| signature_contains(&signature, candidate)) {
            continue;
        }
        let length = signature.canonical.len();
        if best.as_ref().is_none_or(|(_, longest)| length > *longest) {
            best = Some((root, length));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::teams::MemberBinding;

    fn project(id: &str, root: &str) -> ProjectSummary {
        let mut project = ProjectSummary::default();
        project.id = id.to_owned();
        project.name = id.to_owned();
        project.root = root.to_owned();
        project.roots = vec![root.to_owned()];
        project.state = "running".to_owned();
        project
    }

    fn binding(pane_id: Option<i64>, worktree: Option<&str>) -> MemberBinding {
        MemberBinding { pane_id, worktree: worktree.map(str::to_owned) }
    }

    fn hub_match(project_id: &str, matched_root: Option<&str>) -> ProjectMatch {
        ProjectMatch {
            project_id: project_id.to_owned(),
            name: project_id.to_owned(),
            root: matched_root.unwrap_or_default().to_owned(),
            matched_root: matched_root.map(str::to_owned),
        }
    }

    fn health(entries: &[(&str, RootHealth)]) -> RootHealthMap {
        let mut map = RootHealthMap::default();
        for (root, health) in entries {
            map.insert(root, *health);
        }
        map
    }

    fn input<'a>(
        projects: &'a [ProjectSummary],
        hub_matches: &'a [ProjectMatch],
        health: &'a RootHealthMap,
        cwd: Option<&'a str>,
        group: Option<&'a str>,
    ) -> RouteInput<'a> {
        RouteInput {
            cwd: cwd.map(Path::new),
            pane_id: None,
            pane_instance: None,
            group,
            explicit_project_id: None,
            pane_snapshot: None,
            projects,
            hub_matches,
            health,
            now: Instant::now(),
        }
    }

    fn selected(outcome: RouteOutcome) -> Option<(String, RouteSource)> {
        match outcome {
            RouteOutcome::Selected { project_id, source } => Some((project_id, source)),
            _ => None,
        }
    }

    fn candidate_ids(outcome: RouteOutcome) -> Vec<String> {
        match outcome {
            RouteOutcome::Ambiguous { candidates, .. } => {
                candidates.into_iter().map(|candidate| candidate.project_id).collect()
            },
            other => panic!("expected ambiguity, got {other:?}"),
        }
    }

    #[test]
    fn explicit_selection_wins_and_a_missing_id_keeps_the_intent() {
        let projects = vec![project("alpha", "/work/alpha")];
        let health = health(&[("/work/alpha", RootHealth::Valid)]);
        let matches = Vec::new();
        let mut route = input(&projects, &matches, &health, Some("/work/alpha/src"), None);
        route.explicit_project_id = Some("alpha");
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("alpha".to_owned(), RouteSource::Explicit))
        );
        route.explicit_project_id = Some("gone");
        assert_eq!(
            select_terminal_project(&route),
            RouteOutcome::ExplicitMissing { project_id: "gone".to_owned() }
        );
    }

    #[test]
    fn same_group_residual_first_in_api_order_does_not_steal_an_exact_root() {
        // The residual project sits first in the API order and in the same group.
        let projects =
            vec![project("residual", "/work/residual"), project("target", "/work/target")];
        let mut residual = projects[0].clone();
        residual.group = Some("pebrel".to_owned());
        let mut target = projects[1].clone();
        target.group = Some("pebrel".to_owned());
        let projects = vec![residual, target];
        let health =
            health(&[("/work/residual", RootHealth::Valid), ("/work/target", RootHealth::Valid)]);
        let matches = Vec::new();
        let route = input(&projects, &matches, &health, Some("/work/target/src"), Some("pebrel"));
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("target".to_owned(), RouteSource::ProjectRoot))
        );
    }

    #[test]
    fn registry_reorder_and_resolve_cache_paths_agree() {
        let mut a = project("a", "/work/a");
        a.group = Some("g".to_owned());
        let mut b = project("b", "/work/a/libs/b");
        b.group = Some("g".to_owned());
        let forward = vec![a.clone(), b.clone()];
        let reversed = vec![b.clone(), a.clone()];
        let health =
            health(&[("/work/a", RootHealth::Valid), ("/work/a/libs/b", RootHealth::Valid)]);
        let cwd = "/work/a/libs/b/src";
        let resolved =
            vec![hub_match("b", Some("/work/a/libs/b")), hub_match("a", Some("/work/a"))];
        let cached = resolved.clone();
        let no_resolve: Vec<ProjectMatch> = Vec::new();
        for projects in [&forward, &reversed] {
            for matches in [&resolved, &cached, &no_resolve] {
                let route = input(projects, matches, &health, Some(cwd), Some("g"));
                assert_eq!(
                    selected(select_terminal_project(&route)),
                    Some(("b".to_owned(), RouteSource::ProjectRoot)),
                    "same deepest root regardless of order or resolve cache"
                );
            }
        }
        // Hub alias evidence still selects when the local registry root is wider.
        let wide = vec![project("wide", "/work")];
        let hub_alias = vec![hub_match("wide", Some("/work/a/libs/b"))];
        let route = input(&wide, &hub_alias, &health, Some(cwd), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("wide".to_owned(), RouteSource::ProjectRoot))
        );
    }

    #[test]
    fn exact_root_allows_idle_and_offline_but_rejects_invalid_roots() {
        let mut idle = project("idle", "/work/idle");
        idle.state = "idle".to_owned();
        let mut offline = project("offline", "/work/offline");
        offline.state = "offline".to_owned();
        let projects = vec![idle, offline];
        let health_map =
            health(&[("/work/idle", RootHealth::Valid), ("/work/offline", RootHealth::Valid)]);
        let matches = Vec::new();
        for (cwd, expected) in [("/work/idle", "idle"), ("/work/offline/sub", "offline")] {
            let route = input(&projects, &matches, &health_map, Some(cwd), None);
            assert_eq!(
                selected(select_terminal_project(&route)).map(|(id, _)| id),
                Some(expected.to_owned())
            );
        }
        let invalid = health(&[("/work/idle", RootHealth::Invalid)]);
        let route = input(&projects, &matches, &invalid, Some("/work/idle"), None);
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
    }

    #[test]
    fn nested_and_similar_directories_match_whole_components() {
        let projects = vec![
            project("wide", "/work"),
            project("narrow", "/work/orch"),
            project("sibling", "/work/orchestra"),
        ];
        let health = health(&[
            ("/work", RootHealth::Valid),
            ("/work/orch", RootHealth::Valid),
            ("/work/orchestra", RootHealth::Valid),
        ]);
        let matches = Vec::new();
        let route = input(&projects, &matches, &health, Some("/work/orch/src"), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("narrow".to_owned(), RouteSource::ProjectRoot))
        );
        let route = input(&projects, &matches, &health, Some("/work/orchestra"), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("sibling".to_owned(), RouteSource::ProjectRoot))
        );
        // `/work/orch2` is not inside `/work/orch`; only the wide root matches.
        let route = input(&projects, &matches, &health, Some("/work/orch2"), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("wide".to_owned(), RouteSource::ProjectRoot))
        );
    }

    #[test]
    fn active_resolve_cached_and_no_resolve_queries_agree() {
        use super::super::fetch::TeamsFetchQuery;
        let projects = vec![project("wide", "/work"), project("narrow", "/work/orch")];
        let health = health(&[("/work", RootHealth::Valid), ("/work/orch", RootHealth::Valid)]);
        let resolved =
            vec![hub_match("narrow", Some("/work/orch")), hub_match("wide", Some("/work"))];
        let query = |resolve| TeamsFetchQuery {
            cwd: Some("/work/orch/src".into()),
            resolve,
            ..Default::default()
        };
        let now = Instant::now();
        let active = route_query(&query(true), &resolved, &projects, &health, now);
        let from_resolve = current_hub_matches(Some(resolved), &[], &projects);
        let cached = current_hub_matches(None, &from_resolve, &projects);
        let cached_paths: Vec<_> = cached.into_iter().map(|entry| entry.path).collect();
        let cached = route_query(&query(false), &cached_paths, &projects, &health, now);
        let no_resolve = route_query(&query(false), &[], &projects, &health, now);
        for routed in [&active, &cached, &no_resolve] {
            assert_eq!(
                selected(routed.outcome.clone()),
                Some(("narrow".to_owned(), RouteSource::ProjectRoot))
            );
            assert_eq!(routed.matches.first().map(|m| m.project_id.as_str()), Some("narrow"));
        }
        assert_eq!(active.matches, cached.matches);
        assert_eq!(cached.matches, no_resolve.matches);
    }

    #[test]
    fn fetch_poll_drops_removed_registry_root_but_retains_valid_hub_aliases() {
        use super::super::fetch::{TeamsFetchQuery, route_poll};

        let mut a = project("a", "/work/shared");
        a.roots.push("/work/a".into());
        let mut c = project("c", "/work/c");
        c.roots.push("/work/c-extra".into());
        let mut projects = vec![a, c];
        let mut query = TeamsFetchQuery {
            cwd: Some("/work/shared/src".into()), resolve: true, ..Default::default()
        };
        let alias_root = "/work/c-wt/dev";
        let alias_query = TeamsFetchQuery {
            cwd: Some("/work/c-wt/dev/src".into()),
            resolve: true,
            ..Default::default()
        };
        let probe = |_: &[ProjectSummary], _: &[ProjectMatch]| {
            health(&[
                ("/work/shared", RootHealth::Valid),
                ("/work/a", RootHealth::Valid),
                (alias_root, RootHealth::Valid),
            ])
        };
        let (initial, cache) = route_poll(
            &query, Some(vec![hub_match("a", Some("/work/shared"))]), &projects, probe,
        );
        assert_eq!(selected(initial.outcome), Some(("a".into(), RouteSource::ProjectRoot)));
        let alias_hit = ProjectMatch {
            root: "/work/c".into(),
            ..hub_match("c", Some(alias_root))
        };
        let (fresh_alias, alias_cache) =
            route_poll(&alias_query, Some(vec![alias_hit.clone()]), &projects, probe);
        assert_eq!(alias_cache.len(), 1);
        assert_eq!(alias_cache[0].path, alias_hit);

        // The old display root still exists on disk, but stopped being a
        // registry routing root when B took ownership.
        projects[0].roots = vec!["/work/a".into()];
        projects[1].roots.reverse();
        projects.insert(0, project("b", "/work/shared"));
        query.resolve = false;
        query.cached_matches = cache;
        let (poll, cache) = route_poll(&query, None, &projects, probe);
        let (uncached, _) = route_poll(&TeamsFetchQuery {
            cached_matches: Vec::new(), ..query.clone()
        }, None, &projects, probe);
        let (active, _) = route_poll(&TeamsFetchQuery {
            resolve: true, ..query.clone()
        }, Some(vec![hub_match("b", Some("/work/shared"))]), &projects, probe);
        assert_eq!(selected(poll.outcome.clone()), Some(("b".into(), RouteSource::ProjectRoot)));
        assert_eq!(poll.outcome, active.outcome);
        assert_eq!(poll.outcome, uncached.outcome);
        assert_eq!(poll.matches, uncached.matches);
        assert!(cache.is_empty());

        // The unrelated project's alias survives a reorder of its roots.
        let (cached_alias, _) = route_poll(&TeamsFetchQuery {
            resolve: false, cached_matches: alias_cache, ..alias_query
        }, None, &projects, probe);
        assert_eq!(selected(fresh_alias.outcome.clone()), Some(("c".into(), RouteSource::ProjectRoot)));
        assert_eq!(cached_alias.outcome, fresh_alias.outcome);
        assert_eq!(cached_alias.matches, vec![alias_hit]);
    }

    #[test]
    fn fetch_poll_rejects_resolve_hit_transferred_before_registry_list() {
        use super::super::fetch::{TeamsFetchQuery, route_poll};

        let a = project("a", "/work/shared");
        let stale = hub_match(&a.id, Some(&a.root));

        // Resolve has already returned. The newer registry retains A's display
        // root but lists /work/shared as an effective root only for idle B.
        let a = ProjectSummary { roots: vec!["/work/a".into()], ..a };
        let mut b = project("b", "/work/shared");
        b.state = "idle".into();
        let projects = [a, b];
        let probe = |_: &[ProjectSummary], _: &[ProjectMatch]| {
            health(&[("/work/shared", RootHealth::Valid), ("/work/a", RootHealth::Valid)])
        };
        let query = TeamsFetchQuery {
            cwd: Some("/work/shared/src".into()),
            resolve: true,
            ..Default::default()
        };
        let (active, cache) = route_poll(&query, Some(vec![stale]), &projects, probe);
        let poll_query = TeamsFetchQuery {
            resolve: false,
            cached_matches: cache.clone(),
            ..query
        };
        let (poll, poll_cache) = route_poll(&poll_query, None, &projects, probe);

        for routed in [active, poll] {
            assert_eq!(selected(routed.outcome), Some(("b".into(), RouteSource::ProjectRoot)));
            assert_eq!(routed.matches, vec![hub_match("b", Some("/work/shared"))]);
        }
        assert!(cache.is_empty());
        assert!(poll_cache.is_empty());
    }

    #[test]
    fn resolve_cache_checks_effective_root_and_alias_in_project_namespace() {
        let mut summary = project("a", "/work/repo");
        summary.wsl_distro = Some("Ubuntu".into());
        summary.roots.clear();
        for (matched_root, accepted) in [
            ("//wsl.localhost/ubuntu/work/repo/", true),
            ("//wsl$/Ubuntu/work/repo-worktrees/dev", true),
            ("//wsl$/Debian/work/repo-wt/dev", false),
            ("/work/repo/sub", false),
            ("/work/repo-alias", false),
        ] {
            let cache = current_hub_matches(
                Some(vec![hub_match("a", Some(matched_root))]),
                &[],
                std::slice::from_ref(&summary),
            );
            assert_eq!(!cache.is_empty(), accepted, "{matched_root}");
        }
    }

    #[test]
    fn longest_root_prefix_wins_and_unrelated_cwd_never_falls_back() {
        let projects = vec![project("wide", "/work"), project("narrow", "/work/orch")];
        let health = health(&[("/work", RootHealth::Valid), ("/work/orch", RootHealth::Valid)]);
        let matches = Vec::new();
        for (cwd, expected) in [
            ("/work/orch/src", Some("narrow")),
            ("/work", Some("wide")),
            ("/work/other", Some("wide")),
            ("/srv/other", None),
        ] {
            let route = input(&projects, &matches, &health, Some(cwd), None);
            assert_eq!(
                selected(select_terminal_project(&route)).map(|(id, _)| id),
                expected.map(str::to_owned),
                "{cwd}"
            );
        }
        let route = input(&projects, &matches, &health, None, None);
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
    }

    #[test]
    fn pane_binding_overrides_path_and_duplicates_fall_back_to_paths() {
        let mut owner = project("owner", "/work/owner");
        owner.member_bindings = Some(vec![binding(Some(42), None)]);
        let mut other = project("other", "/work/other");
        other.member_bindings = Some(vec![binding(Some(7), Some("/work/other/wt"))]);
        let projects = vec![owner, other];
        let health =
            health(&[("/work/owner", RootHealth::Valid), ("/work/other", RootHealth::Valid)]);
        let matches = Vec::new();
        let mut route = input(&projects, &matches, &health, Some("/work/other/wt/src"), None);
        route.pane_id = Some(42);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("owner".to_owned(), RouteSource::PaneBinding))
        );

        // Duplicate binding for the same pane is ambiguous and yields to path evidence.
        let mut duplicate = project("duplicate", "/work/other");
        duplicate.member_bindings = Some(vec![binding(Some(42), None)]);
        let projects = vec![projects[0].clone(), projects[1].clone(), duplicate];
        let mut route = input(&projects, &matches, &health, Some("/work/other/wt/src"), None);
        route.pane_id = Some(42);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("other".to_owned(), RouteSource::MemberWorktree))
        );

        // Explicit empty bindings never bind the pane.
        let mut empty = project("empty", "/work/owner");
        empty.member_bindings = Some(Vec::new());
        let projects = vec![empty];
        let mut route = input(&projects, &matches, &health, Some("/work/owner"), None);
        route.pane_id = Some(42);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("empty".to_owned(), RouteSource::ProjectRoot))
        );
    }

    #[test]
    fn legacy_pane_snapshot_is_brief_and_clears_on_switch_empty_or_timeout() {
        let mut legacy = project("legacy", "/work/legacy");
        legacy.member_bindings = None;
        let projects = vec![legacy];
        let health = health(&[("/work/legacy", RootHealth::Valid)]);
        let matches = Vec::new();
        let now = Instant::now();
        let pane_instance = gpui::EntityId::from(1);
        let snapshot = PaneOwnerSnapshot {
            project_id: "legacy".to_owned(), pane_id: 42, pane_instance, captured_at: now,
        };
        // cwd outside any root: only the fresh same-pane snapshot keeps the team.
        let mut route = input(&projects, &matches, &health, Some("/elsewhere"), None);
        route.pane_id = Some(42);
        route.pane_instance = Some(pane_instance);
        route.pane_snapshot = Some(&snapshot);
        route.now = now;
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("legacy".to_owned(), RouteSource::PaneSnapshot))
        );

        route.pane_id = Some(43);
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
        route.pane_id = Some(42);
        route.pane_instance = Some(gpui::EntityId::from(2));
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
        route.pane_instance = None;
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
        route.pane_instance = Some(pane_instance);

        // Timeout: cleared.
        route.now = now + PANE_SNAPSHOT_TTL + Duration::from_millis(1);
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);

        // Explicit empty bindings clear the snapshot.
        let mut empty = projects[0].clone();
        empty.member_bindings = Some(Vec::new());
        let projects = vec![empty];
        let route = RouteInput {
            cwd: Some(Path::new("/elsewhere")),
            pane_id: Some(42),
            pane_instance: Some(pane_instance),
            group: None,
            explicit_project_id: None,
            pane_snapshot: Some(&snapshot),
            projects: &projects,
            hub_matches: &matches,
            health: &health,
            now,
        };
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
    }

    #[test]
    fn worktree_beats_project_root_and_equal_depth_cross_team_defers_to_roots() {
        let mut worker = project("worker", "/repo");
        worker.member_bindings = Some(vec![binding(None, Some("/repo-wt/dev"))]);
        let mut host = project("host", "/repo-wt/dev/sub");
        host.member_bindings = Some(Vec::new());
        let projects = vec![worker, host];
        let health_map = health(&[
            ("/repo", RootHealth::Valid),
            ("/repo-wt/dev", RootHealth::Valid),
            ("/repo-wt/dev/sub", RootHealth::Valid),
        ]);
        let matches = Vec::new();
        let route = input(&projects, &matches, &health_map, Some("/repo-wt/dev/sub/file"), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("worker".to_owned(), RouteSource::MemberWorktree)),
            "member worktree ownership outranks a plain project root"
        );

        // Equal-depth worktrees for two teams fall through to project roots.
        let mut a = project("a", "/a");
        a.member_bindings = Some(vec![binding(None, Some("/shared/wt"))]);
        let mut b = project("b", "/b");
        b.member_bindings = Some(vec![binding(None, Some("/shared/wt"))]);
        let projects = vec![a, b];
        let health_map = health(&[
            ("/a", RootHealth::Valid),
            ("/b", RootHealth::Valid),
            ("/shared/wt", RootHealth::Valid),
        ]);
        let matches = vec![hub_match("b", Some("/shared/wt"))];
        let route = input(&projects, &matches, &health_map, Some("/shared/wt/src"), None);
        // No project root contains the worktree; hub root evidence disambiguates.
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("b".to_owned(), RouteSource::ProjectRoot))
        );
    }

    #[test]
    fn same_root_conflict_prefers_unique_running_else_shows_options() {
        let mut first = project("first", "/work/shared");
        first.state = "idle".to_owned();
        let mut second = project("second", "/work/shared");
        second.state = "running".to_owned();
        let projects = vec![first, second];
        let health = health(&[("/work/shared", RootHealth::Valid)]);
        let matches = Vec::new();
        let route = input(&projects, &matches, &health, Some("/work/shared/src"), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("second".to_owned(), RouteSource::ProjectRoot))
        );

        // Two running teams on the same root: options instead of API order.
        let mut both = projects.clone();
        both[0].state = "running".to_owned();
        let route = input(&both, &matches, &health, Some("/work/shared/src"), None);
        let mut options = candidate_ids(select_terminal_project(&route));
        options.sort();
        assert_eq!(options, vec!["first".to_owned(), "second".to_owned()]);
    }

    #[test]
    fn wsl_alias_distro_and_namespace_isolation() {
        let mut app = project("app", "\\\\wsl.localhost\\Ubuntu\\home\\a\\app");
        app.runtime = Some("wsl".to_owned());
        app.wsl_distro = Some("Ubuntu".to_owned());
        let mut other = project("other", "\\\\wsl.localhost\\Ubuntu-22.04\\home\\a\\app");
        other.runtime = Some("wsl".to_owned());
        other.wsl_distro = Some("Ubuntu-22.04".to_owned());
        let windows = project("win", "F:\\work\\app");
        let projects = vec![app, other, windows];
        let health = health(&[]);
        let matches = Vec::new();

        // Distro is case-insensitive and both UNC spellings agree.
        for cwd in
            ["\\\\wsl.localhost\\ubuntu\\home\\a\\app\\src", "\\\\wsl$\\Ubuntu\\home\\a\\app"]
        {
            let route = input(&projects, &matches, &health, Some(cwd), None);
            assert_eq!(
                selected(select_terminal_project(&route)).map(|(id, _)| id),
                Some("app".to_owned()),
                "{cwd}"
            );
        }
        // Windows and WSL/POSIX namespaces never cross.
        let route = input(&projects, &matches, &health, Some("F:\\work\\app"), None);
        assert_eq!(
            selected(select_terminal_project(&route)).map(|(id, _)| id),
            Some("win".to_owned())
        );
        let route = input(
            &projects,
            &matches,
            &health,
            Some("\\\\wsl.localhost\\Ubuntu\\home\\a\\app"),
            None,
        );
        assert_eq!(
            selected(select_terminal_project(&route)).map(|(id, _)| id),
            Some("app".to_owned())
        );
        // `/mnt/f/...` is the Windows drive it automounts.
        let route = input(&projects, &matches, &health, Some("/mnt/f/work/app/src"), None);
        assert_eq!(
            selected(select_terminal_project(&route)).map(|(id, _)| id),
            Some("win".to_owned())
        );

        // Guest-side POSIX root on a WSL project still respects its distro.
        let mut guest = project("guest", "/home/a/app");
        guest.runtime = Some("wsl".to_owned());
        guest.wsl_distro = Some("Ubuntu".to_owned());
        let projects = vec![guest];
        let route = input(
            &projects,
            &matches,
            &health,
            Some("\\\\wsl.localhost\\Ubuntu-22.04\\home\\a\\app"),
            None,
        );
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
        let route = input(
            &projects,
            &matches,
            &health,
            Some("\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\src"),
            None,
        );
        assert_eq!(
            selected(select_terminal_project(&route)).map(|(id, _)| id),
            Some("guest".to_owned())
        );
    }

    #[test]
    fn multi_root_and_hub_worktree_alias_are_recognised() {
        let mut multi = project("multi", "/work/app");
        multi.roots = vec!["/work/app".to_owned(), "/work/app/libs/shared".to_owned()];
        let projects = vec![multi];
        let health = health(&[
            ("/work/app", RootHealth::Valid),
            ("/work/app/libs/shared", RootHealth::Valid),
        ]);
        let matches = Vec::new();
        let route = input(&projects, &matches, &health, Some("/work/app/libs/shared/src"), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("multi".to_owned(), RouteSource::ProjectRoot))
        );
        // Worktree sibling alias maps back to the main checkout root.
        let route = input(&projects, &matches, &health, Some("/work/app-wt/dev/src"), None);
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("multi".to_owned(), RouteSource::ProjectRoot))
        );
    }

    #[test]
    fn group_fallback_requires_one_running_confirmed_valid_root() {
        let mut first = project("first", "/work/first");
        first.group = Some(" Pebrel ".to_owned());
        first.state = "idle".to_owned();
        let mut second = project("second", "/work/second");
        second.group = Some("pebrel".to_owned());
        let mut invalid = project("invalid", "/work/gone");
        invalid.group = Some("PEBREl".to_owned());
        let mut remote = project("remote", "\\\\wsl.localhost\\Ubuntu\\home\\a\\remote");
        remote.group = Some("pebrel".to_owned());
        remote.runtime = Some("wsl".to_owned());
        remote.wsl_distro = Some("Ubuntu".to_owned());
        let projects = vec![first, second, invalid, remote];
        let health = health(&[
            ("/work/first", RootHealth::Valid),
            ("/work/second", RootHealth::Valid),
            ("/work/gone", RootHealth::Invalid),
            ("\\\\wsl.localhost\\Ubuntu\\home\\a\\remote", RootHealth::Unverifiable),
        ]);
        let matches = Vec::new();
        // Group names ignore case and surrounding whitespace; only `second` is
        // the unique running team with a confirmed-valid root.
        let route = input(&projects, &matches, &health, Some("/unrelated"), Some("  pebrel  "));
        assert_eq!(
            selected(select_terminal_project(&route)),
            Some(("second".to_owned(), RouteSource::GroupFallback))
        );

        // Several running valid teams: options, never API order.
        let mut second = projects[1].clone();
        second.name = "second".to_owned();
        let mut first_running = projects[0].clone();
        first_running.state = "running".to_owned();
        let projects = vec![first_running, second];
        let route = input(&projects, &matches, &health, Some("/unrelated"), Some("pebrel"));
        let mut options = candidate_ids(select_terminal_project(&route));
        options.sort();
        assert_eq!(options, vec!["first".to_owned(), "second".to_owned()]);

        // Only an unverifiable remote running team: still offered for manual pick,
        // never auto-selected.
        let mut only_remote = project("remote", "\\\\wsl.localhost\\Ubuntu\\home\\a\\remote");
        only_remote.group = Some("pebrel".to_owned());
        only_remote.runtime = Some("wsl".to_owned());
        let projects = vec![only_remote];
        let route = input(&projects, &matches, &health, Some("/unrelated"), Some("pebrel"));
        assert_eq!(candidate_ids(select_terminal_project(&route)), vec!["remote".to_owned()]);
    }

    #[test]
    fn unresolved_path_ambiguity_blocks_group_fallback() {
        let mut a = project("a", "/work/shared");
        a.group = Some("g".to_owned());
        let mut b = project("b", "/work/shared");
        b.group = Some("g".to_owned());
        let mut c = project("c", "/work/c");
        c.group = Some("g".to_owned());
        c.state = "idle".to_owned();
        let projects = vec![a, b, c];
        let health = health(&[("/work/shared", RootHealth::Valid), ("/work/c", RootHealth::Valid)]);
        let matches = Vec::new();
        let route = input(&projects, &matches, &health, Some("/work/shared/src"), Some("g"));
        let mut options = candidate_ids(select_terminal_project(&route));
        options.sort();
        assert_eq!(options, vec!["a".to_owned(), "b".to_owned()]);
    }

    #[test]
    fn namespace_boundaries_and_dot_components_apply_to_root_and_worktree() {
        let mut unc = project("unc", r"\\Server\Share\Team");
        unc.member_bindings = Some(vec![binding(None, Some(r"\\Server\Share\Team\wt"))]);
        let local = project("local", "/home/member/team");
        let mut guest = project("guest", "/home/member/team");
        guest.wsl_distro = Some("Ubuntu".into());
        let projects = [unc, local, guest];
        let health = RootHealthMap::default();
        for (cwd, expected) in [
            (r"\\server\share\TEAM\src", Some(("unc", RouteSource::ProjectRoot))),
            (r"\\server\share\TEAM\wt\src", Some(("unc", RouteSource::MemberWorktree))),
            (r"\\server\share\TEAM\wt\..\src", Some(("unc", RouteSource::ProjectRoot))),
            (r"\\server\other\team\src", None),
            (r"\\server\share\team\..\elsewhere", None),
            (r"\\wsl$\Ubuntu\home\member\team", Some(("guest", RouteSource::ProjectRoot))),
            (r"\\wsl$\Other\home\member\team", None),
            ("/home/member/team", Some(("local", RouteSource::ProjectRoot))),
        ] {
            let route = input(&projects, &[], &health, Some(cwd), None);
            assert_eq!(
                selected(select_terminal_project(&route)),
                expected.map(|(id, source)| (id.into(), source)),
                "{cwd}"
            );
        }
    }

    #[test]
    fn stale_hub_matches_for_another_cwd_are_ignored() {
        let projects = vec![project("alpha", "/work/alpha")];
        let health = health(&[("/work/alpha", RootHealth::Valid)]);
        let stale = vec![hub_match("alpha", Some("/work/alpha"))];
        let route = input(&projects, &stale, &health, Some("/elsewhere"), None);
        assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
    }

    #[test]
    fn path_matches_are_deterministic_and_drop_invalid_roots() {
        let mut wide = project("wide", "/work");
        wide.name = "Wide".to_owned();
        let mut narrow = project("narrow", "/work/orch");
        narrow.name = "Narrow".to_owned();
        let mut gone = project("gone", "/work/orch/gone");
        gone.name = "Gone".to_owned();
        let projects = vec![wide, narrow, gone];
        let health = health(&[
            ("/work", RootHealth::Valid),
            ("/work/orch", RootHealth::Valid),
            ("/work/orch/gone", RootHealth::Invalid),
        ]);
        let matches = path_matches(Some(Path::new("/work/orch/src")), &projects, &[], &health);
        let ids: Vec<&str> = matches.iter().map(|m| m.project_id.as_str()).collect();
        assert_eq!(ids, vec!["narrow", "wide"]);
        assert_eq!(matches[0].matched_root.as_deref(), Some("/work/orch"));
    }
}
