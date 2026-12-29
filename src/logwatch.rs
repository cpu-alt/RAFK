//! Detect in-game disconnects (error 277, kicks…) by tailing Roblox's own logs.
//!
//! The game window stays open on the "Disconnected" dialog, so the watchdog can't
//! see it; the client log can.
use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Studio, the installer and the crash handler log to the same folder as the game.
const NOT_THE_GAME: [&str; 3] = ["studio", "installer", "crashhandler"];

pub struct LogWatcher {
    patterns: Vec<String>,
    folder: PathBuf,
    /// How far each file was read.
    offsets: HashMap<u64, u64>,
}

/// Sober reuses the name "latest.log" for each session, so names don't identify a log there.
#[cfg(unix)]
fn file_id(_path: &Path, metadata: &Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(metadata)
}

#[cfg(windows)]
fn file_id(path: &Path, _metadata: &Metadata) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

fn logs(folder: &Path) -> impl Iterator<Item = (PathBuf, Metadata)> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter_map(|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !name.ends_with(".log") || NOT_THE_GAME.iter().any(|word| name.contains(word)) {
            return None;
        }
        // Not entry.metadata(): on Windows its size lags behind for a file being written.
        // An error means that Roblox deleted an old log while we looked.
        let path = entry.path();
        fs::metadata(&path).ok().map(|m| (path, m))
    })
}

/// The game being played, or the last one: the place the user launched, not the part of the
/// game they were teleported to, which can't always be joined from outside.
pub fn current_game(folder: &Path) -> Option<u64> {
    let mut logs: Vec<_> = logs(folder).collect();
    logs.sort_by_key(|(_, m)| std::cmp::Reverse(m.modified().ok()));
    logs.iter().find_map(|(path, _)| launched_place(&String::from_utf8_lossy(&fs::read(path).ok()?)))
}

fn launched_place(log: &str) -> Option<u64> {
    let field = |line: &str, name: &str| Some(line.split_once(name)?.1.split(',').next()?.trim().to_owned());
    // (place, whole game, whether the user launched it)
    let joins = log.lines().rev().filter(|l| l.contains("game_join_loadtime")).filter_map(|line| {
        let place: u64 = field(line, "placeid:")?.parse().ok()?;
        let launched = field(line, "referral_page:").is_some_and(|page| !page.is_empty());
        Some((place, field(line, "universeid:"), launched))
    });
    let mut joins = joins.peekable();
    let (last, game, _) = joins.peek()?.clone();
    joins.find(|(_, g, launched)| *launched && *g == game).map(|(place, ..)| place).or(Some(last))
}

impl LogWatcher {
    /// Starts at the end of whatever exists now: old sessions don't count.
    pub fn new(patterns: impl IntoIterator<Item = String>, folder: &Path) -> Self {
        Self {
            patterns: patterns.into_iter().map(|p| p.to_lowercase()).collect(),
            folder: folder.to_owned(),
            offsets: logs(folder).map(|(path, m)| (file_id(&path, &m), m.len())).collect(),
        }
    }

