//! macOS backend. A window id is the pid of its app: focus, hiding and hangs are
//! per application on a Mac, and Roblox has one game window per process.
//!
//! Sending keys and focusing need the Accessibility permission, granted to whatever
//! runs RAFK (usually Terminal).
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::ptr::{null, null_mut};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, Once};

pub use crate::unix::{catch_signals, fatal, local_time, terminate_process, use_terminal};

use crate::roblox::{GameWindow, is_named};
use crate::{lock, sleep, unix};

pub const PROCESS_NAME: &str = "RobloxPlayer";
pub const HELPER_PROCESSES: bool = false;
/// Virtual key codes: physical positions, whatever the keyboard layout. Same order as `actions::KEYS`.
pub const KEY_CODES: [u16; 9] = [49, 13, 0, 1, 2, 34, 31, LEFT, RIGHT];
const LEFT: u16 = 123;
const RIGHT: u16 = 124;
const F_KEYS: [u16; 20] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90];

const UTF8: u32 = 0x0800_0100;
const CF_INT64: c_long = 4;
const LIST_NO_DESKTOP: u32 = 16;
/// "numeric pad" and "fn", as a real keyboard marks its arrows.
const ARROW_FLAGS: u64 = 0x20_0000 | 0x80_0000;
const HID_EVENT_TAP: u32 = 0;
const HID_STATE: c_int = 1;
const ANY_INPUT: u32 = u32::MAX;
const AX_CANNOT_COMPLETE: c_int = -25204;
const MIN_GAME_SIZE: f64 = 200.0;
const BACKGROUND_APP: u32 = 4;

type Ref = *const c_void;
type ProcessSerial = [u32; 2];

#[repr(C)]
#[derive(Default)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: Ref;
    static kCFBooleanFalse: Ref;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFArrayGetCount(array: Ref) -> c_long;
    fn CFArrayGetValueAtIndex(array: Ref, index: c_long) -> Ref;
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
    fn CFDictionaryCreate(allocator: Ref, keys: *const Ref, values: *const Ref, count: c_long, on_keys: Ref, on_values: Ref) -> Ref;
    fn CFNumberGetValue(number: Ref, kind: c_long, value: *mut c_void) -> u8;
    fn CFBooleanGetValue(value: Ref) -> u8;
    fn CFRelease(value: Ref);
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(options: u32, relative_to: u32) -> Ref;
    fn CGRectMakeWithDictionaryRepresentation(dictionary: Ref, rect: *mut Rect) -> bool;
    fn CGEventCreateKeyboardEvent(source: Ref, code: u16, down: bool) -> Ref;
    fn CGEventPost(tap: u32, event: Ref);
    fn CGEventSetFlags(event: Ref, flags: u64);
    fn CGEventSourceSecondsSinceLastEventType(state: c_int, kind: u32) -> f64;
    fn CGEventSourceKeyState(state: c_int, code: u16) -> bool;
    fn AXIsProcessTrustedWithOptions(options: Ref) -> u8;
    fn AXUIElementCreateApplication(pid: c_int) -> Ref;
    fn AXUIElementSetMessagingTimeout(element: Ref, seconds: f32) -> c_int;
    fn AXUIElementCopyAttributeValue(element: Ref, attribute: Ref, value: *mut Ref) -> c_int;
    fn AXUIElementSetAttributeValue(element: Ref, attribute: Ref, value: Ref) -> c_int;
    // Deprecated for years but the only calls that tell and change the active app at once, from
    // any program: the Accessibility way delivers the next keys late (measured, macOS 15).
    fn GetFrontProcess(serial: *mut ProcessSerial) -> i16;
    fn SetFrontProcess(serial: *const ProcessSerial) -> i16;
    fn GetProcessPID(serial: *const ProcessSerial, pid: *mut c_int) -> c_int;
    fn GetProcessForPID(pid: c_int, serial: *mut ProcessSerial) -> c_int;
    fn TransformProcessType(serial: *const ProcessSerial, kind: u32) -> c_int;
}

unsafe extern "C" {
    fn proc_listallpids(buffer: *mut c_void, size: c_int) -> c_int;
    fn proc_name(pid: c_int, buffer: *mut c_void, size: u32) -> c_int;
}

