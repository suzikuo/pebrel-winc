use std::fs;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;

const NATIVE: &str = r#"
manifest_version = 1
api_version = 1
id = "example.overview"
name = "运行时概览"
version = "0.1.0"
permissions = ["runtime.describe"]
[[commands]]
id = "describe"
title = "运行时概览"
method = "runtime.describe"
"#;

fn package(manifest: &str, source: Option<&[u8]>) -> (tempfile::TempDir, Package) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("plugin.toml"), manifest).unwrap();
    if let Some(source) = source {
        fs::write(dir.path().join("init.lua"), source).unwrap();
    }
    let package = Package::open(dir.path()).unwrap();
    (dir, package)
}

fn legacy_manifest() -> String {
    NATIVE
        .replace("permissions =", "entry = 'init.lua'\npermissions =")
        .replace("method = \"runtime.describe\"", "handler = \"describe\"")
}

#[test]
fn resource_command_uses_native_result() {
    let (_dir, package) = package(NATIVE, None);
    let execution = execute(
        &package,
        "describe",
        json!({"label":"中文"}),
        Duration::from_secs(1),
        &mut |method, params, _| {
            assert_eq!(method, "runtime.describe");
            assert_eq!(params, json!({"label":"中文"}));
            Ok(json!({"version": 1}))
        },
    )
    .unwrap();
    assert_eq!(execution.engine, "native");
    assert_eq!(execution.lua_memory_bytes, 0);
    assert_eq!(execution.interrupt_count, 0);
}

#[test]
fn legacy_handler_reports_unavailable_without_touching_runtime() {
    let (_dir, package) = package(&legacy_manifest(), Some(b"not valid Lua !!"));
    let error = execute(&package, "describe", json!({}), Duration::from_secs(1), &mut |_, _, _| {
        panic!("legacy handler must not reach Runtime")
    })
    .unwrap_err();
    assert_eq!(error.code, "luau_unavailable");
}

#[test]
fn mixed_package_native_command_still_works_with_legacy_entry() {
    let manifest = format!(
        "{}\n[[commands]]\nid='dynamic'\ntitle='动态'\nhandler='dynamic'\n",
        NATIVE.replace("permissions =", "entry = 'init.lua'\npermissions =")
    );
    let (_dir, package) = package(&manifest, Some(b"not valid Lua !!"));
    let execution =
        execute(&package, "describe", json!({}), Duration::from_secs(1), &mut |_, _, _| {
            Ok(Value::Null)
        })
        .unwrap();
    assert_eq!(execution.engine, "native");
    assert_eq!(execution.lua_memory_bytes, 0);
    let error = execute(&package, "dynamic", json!({}), Duration::from_secs(1), &mut |_, _, _| {
        panic!("legacy handler must not reach Runtime")
    })
    .unwrap_err();
    assert_eq!(error.code, "luau_unavailable");
}

#[test]
fn manifest_cannot_grant_itself_core_control_or_unreviewed_capabilities() {
    for method in [
        "window.close",
        "window.focus",
        "tab.close",
        "tab.move",
        "pane.close",
        "pane.prompt",
        "pane.paste",
        "pane.send_key",
        "pane.run",
        "pane.exec",
        "pane.resize",
        "pane.split",
        "agent.start",
        "conversation.send",
        "runtime.snapshot",
        "pane.read",
        "runtime.future_action",
        "runtime.describe.extra",
    ] {
        for lua in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let manifest = if lua { legacy_manifest() } else { NATIVE.to_owned() };
            let manifest = manifest.replace("runtime.describe", method);
            fs::write(dir.path().join("plugin.toml"), manifest).unwrap();
            let error = Package::open(dir.path()).unwrap_err();
            assert_eq!(error.code, "unsupported_plugin_capability", "{method}");
            assert_eq!(error.details.as_ref().unwrap()["method"], method);
        }
    }
}

