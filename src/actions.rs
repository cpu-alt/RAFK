//! Anti-AFK actions. Each one leaves the character roughly where it was.
use crate::{sleep, sys};

/// Every key RAFK can press. The backends' `KEY_CODES` follow the same order.
pub const KEYS: [&str; 9] = ["space", "w", "a", "s", "d", "i", "o", "left", "right"];

/// (keys, seconds each one is held)
type Steps = (&'static [&'static str], f64);

const ACTIONS: [(&str, Steps); 5] = [
    ("jump", (&["space"], 0.1)),
    ("walk", (&["w", "s"], 0.25)),
    ("strafe", (&["a", "d"], 0.25)),
    ("camera", (&["left", "right"], 0.3)),
    ("zoom", (&["i", "o"], 0.2)),
];

/// `spec` is a named action ("jump") or a raw key ("key:space").
fn resolve(spec: &str) -> Result<Steps, String> {
    if let Some(key) = spec.strip_prefix("key:") {
        let known = KEYS.iter().position(|k| *k == key);
        let i = known.ok_or_else(|| format!("Unknown key {key:?} (known: {})", KEYS.join(", ")))?;
        return Ok((&KEYS[i..=i], 0.1));
    }
    let known = ACTIONS.iter().find(|(name, _)| *name == spec);
    known.map(|(_, steps)| *steps).ok_or_else(|| {
        let names = ACTIONS.map(|(name, _)| name).join(", ");
        format!("Unknown action {spec:?} (known: {names}, key:<name>)")
    })
}

pub fn check(spec: &str) -> Result<(), String> {
    resolve(spec).map(drop)
}

pub fn run(spec: &str) -> Result<(), String> {
    let (keys, mut hold) = resolve(spec)?;
    // Measured on Windows: Roblox takes even a 15 ms press. The shorter, the less the focus is away.
    let brief = cfg!(windows);
    if brief {
        hold = 0.04;
    }
    for key in keys {
        press(key, hold)?;
        if keys.len() > 1 && !brief {
            sleep(0.15);
        }
    }
    Ok(())
}

pub fn press(key: &str, hold: f64) -> Result<(), String> {
    let i = KEYS.iter().position(|k| *k == key).ok_or("unknown key")?;
    sys::tap(sys::KEY_CODES[i], hold)
}
