//! Linux backend. Roblox runs there through Sober (https://sober.vinegarhq.org).
//!
//! Windows and focus: the compositor's own protocol where it exists (Sway, Hyprland, niri…),
//! X11 everywhere else, which on GNOME and KDE Wayland means Sober must run through XWayland.
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{LazyLock, Mutex};

pub use crate::unix::{catch_signals, fatal, local_time, use_terminal};

use crate::roblox::{GameWindow, is_named};
use crate::wayland::Wayland;
use crate::x11::{self, X11};
use crate::{lock, now, sleep, unix};

const SOBER: &str = "org.vinegarhq.Sober";
const X11_ONLY: [&str; 2] = ["--nosocket=wayland", "--socket=x11"];
pub const PROCESS_NAME: &str = "sober";
/// Several processes for one window: one without a window isn't a ghost.
pub const HELPER_PROCESSES: bool = true;
/// Kernel key codes: physical positions, whatever the keyboard layout. Same order as `actions::KEYS`.
pub const KEY_CODES: [u16; 9] = [57, 17, 30, 31, 32, 23, 24, 105, 106];

/// Stands for "a native Wayland window", which X11 can neither name nor focus.
const WAYLAND_WINDOW: i64 = -1;

static WAYLAND: LazyLock<Option<Wayland>> = LazyLock::new(|| Wayland::connect().ok());
static X: LazyLock<Option<X11>> = LazyLock::new(|| X11::connect().ok());

/// What lists and focuses windows here.
enum Desktop {
    Wayland(&'static Wayland),
    X11(&'static X11),
    None,
}

fn desktop() -> Desktop {
    match (&*WAYLAND, &*X) {
        (Some(wayland), _) if wayland.has_windows() => Desktop::Wayland(wayland),
        (_, Some(x)) => Desktop::X11(x),
        _ => Desktop::None,
    }
}

fn through_xwayland() -> bool {
    WAYLAND.is_some() && matches!(desktop(), Desktop::X11(_))
}

fn on(name: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_uppercase().contains(name))
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

pub fn data_dir() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from);
    data.unwrap_or_else(|| home().join(".local/share")).join("rafk")
}

pub fn log_dir() -> PathBuf {
    home().join(".var/app").join(SOBER).join("data/sober/sober_logs")
}

// --- Windows -------------------------------------------------------------------

pub fn game_windows(names: &[String]) -> Vec<GameWindow> {
    static PIDS: LazyLock<Mutex<HashMap<i64, u32>>> = LazyLock::new(Mutex::default);
    let all: Vec<(i64, String, String, u32)> = match desktop() {
        Desktop::Wayland(w) => w.windows().into_iter().map(|(id, class, title)| (id, class, title, 0)).collect(),
        Desktop::X11(x) => x.windows().into_iter().map(|c| (c.id, c.class, c.title, c.pid)).collect(),
        Desktop::None => Vec::new(),
    };
    let ours = |class: &str| names.iter().any(|n| class.to_lowercase().contains(&n.to_lowercase()));
    let games = all.into_iter().filter(|(_, class, ..)| ours(class));
    games
        .map(|(id, _, title, reported)| {
            // Flatpak apps can report their pid inside the sandbox, or none: find the real one, once.
            let mut pids = lock(&PIDS);
            let mut pid = pids.get(&id).copied().unwrap_or(reported);
            if !is_named(&process_name(pid), names) {
                let found = list_processes().into_iter().filter(|(_, name)| is_named(name, names));
                pid = found.map(|(pid, _)| pid).min().unwrap_or(0);
            }
            pids.insert(id, pid);
            GameWindow { id, pid, title: if title.is_empty() { "Sober".into() } else { title } }
        })
        .collect()
}

pub fn foreground_window() -> i64 {
    let active = match desktop() {
        Desktop::Wayland(w) => w.active(),
        Desktop::X11(x) => x.active(),
        Desktop::None => 0,
    };
    // GNOME says 0, KDE gives a placeholder.
    if through_xwayland() && !exists(active) { WAYLAND_WINDOW } else { active }
}

