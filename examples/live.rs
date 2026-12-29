//! Live check, run by the CI on each OS: real windows, real focus, real keys.
//!
//!     cargo run --example live      one "Roblox" and one "user" window, driven by RAFK
//!     LIVE_TERMINAL=foot …          native Wayland windows instead of Tk (X11) ones
//!     LIVE_USER_TERMINAL=foot …     only the user's window
//!
//! Needs Python with Tk for the windows. It takes the focus for about 30 s: don't run
//! it while you use the computer.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};

use rafk::app::{App, Loop};
use rafk::roblox::GameWindow;
use rafk::{actions, config, hotkey, now, sleep, sys};

/// Seconds a key may take to show up: the CI's virtual Macs deliver some very late.
const LATE: f64 = 20.0;
const LINUX: bool = cfg!(target_os = "linux");
const MAC: bool = cfg!(target_os = "macos");
const F8: u16 = if cfg!(windows) { 0x42 } else if MAC { 100 } else { 66 };
const F9: u16 = if cfg!(windows) { 0x43 } else if MAC { 101 } else { 67 };

/// Everything started here is stopped at the end, whatever happens.
#[derive(Default)]
struct Children(Vec<Child>);

impl Drop for Children {
    fn drop(&mut self) {
        self.0.iter_mut().for_each(|c| drop(c.kill()));
    }
}

impl Children {
    fn start(&mut self, command: &mut Command) -> u32 {
        let child = command.stdin(Stdio::null()).spawn().expect("cannot start a window");
        let pid = child.id();
        self.0.push(child);
        pid
    }
}

struct Checks(Vec<String>);

impl Checks {
    fn check(&mut self, name: &str, ok: bool) {
        println!("{}  {name}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.0.push(name.to_owned());
        }
    }
}

fn wait(seconds: f64, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = now() + seconds;
    while now() < deadline {
        if condition() {
            return true;
        }
        sleep(0.1);
    }
    condition()
}

fn window(name: &str, title: &str, x: u32, file: &Path) -> Command {
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let terminal = env("LIVE_TERMINAL").or_else(|| env("LIVE_USER_TERMINAL").filter(|_| name == "user"));
    let python = if cfg!(windows) { "python" } else { "python3" };
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_window.py");
    if let Some(terminal) = terminal {
        let mut command = Command::new(terminal);
        command.args(["--app-id", title, python]).arg(script).arg("terminal").arg(file);
        return command;
    }
    let mut command = Command::new(python);
    command.arg(script).args(["window", title]).arg(file).arg(x.to_string());
    command
}

