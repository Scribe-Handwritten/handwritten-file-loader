//! Error log shared through Google Drive.
//!
//! Every error is written to a local copy (%APPDATA%\Handwritten File Loader\errors.csv) and,
//! when the shared folder is reachable, to `<folder>\<YYYY-MM> <COMPUTER>.csv`. One file per
//! computer per month means two machines never write the same Drive file at once.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const DEFAULT_FOLDER: &str =
    r"G:\Shared drives\Scribe Workspace\Scribe Master Folder\Scribe Tools\Handwritten File Loader Logs";

const HEADER: &str = "time,computer,user,version,what,file,drive,details";

fn folder_cell() -> &'static Mutex<String> {
    static FOLDER: OnceLock<Mutex<String>> = OnceLock::new();
    FOLDER.get_or_init(|| Mutex::new(DEFAULT_FOLDER.to_string()))
}

/// Set the shared folder (from Settings). Empty = local copy only.
pub fn set_folder(path: &str) {
    if let Ok(mut f) = folder_cell().lock() {
        *f = path.trim().to_string();
    }
}

pub fn folder() -> String {
    folder_cell().lock().map(|f| f.clone()).unwrap_or_default()
}

pub fn computer() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "unknown-pc".into())
}

pub fn local_path() -> PathBuf {
    crate::config::app_dir().join("errors.csv")
}

/// This computer's file for this month inside `dir`.
pub fn shared_file(dir: &Path) -> PathBuf {
    dir.join(format!("{} {}.csv", chrono::Local::now().format("%Y-%m"), computer()))
}

fn csv_row(cells: &[&str]) -> String {
    cells.iter().map(|s| format!("\"{}\"", s.replace('"', "\"\"").replace(['\r', '\n'], " "))).collect::<Vec<_>>().join(",")
}

fn append(path: &Path, row: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let new = !path.exists();
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path)?;
    if new {
        writeln!(f, "{HEADER}")?;
    }
    writeln!(f, "{row}")
}

/// Record an error. `what` is a short category such as "LOAD FAILED" or "CRASH".
/// Never fails: a log problem must not stop the operator.
pub fn log(what: &str, file: &str, drive: &str, details: &str) {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let row = csv_row(&[
        &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        &computer(),
        &user,
        crate::update::CURRENT,
        what,
        file,
        drive,
        details,
    ]);
    if !cfg!(test) {
        let _ = append(&local_path(), &row);
    }
    let shared = folder();
    if !shared.is_empty() {
        let dir = PathBuf::from(&shared);
        // Only write when the Drive itself is there (e.g. G:\ is mounted); create our folder inside it.
        let drive_ok = dir.ancestors().last().is_some_and(|root| root.exists());
        if drive_ok && let Err(e) = append(&shared_file(&dir), &row) {
            let _ = append(&local_path(), &csv_row(&[
                &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                &computer(),
                &user,
                crate::update::CURRENT,
                "LOG",
                "",
                "",
                &format!("Could not write the shared error log in {shared}: {e}"),
            ]));
        }
    }
}

/// Make sure the shared folder exists (called at start-up and when Settings are saved).
pub fn ensure_folder() -> Result<(), String> {
    let shared = folder();
    if shared.is_empty() {
        return Ok(());
    }
    let dir = PathBuf::from(&shared);
    if !dir.ancestors().last().is_some_and(|root| root.exists()) {
        return Err(format!("{} is not available (is Google Drive running?)", dir.display()));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))
}

/// Open the shared log folder in File Explorer (or the local copy if it isn't reachable).
pub fn open() {
    let shared = PathBuf::from(folder());
    let target = if !shared.as_os_str().is_empty() && shared.is_dir() {
        // Select this computer's file for this month if there is one yet.
        let mine = shared_file(&shared);
        if mine.exists() { mine } else { shared }
    } else {
        let _ = fs::create_dir_all(crate::config::app_dir());
        let p = local_path();
        if p.exists() { p } else { crate::config::app_dir() }
    };
    crate::transfer::show_in_explorer(&target);
}

/// Write crashes to the log before the app closes.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown error".into());
        log("CRASH", "", "", &format!("{msg}{at}"));
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_shared_file_per_computer_and_month() {
        let dir = std::env::temp_dir().join(format!("hfl_errlog_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        set_folder(&dir.display().to_string());
        log("LOAD FAILED", r"G:\x\Nurture 1 Top Letters-1-250.bin", "D:", "Copy to card failed: \"disk full\"\nsecond line");
        log("SCAN", "", "", "Folder not found");
        let file = shared_file(&dir);
        let text = fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], HEADER);
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[1].contains("\"LOAD FAILED\"") && lines[1].contains("\"\"disk full\"\"") && lines[1].contains("second line"));
        assert!(file.file_name().unwrap().to_string_lossy().ends_with(&format!("{}.csv", computer())));
        set_folder("");
        fs::remove_dir_all(&dir).unwrap();
    }
}
