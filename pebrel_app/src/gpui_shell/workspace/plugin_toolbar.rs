//! Windows title-bar buttons for explicitly authorized directory launchers.

use super::*;
use crate::gpui_shell::widgets::{TOOLBAR_BUTTON_SIZE, toolbar_button};
use crate::i18n::Message;
use super::teams_panel::TeamContext;
use crate::plugins::Grant;
use crate::plugins::directory::{Launcher, LauncherIcon, Target};
use crate::plugins::install::{Installed, Library};

#[derive(Clone)]
struct Entry {
    plugin_id: String,
    launcher: Launcher,
}

#[derive(Default)]
pub(super) struct State {
    entries: Vec<Entry>,
    launch: Option<gpui::Task<()>>,
}

impl State {
    pub(super) fn load_entries(&mut self, plugins: &[Installed]) {
        self.entries.clear();
        for plugin in plugins
            .iter()
            .filter(|plugin| plugin.enabled && plugin.grants.contains(&Grant::DirectoryLauncher))
        {
            self.entries.extend(
                plugin
                    .directory_launchers
                    .iter()
                    .cloned()
                    .map(|launcher| Entry { plugin_id: plugin.id.clone(), launcher }),
            );
        }
    }
}

fn team_directory_target(team: Option<&TeamContext>) -> Option<Target> {
    let team = team?;
    if let Some(distro) = team.wsl_distribution() {
        let directory = team.wsl_guest_root()?;
        return Some(Target::Wsl { distribution: distro.to_owned(), directory });
    }
    let root = team.root.trim();
    if root.is_empty() {
        return None;
    }
    let directory = std::path::PathBuf::from(root);
    directory.is_absolute().then_some(Target::Windows(directory))
}

impl NebulaWorkspace {
    fn plugin_directory_target(&self, cx: &App) -> Option<Target> {
        if self.settings_open {
            return None;
        }
        if self.chat_in_main() {
            let team = self.teams_panel()?.read(cx).active_team_context();
            return team_directory_target(team.as_ref());
        }
        let view = self.tabs.get(self.active)?.focused_view()?.read(cx);
        if view.ssh_destination.is_some() {
            return None;
        }
        let cwd = view.working_directory()?;
        if let Some(wsl) = self.active_wsl_cwd(cx) {
            return Some(Target::Wsl { distribution: wsl.distro, directory: wsl.guest });
        }
        let directory = std::path::PathBuf::from(cwd);
        (view.inherits_windows_host_token() && directory.is_absolute())
            .then_some(Target::Windows(directory))
    }

    pub(super) fn plugin_toolbar_width(&self) -> f32 {
        self.plugin_workspace.toolbar.entries.len() as f32
            * (TOOLBAR_BUTTON_SIZE + window_titlebar::TITLE_BAR_CONTROL_GAP)
    }

    #[cfg(all(test, feature = "gpui-test-support"))]
    pub(super) fn set_test_plugin_toolbar(&mut self, enabled: bool) {
        self.plugin_workspace.clear_test_load();
        self.plugin_workspace.toolbar.entries.clear();
        if enabled {
            self.plugin_workspace.toolbar.entries.push(Entry {
                plugin_id: "example.directory-launcher".into(),
                launcher: Launcher {
                    id: "open-directory".into(),
                    title: "Open Directory".into(),
                    icon: Some(LauncherIcon::FolderOpen),
                    executable: r"C:\Tools\viewer.exe".into(),
                    windows_args: Vec::new(),
                    wsl_args: None,
                },
            });
        }
    }

