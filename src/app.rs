//! Main anti-AFK loop: actions, idle detection, watchdog and auto-rejoin.
use std::collections::{BTreeMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::{self, Config, ROBLOX_KICK_SECONDS};
use crate::logwatch::LogWatcher;
use crate::roblox::{self, GameWindow};
use crate::scheduler::{Decision, Situation, backoff, decide};
use crate::{actions, hotkey, lock, notify, now, random, sleep, sys};

const TICK: Duration = Duration::from_secs(1);
/// Line Roblox writes once connected to a game server, also after "Reconnect" in
/// the same window: it ends a detected disconnect.
const JOINED_PATTERN: &str = "Connection accepted from";
/// The OS stamps injected input slightly after we sent it.
const OWN_INPUT_GRACE: f64 = 1.0;
/// Roblox couldn't be focused: wait before trying again.
const RETRY_SECONDS: f64 = 15.0;
const SETUP_CHECK_SECONDS: f64 = 60.0;

/// Set by Ctrl+C and by the system asking us to leave.
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Default)]
struct WindowState {
    pid: u32,
    title: String,
    last_activity: f64,
    interval: f64,
    hung_since: Option<f64>,
    hung_reported: bool,
    postponed_logged: bool,
}

/// What the other threads see of the loop: a copy, so that they never wait for it.
#[derive(Default, Clone)]
struct View {
    windows: BTreeMap<i64, WindowState>,
    nudges: u32,
    /// How long the last action kept the focus, in ms.
    focus_ms: Option<u64>,
    relaunches: u32,
    disconnected: bool,
    needs_setup: bool,
}

/// The part shared with the dashboard, the tray icon and the hotkey.
pub struct App {
    cfg: RwLock<Arc<Config>>,
    /// Held while a setting changes: one at a time.
    changing: Mutex<()>,
    paused: AtomicBool,
    stopping: AtomicBool,
    nudge_requested: AtomicBool,
    started: f64,
    view: Mutex<View>,
    looper: Mutex<Option<Thread>>,
}

impl App {
    pub fn new(cfg: Config) -> Arc<Self> {
        Arc::new(Self {
            cfg: RwLock::new(Arc::new(cfg)),
            changing: Mutex::default(),
            paused: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            nudge_requested: AtomicBool::new(false),
            started: now(),
            view: Mutex::default(),
            looper: Mutex::default(),
        })
    }

