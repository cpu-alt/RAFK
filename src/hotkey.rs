//! Global pause/resume hotkey, listened for on a background thread.
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::app::App;

/// Goes up each time the hotkey changes: the thread of the previous one ends.
static CURRENT: AtomicU32 = AtomicU32::new(0);
static LISTENER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// "F1".."F24" -> 1..24
pub fn parse(name: &str) -> Result<u32, String> {
    let number = name.trim().strip_prefix(['F', 'f']).and_then(|n| n.parse().ok());
    number.filter(|n| (1..=24).contains(n)).ok_or_else(|| format!("Unsupported hotkey {name:?} (use F1..F24)"))
}

/// Replaces the hotkey ("" for none). Returns whether it works. The OS frees it when RAFK exits.
pub fn listen(app: &Arc<App>, name: &str) -> bool {
    let mut listener = crate::lock(&LISTENER);
    let mine = CURRENT.fetch_add(1, Relaxed) + 1;
    if let Some(previous) = listener.take() {
        let _ = previous.join(); // half a second at most, see `hotkey_loop`
    }
    if name.is_empty() {
        return true;
    }
    let Ok(number) = parse(name) else { return false };
    let (ready, is_ready) = mpsc::channel();
    let (app, name) = (app.clone(), name.to_owned());
    *listener = Some(std::thread::spawn(move || {
        if !crate::sys::hotkey_loop(number, &|| app.toggle_pause(), &|| CURRENT.load(Relaxed) == mine, ready) {
            warning!(
                "Raccourci {name} indisponible ici : associe plutôt la commande « rafk --pause » à un raccourci du système"
            );
        }
    }));
    is_ready.recv_timeout(Duration::from_secs(2)).is_ok()
}
