//! Diagnostic log: %LOCALAPPDATA%\QuickLookRS\logs\ql-diag.log
//! (per-user, no admin). QUICKLOOK_LOG_PATH overrides for tests.
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());

pub fn log_path() -> PathBuf {
    if let Ok(p) = std::env::var("QUICKLOOK_LOG_PATH") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"));
    base.join("QuickLookRS").join("logs").join("ql-diag.log")
}

pub fn log_line(tag: &str, msg: &str) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("{secs} [{tag}] {msg}\n");
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Rotate at ~1MB: RAM/disk hygiene, keep one old file.
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1_000_000 {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}