    /// The settings as they are now: they can change at any time.
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Applies settings right away and writes them to config.toml. All or nothing.
    pub fn change(self: &Arc<Self>, changes: &serde_json::Map<String, Value>) -> Result<(), String> {
        let _one_at_a_time = lock(&self.changing);
        let old = self.cfg();
        let (text, mut new) = config::change(&old.path, changes)?;
        new.path = old.path.clone();
        if !changes.contains_key("place_id") {
            new.place_id = old.place_id; // --place isn't in the file
        }
        let new_key = new.pause_hotkey != old.pause_hotkey;
        if new_key && !hotkey::listen(self, &new.pause_hotkey) {
            hotkey::listen(self, &old.pause_hotkey);
            return Err(format!("{} is not available", new.pause_hotkey));
        }
        if let Err(e) = config::save(&old.path, &text) {
            if new_key {
                hotkey::listen(self, &old.pause_hotkey);
            }
            warning!("Réglages non enregistrés ({} : {e})", old.path.display());
            return Err("Can't write config.toml".into());
        }
        let new_webhook = new.discord_webhook != old.discord_webhook;
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(new);
        info!("Réglages modifiés : {}", changes.keys().cloned().collect::<Vec<_>>().join(", "));
        if new_webhook {
            self.notify("🔔 RAFK connecté");
        }
        self.wake();
        Ok(())
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Relaxed)
    }

    pub fn toggle_pause(&self) {
        if self.paused.fetch_xor(true, Relaxed) {
            info!("▶ Reprise");
        } else {
            info!("⏸ Pause (appuie encore sur {} pour reprendre)", self.cfg().pause_hotkey);
        }
        self.wake();
    }

    /// The main loop runs the action on its next tick.
    pub fn request_nudge(&self) {
        self.nudge_requested.store(true, Relaxed);
        self.wake();
    }

    pub fn stop(&self) {
        self.stopping.store(true, Relaxed);
        self.wake();
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Relaxed) || INTERRUPTED.load(Relaxed)
    }

    fn wake(&self) {
        if let Some(thread) = lock(&self.looper).as_ref() {
            thread.unpark();
        }
    }

    pub fn window_count(&self) -> usize {
        lock(&self.view).windows.len()
    }

    pub fn nudges(&self) -> u32 {
        lock(&self.view).nudges
    }

    fn notify(&self, message: &str) {
        notify::send(&self.cfg().discord_webhook, message);
    }

    fn summary(&self) -> String {
        let minutes = ((now() - self.started) / 60.0) as u64;
        let view = lock(&self.view);
        format!("{}h{:02} actif, {} actions, {} relances", minutes / 60, minutes % 60, view.nudges, view.relaunches)
    }

    /// State for the dashboard.
    pub fn snapshot(&self) -> Value {
        let cfg = self.cfg();
        let (now, foreground, view) = (now(), sys::foreground_window(), lock(&self.view).clone());
        let windows = view.windows.iter().map(|(id, w)| {
            json!({
                "id": id,
                "pid": w.pid,
                "title": w.title,
                "elapsed": now - w.last_activity,
                "interval": w.interval,
                "hung": w.hung_since.is_some(),
                "focused": *id == foreground,
            })
        });
        json!({
            "version": crate::VERSION,
            "page": *crate::dashboard::PAGE_ID,
            "platform": std::env::consts::OS,
            "paused": self.is_paused(),
            "stealth": cfg.stealth && sys::can_hide(),
            "can_hide": sys::can_hide(),
            "hotkey": cfg.pause_hotkey,
            "uptime": now - self.started,
            "nudges": view.nudges,
            "focus_ms": view.focus_ms,
            "relaunches": view.relaunches,
            "kick": ROBLOX_KICK_SECONDS,
            "force_after": cfg.force_after_seconds,
            "place_id": cfg.rejoin(),
            "settings": {
                "place_id": cfg.place_id,
                "auto_rejoin": cfg.auto_rejoin,
                "interval_seconds": cfg.interval_seconds,
                // Roblox can miss an action: past this, the next one would come too late.
                "interval_max": cfg.force_after_seconds.min(ROBLOX_KICK_SECONDS / 2.0) - cfg.jitter_seconds,
                "actions": cfg.actions,
                "pause_hotkey": cfg.pause_hotkey,
                "prevent_sleep": cfg.prevent_sleep,
                // The address is a secret: the page only needs to know that there is one.
                "discord": !cfg.discord_webhook.trim().is_empty(),
            },
            "disconnected": view.disconnected,
            "needs_setup": view.needs_setup,
            "windows": windows.collect::<Vec<_>>(),
        })
    }
}

/// Tells the user's input from the keys RAFK sends.
struct UserIdle {
    /// Last input we believe came from the user, not from us.
    input_at: f64,
    own_input_until: f64,
}

impl UserIdle {
    fn new(now: f64, system_idle: f64) -> Self {
        Self { input_at: now - system_idle, own_input_until: now - system_idle }
    }

    fn seconds(&mut self, now: f64, system_idle: f64) -> f64 {
        let last = now - system_idle;
        // Input stamped at or just after the end of our action is ours: ignore it.
        if last > self.own_input_until + OWN_INPUT_GRACE {
            self.input_at = last;
        }
        now - self.input_at
    }
}

/// Makes the window visible again whatever happens.
struct Invisible(i64);

impl Drop for Invisible {
    fn drop(&mut self) {
        sys::set_invisible(self.0, false);
    }
}

type Finder = Box<dyn Fn(&[String]) -> Vec<GameWindow> + Send>;

pub struct Loop {
    app: Arc<App>,
    find: Finder,
    logwatch: Option<LogWatcher>,
    view: View,
    idle: UserIdle,
    killed: HashSet<u32>,
    /// Windows found from now on have just opened.
    looked: bool,
    awake: bool,
    /// Interval and jitter the windows' next actions were drawn with.
    pace: (f64, f64),
    no_window_since: Option<f64>,
    next_launch_at: f64,
    launch_attempts: u32,
    setup_problems: Vec<String>,
    next_setup_check: f64,
}

impl Loop {
    pub fn new(app: &Arc<App>) -> Self {
        Self::with_finder(app, Box::new(sys::game_windows))
    }

