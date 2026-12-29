//! Local dashboard: a small web page served on 127.0.0.1, opened as an app window.
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use crate::app::App;
use crate::sys;

const PAGE: &[u8] = include_bytes!("../assets/dashboard.html");
const ICON: &[u8] = include_bytes!("../assets/rafk.ico");
const MAX_REQUEST: usize = 16 * 1024;
/// Outer size of the window, in logical pixels: just fits the compact page.
const WINDOW_SIZE: (i32, i32) = (316, 232);

pub fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/")
}

/// Serves in the background. Returns the port; fails if it's taken.
pub fn start(app: &Arc<App>, port: u16) -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    let app = app.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let app = app.clone();
                    // The browser went away: nothing to do about it.
                    std::thread::spawn(move || drop(answer(stream, &app, port)));
                }
                Err(_) => crate::sleep(0.1), // out of handles: don't spin
            }
        }
    });
    info!("Tableau de bord : {}", url(port));
    Ok(port)
}

fn answer(mut stream: TcpStream, app: &App, port: u16) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::new();
    let mut chunk = [0; 2048];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk)?;
        if n == 0 || request.len() > MAX_REQUEST {
            return Ok(());
        }
        request.extend_from_slice(&chunk[..n]);
    }
    let (code, kind, body) = respond(&String::from_utf8_lossy(&request), app, port);
    write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

type Response = (&'static str, &'static str, Vec<u8>);

fn respond(request: &str, app: &App, port: u16) -> Response {
    let refuse = |code| (code, "text/plain", Vec::new());
    let state = || ("200 OK", "application/json", app.snapshot().to_string().into_bytes());
    let mut lines = request.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let header = |name: &str| {
        let found = lines.clone().take_while(|l| !l.is_empty()).filter_map(|l| l.split_once(':'));
        found.into_iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
    };
    // Blocks DNS rebinding: a foreign site resolving its name to 127.0.0.1.
    let host = header("Host").unwrap_or_default();
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return refuse("403 Forbidden");
    }
    let path = target.split('?').next().unwrap_or_default(); // ?v=N only busts the browser's favicon cache
    match (method, path) {
        ("GET", "/") => ("200 OK", "text/html; charset=utf-8", PAGE.to_vec()),
        ("GET", "/icon.ico") => ("200 OK", "image/x-icon", ICON.to_vec()),
        ("GET", "/api/state") => state(),
        // A foreign website can't add this header without a CORS preflight, which is
        // never answered here, so it can't pause or quit RAFK.
        ("POST", _) if header("X-RAFK") != Some("1") => refuse("403 Forbidden"),
        ("POST", action) => {
            match action {
                "/api/pause" => app.toggle_pause(),
                "/api/nudge" => app.request_nudge(),
                "/api/stealth" => app.toggle_stealth(),
                "/api/quit" => app.stop(),
                _ => return refuse("404 Not Found"),
            }
            state()
        }
        _ => refuse("404 Not Found"),
    }
}

/// Asks the RAFK already running on this port. Returns the body of its answer.
fn ask(port: u16, method: &str, path: &str) -> io::Result<String> {
    let timeout = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    write!(stream, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-RAFK: 1\r\nContent-Length: 0\r\n\r\n")?;
    let mut answer = String::new();
    stream.take(1 << 20).read_to_string(&mut answer)?;
    match answer.split_once("\r\n\r\n") {
        Some((head, body)) if head.starts_with("HTTP/1.1 200") => Ok(body.to_owned()),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// The state of the RAFK already running on this port, if there is one.
pub fn running(port: u16) -> Option<serde_json::Value> {
    let state: serde_json::Value = serde_json::from_str(&ask(port, "GET", "/api/state").ok()?).ok()?;
    state.get("version").is_some().then_some(state)
}

pub fn send_action(port: u16, action: &str) -> bool {
    ask(port, "POST", &format!("/api/{action}")).is_ok()
}

/// A small panel of its own if a browser with an app mode is installed, else a tab.
pub fn open(port: u16) {
    let url = url(port);
    #[cfg(windows)]
    if let Some(window) = sys::dashboard_window() {
        sys::focus_window(window);
        return;
    }
    let (width, height) = WINDOW_SIZE;
    let args = [format!("--app={url}"), format!("--window-size={width},{height}")];
    let opened = sys::app_browser().is_some_and(|(program, first)| {
        let mut command = Command::new(program);
        command.args(first).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(unix)] // Ctrl+C in the terminal is for RAFK, not for the browser
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.spawn().map(|mut child| std::thread::spawn(move || child.wait())).is_ok()
    });
    if !opened && let Err(e) = sys::launch(&url) {
        warning!("Ouvre {url} dans ton navigateur ({e})");
    }
    #[cfg(windows)]
    if opened {
        std::thread::spawn(place_when_open);
    }
}

/// Edge ignores --window-size when it already runs, and opens behind other windows.
#[cfg(windows)]
fn place_when_open() {
    for _ in 0..100 {
        if let Some(window) = sys::dashboard_window() {
            sys::dock_bottom_right(window, WINDOW_SIZE.0, WINDOW_SIZE.1);
            sys::focus_window(window);
            return;
        }
        crate::sleep(0.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn call(app: &App, request: &str) -> (&'static str, String) {
        let (code, _, body) = respond(&format!("{request}\r\n\r\n"), app, 8765);
        (&code[..3], String::from_utf8_lossy(&body).into_owned())
    }

    #[test]
    fn serves_page_icon_and_state_over_the_network() {
        let app = App::new(Config::default());
        let port = start(&app, 0).unwrap();
        assert!(ask(port, "GET", "/").unwrap().contains("<title>RAFK</title>"));
        assert_eq!(running(port).unwrap()["paused"], false);
        assert!(send_action(port, "pause"));
        assert!(app.is_paused());
        assert!(!send_action(port, "nope"));
        assert_eq!(call(&app, "GET /icon.ico?v=2 HTTP/1.1\r\nhost: localhost:8765").0, "200");
    }

    #[test]
    fn a_foreign_website_gets_nothing() {
        let app = App::new(Config::default());
        assert_eq!(call(&app, "GET /api/state HTTP/1.1\r\nHost: evil.example").0, "403");
        assert_eq!(call(&app, "GET /api/state HTTP/1.1").0, "403");
        assert_eq!(call(&app, "POST /api/quit HTTP/1.1\r\nHost: 127.0.0.1:8765").0, "403");
        // Not a header: it comes after the empty line.
        assert_eq!(call(&app, "POST /api/quit HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n\r\nX-RAFK: 1").0, "403");
        assert!(!app.is_stopping());
        assert_eq!(call(&app, "POST /api/quit HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nx-rafk: 1").0, "200");
        assert!(app.is_stopping());
    }

    #[test]
    fn nobody_running() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(running(free).is_none());
        assert!(!send_action(free, "pause"));
    }
}