fn exists(id: i64) -> bool {
    match desktop() {
        Desktop::Wayland(w) => w.exists(id),
        Desktop::X11(x) => x.exists(id),
        Desktop::None => false,
    }
}

pub fn is_window(id: i64) -> bool {
    id == WAYLAND_WINDOW || (id != 0 && exists(id))
}

pub fn is_minimized(id: i64) -> bool {
    match desktop() {
        Desktop::Wayland(w) => w.is_minimized(id),
        Desktop::X11(x) => x.is_minimized(id),
        Desktop::None => false,
    }
}

pub fn minimize_window(id: i64) {
    match desktop() {
        Desktop::Wayland(w) => w.minimize(id),
        Desktop::X11(x) => x.minimize(id),
        Desktop::None => {}
    }
}

pub fn focus_window(id: i64) -> bool {
    static LAST: AtomicI64 = AtomicI64::new(0);
    if id == WAYLAND_WINDOW {
        // Can't be focused from X11, but minimizing Roblox makes the desktop go back to it.
        minimize_window(LAST.load(Relaxed));
        return true;
    }
    LAST.store(id, Relaxed);
    match desktop() {
        Desktop::Wayland(w) => w.focus(id),
        Desktop::X11(x) => x.focus(id),
        Desktop::None => false,
    }
}

/// Leaves the window time to handle the focus or a key.
pub fn settle(_id: i64) {
    sleep(0.15);
}

/// No reliable sign of it: a frozen Roblox ends up as a disconnect.
pub fn is_hung(_id: i64) -> bool {
    false
}

pub fn can_hide() -> bool {
    matches!(desktop(), Desktop::X11(_))
}

pub fn is_layered(id: i64) -> bool {
    matches!(desktop(), Desktop::X11(x) if x.is_transparent(id))
}

pub fn set_invisible(id: i64, invisible: bool) {
    if let Desktop::X11(x) = desktop() {
        x.set_transparent(id, invisible);
    }
}

/// A browser with an app mode, and the arguments that come before the browser's own.
pub fn app_browser() -> Option<(PathBuf, Vec<String>)> {
    let browsers =
        ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge", "brave-browser", "brave"];
    browsers.into_iter().find_map(which).map(|path| (path, Vec::new()))
}

// --- Processes -------------------------------------------------------------------

fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|folder| folder.join(program)).find(|p| p.is_file())
}

/// (pid, name) of every running process.
pub fn list_processes() -> Vec<(u32, String)> {
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    let pids = entries.filter_map(|e| e.file_name().to_str()?.parse().ok());
    pids.map(|pid| (pid, process_name(pid))).collect()
}

/// "" if the process is gone.
pub fn process_name(pid: u32) -> String {
    fs::read(format!("/proc/{pid}/comm")).map(|name| String::from_utf8_lossy(&name).trim().to_owned()).unwrap_or_default()
}

pub fn terminate_process(pid: u32) -> bool {
    if pid > 0 { unix::terminate_process(pid) } else { unix::succeeds(&["flatpak", "kill", SOBER]) }
}