    /// `find` lists the game windows (the live check only wants to see its own).
    pub fn with_finder(app: &Arc<App>, find: Finder) -> Self {
        Self {
            logwatch: app.cfg().detect_disconnect.then(|| Self::log_watcher(&app.cfg(), &sys::log_dir())),
            app: app.clone(),
            find,
            view: View::default(),
            idle: UserIdle::new(now(), sys::idle_seconds()),
            killed: HashSet::new(),
            looked: false,
            awake: false,
            pace: (app.cfg().interval_seconds, app.cfg().jitter_seconds),
            no_window_since: None,
            next_launch_at: f64::NEG_INFINITY,
            launch_attempts: 0,
            setup_problems: Vec::new(),
            next_setup_check: f64::NEG_INFINITY,
        }
    }

    fn log_watcher(cfg: &Config, folder: &std::path::Path) -> LogWatcher {
        LogWatcher::new(cfg.disconnect_patterns.iter().cloned().chain([JOINED_PATTERN.to_owned()]), folder)
    }

    fn find(&self) -> Vec<GameWindow> {
        (self.find)(&self.app.cfg().process_names)
    }

    /// Blocks until `App::stop` or a signal.
    pub fn run(&mut self) {
        let app = self.app.clone();
        let cfg = app.cfg();
        let hotkey = &cfg.pause_hotkey;
        info!(
            "Anti-AFK actif : action toutes les ~{}s ({}){}. Pour arrêter : « Quit RAFK » ou rafk --quit",
            app.cfg().interval_seconds,
            app.cfg().actions.join(", "),
            if hotkey.is_empty() { String::new() } else { format!(", {hotkey} pour pause") },
        );
        app.notify("🟢 RAFK démarré");
        *lock(&app.looper) = Some(thread::current());
        if let Some(place) = app.cfg().place_id
            && self.find().is_empty()
        {
            roblox::launch_place(place);
            // Give it time to open before the watchdog launches it again.
            self.no_window_since = Some(now());
            self.next_launch_at = now() + app.cfg().launch_wait_seconds;
        }
        while !app.is_stopping() {
            // RAFK runs unattended for hours: one bad tick must not end it. The panic hook logs it.
            let _ = catch_unwind(AssertUnwindSafe(|| self.step()));
            self.publish();
            if !app.is_stopping() {
                thread::park_timeout(TICK);
            }
        }
        let summary = app.summary();
        info!("Arrêt — {summary}");
        app.notify(&format!("🔴 RAFK arrêté — {summary}"));
    }

    /// The settings that aren't simply read when needed.
    fn follow_settings(&mut self) {
        let cfg = self.app.cfg();
        if self.awake != cfg.prevent_sleep {
            self.awake = cfg.prevent_sleep;
            sys::prevent_sleep(self.awake); // from this thread: on Windows it lasts as long as it does
        }
        let pace = (cfg.interval_seconds, cfg.jitter_seconds);
        if self.pace != pace {
            self.pace = pace;
            let intervals: Vec<f64> = self.view.windows.iter().map(|_| self.interval()).collect();
            self.view.windows.values_mut().zip(intervals).for_each(|(w, interval)| w.interval = interval);
        }
    }

    fn step(&mut self) {
        self.follow_settings();
        if self.app.nudge_requested.swap(false, Relaxed) {
            if self.nudge_once() == 0 {
                warning!("Aucune fenêtre Roblox à réveiller");
            }
        } else if self.app.is_paused() {
            // No actions, but keep the disconnect status true.
            let found = self.find();
            let _ = self.check_disconnect(&found);
        } else {
            self.tick();
        }
    }

    fn publish(&self) {
        *lock(&self.app.view) = self.view.clone();
    }

    /// Acts on every game window now. Returns how many there are.
    pub fn nudge_once(&mut self) -> usize {
        let ids: Vec<i64> = self.find().iter().map(|w| w.id).collect();
        if !ids.is_empty() {
            self.nudge(&ids);
        }
        ids.len()
    }

    fn tick(&mut self) {
        let now = now();
        if now >= self.next_setup_check {
            self.check_setup(now);
        }
        let found = self.find();
        self.sync_windows(&found, now);
        let disconnected = self.check_disconnect(&found);
        roblox::kill(&disconnected);
        self.watchdog(&found, now);

        let user_idle = self.idle.seconds(now, sys::idle_seconds());
        let foreground = sys::foreground_window();
        if self.view.disconnected {
            return;
        }
        let mut due = Vec::new();
        for (&id, state) in &mut self.view.windows {
            let decision = decide(Situation {
                elapsed: now - state.last_activity,
                interval: state.interval,
                user_idle,
                roblox_foreground: id == foreground,
                required_idle: self.app.cfg().user_idle_seconds,
                force_after: self.app.cfg().force_after_seconds,
            });
            match decision {
                Decision::Playing => state.last_activity = now,
                Decision::Wait => {}
                Decision::Postpone => {
                    if !state.postponed_logged {
                        info!("Tu utilises le PC, action reportée (forcée avant le kick)");
                        state.postponed_logged = true;
                    }
                }
                Decision::Force => {
                    info!("Action forcée pour éviter le kick");
                    due.push(id);
                }
                Decision::Nudge => due.push(id),
            }
        }
        if !due.is_empty() {
            self.nudge(&due);
        }
    }

