//! Nebula - The GPU Enhanced Terminal.

#![warn(rust_2018_idioms, future_incompatible)]
#![deny(clippy::all, clippy::if_not_else, clippy::enum_glob_use)]
#![cfg_attr(clippy, deny(warnings))]
// With the default subsystem, 'console', windows creates an additional console
// window for the program.
// This is silently ignored on non-windows systems.
// See https://msdn.microsoft.com/en-us/library/4cc7ya5b.aspx for more details.
#![windows_subsystem = "windows"]

use std::error::Error;

#[cfg(windows)]
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

mod agent_env;
mod ai_agents;
mod ai_assistant;
mod ai_hook;
mod ai_providers;
mod ai_sessions;
mod app_icon;
mod assistant_answer;
mod atomic_file;
mod backup_remote;
mod bearer_token;
mod brand;
mod chemistry;
mod cli;
mod clipboard;
mod codex_config;
mod command_lenses;
mod completion;
mod completion_context;
mod config;
mod config_cli;
mod daemon;
mod directory_history;
#[cfg(feature = "gpui-shell")]
#[path = "product_ui/mod.rs"]
mod display;
mod document_io;
mod encrypted_backup;
mod file_uri;
mod font_install;
mod git_completion;
mod git_worktree;
#[cfg(feature = "gpui-shell")]
mod gpui_shell;
mod i18n;
#[cfg(feature = "gpui-shell")]
#[path = "product_input.rs"]
mod input;
mod input_types;
#[path = "i18n/outcomes.rs"]
mod localized_status;
mod logging;
mod luau;
#[cfg(target_os = "macos")]
mod macos;
mod markdown;
mod math;
mod migrate;
mod mobile_connection;
mod motion;
mod native_result_model;
mod native_view_cli;
mod nebula_history;
mod notify;
#[cfg(windows)]
mod panic;
mod platform;
mod plugins;
mod process_tree;
mod profile_environment;
mod profile_launch;
mod prompt_suggestions;
mod provider_test;
mod proxy_test;
mod recent_output;
mod remote_dirs;
mod render_cache;
#[cfg(feature = "gpui-shell")]
#[path = "product_renderer.rs"]
mod renderer;
#[cfg(feature = "gpui-shell")]
mod resource_monitor;
mod runtime_api;
mod runtime_exec;
mod saved_commands;
#[cfg(test)]
mod scientific_corpus;
mod scrollbar;
mod serial_session;
mod session;
mod shell_detect;
mod skills;
mod ssh;
mod ssh_credentials;
mod ssh_profiles;
mod ssh_prompt;
mod ssh_proxy;
mod ssh_session;
mod ssh_sftp;
mod string;
mod svn_status;
mod taskbar;
mod teams;
mod terminal_profiles;
mod text_document;
mod text_preview;
#[cfg(feature = "gpui-shell")]
pub(crate) mod theme_library;
mod tray;
mod update_check;
#[cfg(feature = "gpui-shell")]
mod update_download;
mod update_proxy;
mod ux;
#[cfg(feature = "gpui-shell")]
#[path = "product_window_context.rs"]
pub(crate) mod window_context;

use crate::cli::{Options, Subcommands};