/// Starts a program that lives its own life.
fn detach(command: &[&str]) -> Result<(), String> {
    let mut child = unix::spawn(command)?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Opens a link (roblox://, http://) with the program registered for it.
pub fn launch(uri: &str) -> Result<(), String> {
    if !uri.starts_with("roblox:") || !unix::succeeds(&["flatpak", "info", SOBER]) {
        return detach(&["xdg-open", uri]);
    }
    let options: &[&str] = if through_xwayland() { &X11_ONLY } else { &[] };
    detach(&[&["flatpak", "run"], options, &[SOBER, "--", uri]].concat())
}

/// Opens a text file in the default editor.
pub fn edit(path: &Path) -> Result<(), String> {
    detach(&["xdg-open", &path.to_string_lossy()])
}

// --- Input -----------------------------------------------------------------------

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;

/// A virtual keyboard in the kernel: works on every desktop, but needs write access
/// to /dev/uinput.
pub struct Uinput(Mutex<File>);

impl Uinput {
    pub fn open() -> std::io::Result<Self> {
        const SET_EVBIT: u32 = 0x4004_5564;
        const SET_KEYBIT: u32 = 0x4004_5565;
        const DEV_CREATE: u32 = 0x5501;
        const BUS_VIRTUAL: u16 = 6;
        let mut file = OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        let control = |request: u32, value: i32| match unsafe { libc::ioctl(fd, request as _, value) } {
            0.. => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        };
        control(SET_EVBIT, EV_KEY.into())?;
        // A full set, or the desktop doesn't see a keyboard.
        (1..128).try_for_each(|code| control(SET_KEYBIT, code))?;
        // struct uinput_user_dev: name, bus, vendor, product, version, and no axes.
        let mut device = vec![0u8; 80 + 8 + 4 + 256 * 4];
        device[..13].copy_from_slice(b"RAFK keyboard");
        for (i, value) in [BUS_VIRTUAL, 1, 1, 1].into_iter().enumerate() {
            device[80 + 2 * i..82 + 2 * i].copy_from_slice(&value.to_ne_bytes());
        }
        file.write_all(&device)?;
        control(DEV_CREATE, 0)?;
        sleep(1.0); // time for the desktop to plug it in
        Ok(Self(Mutex::new(file)))
    }

    pub fn key(&self, code: u16, down: bool) -> std::io::Result<()> {
        // struct input_event: the time (filled in by the kernel), type, code, value.
        let event = |kind: u16, code: u16, value: i32| {
            let mut bytes = vec![0u8; size_of::<libc::timeval>()];
            bytes.extend(kind.to_ne_bytes());
            bytes.extend(code.to_ne_bytes());
            bytes.extend(value.to_ne_bytes());
            bytes
        };
        lock(&self.0).write_all(&[event(EV_KEY, code, down.into()), event(EV_SYN, 0, 0)].concat())
    }
}

enum Keyboard {
    Wayland(&'static Wayland),
    X11(&'static X11),
    Kernel(Uinput),
}

/// The best way to press keys here.
static KEYBOARD: LazyLock<Option<Keyboard>> = LazyLock::new(|| {
    if let Desktop::Wayland(w) = desktop()
        && w.can_type()
    {
        return Some(Keyboard::Wayland(w));
    }
    let kernel = || Uinput::open().ok().map(Keyboard::Kernel);
    let x = || X.as_ref().filter(|x| x.can_type).map(Keyboard::X11);
    // XTEST under Wayland can pop up a permission dialog.
    if WAYLAND.is_some() { kernel().or_else(x) } else { x().or_else(kernel) }
});

fn key(code: u16, down: bool) -> Result<(), String> {
    match KEYBOARD.as_ref() {
        Some(Keyboard::Wayland(w)) => w.key(code, down).map_err(|e| e.to_string()),
        Some(Keyboard::X11(x)) => x.key(code, down).map_err(|e| e.to_string()),
        Some(Keyboard::Kernel(k)) => k.key(code, down).map_err(|e| e.to_string()),
        None => Err("Aucun moyen d'envoyer des touches (voir rafk --list)".into()),
    }
}

/// Presses a key, by its code.
pub fn tap(code: u16, hold: f64) -> Result<(), String> {
    let pressed = key(code, true);
    sleep(hold);
    pressed.and(key(code, false))
}

/// GNOME only tells through D-Bus; asked every 3 s at most, it costs a process.
fn gnome_idle() -> Option<f64> {
    /// (when we asked, when the last input was)
    static LAST: Mutex<Option<(f64, f64)>> = Mutex::new(None);
    let mut last = lock(&LAST);
    if last.is_none_or(|(asked, _)| now() - asked > 3.0) {
        *last = None;
        let monitor = "org.gnome.Mutter.IdleMonitor";
        let answer = Command::new("gdbus")
            .args(["call", "--session", "--timeout", "5", "--dest", monitor])
            .args(["--object-path", "/org/gnome/Mutter/IdleMonitor/Core", "--method", &format!("{monitor}.GetIdletime")])
            .output()
            .ok()?;
        let answer = String::from_utf8_lossy(&answer.stdout).into_owned(); // "(uint64 1234,)"
        let digits = answer.split_once("uint64 ")?.1.split(|c: char| !c.is_ascii_digit()).next()?;
        *last = Some((now(), now() - digits.parse::<f64>().ok()? / 1000.0));
    }
    last.map(|(_, input_at)| now() - input_at)
}

/// Time since the last keyboard or mouse input, ours included.
pub fn idle_seconds() -> f64 {
    let idle = match &*WAYLAND {
        Some(wayland) => wayland.idle_seconds().or_else(|| on("GNOME").then(gnome_idle).flatten()),
        None => X.as_ref().and_then(X11::idle_seconds),
    };
    // Unknown counts as away: acting on time matters more than never disturbing.
    idle.unwrap_or(f64::INFINITY)
}

/// Blocks, calling `on_press` at each press of F<number>; false if unavailable.
pub fn hotkey_loop(number: u32, on_press: &dyn Fn(), wanted: &dyn Fn() -> bool, ready: Sender<()>) -> bool {
    // Wayland lets no app listen to the whole keyboard.
    WAYLAND.is_none() && x11::hotkey_loop(number, on_press, wanted, ready).is_ok()
}

// --- The rest ----------------------------------------------------------------------

/// Also keeps the screen from locking: a locked session doesn't deliver keys to Roblox.
pub fn prevent_sleep(enabled: bool) {
    static AWAKE: Mutex<Vec<Child>> = Mutex::new(Vec::new());
    if let (None, Some(x)) = (&*WAYLAND, &*X) {
        x.suspend_screensaver(enabled);
    }
    let mut awake = lock(&AWAKE);
    for mut child in awake.drain(..) {
        let _ = child.kill();
        let _ = child.wait();
    }
    if !enabled {
        return;
    }
    // These tools hold the lock while their command runs: ours ends with RAFK, whatever happens.
    let until_we_exit = format!("while kill -0 {} 2>/dev/null; do sleep 5; done", std::process::id());
    let systemd: &[&str] = &["systemd-inhibit", "--what=idle:sleep", "--who=RAFK", "--why=Keeping Roblox alive"];
    let gnome: &[&str] = &["gnome-session-inhibit", "--inhibit", "idle:suspend", "--reason", "Keeping Roblox alive"];
    let kde: &[&str] = &["kde-inhibit", "--power", "--screenSaver"];
    for (wanted, tool) in [(true, systemd), (on("GNOME"), gnome), (on("KDE"), kde)] {
        if wanted && which(tool[0]).is_some() {
            match unix::spawn(&[tool, &["sh", "-c", &until_we_exit]].concat()) {
                Ok(child) => awake.push(child),
                Err(e) => warning!("Le PC pourra s'endormir ({e})"),
            }
        }
    }
}

/// What stops RAFK from working here.
pub fn problems(_prompt: bool) -> Vec<String> {
    if matches!(desktop(), Desktop::None) {
        return vec!["Aucune session graphique trouvée (ni WAYLAND_DISPLAY, ni DISPLAY utilisable)".into()];
    }
    let mut found = Vec::new();
    let sober = [PROCESS_NAME.to_owned()];
    let running = || list_processes().iter().any(|(_, name)| is_named(name, &sober));
    if through_xwayland() && game_windows(&sober).is_empty() && running() {
        found.push(format!(
            "Sober tourne, mais sa fenêtre est invisible pour RAFK : soit il démarre, soit il est en Wayland natif, \
             que ce bureau cache aux autres applications. Dans ce cas, une seule fois : \
             flatpak override --user {} {SOBER}, puis relance Sober",
            X11_ONLY.join(" ")
        ));
    }
    if KEYBOARD.is_none() {
        let uinput = if Path::new("/dev/uinput").exists() { "donne accès à /dev/uinput" } else { "charge le module uinput" };
        found.push(format!("Aucun moyen d'envoyer des touches : {uinput} (voir le README)"));
    }
    found
}

/// For the live check: whether `idle_seconds` can't see the keys sent by `tap`.
pub fn idle_misses_own_keys() -> bool {
    through_xwayland()
}
