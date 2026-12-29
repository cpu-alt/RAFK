//! A tiny Wayland client: just the wire protocol and the four extensions RAFK needs.
//!
//! - zwlr_foreign_toplevel_manager_v1: list and focus windows (Sway, Hyprland, niri, labwc…)
//! - zwp_virtual_keyboard_v1: press keys, no special permission
//! - ext_idle_notifier_v1: is the user at the computer (KDE has this one too)
//!
//! GNOME offers none of them.
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::{lock, now, sleep};

/// (interface, highest version we know)
type Interface = (&'static str, u32);
const TOPLEVELS: Interface = ("zwlr_foreign_toplevel_manager_v1", 3);
const KEYBOARDS: Interface = ("zwp_virtual_keyboard_manager_v1", 1);
const IDLE: Interface = ("ext_idle_notifier_v1", 2);
const SEAT: Interface = ("wl_seat", 1);

const DISPLAY: u32 = 1;
const STATE_MINIMIZED: u32 = 1;
const STATE_ACTIVATED: u32 = 2;
const IDLE_MS: u32 = 1000;
/// Nobody types for this long without a one-second pause: the compositor is holding the
/// idle signal back, because an app (a game, a video) asked it to keep the screen on.
const NEVER_IDLE_SECONDS: f64 = 300.0;
const KEYMAP: &[u8] = b"xkb_keymap {
xkb_keycodes { include \"evdev+aliases(qwerty)\" };
xkb_types { include \"complete\" };
xkb_compat { include \"complete\" };
xkb_symbols { include \"pc+us+inet(evdev)\" };
};\0";

/// What an object id stands for: how to read its events.
#[derive(Clone, Copy)]
enum Object {
    Display,
    Registry,
    Callback,
    Toplevels,
    Toplevel(i64),
    IdleNotification,
    /// Its events don't matter.
    Other,
}

#[derive(Default, Clone)]
struct Toplevel {
    handle: u32,
    title: String,
    app_id: String,
    states: Vec<u32>,
}

#[derive(Default)]
struct State {
    objects: HashMap<u32, Object>,
    /// Interface -> (name, version) offered by the compositor.
    globals: HashMap<String, (u32, u32)>,
    done: Vec<u32>,
    lost: bool,
    /// Our own numbering: the compositor recycles its handles.
    toplevels: BTreeMap<i64, Toplevel>,
    last_window: i64,
    idle_since: Option<f64>,
    active_since: f64,
}

struct Writer {
    socket: UnixStream,
    last_id: u32,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    writer: Mutex<Writer>,
}

pub struct Wayland {
    shared: Arc<Shared>,
    registry: u32,
    seat: u32,
    toplevels: u32,
    keyboards: u32,
    idle: u32,
    keyboard: Mutex<u32>,
}

/// Arguments of a request.
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn int(mut self, value: u32) -> Self {
        self.0.extend(value.to_ne_bytes());
        self
    }

    fn text(self, text: &str) -> Self {
        let mut body = self.int(text.len() as u32 + 1);
        body.0.extend(text.as_bytes());
        body.0.push(0);
        body.0.resize(body.0.len().next_multiple_of(4), 0);
        body
    }
}

fn ints(body: &[u8]) -> impl Iterator<Item = u32> {
    body.as_chunks().0.iter().map(|b| u32::from_ne_bytes(*b))
}

fn int(body: &[u8]) -> u32 {
    ints(body).next().unwrap_or(0)
}

fn text(body: &[u8]) -> String {
    let end = 4 + (int(body) as usize).saturating_sub(1);
    String::from_utf8_lossy(body.get(4..end).unwrap_or_default()).into_owned()
}

fn message(target: u32, opcode: u32, body: Body) -> Vec<u8> {
    let head = Body::default().int(target).int((8 + body.0.len() as u32) << 16 | opcode);
    [head.0, body.0].concat()
}

/// Sends bytes along with an open file.
fn send_with_fd(socket: RawFd, bytes: &[u8], fd: RawFd) -> io::Result<()> {
    unsafe {
        let mut part = libc::iovec { iov_base: bytes.as_ptr() as *mut _, iov_len: bytes.len() };
        let mut control = [0u64; 8]; // aligned, and bigger than CMSG_SPACE(4)
        let mut header: libc::msghdr = std::mem::zeroed();
        header.msg_iov = &mut part;
        header.msg_iovlen = 1;
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = libc::CMSG_SPACE(4) as _;
        let first = libc::CMSG_FIRSTHDR(&header);
        (*first).cmsg_level = libc::SOL_SOCKET;
        (*first).cmsg_type = libc::SCM_RIGHTS;
        (*first).cmsg_len = libc::CMSG_LEN(4) as _;
        libc::CMSG_DATA(first).cast::<RawFd>().write_unaligned(fd);
        match libc::sendmsg(socket, &header, libc::MSG_NOSIGNAL) {
            sent if sent == bytes.len() as isize => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Shared {
    fn send(&self, target: u32, opcode: u32, body: Body) -> io::Result<()> {
        lock(&self.writer).socket.write_all(&message(target, opcode, body))
    }

    /// Sends a request that creates an object, whose id `body` puts among the arguments.
    fn create(&self, object: Object, target: u32, opcode: u32, body: impl FnOnce(u32) -> Body) -> io::Result<u32> {
        // Locked until it's sent: the compositor wants the ids in order.
        let mut writer = lock(&self.writer);
        writer.last_id += 1;
        let id = writer.last_id;
        lock(&self.state).objects.insert(id, object);
        writer.socket.write_all(&message(target, opcode, body(id)))?;
        Ok(id)
    }

    fn read(&self, mut socket: UnixStream) {
        let mut buffer = Vec::new();
        let mut chunk = [0; 16384];
        while let Ok(n @ 1..) = socket.read(&mut chunk) {
            buffer.extend_from_slice(&chunk[..n]);
            let mut start = 0;
            while buffer.len() - start >= 8 {
                let (target, word) = (int(&buffer[start..]), int(&buffer[start + 4..]));
                let size = (word >> 16) as usize;
                if size < 8 || buffer.len() - start < size {
                    break;
                }
                self.on_event(target, word & 0xFFFF, &buffer[start + 8..start + size]);
                start += size;
            }
            buffer.drain(..start);
        }
        lock(&self.state).lost = true;
        self.changed.notify_all();
        warning!("Connexion à Wayland perdue");
    }

    fn on_event(&self, target: u32, opcode: u32, body: &[u8]) {
        let mut state = lock(&self.state);
        let Some(object) = state.objects.get(&target).copied() else { return };
        match (object, opcode) {
            (Object::Display, 0) => error!("Erreur Wayland : {}", text(body.get(8..).unwrap_or_default())),
            (Object::Display, 1) => drop(state.objects.remove(&int(body))), // an id we may forget
            (Object::Registry, 0) if body.len() >= 12 => {
                let offer = (int(body), int(&body[body.len() - 4..]));
                state.globals.entry(text(&body[4..])).or_insert(offer);
            }
            (Object::Callback, _) => {
                state.done.push(target);
                self.changed.notify_all();
            }
            (Object::Toplevels, 0) => {
                state.last_window += 1;
                let (number, handle) = (state.last_window, int(body));
                state.objects.insert(handle, Object::Toplevel(number));
                state.toplevels.insert(number, Toplevel { handle, ..Default::default() });
            }
            (Object::Toplevel(number), 6) => {
                state.toplevels.remove(&number);
                state.objects.remove(&target);
                drop(state);
                let _ = self.send(target, 7, Body::default());
            }
            (Object::Toplevel(number), _) => {
                let Some(top) = state.toplevels.get_mut(&number) else { return };
                match opcode {
                    0 => top.title = text(body),
                    1 => top.app_id = text(body),
                    4 => top.states = ints(body).skip(1).collect(),
                    _ => {}
                }
            }
            (Object::IdleNotification, 0) => state.idle_since = Some(now() - f64::from(IDLE_MS) / 1000.0),
            (Object::IdleNotification, _) => {
                state.idle_since = None;
                state.active_since = now();
            }
            _ => {}
        }
    }

    /// Waits until the compositor has handled everything sent so far.
    fn roundtrip(&self) -> io::Result<()> {
        let id = self.create(Object::Callback, DISPLAY, 0, |id| Body::default().int(id))?;
        let state = lock(&self.state);
        let waiting = |s: &mut State| !s.lost && !s.done.contains(&id);
        let (mut state, _) = self.changed.wait_timeout_while(state, Duration::from_secs(5), waiting).unwrap_or_else(|e| e.into_inner());
        let before = state.done.len();
        state.done.retain(|done| *done != id);
        if state.done.len() < before { Ok(()) } else { Err(io::Error::other("the Wayland compositor does not answer")) }
    }
}

impl Wayland {
    pub fn connect() -> io::Result<Self> {
        let name = std::env::var_os("WAYLAND_DISPLAY").filter(|n| !n.is_empty()).ok_or(io::ErrorKind::NotFound)?;
        let folder = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default());
        let socket = UnixStream::connect(folder.join(name))?;
        let reader = socket.try_clone()?;
        let mut state = State { active_since: now(), ..Default::default() };
        state.objects.insert(DISPLAY, Object::Display);
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            changed: Condvar::new(),
            writer: Mutex::new(Writer { socket, last_id: DISPLAY }),
        });
        let for_reader = shared.clone();
        std::thread::spawn(move || for_reader.read(reader));

        let registry = shared.create(Object::Registry, DISPLAY, 1, |id| Body::default().int(id))?;
        shared.roundtrip()?;
        let mut client =
            Self { shared, registry, seat: 0, toplevels: 0, keyboards: 0, idle: 0, keyboard: Mutex::new(0) };
        client.seat = client.bind(SEAT, Object::Other)?.0;
        if client.seat != 0 {
            client.watch_idle()?;
            client.keyboards = client.bind(KEYBOARDS, Object::Other)?.0;
            client.toplevels = client.bind(TOPLEVELS, Object::Toplevels)?.0;
        }
        client.shared.roundtrip()?; // the windows…
        client.shared.roundtrip()?; // …then their details
        Ok(client)
    }

    /// (id, version), 0 if the compositor doesn't offer this interface.
    fn bind(&self, (interface, known): Interface, object: Object) -> io::Result<(u32, u32)> {
        let offer = lock(&self.shared.state).globals.get(interface).copied();
        let Some((name, offered)) = offer else { return Ok((0, 0)) };
        let version = offered.min(known);
        let body = |id| Body::default().int(name).text(interface).int(version).int(id);
        Ok((self.shared.create(object, self.registry, 0, body)?, version))
    }

    fn watch_idle(&mut self) -> io::Result<()> {
        let (idle, version) = self.bind(IDLE, Object::Other)?;
        self.idle = idle;
        if idle != 0 {
            // Version 2 can ignore apps that keep the screen on: only real input counts.
            let opcode = if version >= 2 { 2 } else { 1 };
            let body = |id| Body::default().int(id).int(IDLE_MS).int(self.seat);
            self.shared.create(Object::IdleNotification, idle, opcode, body)?;
        }
        Ok(())
    }

    // --- windows --------------------------------------------------------------

    pub fn has_windows(&self) -> bool {
        self.toplevels != 0
    }

    /// (id, class, title): this protocol doesn't tell the pid.
    pub fn windows(&self) -> Vec<(i64, String, String)> {
        let state = lock(&self.shared.state);
        state.toplevels.iter().map(|(id, t)| (*id, t.app_id.clone(), t.title.clone())).collect()
    }

    pub fn active(&self) -> i64 {
        let state = lock(&self.shared.state);
        state.toplevels.iter().find(|(_, t)| t.states.contains(&STATE_ACTIVATED)).map_or(0, |(id, _)| *id)
    }

    fn get(&self, id: i64) -> Option<Toplevel> {
        lock(&self.shared.state).toplevels.get(&id).cloned()
    }

    pub fn exists(&self, id: i64) -> bool {
        self.get(id).is_some()
    }

    pub fn is_minimized(&self, id: i64) -> bool {
        self.get(id).is_some_and(|t| t.states.contains(&STATE_MINIMIZED))
    }

    pub fn minimize(&self, id: i64) {
        if let Some(top) = self.get(id) {
            let _ = self.shared.send(top.handle, 2, Body::default());
        }
    }

    pub fn focus(&self, id: i64) -> bool {
        let Some(top) = self.get(id) else { return false };
        if top.states.contains(&STATE_MINIMIZED) {
            let _ = self.shared.send(top.handle, 3, Body::default());
        }
        let _ = self.shared.send(top.handle, 4, Body::default().int(self.seat));
        for _ in 0..20 {
            if self.active() == id {
                return true;
            }
            sleep(0.05);
        }
        false
    }

    // --- keyboard -------------------------------------------------------------

    pub fn can_type(&self) -> bool {
        self.keyboards != 0
    }

    pub fn key(&self, code: u16, down: bool) -> io::Result<()> {
        let mut keyboard = lock(&self.keyboard);
        if *keyboard == 0 {
            let id = self.shared.create(Object::Other, self.keyboards, 0, |id| Body::default().int(self.seat).int(id))?;
            let fd = unsafe { libc::memfd_create(c"rafk-keymap".as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
            file.write_all(KEYMAP)?;
            let request = message(id, 0, Body::default().int(1).int(KEYMAP.len() as u32));
            send_with_fd(lock(&self.shared.writer).socket.as_raw_fd(), &request, file.as_raw_fd())?;
            self.shared.roundtrip()?;
            *keyboard = id;
        }
        let time = (now() * 1000.0) as u32;
        self.shared.send(*keyboard, 1, Body::default().int(time).int(code.into()).int(down.into()))
    }

    // --- idle -----------------------------------------------------------------

    /// None when the compositor can't tell.
    pub fn idle_seconds(&self) -> Option<f64> {
        let state = lock(&self.shared.state);
        match state.idle_since {
            _ if self.idle == 0 || state.lost => None,
            Some(since) => Some(now() - since),
            None if now() - state.active_since > NEVER_IDLE_SECONDS => None,
            None => Some(0.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format() {
        let bytes = message(3, 5, Body::default().text("abc").text("abcd").int(7));
        assert_eq!(bytes.len(), 8 + (4 + 4) + (4 + 8) + 4);
        assert_eq!((int(&bytes), int(&bytes[4..])), (3, (32 << 16) | 5));
        assert_eq!(text(&bytes[8..]), "abc");
        assert_eq!(text(&bytes[16..]), "abcd");
        assert_eq!(text(&[]), "", "never trust a length");
        assert_eq!(text(&[255, 255, 0, 0, b'a']), "");
    }
}
