//! A second, small copy of Lumen that waits for the first to end and puts the Windows taskbar
//! back when it did not get to do that itself: a crash, or being ended from outside.

use std::process::Command;

use windows::core::w;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

pub const ARG: &str = "--guard";
/// Marks the copy that does the waiting. The one before it only starts it and ends, so ending
/// Lumen together with its child processes does not take the guard along.
const DETACHED: &str = "--detached";

/// What there is to put back once Lumen has ended.
#[derive(Debug, PartialEq, Eq)]
struct Repair {
    taskbar: bool,
    look: bool,
}

fn repair(exit_code: u32, another_runs: bool) -> Repair {
    // A Lumen already running again looks after its own changes. A hidden taskbar is noted on
    // disk, so restoring it does nothing after a clean end; the colours are only reset after a
    // bad one.
    Repair { taskbar: !another_runs, look: !another_runs && exit_code != 0 }
}

fn watched(args: &[String]) -> Option<u32> {
    args.windows(2).find(|pair| pair[0] == ARG).and_then(|pair| pair[1].parse().ok())
}

fn spawn(pid: u32, detached: bool) -> std::io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg(ARG).arg(pid.to_string());
    if detached {
        command.arg(DETACHED);
    }
    command.spawn().map(drop)
}

/// Sets a guard on this process.
pub fn start() {
    if let Err(e) = spawn(std::process::id(), false) {
        crate::warn!("no guard for the taskbar, it would stay hidden if Lumen crashed: {e}");
    }
}

/// Waits for a process to end and returns its exit code.
fn wait_for(pid: u32) -> windows::core::Result<u32> {
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        WaitForSingleObject(process, INFINITE);
        let mut code = 0;
        let read = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        read.map(|()| code)
    }
}

/// The body of `lumen --guard <pid>`.
pub fn run(args: &[String]) -> Result<(), String> {
    let pid = watched(args).ok_or("no process to guard")?;
    if !args.iter().any(|a| a == DETACHED) {
        return spawn(pid, true).map_err(|e| e.to_string());
    }
    let code = wait_for(pid).map_err(|e| e.to_string())?;
    let another_runs = unsafe { FindWindowW(w!("LumenApp"), None) }.is_ok();
    let repair = repair(code, another_runs);
    if repair.taskbar && crate::dock::restore_taskbar() {
        crate::warn!("Lumen ended (code {code}) with the taskbar hidden; it has been put back");
    }
    if repair.look {
        crate::taskbar::restore_windows_look();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_end_puts_everything_back() {
        assert_eq!(repair(1, false), Repair { taskbar: true, look: true });
    }

    #[test]
    fn a_clean_end_leaves_the_colours_alone() {
        assert_eq!(repair(0, false), Repair { taskbar: true, look: false });
    }

    #[test]
    fn a_lumen_already_back_is_left_alone() {
        assert_eq!(repair(1, true), Repair { taskbar: false, look: false });
    }

    #[test]
    fn the_process_to_guard_comes_after_the_switch() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(watched(&args(&["lumen", ARG, "42"])), Some(42));
        assert_eq!(watched(&args(&["lumen", ARG])), None);
        assert_eq!(watched(&args(&["lumen", ARG, "x"])), None);
    }
}