#[test]
fn unused_permissions_do_not_expand_the_host_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = NATIVE.replace(
        "permissions = [\"runtime.describe\"]",
        "permissions = [\"runtime.describe\", \"window.close\"]",
    );
    fs::write(dir.path().join("plugin.toml"), manifest).unwrap();
    assert_eq!(Package::open(dir.path()).unwrap_err().code, "unsupported_plugin_capability");
}

#[test]
fn host_boundary_is_checked_again_at_native_dispatch() {
    let (_dir, mut package) = package(NATIVE, None);
    package.manifest.permissions.push("window.close".to_owned());
    package.manifest.commands[0].method = Some("window.close".to_owned());
    let error = execute(&package, "describe", json!({}), Duration::from_secs(1), &mut |_, _, _| {
        panic!("core control reached the Runtime transport")
    })
    .unwrap_err();
    assert_eq!(error.code, "unsupported_plugin_capability");
}

#[test]
fn legacy_theme_manifest_is_still_accepted_for_compatibility() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = legacy_manifest()
        .replace("handler = \"describe\"", "handler = \"describe\"\noutput = \"theme\"")
        .replace("manifest_version = 1", "manifest_version = 1\nthemes = [\"themes/night.pebrel-theme.zip\"]");
    fs::write(dir.path().join("plugin.toml"), manifest).unwrap();
    fs::write(dir.path().join("init.lua"), "return {}").unwrap();
    let package = Package::open(dir.path()).unwrap();
    assert!(package.manifest.requested_grants().contains(&Grant::ThemeLibrary));
    let error = execute(&package, "describe", json!({}), Duration::from_secs(1), &mut |_, _, _| {
        panic!("legacy handler must not reach Runtime")
    })
    .unwrap_err();
    assert_eq!(error.code, "luau_unavailable");
}

#[test]
fn metadata_versions_unknown_fields_and_duplicate_commands_fail() {
    for manifest in [
        NATIVE.replace("api_version = 1", "api_version = 2"),
        NATIVE.replace("api_version = 1", "api_version = 1\nunknown = true"),
        format!(
            "{NATIVE}\n[[commands]]\nid='describe'\ntitle='duplicate'\nmethod='runtime.describe'"
        ),
        NATIVE.replace("method = \"runtime.describe\"", "method = \"pane.close\""),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("plugin.toml"), manifest).unwrap();
        assert!(Package::open(dir.path()).is_err());
    }
}

#[test]
fn package_reads_are_bounded_and_utf8_only() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("plugin.toml"), vec![b' '; 32 * 1024 + 1]).unwrap();
    assert_eq!(Package::open(dir.path()).unwrap_err().code, "package_file_too_large");
    fs::write(dir.path().join("plugin.toml"), b"\xff").unwrap();
    assert_eq!(Package::open(dir.path()).unwrap_err().code, "invalid_utf8");
    fs::write(dir.path().join("plugin.toml"), legacy_manifest()).unwrap();
    fs::write(dir.path().join("init.lua"), vec![b' '; 256 * 1024 + 1]).unwrap();
    assert_eq!(Package::open(dir.path()).unwrap_err().code, "source_too_large");
}

#[test]
fn entry_paths_are_portable_and_package_relative() {
    for entry in ["../init.lua", "/init.lua", "C:/init.lua", "a\\init.lua", "a//init.lua"] {
        let dir = tempfile::tempdir().unwrap();
        let manifest = legacy_manifest().replace("entry = 'init.lua'", &format!("entry = '{entry}'"));
        fs::write(dir.path().join("plugin.toml"), manifest).unwrap();
        assert_eq!(Package::open(dir.path()).unwrap_err().code, "invalid_entry_path");
    }
}

#[cfg(unix)]
#[test]
fn entry_symlinks_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("plugin.toml"), legacy_manifest()).unwrap();
    fs::write(outside.path().join("other.lua"), "return {}").unwrap();
    std::os::unix::fs::symlink(outside.path().join("other.lua"), dir.path().join("init.lua"))
        .unwrap();
    assert_eq!(Package::open(dir.path()).unwrap_err().code, "linked_package_file");
}
