//! Clearing a card, writing the new file and verifying it.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Files that are never deleted even if their extension matches, such as
/// "USE_FOR_INTIAL_SETUP.saf" that machines need on the card.
pub fn is_protected(name: &str) -> bool {
    name.to_ascii_lowercase().contains("setup")
}

fn is_chip_file(path: &Path, extensions: &[String]) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    ext.is_some_and(|e| extensions.contains(&e))
        && !path.file_name().is_some_and(|n| is_protected(&n.to_string_lossy()))
}

/// Files on the card that will be deleted before loading (matching extensions,
/// anywhere on the card except Windows' own system folder and setup files).
pub fn files_to_clear(card_root: &Path, extensions: &[String]) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let walker = WalkDir::new(card_root).max_depth(4).into_iter().filter_entry(|e| {
        let n = e.file_name().to_string_lossy();
        !(e.depth() == 1 && (n.eq_ignore_ascii_case("System Volume Information") || n.starts_with('$')))
    });
    for entry in walker {
        let entry = entry.map_err(std::io::Error::other)?;
        if !entry.file_type().is_file() {
            continue;
        }
        if is_chip_file(entry.path(), extensions) {
            out.push(entry.path().to_path_buf());
        }
    }
    out.sort();
    Ok(out)
}

/// Other files on the card that will be left alone (shown to the operator).
pub fn files_kept(card_root: &Path, extensions: &[String]) -> Vec<String> {
    let Ok(rd) = fs::read_dir(card_root) else { return vec![] };
    rd.filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| !is_chip_file(&e.path(), extensions))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect()
}

