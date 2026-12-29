// No console window on a double-click; `sys::use_terminal` brings back the one RAFK was typed in.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rafk::app::{App, Loop};
use rafk::config::{self, Config};
use rafk::{dashboard, hotkey, info, journal, roblox, sys, warning};

const HELP: &str = "\
Anti-AFK Roblox pour Windows, macOS et Linux

Utilisation : rafk [options]
Sans option, RAFK démarre et ouvre son tableau de bord.

  -c, --config FICHIER  fichier de config (défaut : config.toml)
      --place ID        ID du jeu à lancer (et à relancer si déconnecté)
      --open            ouvre le tableau de bord au démarrage
      --pause           met en pause / reprend le RAFK qui tourne déjà
      --quit            arrête le RAFK qui tourne déjà
      --list            affiche les fenêtres Roblox détectées
      --once            envoie une seule action puis quitte
      --version         affiche la version
  -h, --help            affiche cette aide";

#[derive(PartialEq, Clone, Copy)]
enum Task {
    Run,
    Send(&'static str),
    List,
    Once,
    Version,
    Help,
}

struct Args {
    task: Task,
    config: Option<PathBuf>,
    place: Option<u64>,
    open: bool,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut args = args.into_iter().peekable();
    let mut parsed = Args { task: Task::Run, config: None, place: None, open: args.peek().is_none() };
    while let Some(arg) = args.next() {
        let (name, mut value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name.to_owned(), Some(value.to_owned())),
            _ => (arg, None),
        };
        let mut value = || value.take().or_else(|| args.next()).ok_or(format!("{name} attend une valeur"));
        match name.as_str() {
            "-c" | "--config" => parsed.config = Some(value()?.into()),
            "--place" => parsed.place = Some(value()?.parse().map_err(|_| "--place attend un nombre")?),
            "--open" => parsed.open = true,
            "--pause" => parsed.task = Task::Send("pause"),
            "--quit" => parsed.task = Task::Send("quit"),
            "--list" => parsed.task = Task::List,
            "--once" => parsed.task = Task::Once,
            "--version" => parsed.task = Task::Version,
            "-h" | "--help" => parsed.task = Task::Help,
            _ => return Err(format!("Option inconnue : {name}\n\n{HELP}")),
        }
    }
    Ok(parsed)
}

/// config.toml here, else in RAFK's own folder.
fn default_config() -> PathBuf {
    let here = PathBuf::from("config.toml");
    if here.exists() { here } else { sys::data_dir().join(here) }
}

fn list_windows(cfg: &Config) -> u8 {
    let windows = sys::game_windows(&cfg.process_names);
    let ghosts = roblox::windowless_pids(&cfg.process_names);
    for w in &windows {
        println!("✔ fenêtre {}  pid {}  {:?}", w.id, w.pid, w.title);
    }
    for pid in &ghosts {
        println!("✘ pid {pid} : Roblox sans fenêtre de jeu (réduit près de l'horloge, ou lancement bloqué)");
    }
    if windows.is_empty() && ghosts.is_empty() {
        println!("Roblox n'est pas lancé.");
    }
    for problem in sys::problems(false) {
        println!("✘ {problem}");
    }
    windows.is_empty().into()
}

fn run(cfg: Config, open: bool) -> u8 {
    let port = cfg.dashboard_port;
    if cfg.dashboard && dashboard::running(port).is_some() {
        info!("RAFK tourne déjà : ouverture de son tableau de bord");
        dashboard::open(port);
        return 0;
    }
    let log_file = if cfg.log_file.is_empty() { sys::data_dir().join("rafk.log") } else { PathBuf::from(&cfg.log_file) };
    if let Err(e) = journal::log_to_file(&log_file) {
        warning!("Pas de fichier de log ({} : {e})", log_file.display());
    }
    sys::catch_signals();
    let app = App::new(cfg);
    if app.cfg.dashboard {
        if let Err(e) = dashboard::start(&app, port) {
            sys::fatal(&format!("The dashboard port {port} can't be used ({e}): change dashboard_port in config.toml."));
            return 3;
        }
        if open {
            dashboard::open(port);
        }
    }
    #[cfg(windows)] // elsewhere the dashboard has its own Quit button
    let tray = rafk::tray::start(&app, port);
    sys::problems(true); // macOS asks for its permission; the main loop logs what's missing
    if app.cfg.prevent_sleep {
        sys::prevent_sleep(true);
    }
    if !app.cfg.pause_hotkey.is_empty() {
        hotkey::listen(&app);
    }
    Loop::new(&app).run();
    #[cfg(windows)]
    rafk::tray::stop(tray);
    sys::prevent_sleep(false);
    0
}

fn start(args: Args) -> u8 {
    if args.task != Task::Run {
        sys::use_terminal();
    }
    match args.task {
        Task::Help => {
            println!("{HELP}");
            return 0;
        }
        Task::Version => {
            println!("rafk {}", rafk::VERSION);
            return 0;
        }
        _ => {}
    }
    let path = args.config.unwrap_or_else(default_config);
    let mut cfg = match config::load(Path::new(&path)) {
        Ok(cfg) => cfg,
        Err(e) => {
            sys::fatal(&format!("Config invalide ({}) : {e}", path.display()));
            return 2;
        }
    };
    cfg.place_id = args.place.or(cfg.place_id);
    cfg.path = std::path::absolute(&path).unwrap_or(path);
    match args.task {
        Task::List => list_windows(&cfg),
        Task::Send(action) => {
            let sent = dashboard::send_action(cfg.dashboard_port, action);
            if !sent {
                sys::fatal("RAFK ne tourne pas (ou son tableau de bord est désactivé).");
            }
            (!sent).into()
        }
        Task::Once => {
            let found = Loop::new(&App::new(cfg)).nudge_once() > 0;
            if !found {
                warning!("Aucune fenêtre Roblox trouvée (essaie --list)");
            }
            (!found).into()
        }
        _ => run(cfg, args.open),
    }
}

fn main() -> ExitCode {
    // Without this, a bug would vanish: there is no console to print it on.
    std::panic::set_hook(Box::new(|panic| rafk::error!("Erreur inattendue : {panic}")));
    match parse_args(std::env::args().skip(1)) {
        Ok(args) => start(args).into(),
        Err(e) => {
            sys::use_terminal();
            sys::fatal(&e);
            2.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Args, String> {
        parse_args(line.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn arguments() {
        assert!(parse("").unwrap().open, "a double-click opens the dashboard");
        let args = parse("--place 42 -c a.toml").unwrap();
        assert_eq!((args.place, args.config, args.open), (Some(42), Some("a.toml".into()), false));
        assert_eq!(parse("--place=42 --open").unwrap().place, Some(42));
        assert!(parse("--pause").unwrap().task == Task::Send("pause"));
        for wrong in ["--nope", "--place", "--place abc", "file.toml"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }
}