    fn check_setup(&mut self, now: f64) {
        self.next_setup_check = now + SETUP_CHECK_SECONDS;
        let problems = sys::problems(false);
        for problem in problems.iter().filter(|p| !self.setup_problems.contains(p)) {
            warning!("{problem}");
        }
        self.view.needs_setup = !problems.is_empty();
        self.setup_problems = problems;
    }

    fn sync_windows(&mut self, found: &[GameWindow], now: f64) {
        self.view.windows.retain(|id, _| {
            let open = found.iter().any(|w| w.id == *id);
            if !open {
                warning!("Fenêtre Roblox {id} fermée");
            }
            open
        });
        for w in found {
            if self.view.windows.contains_key(&w.id) {
                continue;
            }
            info!("Fenêtre Roblox détectée : {:?} (pid {})", w.title, w.pid);
            if sys::is_layered(w.id) {
                // Left invisible by a RAFK killed mid-action (Roblox itself never is layered).
                sys::set_invisible(w.id, false);
            }
            let interval = self.interval();
            let state = WindowState {
                pid: w.pid,
                title: w.title.clone(),
                // Open before RAFK: it may have been idle for long, so act at the first pause.
                last_activity: if self.looked { now } else { now - interval },
                interval,
                ..Default::default()
            };
            self.view.windows.insert(w.id, state);
            self.killed.remove(&w.pid); // the OS reuses pids
            self.launch_attempts = 0;
            self.view.disconnected = false;
        }
        self.looked = true;
    }

    fn interval(&self) -> f64 {
        self.app.cfg().interval_seconds + self.app.cfg().jitter_seconds * (2.0 * random() - 1.0)
    }

    // --- acting ---------------------------------------------------------------

    fn nudge(&mut self, ids: &[i64]) {
        let foreground = sys::foreground_window();
        let give_back = self.app.cfg().restore_focus && !ids.contains(&foreground) && sys::is_window(foreground);
        let previous = give_back.then_some(foreground);
        for &id in ids {
            let start = Instant::now();
            let done = self.nudge_window(id, previous);
            let ms = start.elapsed().as_millis() as u64;
            self.idle.own_input_until = now();
            match &done {
                Ok(spec) => {
                    self.view.focus_ms = Some(ms);
                    info!("Action « {spec} » envoyée en {ms} ms (fenêtre {id})");
                }
                Err(e) => warning!("{e} (fenêtre {id})"),
            }
            self.after_nudge(id, done.is_ok(), now());
        }
        self.publish();
    }

    fn after_nudge(&mut self, id: i64, done: bool, now: f64) {
        let interval = self.interval();
        if done {
            self.view.nudges += 1;
        }
        if let Some(state) = self.view.windows.get_mut(&id) {
            if done {
                state.last_activity = now;
                state.interval = interval;
                state.postponed_logged = false;
            } else {
                state.interval = now - state.last_activity + RETRY_SECONDS;
            }
        }
    }

    /// Focus Roblox, act, give the focus back. In stealth mode Roblox stays fully
    /// transparent meanwhile: Roblox only reads input while focused.
    fn nudge_window(&self, id: i64, previous: Option<i64>) -> Result<String, String> {
        let cfg = self.app.cfg();
        let was_minimized = sys::is_minimized(id);
        let _invisible = cfg.stealth.then(|| {
            sys::set_invisible(id, true);
            Invisible(id)
        });
        if !sys::focus_window(id) {
            return Err("Impossible de mettre Roblox au premier plan".into());
        }
        if was_minimized {
            sleep(0.15); // it hasn't drawn anything for a while
        }
        sys::settle(id);
        let spec = &cfg.actions[(random() * cfg.actions.len() as f64) as usize % cfg.actions.len()];
        let done = actions::run(spec);
        // Another window came to the front meanwhile: it got the keys, not Roblox.
        let kept_focus = sys::foreground_window() == id;
        sys::settle(id);
        if was_minimized && cfg.restore_minimized {
            sys::minimize_window(id);
        }
        if !kept_focus {
            return Err("Roblox a perdu le premier plan pendant l'action".into());
        }
        if let Some(previous) = previous {
            sys::focus_window(previous);
        }
        done.map(|()| spec.clone())
    }