    pub(super) fn render_plugin_toolbar(&self, cx: &mut Context<Self>) -> Vec<Button> {
        let toolbar = &self.plugin_workspace.toolbar;
        if toolbar.entries.is_empty() {
            return Vec::new();
        }
        let target = self.plugin_directory_target(cx);
        let language = crate::gpui_shell::config::ui_language(cx);
        toolbar
            .entries
            .iter()
            .map(|entry| {
                let supported =
                    target.as_ref().is_some_and(|target| target.supports(&entry.launcher));
                let disabled = !supported || toolbar.launch.is_some();
                let id: SharedString =
                    format!("directory-launcher/{}/{}", entry.plugin_id, entry.launcher.id).into();
                let title: SharedString = entry.launcher.title.clone().into();
                let tooltip = if supported {
                    title.clone()
                } else {
                    language.text(Message::SettingsPluginsLauncherNoTarget).into()
                };
                let icon = match entry.launcher.icon.unwrap_or_default() {
                    LauncherIcon::ExternalLink => IconName::ExternalLink,
                    LauncherIcon::FolderOpen => IconName::FolderOpen,
                };
                let entry = entry.clone();
                toolbar_button(id.clone(), icon, disabled)
                    .debug_selector(move || id.to_string())
                    .aria_label(title)
                    .tooltip(tooltip)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_plugin_launcher(&entry, window, cx);
                    }))
            })
            .collect()
    }

    fn run_plugin_launcher(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        use crate::gpui_shell::toast::{ToastKind, toast};

        if self.plugin_workspace.toolbar.launch.is_some() {
            return;
        }
        let Some(target) =
            self.plugin_directory_target(cx).filter(|target| target.supports(&entry.launcher))
        else {
            toast(
                window,
                cx,
                ToastKind::Warning,
                workspace_ui_language().text(Message::SettingsPluginsLauncherNoTarget),
            );
            return;
        };
        let entry = entry.clone();
        let task = cx.background_executor().spawn(async move {
            Library::default().launch_directory(&entry.plugin_id, &entry.launcher, target)
        });
        self.plugin_workspace.toolbar.launch = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.plugin_workspace.toolbar.launch = None;
                if let Err(error) = result {
                    this.refresh_workspace_plugins(cx);
                    toast(
                        window,
                        cx,
                        ToastKind::Warning,
                        workspace_ui_language().format(
                            Message::SettingsPluginsLauncherFailed,
                            &[("error", &error.to_string())],
                        ),
                    );
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team(root: &str, runtime: Option<&str>, distro: Option<&str>) -> TeamContext {
        TeamContext {
            id: "team-one".into(),
            root: root.into(),
            runtime: runtime.map(str::to_owned),
            wsl_distro: distro.map(str::to_owned),
        }
    }

    #[test]
    fn team_directory_target_uses_the_selected_team_root() {
        let local = team(r"C:\work\repo", None, None);
        let Some(Target::Windows(directory)) = team_directory_target(Some(&local)) else {
            panic!("local team must target Windows");
        };
        assert_eq!(directory, std::path::PathBuf::from(r"C:\work\repo"));
    }

    #[test]
    fn wsl_team_directory_target_normalizes_the_guest_directory() {
        for root in [r"\\wsl.localhost\Ubuntu\home\me\repo\", r"\\wsl$\Ubuntu\home\me\repo", "/home/me/repo/"] {
            let wsl = team(root, Some("wsl"), Some("Ubuntu"));
            let Some(Target::Wsl { distribution, directory }) =
                team_directory_target(Some(&wsl))
            else {
                panic!("WSL team must target WSL: {root}");
            };
            assert_eq!(distribution, "Ubuntu");
            assert_eq!(directory, "/home/me/repo");
        }
    }

    #[test]
    fn team_directory_target_rejects_missing_or_invalid_context() {
        assert!(team_directory_target(None).is_none());
        assert!(team_directory_target(Some(&team("", None, None))).is_none());
        assert!(team_directory_target(Some(&team("relative/repo", None, None))).is_none());
        assert!(
            team_directory_target(Some(&team("/home/me/repo", Some("wsl"), None))).is_none()
        );
        assert!(team_directory_target(Some(&team(
            r"\\wsl.localhost\Other\home\me",
            Some("wsl"),
            Some("Ubuntu")
        )))
        .is_none());
    }
}
