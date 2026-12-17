use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const DAEMON_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;

pub(crate) fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("anime-organizer")
}

pub(crate) fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

pub(crate) fn daemon_log_path() -> PathBuf {
    logs_dir().join("daemon.log")
}

pub(crate) fn tray_log_path() -> PathBuf {
    logs_dir().join("tray.log")
}

fn timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(crate) fn log_tray(message: &str) {
    let path = tray_log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{}] {}", timestamp_secs(), message);
    }
}

pub(crate) fn rotate_daemon_log_if_needed() {
    let path = daemon_log_path();
    rotate_log_if_needed(&path, DAEMON_LOG_MAX_BYTES);
}

fn rotate_log_if_needed(path: &std::path::Path, max_bytes: u64) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.len() <= max_bytes {
        return;
    }
    let backup = path.with_extension("log.1");
    let _ = fs::remove_file(&backup);
    let _ = fs::rename(path, backup);
}

pub(crate) fn open_daemon_log() -> Result<File, String> {
    let path = daemon_log_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建日志目录失败：{error}"))?;
    }
    rotate_daemon_log_if_needed();
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("打开 daemon 日志失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_only_happens_when_limit_is_exceeded() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("daemon.log");
        fs::write(&path, b"small").unwrap();
        rotate_log_if_needed(&path, 100);
        assert!(path.exists());
        assert!(!path.with_extension("log.1").exists());

        fs::write(&path, vec![b'x'; 101]).unwrap();
        rotate_log_if_needed(&path, 100);
        assert!(!path.exists());
        assert!(path.with_extension("log.1").exists());
    }
}