pub enum Progress {
    Step(String),
    Done(LoadReport),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct LoadReport {
    pub removed: Vec<String>,
    pub written: PathBuf,
    pub bytes: u64,
    pub sha256: String,
}

/// Clear the card and copy `source` onto its root, then read it back to verify.
pub fn load_card(
    source: &Path,
    card_root: &Path,
    extensions: &[String],
    report: &dyn Fn(Progress),
) -> Result<LoadReport, String> {
    let name = source.file_name().ok_or("Source has no file name")?;

    report(Progress::Step("Reading source file…".into()));
    let expected_len = fs::metadata(source).map_err(|e| format!("Cannot open source file: {e}"))?.len();
    let data = fs::read(source).map_err(|e| format!("Cannot read source file: {e}"))?;
    if data.len() as u64 != expected_len || data.is_empty() {
        return Err(format!(
            "Source file read was incomplete ({} of {} bytes). Is Google Drive still syncing?",
            data.len(),
            expected_len
        ));
    }
    let hash = Sha256::digest(&data);

    let dest = card_root.join(name);
    let old: Vec<PathBuf> = files_to_clear(card_root, extensions)
        .map_err(|e| format!("Cannot read card: {e}"))?
        .into_iter()
        .filter(|p| !same_name(p, &dest))
        .collect();
    if dest.exists() {
        return Err(format!("The card already has a file named {}. Use a different card.", name.to_string_lossy()));
    }

    // 1. Copy the new file onto the card.
    report(Progress::Step("Copying new file to card…".into()));
    let write = || -> std::io::Result<()> {
        let mut f = fs::File::create(&dest)?;
        f.write_all(&data)?;
        f.sync_all()
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(&dest);
        let hint = if old.is_empty() { "" } else { " The old file is still on the card (not enough room for both?)." };
        return Err(format!("Copy to card failed: {e}.{hint}"));
    }

    // 2. Verify it.
    report(Progress::Step("Verifying new file…".into()));
    let back = fs::read(&dest).map_err(|e| format!("Could not read back file: {e}"))?;
    if Sha256::digest(&back) != hash {
        let _ = fs::remove_file(&dest);
        return Err("Verification failed: the copy on the card does not match the source. The old file was left in place. Try again or use a different card.".into());
    }

    // 3. Only now remove the file(s) that were on the card before.
    report(Progress::Step("Removing old file(s) from card…".into()));
    let mut removed = Vec::new();
    for p in &old {
        fs::remove_file(p).map_err(|e| format!("New file copied, but could not delete old file {}: {e}", p.display()))?;
        removed.push(p.strip_prefix(card_root).unwrap_or(p).display().to_string());
    }

    let now_on_card = files_to_clear(card_root, extensions).map_err(|e| format!("Cannot read card: {e}"))?;
    if now_on_card.len() != 1 {
        return Err(format!(
            "Expected exactly 1 file on the card but found {}: {}",
            now_on_card.len(),
            now_on_card.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
        ));
    }

    Ok(LoadReport {
        removed,
        written: dest,
        bytes: data.len() as u64,
        sha256: hash.iter().map(|b| format!("{b:02x}")).collect(),
    })
}

fn same_name(a: &Path, b: &Path) -> bool {
    match (a.file_name(), b.file_name()) {
        (Some(x), Some(y)) => x.to_string_lossy().eq_ignore_ascii_case(&y.to_string_lossy()),
        _ => false,
    }
}

/// Files on the card whose names match a file in the queue: (name on card, queue index).
pub fn queued_names_on_card(card_root: &Path, extensions: &[String], queue: &[&str]) -> Vec<(String, usize)> {
    let Ok(files) = files_to_clear(card_root, extensions) else { return vec![] };
    let mut out = Vec::new();
    for p in files {
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if let Some(i) = queue.iter().position(|q| q.eq_ignore_ascii_case(&name)) {
            out.push((name, i));
        }
    }
    out
}

/// Move a loaded source file into a "Used …" folder beside it.
pub fn move_to_used(source: &Path, default_name: &str) -> Result<PathBuf, String> {
    let parent = source.parent().ok_or("No parent folder")?;
    let existing = fs::read_dir(parent).ok().and_then(|rd| {
        rd.filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .find(|e| e.file_name().to_string_lossy().to_ascii_lowercase().starts_with("used"))
            .map(|e| e.path())
    });
    let dir = existing.unwrap_or_else(|| parent.join(default_name));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(source.file_name().ok_or("No file name")?);
    if dest.exists() {
        return Err(format!("{} already exists", dest.display()));
    }
    fs::rename(source, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Append a line to the load log (CSV) in the app's settings folder.
pub fn log_path() -> PathBuf {
    crate::config::app_dir().join("load_log.csv")
}

/// Open File Explorer at `path`: a file is shown selected in its folder, a folder is opened.
/// Explorer needs `/select,"C: bile.csv"` exactly; normal argument quoting would wrap the
/// whole thing in quotes, which Explorer ignores (it opens Documents instead).
pub fn show_in_explorer(path: &Path) {
    use std::os::windows::process::CommandExt;
    let arg = if path.is_file() { format!("/select,\"{}\"", path.display()) } else { format!("\"{}\"", path.display()) };
    let _ = std::process::Command::new("explorer").raw_arg(arg).spawn();
}

/// Show the load log in File Explorer (selected), creating the folder if needed.
pub fn open_log() {
    let _ = fs::create_dir_all(crate::config::app_dir());
    let path = log_path();
    show_in_explorer(if path.exists() { &path } else { path.parent().unwrap_or(&path) });
}

pub fn log_load(line: &[&str]) {
    let dir = crate::config::app_dir();
    let _ = fs::create_dir_all(&dir);
    let path = log_path();
    let new = !path.exists();
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        if new {
            let _ = writeln!(f, "time,result,file,card,card_serial,details");
        }
        let row: Vec<String> = line.iter().map(|s| format!("\"{}\"", s.replace('"', "\"\""))).collect();
        let _ = writeln!(f, "{}", row.join(","));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clears_and_loads() {
        let tmp = std::env::temp_dir().join(format!("hwloader-test-{}", std::process::id()));
        let card = tmp.join("card");
        let src_dir = tmp.join("src");
        fs::create_dir_all(card.join("sub")).unwrap();
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(card.join("old.bin"), b"old").unwrap();
        fs::write(card.join("sub").join("older.BIN"), b"old").unwrap();
        fs::write(card.join("keep.saf"), b"keep").unwrap();
        let src = src_dir.join("Nurture 1 Top Letters-1-250.bin");
        fs::write(&src, vec![7u8; 5000]).unwrap();

        let exts = vec!["bin".to_string()];
        assert_eq!(files_to_clear(&card, &exts).unwrap().len(), 2);
        let r = load_card(&src, &card, &exts, &|_| {}).unwrap();
        assert_eq!(r.removed.len(), 2);
        assert_eq!(r.bytes, 5000);
        assert!(card.join("keep.saf").exists());
        assert_eq!(fs::read(card.join("Nurture 1 Top Letters-1-250.bin")).unwrap().len(), 5000);
        assert_eq!(files_kept(&card, &exts), vec!["keep.saf".to_string()]);

        let moved = move_to_used(&src, "Used").unwrap();
        assert!(moved.ends_with("Used/Nurture 1 Top Letters-1-250.bin") || moved.ends_with("Used\\Nurture 1 Top Letters-1-250.bin"));
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn copies_before_deleting_and_flags_queued_names() {
        let tmp = std::env::temp_dir().join(format!("hwloader-test2-{}", std::process::id()));
        let card = tmp.join("card");
        fs::create_dir_all(&card).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(card.join("Bulk Nurture 2315 Envelopes-2341-2520.bin"), b"old").unwrap();
        let src = tmp.join("src").join("Nurture 2347 FF Short Letters-1-250.bin");
        fs::write(&src, b"new data").unwrap();
        let exts = vec!["bin".to_string()];
        let queue = ["Nurture 2347 FF Short Letters-1-250.bin", "Nurture 2347 FF Short Letters-251-500.bin"];

        // Old file is not in the queue → no conflict.
        assert!(queued_names_on_card(&card, &exts, &queue).is_empty());

        // Steps happen in the right order: copy, verify, then delete.
        let steps = std::cell::RefCell::new(vec![]);
        load_card(&src, &card, &exts, &|p| {
            if let Progress::Step(s) = p {
                steps.borrow_mut().push(s)
            }
        })
        .unwrap();
        let steps = steps.into_inner();
        let pos = |w: &str| steps.iter().position(|s| s.contains(w)).unwrap();
        assert!(pos("Copying") < pos("Verifying") && pos("Verifying") < pos("Removing"));
        assert!(!card.join("Bulk Nurture 2315 Envelopes-2341-2520.bin").exists());

        // Card now holds a queued file → conflict (case-insensitive), and loading it again is refused.
        let hits = queued_names_on_card(&card, &exts, &queue);
        assert_eq!(hits, vec![("Nurture 2347 FF Short Letters-1-250.bin".to_string(), 0)]);
        assert!(load_card(&src, &card, &exts, &|_| {}).is_err());
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn usb_drive_swaps_saf_but_keeps_setup_file() {
        let tmp = std::env::temp_dir().join(format!("hfl_usb_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let card = tmp.join("usb");
        fs::create_dir_all(&card).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(card.join("USE_FOR_INTIAL_SETUP.saf"), b"setup").unwrap();
        fs::write(card.join("Nurture 2324 NEW Letters_250-001.saf"), b"old").unwrap();
        fs::write(card.join("Nurture 9 Top Letters-1-250.bin"), b"bin").unwrap();
        let src = tmp.join("src").join("Nurture 2324 NEW Letters_500-251.saf");
        fs::write(&src, vec![3u8; 2000]).unwrap();

        let exts = vec!["saf".to_string()];
        assert_eq!(files_to_clear(&card, &exts).unwrap().len(), 1);
        let r = load_card(&src, &card, &exts, &|_| {}).unwrap();
        assert_eq!(r.removed, vec!["Nurture 2324 NEW Letters_250-001.saf".to_string()]);
        assert!(card.join("USE_FOR_INTIAL_SETUP.saf").exists());
        assert!(card.join("Nurture 9 Top Letters-1-250.bin").exists());
        assert!(card.join("Nurture 2324 NEW Letters_500-251.saf").exists());
        fs::remove_dir_all(&tmp).unwrap();
    }
}
