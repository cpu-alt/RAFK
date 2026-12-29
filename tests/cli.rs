//! The real program: starts, obeys the other commands, quits cleanly.
use std::process::{Child, Command, Stdio};

use rafk::dashboard::{running, send_action};

struct Rafk {
    port: u16,
    config: std::path::PathBuf,
}

impl Rafk {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rafk"));
        command.arg("--config").arg(&self.config).args(args);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command
    }

    fn code(&self, args: &[&str]) -> i32 {
        self.command(args).status().unwrap().code().unwrap()
    }
}

/// `Child::wait` with a limit.
fn exit_code(child: &mut Child) -> Option<i32> {
    for _ in 0..100 {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        rafk::sleep(0.1);
    }
    let _ = child.kill();
    None
}

#[test]
fn start_pause_quit() {
    let folder = std::env::temp_dir().join(format!("rafk-cli-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let rafk = Rafk { port, config: folder.join("config.toml") };
    let log = folder.join("rafk.log");
    let settings = format!(
        "dashboard_port = {port}\npause_hotkey = ''\nprevent_sleep = false\nprocess_names = ['no-such-game']\nlog_file = '{}'\n",
        log.display()
    );
    std::fs::write(&rafk.config, settings).unwrap();

    assert_eq!(rafk.code(&["--pause"]), 1, "nothing runs yet");
    assert_eq!(rafk.code(&["--list"]), 1, "no window");
    assert_eq!(rafk.code(&["--nope"]), 2);
    assert_eq!(rafk.code(&["--version"]), 0);

    let mut child = rafk.command(&[]).spawn().unwrap();
    for _ in 0..200 {
        if running(rafk.port).is_some() {
            break;
        }
        rafk::sleep(0.1);
    }
    let paused = || running(port).expect("RAFK does not answer")["paused"].clone();
    assert_eq!(paused(), false);
    assert_eq!(rafk.code(&["--pause"]), 0);
    assert_eq!(paused(), true);
    assert!(send_action(port, "nudge"), "no window: just a line in the log");
    rafk::sleep(0.5);
    assert_eq!(rafk.code(&["--quit"]), 0);
    assert_eq!(exit_code(&mut child), Some(0));

    let log = std::fs::read_to_string(log).unwrap();
    for line in ["Pause", "Aucune fenêtre Roblox à réveiller", "Arrêt"] {
        assert!(log.contains(line), "{line} missing in {log}");
    }

    std::fs::write(&rafk.config, "nope = 1").unwrap();
    assert_eq!(rafk.code(&[]), 2);
    std::fs::remove_dir_all(&folder).unwrap();
}
