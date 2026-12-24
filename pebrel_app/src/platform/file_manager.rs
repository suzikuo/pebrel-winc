use std::path::Path;
use std::process::{Command, Stdio};

use super::Platform;

pub fn open(path: &Path) -> std::io::Result<()> {
    let res = open_command(Platform::current(), path).spawn().map(|_| ());
    #[cfg(target_os = "linux")]
    if res.is_err() {
        if command("gio").arg("open").arg(path).spawn().is_ok() {
            return Ok(());
        }
    }
    res
}

pub fn reveal(path: &Path) -> std::io::Result<()> {
    reveal_with_distro(path, None)
}

pub fn reveal_with_distro(path: &Path, wsl_distro: Option<&str>) -> std::io::Result<()> {
    match reveal_command(Platform::current(), path, wsl_distro) {
        Some(mut command) => command.spawn().map(|_| ()),
        None => Ok(()),
    }
}

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

fn open_command(platform: Platform, path: &Path) -> Command {
    let program = match platform {
        Platform::Windows => "explorer.exe",
        Platform::MacOS => "open",
        Platform::Linux => "xdg-open",
    };
    let mut command = command(program);
    command.arg(path);
    command
}

fn reveal_command(platform: Platform, path: &Path, wsl_distro: Option<&str>) -> Option<Command> {
    let mut command = match platform {
        Platform::Windows => return Some(windows_reveal_command(path, wsl_distro)),
        Platform::MacOS => command("open"),
        Platform::Linux => return path.parent().map(|parent| open_command(platform, parent)),
    };
    command.arg("-R").arg(path);
    Some(command)
}

/// explorer 自己解析命令行，不遵守 CommandLineToArgvW：`/select,<path>` 整体被
/// 标准 quoting 包成 `"/select,<path>"` 后，它会在路径的第一个空格处截断，
/// 目标不存在就回退到仍然存在的祖先目录（实测 `D:\…\My Projects\…\file`
/// 打开了 `D:\Documents`）。引号必须只包住路径，即 `/select,"<path>"`，
/// 所以用 `raw_arg` 跳过标准 quoting。Windows 路径本身不能含 `"`，拼接安全。
#[cfg(windows)]
fn windows_reveal_command(path: &Path, wsl_distro: Option<&str>) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = command("explorer.exe");
    command.raw_arg(windows_reveal_argument(path, wsl_distro));
    command
}

/// 非 Windows 构建只用于跨平台测试：让 argv 内容与 Windows 上 `raw_arg`
/// 写入的原始串完全一致，测试因此不需要按平台分叉。
#[cfg(not(windows))]
fn windows_reveal_command(path: &Path, wsl_distro: Option<&str>) -> Command {
    let mut command = command("explorer.exe");
    command.arg(windows_reveal_argument(path, wsl_distro));
    command
}

/// Explorer `select` argument for `path`, applying the same path normalization
/// on every platform build so tests can assert the exact raw argument.
pub(crate) fn windows_reveal_argument(path: &Path, wsl_distro: Option<&str>) -> std::ffi::OsString {
    let normalized = normalize_windows_reveal_path(path, wsl_distro);
    windows_select_arg(Path::new(&normalized))
}

fn strip_prefix_ascii_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &value[prefix.len()..])
}

fn normalize_windows_reveal_path(path: &Path, wsl_distro: Option<&str>) -> String {
    let raw = path.to_string_lossy();
    let raw = raw.as_ref();
    let distro = wsl_distro.map(str::trim).filter(|distro| !distro.is_empty());
    if raw.starts_with('/') && !raw.starts_with("//") {
        if let Some(distro) = distro {
            let mut mapped = format!(r"\\wsl.localhost\{distro}");
            mapped.push_str(&raw.replace('/', "\\"));
            return mapped;
        }
    }
    let slashed = raw.replace('/', "\\");
    if let Some(rest) = strip_prefix_ascii_case(&slashed, r"\\?\") {
        if let Some(unc) = strip_prefix_ascii_case(rest, "UNC\\") {
            return format!(r"\\{unc}");
        }
        return rest.to_owned();
    }
    slashed
}

