//! X11, spoken directly to the server: no library needed on the computer. Also drives
//! XWayland windows, which is how RAFK reaches Sober on GNOME and KDE.
use std::collections::HashMap;
use std::error::Error;
use std::os::fd::AsRawFd;
use std::sync::Mutex;
use std::sync::mpsc::Sender;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::screensaver::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, GrabMode, ModMask, PropMode, Window};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::{lock, sleep};

type Res<T> = Result<T, Box<dyn Error>>;

/// "The user asked": window managers don't refuse the focus to it.
const SOURCE_PAGER: u32 = 2;
const ICONIC: u32 = 3;
const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
/// X keycode = kernel key code + 8.
const EVDEV_OFFSET: u16 = 8;
const OPACITY: &str = "_NET_WM_WINDOW_OPACITY";

/// One connection to the X server.
pub struct X11 {
    x: RustConnection,
    root: Window,
    atoms: Mutex<HashMap<&'static str, u32>>,
    pub can_type: bool,
}

pub struct Client {
    pub id: i64,
    pub class: String,
    pub title: String,
    pub pid: u32,
}

impl X11 {
    pub fn connect() -> Res<Self> {
        let (x, screen) = x11rb::connect(None)?;
        let root = x.setup().roots[screen].root;
        let can_type = x.xtest_get_version(2, 2).is_ok_and(|c| c.reply().is_ok());
        Ok(Self { x, root, atoms: Mutex::default(), can_type })
    }

    fn atom(&self, name: &'static str) -> Res<u32> {
        if let Some(atom) = lock(&self.atoms).get(name) {
            return Ok(*atom);
        }
        let atom = self.x.intern_atom(false, name.as_bytes())?.reply()?.atom;
        lock(&self.atoms).insert(name, atom);
        Ok(atom)
    }

    fn numbers(&self, window: Window, name: &'static str) -> Vec<u32> {
        let read = || -> Res<Vec<u32>> {
            let reply = self.x.get_property(false, window, self.atom(name)?, AtomEnum::ANY, 0, 4096)?.reply()?;
            Ok(reply.value32().map(Iterator::collect).unwrap_or_default())
        };
        read().unwrap_or_default()
    }

    fn text(&self, window: Window, name: &'static str) -> String {
        let read = || -> Res<Vec<u8>> {
            Ok(self.x.get_property(false, window, self.atom(name)?, AtomEnum::ANY, 0, 4096)?.reply()?.value)
        };
        String::from_utf8_lossy(&read().unwrap_or_default()).replace('\0', " ").trim().to_owned()
    }

    /// The windows the window manager handles.
    pub fn windows(&self) -> Vec<Client> {
        let client = |w: Window| {
            let title = self.text(w, "_NET_WM_NAME");
            Client {
                id: w.into(),
                class: self.text(w, "WM_CLASS"),
                title: if title.is_empty() { self.text(w, "WM_NAME") } else { title },
                pid: self.numbers(w, "_NET_WM_PID").first().copied().unwrap_or(0),
            }
        };
        self.numbers(self.root, "_NET_CLIENT_LIST").into_iter().map(client).collect()
    }

    pub fn active(&self) -> i64 {
        self.numbers(self.root, "_NET_ACTIVE_WINDOW").first().copied().unwrap_or(0).into()
    }

    pub fn exists(&self, id: i64) -> bool {
        self.numbers(self.root, "_NET_CLIENT_LIST").iter().any(|w| i64::from(*w) == id)
    }

    pub fn is_minimized(&self, id: i64) -> bool {
        self.atom("_NET_WM_STATE_HIDDEN").is_ok_and(|hidden| self.numbers(id as Window, "_NET_WM_STATE").contains(&hidden))
    }

    fn ask_window_manager(&self, id: i64, message: &'static str, data: [u32; 5]) -> Res<()> {
        let event = ClientMessageEvent::new(32, id as Window, self.atom(message)?, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        Ok(self.x.send_event(false, self.root, mask, event)?.check()?)
    }

    pub fn minimize(&self, id: i64) {
        let _ = self.ask_window_manager(id, "WM_CHANGE_STATE", [ICONIC, 0, 0, 0, 0]);
    }

    pub fn focus(&self, id: i64) -> bool {
        for attempt in 0..20 {
            if self.active() == id {
                return true;
            }
            if attempt % 5 == 0 {
                let _ = self.ask_window_manager(id, "_NET_ACTIVE_WINDOW", [SOURCE_PAGER, 0, 0, 0, 0]);
            }
            sleep(0.05);
        }
        self.active() == id
    }

    // Compositors honour this property; without one, the window just stays visible.
    pub fn is_transparent(&self, id: i64) -> bool {
        self.numbers(id as Window, OPACITY) == [0]
    }

    pub fn set_transparent(&self, id: i64, on: bool) {
        let set = || -> Res<()> {
            let opacity = self.atom(OPACITY)?;
            if on {
                self.x.change_property32(PropMode::REPLACE, id as Window, opacity, AtomEnum::CARDINAL, &[0])?.check()?;
            } else {
                self.x.delete_property(id as Window, opacity)?.check()?;
            }
            Ok(())
        };
        let _ = set(); // the window may just have closed
    }

    pub fn key(&self, code: u16, down: bool) -> Res<()> {
        let kind = if down { KEY_PRESS } else { KEY_RELEASE };
        let code = u8::try_from(code + EVDEV_OFFSET)?;
        Ok(self.x.xtest_fake_input(kind, code, 0, self.root, 0, 0, 0)?.check()?)
    }

    pub fn idle_seconds(&self) -> Option<f64> {
        let info = self.x.screensaver_query_info(self.root).ok()?.reply().ok()?;
        Some(f64::from(info.ms_since_user_input) / 1000.0)
    }

    pub fn suspend_screensaver(&self, on: bool) {
        if let Ok(request) = self.x.screensaver_suspend(on.into()) {
            let _ = request.check();
        }
    }
}

/// Blocks, calling `on_press` at each press of F<number>; an error if another app owns it.
pub fn hotkey_loop(number: u32, on_press: &dyn Fn(), wanted: &dyn Fn() -> bool, ready: Sender<()>) -> Res<()> {
    let conn = X11::connect()?; // its own connection: waiting for events blocks it
    let code = match number {
        1..=10 => 58 + number,
        11..=12 => 76 + number,
        _ => 170 + number,
    };
    let code = u8::try_from(code + u32::from(EVDEV_OFFSET))?;
    // Caps Lock and Num Lock on or off.
    for locks in [ModMask::default(), ModMask::LOCK, ModMask::M2, ModMask::LOCK | ModMask::M2] {
        conn.x.grab_key(false, conn.root, locks, code, GrabMode::ASYNC, GrabMode::ASYNC)?.check()?;
    }
    let _ = ready.send(());
    while wanted() {
        while let Some(event) = conn.x.poll_for_event()? {
            if let Event::KeyPress(_) = event {
                on_press();
            }
        }
        let mut socket = libc::pollfd { fd: conn.x.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut socket, 1, 500) }; // an event, or half a second
    }
    Ok(())
}
