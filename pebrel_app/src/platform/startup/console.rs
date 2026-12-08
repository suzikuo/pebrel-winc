//! Normalize the process attribute before any terminal children inherit it.

/// True when any standard stream was handed to us as a pipe.
///
/// Pebrel is a GUI-subsystem binary: launched from a terminal it gets NULL std
/// handles and must `AttachConsole` to reach the console, while pipe redirection
/// (`execFile`, `spawn(..., { windowsHide: true })`, `cmd | …`) leaves real pipe
/// handles in place. CLI subcommands driven by the orchestrator/hook callers use
/// pipes only, and those callers must never touch the console API: an attach can
/// surface an ancestor console window and would give the caller a console its
/// pipes cannot use. `main` therefore skips the attach when this is true.
#[cfg(windows)]
pub(crate) fn stdio_is_redirected() -> bool {
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .into_iter()
        .any(|which| handle_is_pipe(unsafe { GetStdHandle(which) }))
}

#[cfg(windows)]
pub(crate) fn handle_is_pipe(handle: windows_sys::Win32::Foundation::HANDLE) -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};

    !handle.is_null() && handle != INVALID_HANDLE_VALUE && unsafe { GetFileType(handle) } == FILE_TYPE_PIPE
}

pub(crate) fn prepare_console_for_gui() -> std::io::Result<()> {
    // The NULL-handler ignore flag is inherited by ConPTY shells. Normalize it
    // once, before any workers or terminals exist; never toggle it around spawn.
    // SAFETY: this changes only this process's console attribute, not its parent
    // or any existing child. The call also works without an attached console.
    if unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Pipes::CreatePipe;

    #[test]
    fn absent_handles_are_not_pipes() {
        assert!(!handle_is_pipe(std::ptr::null_mut()));
        assert!(!handle_is_pipe(INVALID_HANDLE_VALUE));
    }

    #[test]
    fn anonymous_pipe_ends_are_detected() {
        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        // SAFETY: both out-params are valid stack slots; no attributes requested.
        let created = unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) };
        assert_ne!(created, 0, "CreatePipe failed: {}", std::io::Error::last_os_error());
        assert!(handle_is_pipe(read));
        assert!(handle_is_pipe(write));
        // SAFETY: handles were created above and are closed exactly once.
        unsafe {
            CloseHandle(read);
            CloseHandle(write);
        }
    }
}