fn main() -> ExitCode {
    let folder = std::env::temp_dir().join(format!("rafk-live-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let failures = run(&folder);
    let _ = fs::remove_dir_all(&folder);
    if failures.is_empty() {
        println!("All good.");
        return ExitCode::SUCCESS;
    }
    println!("FAILED: {}", failures.join(", "));
    ExitCode::FAILURE
}

fn run(folder: &Path) -> Vec<String> {
    let mut t = Checks(Vec::new());
    let mut children = Children::default();
    let files: [PathBuf; 2] = [folder.join("roblox"), folder.join("user")];
    let keys = |file: &Path| -> Vec<String> {
        fs::read_to_string(file).unwrap_or_default().split_whitespace().map(str::to_owned).collect()
    };
    let game_keys = || keys(&files[0]);

    let game_pid = children.start(&mut window("roblox", if LINUX { "sober" } else { "Roblox" }, 40, &files[0]));
    let names = if LINUX {
        // Found by window class; the pid comes from a process named "sober".
        let fake = folder.join("sober");
        fs::copy("/bin/dash", &fake).unwrap();
        children.start(Command::new(&fake).args(["-c", "sleep 300; :"]));
        vec!["sober".to_owned()]
    } else {
        sleep(3.0); // on a Mac, Python restarts itself under another name first
        vec![sys::process_name(game_pid)]
    };
    // Only our fake window, whatever else has the same process name.
    let only_ours = move |names: &[String]| -> Vec<GameWindow> {
        sys::game_windows(names).into_iter().filter(|w| LINUX || w.pid == game_pid).collect()
    };
    println!("process name: {names:?} | problems: {:?}", sys::problems(false));
    t.check("finds the game window", wait(15.0, || only_ours(&names).len() == 1));
    let Some(game) = only_ours(&names).pop() else { return t.0 };
    t.check("knows its pid", children.0.iter().any(|c| c.id() == game.pid));

    let user_pid = children.start(&mut window("user", "user", 520, &files[1]));
    if MAC {
        // Programs started from a script don't come to the front there.
        sleep(3.0);
        sys::focus_window(user_pid.into());
    }
    // For 2 s in a row: while it opens, GNOME has moments with no X11 window in front.
    let mut steady = 0;
    wait(LATE, || {
        steady = if [0, game.id].contains(&sys::foreground_window()) { 0 } else { steady + 1 };
        steady > 20
    });
    let user = sys::foreground_window();
    t.check(&format!("sees the user's window in front ({user}, game {})", game.id), ![0, game.id].contains(&user));
    t.check("no problem reported", sys::problems(false).is_empty());
    if MAC {
        let mut info = Command::new("lsappinfo");
        info.args(["info", "-only", "ApplicationType", &std::process::id().to_string()]);
        let kind = String::from_utf8_lossy(&info.output().unwrap().stdout).trim().to_owned();
        t.check(&format!("no icon in the Dock ({kind})"), !kind.contains("Foreground"));
    }

    let settings = format!(
        "process_names = {names:?}\nactions = ['jump']\ninterval_seconds = 4\njitter_seconds = 0\nuser_idle_seconds = 2\ndetect_disconnect = false"
    );
    let app = App::new(config::parse(&settings).unwrap());
    let mut looper = Loop::with_finder(&app, Box::new(only_ours));

    looper.nudge_once();
    t.check("the game gets the key", wait(LATE, || game_keys() == ["space"]));
    t.check("the user's window doesn't", keys(&files[1]).is_empty());
    t.check("focus goes back to the user", wait(3.0, || sys::foreground_window() == user));
    t.check("the game is visible again", !sys::is_layered(game.id));

    sys::focus_window(game.id);
    sleep(0.5);
    let start = game_keys().len();
    for key in actions::KEYS {
        if let Err(e) = actions::press(key, 0.05) {
            println!("      {key}: {e}");
        }
        sleep(0.05);
    }
    let expected = ["space", "w", "a", "s", "d", "i", "o", "Left", "Right"];
    let all = wait(LATE, || game_keys()[start..] == expected);
    t.check("every key arrives as expected", all);
    if !all {
        println!("      got {:?}", &game_keys()[start..]);
    }
    sys::focus_window(user);

    sys::minimize_window(game.id);
    if wait(3.0, || sys::is_minimized(game.id)) {
        let before = game_keys().len();
        looper.nudge_once();
        t.check("a minimized game gets the key", wait(LATE, || game_keys().len() > before));
        t.check("and is minimized again", wait(3.0, || sys::is_minimized(game.id)));
    } else {
        println!("skip  this desktop has no minimized windows");
    }

    sleep(3.0);
    let idle = sys::idle_seconds();
    t.check(&format!("idle time grows ({idle:.1} s)"), idle > 1.5);
    let _ = actions::press("d", 0.1);
    if sys::idle_misses_own_keys() {
        println!("skip  a key sent to XWayland isn't user input for the desktop");
    } else {
        t.check("idle time drops on input", wait(4.0, || sys::idle_seconds() < 1.5));
    }

    if hotkey::listen(&app, "F8") {
        let _ = sys::tap(F8, 0.1);
        t.check("F8 pauses", wait(LATE, || app.is_paused()));
        if app.is_paused() {
            app.toggle_pause();
        }
        t.check("F9 can replace it", hotkey::listen(&app, "F9"));
        let _ = sys::tap(F8, 0.1);
        sleep(1.0);
        t.check("then F8 does nothing", !app.is_paused());
        let _ = sys::tap(F9, 0.1);
        t.check("and F9 pauses", wait(LATE, || app.is_paused()));
        if app.is_paused() {
            app.toggle_pause();
        }
    } else {
        t.check("no global hotkey: only expected on Wayland", std::env::var_os("WAYLAND_DISPLAY").is_some());
    }

    let before = app.nudges();
    sys::prevent_sleep(true);
    let thread = std::thread::spawn(move || looper.run());
    t.check("the real loop acts by itself", wait(20.0, || app.nudges() > before));
    app.stop();
    let _ = thread.join();
    sys::prevent_sleep(false);
    t.0
}