fn main() -> Result<(), Box<dyn Error>> {
    #[cfg(all(target_os = "macos", feature = "gpui-shell"))]
    if crate::platform::distribution::UPDATES_ENABLED
        && let Some(code) = update_download::handoff::macos::run_helper_if_requested()
    {
        std::process::exit(code);
    }
    if let Some(code) = platform::ai_session_identity::run_helper_if_requested() {
        std::process::exit(code);
    }
    // No worker threads exist yet; import the new override names for legacy readers.
    unsafe { platform::environment::import_environment_aliases() };
    // OpenSSH AskPass reuses the GUI executable as a credential helper. It
    // must exit before CLI parsing or window initialization because ssh passes
    // the human-readable prompt as an argument, not as a Nebula subcommand.
    #[cfg(windows)]
    if let Some(code) = ssh_credentials::run_askpass_from_env() {
        std::process::exit(code);
    }

    boot_trace("main enter");

    // When linked with the windows subsystem windows won't automatically attach
    // to the console of the parent process, so we do it explicitly. This fails
    // silently if the parent has no console.
    //
    // Pipe redirection never needs the console API: the orchestrator daemon and
    // hook callers spawn CLI subcommands with `execFile`/pipes, and attaching
    // there can surface an ancestor console — on Windows 11 (Windows Terminal as
    // the default terminal) that is the periodic black window. Redirected
    // streams keep working on their inherited pipe handles either way.
    #[cfg(windows)]
    if !platform::startup::console::stdio_is_redirected() {
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    // Load command line options.
    let options = Options::new();
    #[cfg(feature = "gpui-shell")]
    platform::startup::instance::initialize(options.new_instance);
    if let Err(error) = pebrel_settings::migrate_legacy_data() {
        platform::startup::report_error(&error, options.subcommands.is_none());
        return Err(error.into());
    }
    #[cfg(windows)]
    panic::attach_handler();

    if options.subcommands.is_none()
        && let Err(error) = platform::startup::prepare_gui_process()
    {
        platform::startup::report_error(&error, true);
        return Err(error.into());
    }

    // 产品主窗：GPUI 作为 pebrel.exe 的 UI 层，从主线程直接进 GPUI
    // 消息循环。1.1.0 安装包 / 双击 / 资源管理器右键都走这里。
    //
    // mux probe 必须在 `run_shell` 之前：第二份 GUI 进程交给驻留实例
    // （ATTACH），不能再拉一套 PTY。
    #[cfg(feature = "gpui-shell")]
    if wants_gpui_shell(&options) {
        let terminal_options = &options.window_options.terminal_options;
        // `--shell <id>`（右键菜单「在 Pebrel 中打开（Ubuntu）」用它）一路带到
        // 首个标签；缺省仍然用设置里的默认 shell。
        let shell_id = terminal_options.shell_id();
        let requested_shell = terminal_options.command().map(Into::into).or_else(|| {
            crate::gpui_shell::workspace::shell_launch::startup_shell(shell_id.clone())
        });
        let initial_cwd = terminal_options.resolved_working_directory().and_then(|path| {
            platform::launch_directory::validate(
                path,
                platform::launch_directory::is_wsl(requested_shell.as_ref()),
            )
        });
        platform::startup::prepare_gui();
        let _log_file = logging::initialize(&options).expect("Unable to initialize logger");
        // 显式点名的 shell 解析不了就别开窗：悄悄换回默认 shell 是这条路径最该
        // 避免的失败（用户点的是 Ubuntu，拿到的却是 PowerShell）。校验排在交接
        // 之前，坏 id 不会被丢给驻留实例。
        if let Some(shell_id) = shell_id.as_deref()
            && let Err(error) =
                crate::gpui_shell::workspace::shell_launch::resolve_shell_id(shell_id)
        {
            platform::startup::report_error(&error, true);
            return Err(error.into());
        }
        #[cfg(windows)]
        if try_hand_over_to_resident(&options) {
            return Ok(());
        }
        // The first WSL pane spawns before any guest could answer; ask its guest
        // now, off this thread, so a running distribution has answered by then
        // (see `platform::wsl_guest_shell`). An explicit command opens no shell.
        if terminal_options.command().is_none() {
            let shell_id = shell_id.clone();
            platform::wsl_guest_shell::warm_up(move || {
                crate::gpui_shell::workspace::shell_launch::startup_shell(shell_id)
            });
        }
        gpui_shell::run_shell(
            initial_cwd,
            terminal_options.command(),
            shell_id,
            options.config_file.clone(),
            options.launched_at_login,
            terminal_options.hold,
        );
        return Ok(());
    }

    match options.subcommands {
        Some(Subcommands::Predict(options)) => {
            std::process::exit(prompt_suggestions::launcher::run(options))
        },
        Some(Subcommands::Ctl(options)) => runtime_api::run_cli(options)?,
        // Resource-verb commands are thin aliases over `ctl`, speaking the same
        // serialized protocol (see `runtime_api::shortcuts`).
        Some(Subcommands::Env(options)) => runtime_api::shortcuts::env(options)?,
        Some(Subcommands::Window(options)) => runtime_api::shortcuts::window(options)?,
        Some(Subcommands::Tab(options)) => runtime_api::shortcuts::tab(options)?,
        Some(Subcommands::Pane(options)) => runtime_api::shortcuts::pane(options)?,
        Some(Subcommands::Agent(options)) => runtime_api::shortcuts::agent(options)?,
        Some(Subcommands::Migrate(options)) => migrate::migrate(options),
        Some(Subcommands::Config(options)) => std::process::exit(config_cli::run(options)),
        Some(Subcommands::Plugin(options)) => std::process::exit(plugins::cli::run(options)),
        #[cfg(feature = "gpui-shell")]
        Some(Subcommands::Theme(options)) => {
            std::process::exit(theme_library::package::cli::run(options))
        },
        Some(Subcommands::View(options)) => std::process::exit(native_view_cli::run(options)),
        #[cfg(windows)]
        Some(Subcommands::NotifyTest) => std::process::exit(crate::notify::notify_test()),
        Some(Subcommands::SetupAi(options)) => {
            #[cfg(windows)]
            if let Some(distro) = &options.wsl {
                std::process::exit(crate::platform::wsl_hooks::setup_cli(
                    distro,
                    options.wsl_user.as_deref(),
                    options.remove,
                ));
            }
            #[cfg(not(windows))]
            if options.wsl.is_some() {
                return Err("--wsl requires a Windows host; use --ssh for remote setup".into());
            }
            if let Some(destination) = &options.ssh {
                std::process::exit(crate::ssh_session::setup_ai_cli(destination, options.remove));
            }
            std::process::exit(crate::ai_hook::setup_ai_cli(options.remove))
        },
        #[cfg(windows)]
        Some(Subcommands::Ssh(options)) => std::process::exit(crate::ssh::run(options.args)),
        None => {
            return Err("the requested launch mode requires the GPUI shell".into());
        },
    }

    Ok(())
}

/// Startup profiling: `PEBREL_BOOT_TRACE=1 pebrel` prints a per-stage
/// timeline to stderr, timed from process entry. First call sets t=0, so it
/// must be the first statement in `main`.
pub(crate) fn boot_trace(label: &str) {
    use std::sync::OnceLock;
    use std::time::Instant;
    static T0: OnceLock<Instant> = OnceLock::new();
    static ON: OnceLock<bool> = OnceLock::new();
    let t0 = *T0.get_or_init(Instant::now);
    if *ON.get_or_init(|| std::env::var_os("PEBREL_BOOT_TRACE").is_some()) {
        eprintln!("[boot +{:>7.1}ms] {label}", t0.elapsed().as_secs_f64() * 1000.0);
    }
}

/// `gpui-shell` 构建的 GUI 默认进 GPUI。子命令、daemon 和 ref-test
/// 不进入窗口循环。`--gpui` 只是显式同义开关。
#[cfg(feature = "gpui-shell")]
fn wants_gpui_shell(options: &Options) -> bool {
    if options.subcommands.is_some() || options.daemon || options.ref_test {
        return false;
    }
    true
}

/// Windows 单实例交接：普通启动或带工作目录、无 `-e` 时，先 ATTACH 到
/// 驻留进程，再 `tab.new`，避免第二份进程无声退出。
#[cfg(windows)]
fn try_hand_over_to_resident(options: &Options) -> bool {
    if platform::startup::instance::is_private() {
        return false;
    }
    let terminal_options = &options.window_options.terminal_options;
    // 这些入口从不交接；提前返回，避免为独立命令启动新增设置读取和目录检查。
    if options.daemon || terminal_options.command().is_some() || terminal_options.hold {
        return false;
    }
    let shell_id = terminal_options.shell_id();
    let settings = pebrel_settings::RuntimeSettings::load();
    let launch_dir = resident_launch_directory(terminal_options, &settings);
    if settings.windowing_behavior == pebrel_settings::WindowingBehaviorName::UseNew {
        return runtime_api::try_open_window_existing(launch_dir.as_deref(), shell_id.as_deref());
    }
    if launch_dir.is_none() && runtime_api::try_open_default_tab_existing(shell_id.as_deref()) {
        return true;
    }
    // Explorer 右键「在 Nebula 中打开」带着 --working-directory 走到这里。
    // 带目录、无 -e 命令的启动优先并入驻留实例——ATTACH 恢复窗口，再在
    // 其中打开定目录标签；没有驻留实例时照旧独立启动。
    if let Some(dir) = launch_dir
        && runtime_api::try_open_directory_existing(&dir, shell_id.as_deref())
    {
        return true;
    }
    false
}

fn resident_launch_directory(
    options: &cli::TerminalOptions,
    settings: &pebrel_settings::RuntimeSettings,
) -> Option<std::path::PathBuf> {
    #[cfg(feature = "gpui-shell")]
    let shell = options.command().map(Into::into).or_else(|| {
        crate::gpui_shell::workspace::shell_launch::startup_shell(
            options.shell_id().or_else(|| settings.shell.clone()),
        )
    });
    #[cfg(not(feature = "gpui-shell"))]
    let shell = options.command().map(Into::into);
    platform::startup::resident_launch_directory(
        options.resolved_working_directory(),
        settings,
        platform::launch_directory::is_wsl(shell.as_ref()),
    )
}

#[cfg(test)]
mod resident_launch_tests {
    use super::*;
    use clap::Parser as _;
    use pebrel_settings::{RawSettings, RuntimeSettings};

    #[test]
    fn ordinary_resident_launch_honors_the_configured_directory() {
        let directory = tempfile::Builder::new().prefix("pebrel 启动目录 ").tempdir().unwrap();
        let mut settings = RuntimeSettings::from_raw(&RawSettings::default());
        settings.startup_directory = Some(format!(" {} ", directory.path().display()));
        let options = Options::try_parse_from(["pebrel", "--gpui"]).unwrap();
        assert_eq!(
            resident_launch_directory(&options.window_options.terminal_options, &settings),
            Some(std::path::absolute(directory.path()).unwrap()),
        );
    }

    #[test]
    fn explicit_resident_directory_keeps_precedence_and_relative_resolution() {
        let directory = tempfile::tempdir().unwrap();
        let mut settings = RuntimeSettings::from_raw(&RawSettings::default());
        settings.startup_directory = Some(directory.path().to_string_lossy().into_owned());
        for args in [vec!["pebrel", "--working-directory", "."], vec!["pebrel", "."]] {
            let options = Options::try_parse_from(args).unwrap();
            assert_eq!(
                resident_launch_directory(&options.window_options.terminal_options, &settings),
                Some(std::env::current_dir().unwrap()),
            );
        }
        let missing = directory.path().join("missing");
        let mut options = cli::TerminalOptions::default();
        options.working_directory = Some(missing);
        assert_eq!(resident_launch_directory(&options, &settings), None);
    }

    #[test]
    fn unusable_startup_directory_keeps_the_launch_directory_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("file");
        std::fs::write(&file, "not a directory").unwrap();
        let mut settings = RuntimeSettings::from_raw(&RawSettings::default());
        for configured in [
            None,
            Some(String::new()),
            Some("   ".to_owned()),
            Some(directory.path().join("missing").to_string_lossy().into_owned()),
            Some(file.to_string_lossy().into_owned()),
        ] {
            settings.startup_directory = configured;
            assert_eq!(
                resident_launch_directory(&cli::TerminalOptions::default(), &settings),
                Some(std::env::current_dir().unwrap()),
            );
        }
    }
}
