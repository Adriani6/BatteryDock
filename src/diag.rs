//! `--diagnose` mode: appends timestamped lines to `diagnose.log` next to the config file.
//! Hide decisions are logged only when their reason changes, so the log stays readable.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static ENABLED: AtomicBool = AtomicBool::new(false);
static LAST_DECISION: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
static WRITE_LOCK: Mutex<()> = Mutex::new(());
static STARTED: OnceLock<std::time::Instant> = OnceLock::new();

pub fn enable() {
    ENABLED.store(true, Ordering::Release);
    let _ = STARTED.set(std::time::Instant::now());
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Start a fresh log on every diagnose run
    let _ = std::fs::write(&path, "");
    log(&format!(
        "BatteryDock v{} diagnose session started",
        env!("CARGO_PKG_VERSION")
    ));
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

/// Raw HID frames are traced only during the first minute, so the log doesn't grow with every poll.
pub fn hid_trace_enabled() -> bool {
    enabled()
        && STARTED
            .get()
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60))
}

pub fn log_path() -> PathBuf {
    crate::config::AppConfig::config_path()
        .parent()
        .map(|p| p.join("diagnose.log"))
        .unwrap_or_else(|| PathBuf::from("diagnose.log"))
}

fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let day_secs = secs % 86400.0;
    let h = (day_secs / 3600.0) as u32;
    let m = ((day_secs % 3600.0) / 60.0) as u32;
    let s = day_secs % 60.0;
    format!("{h:02}:{m:02}:{s:06.3} UTC")
}

pub fn log(line: &str) {
    if !enabled() {
        return;
    }
    let _guard = WRITE_LOCK.lock();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = writeln!(f, "[{}] {}", timestamp(), line);
    }
}

pub fn log_block(title: &str, body: &str) {
    if !enabled() {
        return;
    }
    log(title);
    let _guard = WRITE_LOCK.lock();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = writeln!(f, "{body}");
    }
}

/// Records a visibility decision for `target` (e.g. "primary", "monitor 2").
/// Only writes when the decision text differs from the last one for that target.
pub fn log_decision(target: &str, decision: &str) {
    if !enabled() {
        return;
    }
    let map = LAST_DECISION.get_or_init(|| Mutex::new(HashMap::new()));
    let changed = {
        let mut guard = map.lock().unwrap();
        if guard.get(target).map(|s| s.as_str()) == Some(decision) {
            false
        } else {
            guard.insert(target.to_string(), decision.to_string());
            true
        }
    };
    if changed {
        log(&format!("[visibility:{target}] {decision}"));
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hex_formatting() {
        assert_eq!(hex(&[0x51, 0x0b, 0x00]), "51 0b 00");
        assert_eq!(hex(&[]), "");
    }
}
