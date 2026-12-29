//! Finding, launching and killing the Roblox client.
use std::collections::HashSet;

use crate::sys;

#[derive(Debug, Clone, PartialEq)]
pub struct GameWindow {
    pub id: i64,
    /// 0 when the system doesn't tell.
    pub pid: u32,
    pub title: String,
}

pub fn is_named(process: &str, names: &[String]) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(process))
}

/// Roblox processes running without a game window (stuck launch, ghost).
/// Walks all processes: not for the every-second path.
pub fn windowless_pids(names: &[String]) -> HashSet<u32> {
    let windows = sys::game_windows(names);
    if sys::HELPER_PROCESSES && !windows.is_empty() {
        return HashSet::new();
    }
    let all = sys::list_processes().into_iter().filter(|(_, name)| is_named(name, names));
    all.map(|(pid, _)| pid).filter(|pid| windows.iter().all(|w| w.pid != *pid)).collect()
}

/// Open a Roblox place through its roblox:// link.
pub fn launch_place(place_id: u64) {
    info!("Lancement du jeu {place_id}");
    if let Err(e) = sys::launch(&format!("roblox://experiences/start?placeId={place_id}")) {
        error!("Impossible de lancer Roblox : {e}");
    }
}

pub fn kill(pids: &HashSet<u32>) {
    for &pid in pids {
        if sys::terminate_process(pid) {
            info!("Processus Roblox {pid} arrêté");
        } else {
            warning!("Impossible d'arrêter le processus {pid}");
        }
    }
}
