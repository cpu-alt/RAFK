//! What the macOS and Linux backends share.
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;

fn silent(command: &[&str]) -> Command {
    use std::os::unix::process::CommandExt;
    let mut silent = Command::new(command[0]);
    silent.args(&command[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    silent.process_group(0); // Ctrl+C in the terminal is for RAFK, not for them
    silent
}

/// Starts a silent helper.
pub fn spawn(command: &[&str]) -> Result<Child, String> {
    silent(command).spawn().map_err(|e| format!("{} : {e}", command[0]))
}

/// Runs a short command. Whether it succeeded.
pub fn succeeds(command: &[&str]) -> bool {
    silent(command).status().is_ok_and(|s| s.success())
}

pub fn terminate_process(pid: u32) -> bool {
    // 0 and negative numbers would hit whole groups of processes, ours included.
    i32::try_from(pid).is_ok_and(|pid| pid > 0 && unsafe { libc::kill(pid, libc::SIGKILL) } == 0)
}

/// Ctrl+C, closing the terminal and logging out lead to the same clean exit as "Quit".
pub fn catch_signals() {
    extern "C" fn on_signal(_: libc::c_int) {
        crate::app::INTERRUPTED.store(true, Relaxed);
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe { libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

/// ("2026-12-29", "03:14:15")
pub fn local_time() -> (String, String) {
    let t = unsafe {
        let mut t = std::mem::zeroed();
        libc::localtime_r(&libc::time(std::ptr::null_mut()), &mut t);
        t
    };
    (
        format!("{:04}-{:02}-{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday),
        format!("{:02}:{:02}:{:02}", t.tm_hour, t.tm_min, t.tm_sec),
    )
}

/// Only Windows separates programs from their terminal.
pub fn use_terminal() {}

pub fn fatal(message: &str) {
    eprintln!("{message}");
}