/// Something we must release.
struct Owned(Ref);

impl Owned {
    fn new(value: Ref) -> Option<Self> {
        (!value.is_null()).then_some(Self(value))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

/// A CFString, kept for the life of the process.
fn name(text: &'static str) -> Ref {
    static NAMES: Mutex<Option<HashMap<&str, usize>>> = Mutex::new(None);
    let mut names = lock(&NAMES);
    let create = || {
        let text = CString::new(text).unwrap_or_default();
        unsafe { CFStringCreateWithCString(null(), text.as_ptr(), UTF8) as usize }
    };
    *names.get_or_insert_default().entry(text).or_insert_with(create) as Ref
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

pub fn data_dir() -> PathBuf {
    home().join("Library/Application Support/RAFK")
}

pub fn log_dir() -> PathBuf {
    home().join("Library/Logs/Roblox")
}

// --- Windows -------------------------------------------------------------------

/// The window calls make macOS see RAFK as an app: without this, its icon bounces in the Dock.
fn stay_out_of_the_dock() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        TransformProcessType(&[0, 2], BACKGROUND_APP);
    });
}

/// (owner pid, bounds) of normal app windows, hidden ones included.
fn windows() -> Vec<(u32, Rect)> {
    stay_out_of_the_dock();
    let mut found = Vec::new();
    unsafe {
        let Some(info) = Owned::new(CGWindowListCopyWindowInfo(LIST_NO_DESKTOP, 0)) else { return found };
        for i in 0..CFArrayGetCount(info.0) {
            let window = CFArrayGetValueAtIndex(info.0, i);
            let number = |key| {
                let (value, mut number) = (CFDictionaryGetValue(window, name(key)), 0i64);
                (!value.is_null() && CFNumberGetValue(value, CF_INT64, (&raw mut number).cast()) != 0).then_some(number)
            };
            let (bounds, mut rect) = (CFDictionaryGetValue(window, name("kCGWindowBounds")), Rect::default());
            if bounds.is_null() || !CGRectMakeWithDictionaryRepresentation(bounds, &mut rect) {
                continue;
            }
            // Menus, the Dock and overlays live on other layers.
            if let (Some(pid), Some(0)) = (number("kCGWindowOwnerPID"), number("kCGWindowLayer")) {
                found.push((pid as u32, rect));
            }
        }
    }
    found
}

pub fn game_windows(names: &[String]) -> Vec<GameWindow> {
    let big = windows().into_iter().filter(|(_, r)| r.w.min(r.h) >= MIN_GAME_SIZE);
    let mut owners: Vec<u32> = big.map(|(pid, _)| pid).collect();
    owners.sort_unstable();
    owners.dedup();
    owners.retain(|pid| is_named(&process_name(*pid), names));
    owners.into_iter().map(|pid| GameWindow { id: pid.into(), pid, title: "Roblox".into() }).collect()
}

pub fn foreground_window() -> i64 {
    // Not the topmost window: it can belong to an inactive app. Not NSWorkspace either: its
    // answer goes stale in a program without an AppKit run loop.
    stay_out_of_the_dock();
    let (mut serial, mut pid) = ([0; 2], 0);
    let known = unsafe { GetFrontProcess(&mut serial) == 0 && GetProcessPID(&serial, &mut pid) == 0 };
    if known { pid.into() } else { 0 }
}

