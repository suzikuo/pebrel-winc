//! 安装库与兼容回执：授权、只复制声明文件、启停、卸载，以及旧版主题/工作区清单的兼容。

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::install::Library;
use super::package::Grant;
use super::*;

const MANIFEST: &str = r#"
manifest_version = 1
api_version = 1
id = "example.ocean"
name = "Ocean"
version = "1.0.0"
entry = "init.luau"
[[commands]]
id = "generate"
title = "Generate Ocean"
handler = "generate"
output = "theme"
"#;

const SOURCE: &str = r##"
return {
    generate = function(ctx, args)
        return { base = "Nord", name = "Ocean", terminal = { background = "#001122" } }
    end,
}
"##;

fn write_package(directory: &Path, manifest: &str, source: &str) {
    fs::write(directory.join("plugin.toml"), manifest).unwrap();
    fs::write(directory.join("init.luau"), source).unwrap();
}

fn fixture() -> (tempfile::TempDir, tempfile::TempDir, Library) {
    let source = tempfile::tempdir().unwrap();
    write_package(source.path(), MANIFEST, SOURCE);
    let config = tempfile::tempdir().unwrap();
    let library = Library::new(config.path().join("plugins"));
    (source, config, library)
}

const DIRECTORY_LAUNCHER: &str = r#"
manifest_version = 1
api_version = 1
id = "example.directory-launcher"
name = "Directory Viewer"
version = "1.0.0"

[[directory_launchers]]
id = "open-directory"
title = "Open Directory"
executable = 'C:\Tools\viewer.exe'
windows_args = ["--open", "."]
wsl_args = ["--wsl", "{distribution}", "{directory}"]
"#;

#[test]
fn directory_launchers_require_approval_and_reject_changed_arguments() {
    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join("plugin.toml"), DIRECTORY_LAUNCHER).unwrap();
    let config = tempfile::tempdir().unwrap();
    let root = config.path().join("plugins");
    let library = Library::new(&root);
    let id = "example.directory-launcher";

    assert_eq!(library.install(source.path(), &[]).unwrap_err().code, "grant_required");
    let installed = library.install(source.path(), &[Grant::DirectoryLauncher]).unwrap();
    assert_eq!(installed.directory_launchers.len(), 1);
    assert!(installed.theme_commands.is_empty());
    library.set_enabled(id, false).unwrap();
    #[cfg(all(windows, feature = "gpui-shell"))]
    assert_eq!(
        library
            .launch_directory(
                id,
                &installed.directory_launchers[0],
                super::directory::Target::Windows(config.path().to_owned()),
            )
            .unwrap_err()
            .code,
        "plugin_disabled",
    );
    library.set_enabled(id, true).unwrap();

    let changed = DIRECTORY_LAUNCHER.replace("--open", "--changed");
    fs::write(root.join(id).join("plugin.toml"), changed).unwrap();
    assert_eq!(library.open_enabled(id).unwrap_err().code, "invalid_install");
    assert_eq!(library.list().unwrap().broken[0].id, id);
}

#[cfg(feature = "gpui-shell")]
#[test]
fn interactive_install_rejects_a_different_launcher_than_the_user_reviewed() {
    let source = tempfile::tempdir().unwrap();
    let manifest = source.path().join("plugin.toml");
    fs::write(&manifest, DIRECTORY_LAUNCHER).unwrap();
    let reviewed = Library::inspect(source.path()).unwrap();
    fs::write(&manifest, DIRECTORY_LAUNCHER.replace("viewer.exe", "other.exe")).unwrap();
    let config = tempfile::tempdir().unwrap();
    let library = Library::new(config.path().join("plugins"));

    assert_eq!(
        library.install_reviewed(source.path(), &reviewed).unwrap_err().code,
        "package_changed"
    );
    assert!(library.list().unwrap().plugins.is_empty());
}

#[test]
fn malformed_directory_launchers_fail_manifest_checks() {
    let source = tempfile::tempdir().unwrap();
    for manifest in [
        DIRECTORY_LAUNCHER.replace(r"C:\Tools\viewer.exe", "viewer.exe"),
        DIRECTORY_LAUNCHER.replace("viewer.exe", "viewer.cmd"),
        DIRECTORY_LAUNCHER.replace("{directory}", "{distribution}"),
        DIRECTORY_LAUNCHER.replace("{directory}", "--dir={directory}"),
    ] {
        fs::write(source.path().join("plugin.toml"), manifest).unwrap();
        assert_eq!(Library::inspect(source.path()).unwrap_err().code, "invalid_directory_launcher");
    }
}

