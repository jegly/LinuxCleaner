use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Turns an io error into a short message a person can act on.
pub fn explain(err: &io::Error, path: &Path) -> String {
    let p = path.display();
    match err.raw_os_error() {
        Some(1) => {
            format!("{p}: not permitted. If this folder is locked with chattr +i, unlock it and try again.")
        }
        Some(13) => format!("{p}: permission denied"),
        Some(2) => format!("{p}: no longer exists"),
        Some(40) => format!("{p}: skipped, it is a symlink"),
        Some(20) => format!("{p}: skipped, a parent folder is a symlink or not a folder"),
        Some(16) => format!("{p}: in use"),
        Some(30) => format!("{p}: read-only file system"),
        _ => format!("{p}: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1536), "1.50 KB");
        assert_eq!(format_size(50 * 1024 * 1024), "50.0 MB");
        assert_eq!(format_size(1900 * 1024 * 1024), "1.86 GB");
    }
}
