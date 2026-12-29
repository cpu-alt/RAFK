//! Global pause/resume hotkey, listened for on a background thread.
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::app::App;

/// "F1".."F24" -> 1..24
pub fn parse(name: &str) -> Result<u32, String> {
    let number = name.trim().strip_prefix(['F', 'f']).and_then(|n| n.parse().ok());
    number.filter(|n| (1..=24).contains(n)).ok_or_else(|| format!("Unsupported hotkey {name:?} (use F1..F24)"))
}

/// Returns whether it works. Never stopped: the OS frees the hotkey when RAFK exits.
pub fn listen(app: &Arc<App>) -> bool {
    let name = app.cfg.pause_hotkey.clone();
    let Ok(number) = parse(&name) else { return false };
    let (ready, is_ready) = mpsc::channel();
    let app = app.clone();
    std::thread::spawn(move || {
        if !crate::sys::hotkey_loop(number, &|| app.toggle_pause(), ready) {
            warning!(
                "Raccourci {name} indisponible ici : associe plutôt la commande « rafk --pause » à un raccourci du système"
            );
        }
    });
    is_ready.recv_timeout(Duration::from_secs(2)).is_ok()
}