    // --- watchdog & rejoin ----------------------------------------------------

    fn watchdog(&mut self, found: &[GameWindow], now: f64) {
        let rejoin = self.app.cfg().rejoin();
        let timeout = self.app.cfg().hang_timeout_seconds;
        let mut hung = HashSet::new();
        for w in found {
            let Some(state) = self.view.windows.get_mut(&w.id) else { continue };
            if !sys::is_hung(w.id) {
                state.hung_since = None;
                state.hung_reported = false;
            } else if now - *state.hung_since.get_or_insert(now) >= timeout {
                hung.insert(w.pid);
                if !state.hung_reported {
                    error!("Roblox ne répond plus depuis {timeout}s");
                    self.app.notify("⚠️ Roblox ne répond plus");
                    state.hung_reported = true;
                }
            }
        }
        if !hung.is_empty() {
            if rejoin.is_some() {
                roblox::kill(&hung);
            }
            return;
        }
        if !found.is_empty() {
            self.no_window_since = None;
            return;
        }
        let since = *self.no_window_since.get_or_insert_with(|| {
            warning!("Aucune fenêtre Roblox trouvée");
            if rejoin.is_some() {
                self.app.notify("⚠️ Roblox fermé / déconnecté, relance prévue");
            }
            now
        });
        if let Some(place) = rejoin
            && now - since >= self.app.cfg().rejoin_after_seconds
            && now >= self.next_launch_at
        {
            self.relaunch(place, now);
        }
    }

    /// Follows Roblox's log. Returns the processes to kill so that the watchdog rejoins.
    #[must_use]
    fn check_disconnect(&mut self, found: &[GameWindow]) -> HashSet<u32> {
        let line = self.logwatch.as_mut().filter(|_| !found.is_empty()).and_then(LogWatcher::poll);
        if let Some(line) = line {
            if line.to_lowercase().contains(&JOINED_PATTERN.to_lowercase()) {
                if self.view.disconnected {
                    info!("Reconnecté au jeu");
                    self.view.disconnected = false;
                    // A new server session starts a fresh idle timer.
                    self.view.windows.values_mut().for_each(|w| w.last_activity = now());
                }
            } else {
                error!("Déconnexion détectée dans les logs Roblox : {}", line.chars().take(200).collect::<String>());
                self.app.notify("⚠️ Déconnecté du jeu");
                self.view.disconnected = true;
            }
        }
        // Relaunch only when not paused: a disconnect seen during a pause is handled on resume.
        if !self.view.disconnected || self.app.cfg().rejoin().is_none() || self.app.is_paused() {
            return HashSet::new();
        }
        found.iter().map(|w| w.pid).filter(|pid| self.killed.insert(*pid)).collect()
    }

