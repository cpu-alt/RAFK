//! Local dashboard: a small web page served on 127.0.0.1, opened as an app window.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use crate::app::App;
use crate::{config, logwatch, sys};

const PAGE: &[u8] = include_bytes!("../assets/dashboard.html");
const PREACT: &[u8] = include_bytes!("../assets/preact.js");
const ICON: &[u8] = include_bytes!("../assets/rafk.ico");
const MAX_REQUEST: usize = 16 * 1024;
/// Outer size of the window, in logical pixels: just fits the compact page.
/// Also in dashboard.html, which goes back to it.
const WINDOW_SIZE: (i32, i32) = (356, 268);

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

fn answer(mut stream: TcpStream, app: &Arc<App>, port: u16) -> io::Result<()> {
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
    // The settings come in the body.
    let head = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_default() + 4;
    let length = header(&String::from_utf8_lossy(&request[..head]), "Content-Length").and_then(|n| n.parse().ok()).unwrap_or(0);
    if length > MAX_REQUEST {
        return Ok(());
    }
    while request.len() < head + length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        request.extend_from_slice(&chunk[..n]);
    }
    let Response { code, kind, body, quit } = respond(&String::from_utf8_lossy(&request), app, port);
    write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    drop(stream);
    if quit {
        app.stop(); // only now: the program can be gone before this thread's next line
    }
    Ok(())
}

struct Response {
    code: &'static str,
    kind: &'static str,
    body: Vec<u8>,
    quit: bool,
}

/// A header's value; what comes after the empty line isn't one.
fn header(request: &str, name: &str) -> Option<String> {
    let lines = request.split("\r\n").skip(1).take_while(|l| !l.is_empty());
    let mut found = lines.filter_map(|l| l.split_once(':')).filter(|(n, _)| n.eq_ignore_ascii_case(name));
    found.next().map(|(_, value)| value.trim().to_owned())
}

/// Changes the settings given as a JSON object.
fn change(app: &Arc<App>, body: &str) -> Result<(), String> {
    let changes: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    app.change(changes.as_object().ok_or("Not an object")?)
}