#[cfg(feature = "gpui-shell")]
#[test]
fn workspace_menu_requires_a_current_receipt_and_reviewed_legacy_source() {
    let source = tempfile::tempdir().unwrap();
    let manifest = include_str!("../../examples/plugins/workspace-tabs/plugin.toml");
    let script = include_str!("../../examples/plugins/workspace-tabs/init.luau");
    write_package(source.path(), manifest, script);
    let config = tempfile::tempdir().unwrap();
    let root = config.path().join("plugins");
    let library = Library::new(&root);
    let id = "example.workspace-tabs";
    let reviewed = Library::inspect(source.path()).unwrap();
    assert_eq!(reviewed.requested, [Grant::WorkspaceUi]);
    assert_eq!(library.install(source.path(), &[]).unwrap_err().code, "grant_required");
    write_package(source.path(), manifest, "return {}\n");
    assert_eq!(
        library.install_reviewed(source.path(), &reviewed).unwrap_err().code,
        "package_changed"
    );
    write_package(source.path(), manifest, script);
    let installed = library.install_reviewed(source.path(), &reviewed).unwrap();
    let approval = installed.workspace_approval.as_deref().unwrap();
    assert_eq!(installed.workspace_commands.len(), 3);
    let context = || {
        json!({
            "tab": {"id": "fixture-tab", "title": "Deploy", "active": false},
            "groups": [{"id": "7", "name": "Work"}],
        })
        .as_object()
        .unwrap()
        .clone()
    };
    assert_eq!(
        library.workspace_tab_action(id, approval, "mark-tab", context()).unwrap_err().code,
        "luau_unavailable",
    );
    library.set_enabled(id, false).unwrap();
    assert_eq!(
        library.workspace_tab_action(id, approval, "mark-tab", context()).unwrap_err().code,
        "plugin_disabled"
    );
    library.set_enabled(id, true).unwrap();
    fs::write(root.join(id).join("init.luau"), "return {}\n").unwrap();
    assert_eq!(
        library.workspace_tab_action(id, approval, "mark-tab", context()).unwrap_err().code,
        "invalid_install"
    );
    library.install(source.path(), &[Grant::WorkspaceUi]).unwrap();
    assert_eq!(
        library.workspace_tab_action(id, "stale-approval", "mark-tab", context()).unwrap_err().code,
        "workspace_changed"
    );
}

#[test]
fn scratch_terminal_is_an_explicit_reviewed_workspace_contribution() {
    let source = tempfile::tempdir().unwrap();
    let manifest = include_str!("../../examples/plugins/scratch-terminal/plugin.toml");
    fs::write(source.path().join("plugin.toml"), manifest).unwrap();
    let config = tempfile::tempdir().unwrap();
    let root = config.path().join("plugins");
    let library = Library::new(&root);
    let id = "local.scratch-terminal";

    assert_eq!(Library::inspect(source.path()).unwrap().requested, [Grant::WorkspaceUi]);
    assert_eq!(library.install(source.path(), &[]).unwrap_err().code, "grant_required");
    let installed = library.install(source.path(), &[Grant::WorkspaceUi]).unwrap();
    assert!(installed.workspace.unwrap().scratch_terminal);
    library.set_enabled(id, false).unwrap();
    assert!(!library.list().unwrap().plugins[0].enabled);
    fs::write(
        root.join(id).join("plugin.toml"),
        format!("{manifest}\n[workspace.sidebar]\nsection_gap = 4\n"),
    )
    .unwrap();
    let listing = library.list().unwrap();
    assert!(listing.plugins.is_empty());
    assert_eq!(listing.broken.len(), 1);
}

#[test]
fn workspace_manifest_validates_style_and_menu_references() {
    let source = tempfile::tempdir().unwrap();
    let fixture = include_str!("../../examples/plugins/workspace-tabs/plugin.toml");
    for (manifest, expected) in [
        (fixture.replace("tab_height = 36", "tab_height = 16"), "invalid_workspace_style"),
        (fixture.replace("\"mark-tab\",", "\"undeclared\","), "invalid_workspace_menu"),
    ] {
        write_package(source.path(), &manifest, "return {}\n");
        assert_eq!(Library::inspect(source.path()).unwrap_err().code, expected);
    }
}

#[test]
fn install_requires_every_requested_grant_before_touching_the_library() {
    let (source, config, library) = fixture();
    let error = library.install(source.path(), &[]).unwrap_err();
    assert_eq!(error.code, "grant_required");
    assert_eq!(error.details.unwrap()["missing"], json!(["theme_library"]));
    assert!(!config.path().join("plugins/example.ocean").exists());
    assert!(library.list().unwrap().plugins.is_empty());
}