pub fn is_window(id: i64) -> bool {
    if id <= 0 {
        return false;
    }
    let answer = unsafe { libc::kill(id as c_int, 0) };
    answer == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// An app, seen through Accessibility.
struct Element(Owned);

impl Element {
    fn app(id: i64) -> Option<Self> {
        let app = Owned::new(unsafe { AXUIElementCreateApplication(id as c_int) })?;
        unsafe { AXUIElementSetMessagingTimeout(app.0, 1.0) };
        Some(Self(app))
    }

    fn get(element: Ref, attribute: &'static str) -> Result<Option<Owned>, c_int> {
        let mut value = null();
        match unsafe { AXUIElementCopyAttributeValue(element, name(attribute), &mut value) } {
            0 => Ok(Owned::new(value)),
            error => Err(error),
        }
    }

    fn flag(element: Ref, attribute: &'static str) -> bool {
        matches!(Self::get(element, attribute), Ok(Some(value)) if unsafe { CFBooleanGetValue(value.0) } != 0)
    }

    fn set(element: Ref, attribute: &'static str, on: bool) {
        unsafe { AXUIElementSetAttributeValue(element, name(attribute), if on { kCFBooleanTrue } else { kCFBooleanFalse }) };
    }

    /// True if every window of the app is minimized in the Dock; `restore` brings them back.
    fn docked(&self, restore: bool) -> bool {
        let Ok(Some(windows)) = Self::get(self.0.0, "AXWindows") else { return false };
        let count = unsafe { CFArrayGetCount(windows.0) };
        let all: Vec<Ref> = (0..count).map(|i| unsafe { CFArrayGetValueAtIndex(windows.0, i) }).collect();
        let docked = !all.is_empty() && all.iter().all(|w| Self::flag(*w, "AXMinimized"));
        if docked && restore {
            all.iter().for_each(|w| Self::set(*w, "AXMinimized", false));
        }
        docked
    }
}

pub fn is_minimized(id: i64) -> bool {
    Element::app(id).is_some_and(|app| Element::flag(app.0.0, "AXHidden") || app.docked(false))
}

pub fn minimize_window(id: i64) {
    // Hiding (⌘H) rather than minimizing: no animation, and the previous app comes back.
    if let Some(app) = Element::app(id) {
        Element::set(app.0.0, "AXHidden", true);
    }
}

pub fn focus_window(id: i64) -> bool {
    let Some(app) = Element::app(id) else { return false };
    if Element::flag(app.0.0, "AXHidden") {
        Element::set(app.0.0, "AXHidden", false);
    }
    app.docked(true);
    let mut serial = [0; 2];
    let known = unsafe { GetProcessForPID(id as c_int, &mut serial) } == 0;
    // A full-screen Roblox lives on its own Space: sliding there takes a while.
    for attempt in 0..20 {
        if foreground_window() == id {
            return true;
        }
        if known && attempt % 5 < 4 {
            unsafe { SetFrontProcess(&serial) };
        } else {
            Element::set(app.0.0, "AXFrontmost", true);
        }
        sleep(0.1);
    }
    foreground_window() == id
}

/// Leaves the window time to handle the focus or a key.
pub fn settle(_id: i64) {
    sleep(0.15);
}

pub fn is_hung(id: i64) -> bool {
    /// Apps that replied to Accessibility at least once.
    static ANSWERED: Mutex<Option<HashSet<i64>>> = Mutex::new(None);
    let Some(app) = Element::app(id) else { return false };
    let silent = matches!(Element::get(app.0.0, "AXHidden"), Err(AX_CANNOT_COMPLETE));
    let mut answered = lock(&ANSWERED);
    let answered = answered.get_or_insert_default();
    if !silent {
        answered.insert(id);
        return false;
    }
    answered.contains(&id) // an app that never replies isn't proof of a hang
}

/// macOS has no way to make another app's window transparent.
pub fn can_hide() -> bool {
    false
}

pub fn is_layered(_id: i64) -> bool {
    false
}

pub fn set_invisible(_id: i64, _invisible: bool) {}

/// A browser with an app mode, and the arguments that come before the browser's own.
pub fn app_browser() -> Option<(PathBuf, Vec<String>)> {
    let browsers = ["Google Chrome", "Microsoft Edge", "Brave Browser", "Chromium"];
    let found = browsers.into_iter().find(|name| Path::new(&format!("/Applications/{name}.app")).exists())?;
    Some(("/usr/bin/open".into(), ["-na", found, "--args"].map(str::to_owned).to_vec()))
}

// --- Processes -------------------------------------------------------------------

/// (pid, name) of every running process.
pub fn list_processes() -> Vec<(u32, String)> {
    let mut pids: Vec<c_int> = vec![0; 16384];
    let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), std::mem::size_of_val(&pids[..]) as c_int) };
    pids.truncate(count.max(0) as usize);
    pids.into_iter().map(|pid| (pid as u32, process_name(pid as u32))).collect()
}