    fn relaunch(&mut self, place: u64, now: f64) {
        let ghosts = roblox::windowless_pids(&self.app.cfg().process_names);
        if !ghosts.is_empty() {
            info!("Nettoyage de {} processus Roblox sans fenêtre", ghosts.len());
            roblox::kill(&ghosts);
        }
        roblox::launch_place(place);
        self.view.relaunches += 1;
        self.app.notify(&format!("🔁 Relance du jeu {place}"));
        self.next_launch_at = now + backoff(self.launch_attempts);
        self.launch_attempts += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;
    use crate::logwatch::tests::{append, folder};

    // Real lines from a Roblox client log (12/2026).
    const KICK: &str = "2026-12-19T15:31:52.552Z,20170.5,1b24,6,Info [DFLog::NetworkClient] Client:Disconnect setting replicator disconnect reason to 278\n";
    const JOIN: &str = "2026-12-19T11:07:38.093Z,4316.0,1348,6,Info [DFLog::NetworkClient] Connection accepted from 128.116.32.33|50321\n";

    fn setup(name: &str, config: &str) -> (Loop, std::path::PathBuf, Vec<GameWindow>) {
        let log = folder(name).join("s.log");
        append(&log, "boot\n");
        let mut looper = Loop::new(&App::new(parse(config).unwrap()));
        looper.logwatch = Some(Loop::log_watcher(&looper.app.cfg(), log.parent().unwrap()));
        (looper, log, vec![GameWindow { id: 1, pid: 42, title: "Roblox".into() }])
    }

    #[test]
    fn own_input_is_not_the_user() {
        let mut idle = UserIdle::new(1000.0, 100.0);
        idle.own_input_until = 1000.0;
        assert_eq!(idle.seconds(1010.0, 9.5), 110.0, "last input 0.5 s after our action ended");
        assert_eq!(idle.seconds(1010.0, 2.0), 2.0);
        assert_eq!(UserIdle::new(1000.0, f64::INFINITY).seconds(1001.0, f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn failed_focus_waits_before_retrying() {
        let (mut looper, ..) = setup("focus", "");
        looper.view.windows.insert(7, WindowState { last_activity: 300.0, interval: 600.0, ..Default::default() });
        looper.after_nudge(7, false, 1000.0);
        assert_eq!(looper.view.windows[&7].interval, 700.0 + RETRY_SECONDS);
        assert_eq!(looper.view.nudges, 0);
        looper.after_nudge(7, true, 1000.0);
        assert_eq!(looper.view.windows[&7].last_activity, 1000.0);
        assert!((420.0..=540.0).contains(&looper.view.windows[&7].interval));
        assert_eq!(looper.view.nudges, 1);
    }

    #[test]
    fn settings_apply_at_once_and_are_kept() {
        let path = folder("change").join("config.toml");
        std::fs::write(&path, "# mine\ninterval_seconds = 600 # slow\nlaunch_place_id = 7\n").unwrap();
        let mut cfg = config::load(&path).unwrap();
        cfg.path = path.clone();
        cfg.prevent_sleep = false;
        let mut looper = Loop::new(&App::new(cfg));
        looper.view.windows.insert(7, WindowState { interval: 600.0, ..Default::default() });
        let change = |app: &Arc<App>, json: Value| app.change(json.as_object().unwrap());

        change(&looper.app, json!({ "interval_seconds": 180, "place_id": null, "prevent_sleep": false })).unwrap();
        looper.follow_settings();
        assert!((120.0..=240.0).contains(&looper.view.windows[&7].interval), "the wait under way changes too");
        assert_eq!(looper.app.cfg().place_id, None, "the old name of the setting is gone as well");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\ninterval_seconds = 180 # slow\n"), "{text}");

        for wrong in [
            json!({ "interval_seconds": 5000 }),
            json!({ "actions": [] }),
            json!({ "process_names": ["explorer.exe"] }),
            json!({ "discord_webhook": "https://evil.example/api/webhooks/1/x" }),
            json!({ "stealth": false, "nope": 1 }),
        ] {
            assert!(change(&looper.app, wrong.clone()).is_err(), "{wrong}");
        }
        assert!(looper.app.cfg().stealth, "all or nothing");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_window_open_before_rafk_may_be_close_to_the_kick() {
        let mut looper = Loop::new(&App::new(Config::default()));
        let window = |id| GameWindow { id, pid: id as u32, title: "Roblox".into() };
        looper.sync_windows(&[window(1)], 5000.0);
        looper.sync_windows(&[window(1), window(2)], 5001.0);
        let elapsed = |id| 5001.0 - looper.view.windows[&id].last_activity;
        assert!(elapsed(1) >= looper.view.windows[&1].interval, "RAFK restarted: due now");
        assert_eq!(elapsed(2), 0.0, "just opened");
    }

    #[test]
    fn kick_then_reconnect_in_the_same_window() {
        let (mut looper, log, found) = setup("reconnect", "");
        append(&log, KICK);
        assert!(looper.check_disconnect(&found).is_empty(), "no place_id: nothing to relaunch");
        assert!(looper.view.disconnected);
        append(&log, JOIN);
        let _ = looper.check_disconnect(&found);
        assert!(!looper.view.disconnected);
        append(&log, &format!("{KICK}{JOIN}"));
        let _ = looper.check_disconnect(&found);
        assert!(!looper.view.disconnected, "the latest event wins within one poll");
    }

    #[test]
    fn paused_detects_but_relaunches_only_on_resume() {
        let (mut looper, log, found) = setup("paused", "place_id = 123");
        looper.app.toggle_pause();
        append(&log, KICK);
        assert!(looper.check_disconnect(&found).is_empty());
        assert!(looper.view.disconnected);
        looper.app.toggle_pause();
        assert_eq!(looper.check_disconnect(&found), HashSet::from([42]));
        assert!(looper.check_disconnect(&found).is_empty(), "killed once only");
    }
}