#[test]
fn install_copies_only_declared_files_and_records_host_state() {
    let (source, config, library) = fixture();
    fs::write(source.path().join("secret.txt"), "not declared").unwrap();
    fs::write(source.path().join("pebrel-install.json"), r#"{"enabled":true}"#).unwrap();
    let plugin = library.install(source.path(), &[Grant::ThemeLibrary]).unwrap();
    assert!(plugin.enabled);
    assert_eq!(plugin.grants, vec![Grant::ThemeLibrary]);
    assert_eq!(plugin.theme_commands[0].id, "generate");
    let installed = config.path().join("plugins/example.ocean");
    let mut files: Vec<_> = fs::read_dir(&installed)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["init.luau", "pebrel-install.json", "plugin.toml"]);
    let receipt: Value =
        serde_json::from_slice(&fs::read(installed.join("pebrel-install.json")).unwrap()).unwrap();
    assert_eq!(receipt["grants"], json!(["theme_library"]));
    assert_eq!(library.list().unwrap().plugins, vec![plugin]);
}

#[test]
fn legacy_theme_grant_receipt_still_lists_installed_plugin() {
    let (source, config, library) = fixture();
    library.install(source.path(), &[Grant::ThemeLibrary]).unwrap();
    let receipt = config.path().join("plugins/example.ocean/pebrel-install.json");
    let mut value: Value =
        serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    value["grants"] = json!(["theme_library"]);
    fs::write(&receipt, serde_json::to_vec(&value).unwrap()).unwrap();
    let plugin = library.load("example.ocean").unwrap();
    assert_eq!(plugin.grants, vec![Grant::ThemeLibrary]);
    assert_eq!(plugin.bundled_themes, 0);
}

#[test]
fn unrequested_grants_are_not_recorded() {
    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join("plugin.toml"), MANIFEST.replace("output = \"theme\"", ""))
        .unwrap();
    fs::write(source.path().join("init.luau"), SOURCE).unwrap();
    let config = tempfile::tempdir().unwrap();
    let library = Library::new(config.path().join("plugins"));
    let plugin = library.install(source.path(), &[Grant::ThemeLibrary]).unwrap();
    assert!(plugin.grants.is_empty());
    assert!(plugin.theme_commands.is_empty());
}

#[test]
fn disabled_plugins_do_not_open_until_enabled_again() {
    let (source, _config, library) = fixture();
    library.install(source.path(), &[Grant::ThemeLibrary]).unwrap();
    assert!(!library.set_enabled("example.ocean", false).unwrap().enabled);
    assert_eq!(library.open_enabled("example.ocean").unwrap_err().code, "plugin_disabled");
    assert!(library.set_enabled("example.ocean", true).unwrap().enabled);
    assert!(library.open_enabled("example.ocean").is_ok());
}

#[test]
fn reinstall_replaces_the_previous_version_and_enables_it() {
    let (source, _config, library) = fixture();
    library.install(source.path(), &[Grant::ThemeLibrary]).unwrap();
    library.set_enabled("example.ocean", false).unwrap();
    write_package(source.path(), &MANIFEST.replace("1.0.0", "1.1.0"), SOURCE);
    let plugin = library.install(source.path(), &[Grant::ThemeLibrary]).unwrap();
    assert_eq!(plugin.version, "1.1.0");
    assert!(plugin.enabled);
    let listing = library.list().unwrap();
    assert_eq!(listing.plugins.len(), 1);
    assert!(listing.broken.is_empty());
}

#[test]
fn uninstall_removes_files_and_broken_installs_are_listed_not_hidden() {
    let (source, config, library) = fixture();
    library.install(source.path(), &[Grant::ThemeLibrary]).unwrap();
    let broken = config.path().join("plugins/example.broken");
    fs::create_dir_all(&broken).unwrap();
    let listing = library.list().unwrap();
    assert_eq!(listing.broken[0].id, "example.broken");
    library.uninstall("example.ocean").unwrap();
    library.uninstall("example.broken").unwrap();
    let listing = library.list().unwrap();
    assert!(listing.plugins.is_empty() && listing.broken.is_empty());
    assert_eq!(library.uninstall("example.ocean").unwrap_err().code, "plugin_not_installed");
    assert_eq!(library.uninstall("../themes").unwrap_err().code, "invalid_plugin_id");
}

#[test]
fn windows_device_names_cannot_become_plugin_directories() {
    let source = tempfile::tempdir().unwrap();
    write_package(source.path(), &MANIFEST.replace("example.ocean", "com1.theme"), SOURCE);
    let config = tempfile::tempdir().unwrap();
    let library = Library::new(config.path().join("plugins"));
    assert_eq!(
        library.install(source.path(), &[Grant::ThemeLibrary]).unwrap_err().code,
        "invalid_metadata"
    );
}

#[test]
fn theme_output_requires_a_luau_handler() {
    let manifest = r#"
manifest_version = 1
api_version = 1
id = "example.native"
name = "Native"
version = "1.0.0"
permissions = ["runtime.describe"]
[[commands]]
id = "describe"
title = "Describe"
method = "runtime.describe"
output = "theme"
"#;
    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join("plugin.toml"), manifest).unwrap();
    assert_eq!(Package::open(source.path()).unwrap_err().code, "invalid_command");
}