fn windows_select_arg(path: &Path) -> std::ffi::OsString {
    let mut select = std::ffi::OsString::from("/select,\"");
    select.push(path.as_os_str());
    select.push(std::ffi::OsStr::new("\""));
    select
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn open_keeps_the_path_as_one_argument_on_every_platform() {
        let path = Path::new("project with spaces").join("file.txt");
        for (platform, program) in [
            (Platform::Windows, "explorer.exe"),
            (Platform::MacOS, "open"),
            (Platform::Linux, "xdg-open"),
        ] {
            let command = open_command(platform, &path);
            assert_eq!(command.get_program(), program);
            assert_eq!(command.get_args().collect::<Vec<_>>(), [path.as_os_str()]);
        }
    }

    #[test]
    fn reveal_preserves_platform_selection_semantics() {
        let path = Path::new("project with spaces").join("file.txt");
        let windows_path = Path::new(&normalize_windows_reveal_path(&path, None)).to_path_buf();
        for (platform, program, arguments) in [
            (Platform::Windows, "explorer.exe", vec![windows_select_arg(&windows_path)]),
            (Platform::MacOS, "open", vec![OsString::from("-R"), path.clone().into_os_string()]),
            (Platform::Linux, "xdg-open", vec![path.parent().unwrap().as_os_str().to_owned()]),
        ] {
            let command = reveal_command(platform, &path, None).unwrap();
            assert_eq!(command.get_program(), program);
            assert_eq!(command.get_args().collect::<Vec<_>>(), arguments);
        }
        assert!(reveal_command(Platform::Linux, Path::new(""), None).is_none());
    }

    #[test]
    fn windows_reveal_quotes_only_the_path_after_the_select_switch() {
        let arg = windows_select_arg(Path::new("D:\\Documents\\HTA\\My Projects\\file.txt"));
        assert_eq!(arg, OsString::from("/select,\"D:\\Documents\\HTA\\My Projects\\file.txt\""));
    }

    #[test]
    fn windows_reveal_normalizes_mixed_slashes_and_extended_prefixes() {
        for (input, expected) in [
            (r"C:/Users/me/My Projects/file.txt", r"C:\Users\me\My Projects\file.txt"),
            (r"\\?\C:\Users\me\My Projects/file.txt", r"C:\Users\me\My Projects\file.txt"),
            (r"//?/D:/My Projects/file.txt", r"D:\My Projects\file.txt"),
            (r"\\?\UNC\server\share\My Projects\file.txt", r"\\server\share\My Projects\file.txt"),
            (r"\\server\share\My Projects\file.txt", r"\\server\share\My Projects\file.txt"),
        ] {
            assert_eq!(normalize_windows_reveal_path(Path::new(input), None), expected, "{input}");
        }
    }

    #[test]
    fn windows_reveal_maps_wsl_guest_paths_to_the_current_distro_share() {
        let guest = Path::new("/home/me/My Projects/pic.png");
        assert_eq!(
            normalize_windows_reveal_path(guest, Some("Ubuntu")),
            r"\\wsl.localhost\Ubuntu\home\me\My Projects\pic.png"
        );
        assert_eq!(
            normalize_windows_reveal_path(guest, Some("  Debian  ")),
            r"\\wsl.localhost\Debian\home\me\My Projects\pic.png"
        );
        assert_eq!(
            normalize_windows_reveal_path(guest, None),
            r"\home\me\My Projects\pic.png"
        );
        assert_eq!(
            normalize_windows_reveal_path(Path::new(r"//?/C:/NotGuest/file.png"), Some("Ubuntu")),
            r"C:\NotGuest\file.png"
        );
    }

    #[test]
    fn reveal_command_passes_normalized_windows_path_with_distro() {
        let guest = Path::new("/home/me/My Projects/pic.png");
        let command = reveal_command(Platform::Windows, guest, Some("Ubuntu")).unwrap();
        assert_eq!(command.get_program(), "explorer.exe");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [windows_select_arg(Path::new(
                r"\\wsl.localhost\Ubuntu\home\me\My Projects\pic.png"
            ))]
        );
    }

    #[test]
    fn windows_reveal_argument_selects_resolved_wsl_host_paths() {
        let host = Path::new(r"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png");
        assert_eq!(
            windows_reveal_argument(host, Some("PebrelTestDistro")),
            OsString::from(
                r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png""#
            )
        );
        assert_eq!(
            windows_reveal_argument(host, None),
            OsString::from(
                r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png""#
            )
        );
    }
}