/// "" if the process is gone.
pub fn process_name(pid: u32) -> String {
    let mut buffer = [0u8; 256];
    unsafe { proc_name(pid as c_int, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    CStr::from_bytes_until_nul(&buffer).unwrap_or_default().to_string_lossy().into_owned()
}

/// Opens a link (roblox://, http://) with the program registered for it.
pub fn launch(uri: &str) -> Result<(), String> {
    if unix::succeeds(&["/usr/bin/open", uri]) { Ok(()) } else { Err(format!("aucune application n'ouvre {uri}")) }
}

/// Opens a text file in the default text editor.
pub fn edit(path: &Path) -> Result<(), String> {
    let path = path.to_string_lossy();
    if unix::succeeds(&["/usr/bin/open", "-t", &path]) { Ok(()) } else { Err("aucun éditeur de texte".into()) }
}

// --- Input -----------------------------------------------------------------------

fn post_key(code: u16, down: bool) -> bool {
    unsafe {
        let Some(event) = Owned::new(CGEventCreateKeyboardEvent(null(), code, down)) else { return false };
        if [LEFT, RIGHT].contains(&code) {
            CGEventSetFlags(event.0, ARROW_FLAGS);
        }
        CGEventPost(HID_EVENT_TAP, event.0);
    }
    true
}

/// Presses a key, by its code.
pub fn tap(code: u16, hold: f64) -> Result<(), String> {
    let sent = post_key(code, true);
    sleep(hold);
    if post_key(code, false) && sent { Ok(()) } else { Err("macOS a refusé la touche".into()) }
}

/// Time since the last keyboard or mouse input, ours included.
pub fn idle_seconds() -> f64 {
    unsafe { CGEventSourceSecondsSinceLastEventType(HID_STATE, ANY_INPUT) }
}

/// Blocks, calling `on_press` at each press of F<number>; false if unavailable.
pub fn hotkey_loop(number: u32, on_press: &dyn Fn(), wanted: &dyn Fn() -> bool, ready: Sender<()>) -> bool {
    let Some(&code) = F_KEYS.get(number as usize - 1) else { return false };
    let _ = ready.send(());
    // shortcut: polled 50×/s, a tap shorter than 20 ms can be missed; a real listener needs an AppKit main loop
    let mut was_down = false;
    while wanted() {
        let down = unsafe { CGEventSourceKeyState(HID_STATE, code) };
        if down && !was_down {
            on_press();
        }
        was_down = down;
        sleep(0.02);
    }
    true
}

// --- The rest ----------------------------------------------------------------------

pub fn prevent_sleep(enabled: bool) {
    static AWAKE: Mutex<Option<Child>> = Mutex::new(None);
    let mut awake = lock(&AWAKE);
    if let Some(mut child) = awake.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if enabled {
        // Display too: a locked Mac doesn't deliver keys to Roblox. -w: ends with us, whatever happens.
        match unix::spawn(&["/usr/bin/caffeinate", "-di", "-w", &std::process::id().to_string()]) {
            Ok(child) => *awake = Some(child),
            Err(e) => warning!("Le Mac pourra s'endormir ({e})"),
        }
    }
}

/// What stops RAFK from working here; `prompt` lets macOS show its permission dialog.
pub fn problems(prompt: bool) -> Vec<String> {
    let trusted = unsafe {
        let (key, value) = (name("AXTrustedCheckOptionPrompt"), if prompt { kCFBooleanTrue } else { kCFBooleanFalse });
        let options = Owned::new(CFDictionaryCreate(null(), &key, &value, 1, &raw const kCFTypeDictionaryKeyCallBacks, null_mut()));
        AXIsProcessTrustedWithOptions(options.as_ref().map_or(null(), |o| o.0)) != 0
    };
    if trusted {
        return Vec::new();
    }
    vec![
        "RAFK n'a pas le droit d'envoyer des touches : Réglages Système > Confidentialité et sécurité > \
         Accessibilité, active l'application qui lance RAFK (Terminal), puis relance RAFK"
            .into(),
    ]
}

/// For the live check: whether `idle_seconds` can't see the keys sent by `tap`.
pub fn idle_misses_own_keys() -> bool {
    false
}