    /// The last new log line matching a pattern, if any: the latest event wins
    /// (a disconnect followed by a rejoin means connected).
    pub fn poll(&mut self) -> Option<String> {
        let (path, metadata) = logs(&self.folder).max_by_key(|(_, m)| m.modified().ok())?;
        let offset = self.offsets.entry(file_id(&path, &metadata)).or_default();
        if *offset == metadata.len() {
            return None; // nothing new: don't even open it
        }
        if *offset > metadata.len() {
            *offset = 0; // emptied and started over
        }
        let mut chunk = Vec::new();
        let mut file = File::open(&path).ok()?;
        file.seek(SeekFrom::Start(*offset)).ok()?;
        file.read_to_end(&mut chunk).ok()?;
        // Only consume complete lines; keep a partial last line for the next poll.
        chunk.truncate(chunk.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
        *offset += chunk.len() as u64;
        let text = String::from_utf8_lossy(&chunk);
        let found = text.lines().rfind(|line| {
            let line = line.to_lowercase();
            self.patterns.iter().any(|p| line.contains(p))
        });
        found.map(|line| line.trim().to_owned())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_game_the_user_launched() {
        let join = |place: u64, game: u64, page: &str| {
            format!(
                "2026-12-29T09:32:43.226Z,428.2,7454,6 [FLog::GameJoinLoadTime] Report game_join_loadtime: \
                 placeid:{place}, join_time:0.6, universeid:{game}, referral_page:{page}, sid:23b9, userid:1, \n"
            )
        };
        assert_eq!(launched_place("nothing here\n"), None);
        assert_eq!(launched_place(&(join(10, 1, "RequestGame") + &join(11, 1, ""))), Some(10), "teleported inside the game");
        assert_eq!(launched_place(&(join(10, 1, "RequestGame") + &join(20, 2, "RequestGame"))), Some(20), "changed game");
        assert_eq!(launched_place(&(join(10, 1, "RequestGame") + &join(30, 3, ""))), Some(30), "sent to another game");

        let folder = folder("current");
        append(&folder.join("a_Player_last.log"), &join(10, 1, "RequestGame"));
        crate::sleep(0.05);
        append(&folder.join("b_Player_last.log"), "a session that joined nothing\n");
        assert_eq!(current_game(&folder), Some(10));
    }

    /// An empty folder of its own for each test.
    pub fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("rafk-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    pub fn append(path: &Path, text: &str) {
        fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
    }

    fn watch(folder: &Path) -> LogWatcher {
        LogWatcher::new(["Lost connection with reason".to_owned()], folder)
    }

    fn pause() {
        crate::sleep(0.05); // so that the logs don't have the same date
    }

    #[test]
    fn only_new_complete_matching_lines() {
        let dir = folder("lines");
        let log = dir.join("s.log");
        append(&log, "Lost connection with reason: old\n");
        let mut watcher = watch(&dir);
        assert_eq!(watcher.poll(), None);
        append(&log, "noise\n2026 [FLog::Network] LOST connection with reason : 277\nnoise\n");
        assert!(watcher.poll().unwrap().contains("277"));
        assert_eq!(watcher.poll(), None);
        append(&log, "Lost connection with");
        assert_eq!(watcher.poll(), None);
        append(&log, " reason: 279\n");
        assert_eq!(watcher.poll().unwrap(), "Lost connection with reason: 279");
    }

    #[test]
    fn default_patterns_match_real_roblox_lines() {
        let dir = folder("real");
        let log = dir.join("s.log");
        let mut watcher = LogWatcher::new(crate::config::Config::default().disconnect_patterns, &dir);
        for line in [
            "2026-12-19T11:06:40.455Z,4258.455078,2538,6,Info [DFLog::NetworkClient] Client:Disconnect setting replicator disconnect reason to 278\n",
            "... disconnected with reason: Lost connection to the game server, please reconnect\n",
        ] {
            append(&log, line);
            assert!(watcher.poll().is_some(), "{line}");
        }
        append(&log, "Client:Disconnect setting replicator disconnect reason to 285\n");
        assert_eq!(watcher.poll(), None, "285 = you left: must not trigger a relaunch");
    }

    #[test]
    fn follows_the_new_session_and_ignores_other_programs() {
        let dir = folder("sessions");
        append(&dir.join("0.1_Player_A_last.log"), "boot\n");
        let mut watcher = watch(&dir);
        append(&dir.join("0.1_Player_A_last.log"), "Lost connection with reason: 277\n");
        pause();
        append(&dir.join("0.1_Studio_B_last.log"), "Lost connection with reason: studio\n");
        append(&dir.join("0.1_Player_A_CrashHandler_last.log"), "x\n");
        assert!(watcher.poll().unwrap().contains("277"));
        append(&dir.join("0.2_Player_C_last.log"), "Lost connection with reason: new session\n");
        assert!(watcher.poll().unwrap().contains("new session"));
    }

    #[test]
    fn going_back_to_an_older_log_does_not_reread_it() {
        let dir = folder("back");
        append(&dir.join("a.log"), "Lost connection with reason: old\n");
        append(&dir.join("b.log"), "x\n");
        let mut watcher = watch(&dir);
        for name in ["b.log", "a.log", "b.log", "a.log"] {
            pause();
            append(&dir.join(name), "noise\n");
            assert_eq!(watcher.poll(), None);
        }
    }

    #[test]
    fn same_file_started_over() {
        let dir = folder("over"); // Sober's latest.log
        let log = dir.join("latest.log");
        append(&log, &"a long first session\n".repeat(20));
        let mut watcher = watch(&dir);
        fs::write(&log, "Lost connection with reason: 278\n").unwrap();
        assert!(watcher.poll().unwrap().contains("278"));
    }

    #[test]
    fn missing_folder_is_harmless() {
        assert_eq!(watch(Path::new("/nope/nope")).poll(), None);
    }
}