fn respond(request: &str, app: &Arc<App>, port: u16) -> Response {
    let refuse = |code| Response { code, kind: "text/plain", body: Vec::new(), quit: false };
    let send = |kind, body| Response { code: "200 OK", kind, body, quit: false };
    let state = || send("application/json", app.snapshot().to_string().into_bytes());
    let (head, body) = request.split_once("\r\n\r\n").unwrap_or((request, ""));
    let mut first = head.split("\r\n").next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    // Blocks DNS rebinding: a foreign site resolving its name to 127.0.0.1.
    let host = header(head, "Host").unwrap_or_default();
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return refuse("403 Forbidden");
    }
    let path = target.split('?').next().unwrap_or_default(); // ?v=N only busts the browser's favicon cache
    match (method, path) {
        ("GET", "/") => send("text/html; charset=utf-8", PAGE.to_vec()),
        ("GET", "/preact.js") => send("text/javascript; charset=utf-8", PREACT.to_vec()),
        ("GET", "/icon.ico") => send("image/x-icon", ICON.to_vec()),
        ("GET", "/api/state") => state(),
        // A foreign website can't add this header without a CORS preflight, which is
        // never answered here, so it can't pause or quit RAFK.
        ("POST", _) if header(head, "X-RAFK").as_deref() != Some("1") => refuse("403 Forbidden"),
        ("POST", action) => {
            match action {
                "/api/pause" => app.toggle_pause(),
                "/api/nudge" => app.request_nudge(),
                "/api/settings" => {
                    if let Err(why) = change(app, body) {
                        return Response { body: why.into_bytes(), ..refuse("400 Bad Request") };
                    }
                }
                "/api/current-game" => {
                    let done = match logwatch::current_game(&sys::log_dir()) {
                        Some(place) => change(app, &format!(r#"{{"place_id":{place},"auto_rejoin":true}}"#)),
                        None => Err("No game found".into()),
                    };
                    if let Err(why) = done {
                        return Response { body: why.into_bytes(), ..refuse("400 Bad Request") };
                    }
                }
                #[cfg(windows)]
                "/api/unmaximize" => sys::dashboard_window().into_iter().for_each(sys::unmaximize),
                "/api/file" => config::edit(&app.cfg().path),
                "/api/quit" => return Response { quit: true, ..state() },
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

/// Changes with the page: one left open during an update knows it must reload.
pub static PAGE_ID: LazyLock<String> = LazyLock::new(|| {
    let mut hasher = DefaultHasher::new();
    PAGE.hash(&mut hasher);
    format!("{:x}", hasher.finish())
});

/// A small panel of its own if a browser with an app mode is installed, else a tab.
/// Returns once it is in place, which can take seconds.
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
        place_when_open();
    }
}

/// Edge ignores --window-size when it already runs, and opens behind other windows.
#[cfg(windows)]
fn place_when_open() {
    for _ in 0..100 {
        if let Some(window) = sys::dashboard_window() {
            sys::fix_size(window);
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

    fn call(app: &Arc<App>, request: &str) -> (&'static str, bool) {
        let response = respond(&format!("{request}\r\n\r\n"), app, 8765);
        (&response.code[..3], response.quit)
    }

    #[test]
    fn serves_page_icon_and_state_over_the_network() {
        let app = App::new(Config::default());
        let port = start(&app, 0).unwrap();
        assert!(ask(port, "GET", "/").unwrap().contains("<title>RAFK</title>"));
        assert!(ask(port, "GET", "/preact.js").unwrap().contains("htmPreact"));
        assert_eq!(running(port).unwrap()["paused"], false);
        assert!(send_action(port, "pause"));
        assert!(app.is_paused());
        assert!(!send_action(port, "nope"));
        assert!(!app.is_stopping());
        assert!(send_action(port, "quit"), "answers before it stops");
        for _ in 0..100 {
            if app.is_stopping() {
                break;
            }
            crate::sleep(0.05);
        }
        assert!(app.is_stopping());
        assert_eq!(call(&app, "GET /icon.ico?v=2 HTTP/1.1\r\nhost: localhost:8765"), ("200", false));
    }

    #[test]
    fn a_foreign_website_gets_nothing() {
        let app = App::new(Config::default());
        let refused = ("403", false);
        assert_eq!(call(&app, "GET /api/state HTTP/1.1\r\nHost: evil.example"), refused);
        assert_eq!(call(&app, "GET /api/state HTTP/1.1"), refused);
        assert_eq!(call(&app, "POST /api/quit HTTP/1.1\r\nHost: 127.0.0.1:8765"), refused);
        // Not a header: it comes after the empty line.
        assert_eq!(call(&app, "POST /api/quit HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n\r\nX-RAFK: 1"), refused);
        assert_eq!(call(&app, "POST /api/quit HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nx-rafk: 1"), ("200", true));
    }

    #[test]
    fn settings_come_in_the_body() {
        let path = crate::logwatch::tests::folder("body").join("config.toml");
        let app = App::new(Config { path: path.clone(), ..Config::default() });
        let port = start(&app, 0).unwrap();
        let post = |body: &str| {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            let head = format!("POST /api/settings HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-RAFK: 1\r\nContent-Length: {}\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).unwrap();
            crate::sleep(0.05); // the body in a packet of its own
            stream.write_all(body.as_bytes()).unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            answer
        };
        assert!(post(r#"{"auto_rejoin": false, "discord_webhook": ""}"#).starts_with("HTTP/1.1 200"));
        assert!(!config::load(&path).unwrap().auto_rejoin, "created with the change in it");
        assert!(post(r#"{"actions": ["dance"]}"#).contains("Unknown action"));
        assert!(post("not json").starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn nobody_running() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(running(free).is_none());
        assert!(!send_action(free, "pause"));
    }
}
