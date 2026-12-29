//! Optional Discord webhook notifications.
use std::io::Write;
use std::process::{Command, Stdio};

/// curl ships with Windows 10+, macOS and nearly every Linux: no TLS code to carry around.
fn curl() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The full path: Windows would otherwise look for curl.exe next to RAFK.exe first.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut command = Command::new(std::path::Path::new(&root).join(r"System32\curl.exe"));
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        command
    }
    #[cfg(unix)]
    Command::new("curl")
}

fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn curl_config(webhook: &str, message: &str) -> String {
    let body = serde_json::json!({ "username": "RAFK", "content": message }).to_string();
    format!("url = {}\nheader = \"Content-Type: application/json\"\ndata-raw = {}\n", quote(webhook), quote(&body))
}

/// In the background. curl is its own process: the goodbye message leaves even though RAFK exits.
pub fn send(webhook: &str, message: &str) {
    let webhook = webhook.trim();
    if webhook.is_empty() {
        return;
    }
    // The address is a secret: given on stdin, not in the command line every program can read.
    let child = curl()
        .args(["--silent", "--fail", "--max-time", "10", "--user-agent", "RAFK", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(curl_config(webhook, message).as_bytes());
            }
            std::thread::spawn(move || match child.wait() {
                Ok(status) if status.success() => {}
                result => warning!("Notification Discord échouée : {result:?}"),
            });
        }
        Err(e) => warning!("Notification Discord impossible (curl : {e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn curl_sends_the_message_as_written() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let message = "🔁 Relance \"du\" jeu\\ 42\nfin";
        send(&format!("http://{}/hook", server.local_addr().unwrap()), message);
        let (mut stream, _) = server.accept().unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut request = Vec::new();
        let mut chunk = [0; 4096];
        while !request.ends_with(b"}") {
            let n = stream.read(&mut chunk).unwrap();
            assert!(n > 0, "connection closed early");
            request.extend_from_slice(&chunk[..n]);
        }
        let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with("POST /hook"), "{request}");
        let body: serde_json::Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["content"], message);
    }
}
