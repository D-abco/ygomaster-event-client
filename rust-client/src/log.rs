//! A small log file, so that players can send something useful when asking for
//! help. Never write player identities to it.

use crate::client::data_dir;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_LOG_BYTES: u64 = 256 * 1024;

/// Output of the most recently launched client.
pub fn client_log_path() -> Result<PathBuf, String> {
    Ok(data_dir()?.join("client.log"))
}

/// Logging is best effort: a full disk must not break the launcher.
pub fn write(message: &str) {
    if let Ok(directory) = data_dir() {
        let _ = append(&directory.join("launcher.log"), message);
    }
}

pub fn recent(lines: usize) -> String {
    data_dir()
        .map(|directory| tail(&directory.join("launcher.log"), lines))
        .unwrap_or_default()
}

pub fn recent_client(lines: usize) -> String {
    client_log_path()
        .map(|path| tail(&path, lines))
        .unwrap_or_default()
}

fn append(path: &Path, message: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    if fs::metadata(path).is_ok_and(|metadata| metadata.len() > MAX_LOG_BYTES) {
        fs::rename(path, path.with_extension("log.old"))?;
    }

    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let line = format!("{} {}\n", timestamp(seconds), message.replace('\n', " "));

    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

fn tail(path: &Path, lines: usize) -> String {
    // Client output is not guaranteed to be valid UTF-8.
    let bytes = fs::read(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<_> = text.lines().collect();

    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Formats Unix seconds as UTC, using the standard civil-from-days algorithm.
fn timestamp(seconds: u64) -> String {
    let days = seconds / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);

    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        seconds / 3_600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::WorkDirectory;

    #[test]
    fn timestamps_are_correct() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(timestamp(1_798_761_599), "2026-12-31 23:59:59Z");
    }

    #[test]
    fn logs_are_appended_rotated_and_tailed() {
        let work = WorkDirectory::create().unwrap();
        let path = work.path.join("launcher.log");

        for message in ["one", "two\nlines", "three"] {
            append(&path, message).unwrap();
        }

        let recent = tail(&path, 2);
        assert_eq!(recent.lines().count(), 2);
        assert!(recent.contains("two lines") && recent.ends_with("three"));

        fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize + 1]).unwrap();
        append(&path, "fresh").unwrap();
        assert_eq!(tail(&path, 9).lines().count(), 1);
        assert!(work.path.join("launcher.log.old").is_file());
    }
}
