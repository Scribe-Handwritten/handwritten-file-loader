//! Self-update from GitHub Releases.
//!
//! The app asks GitHub for the latest release of this repo. If its tag (e.g. "v0.3.0") is
//! newer than the running version, the operator gets an Update button. Updating downloads the
//! release's .exe next to the running one, checks it, swaps the files and restarts.

use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const REPO: &str = "Scribe-Handwritten/handwritten-file-loader";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct Release {
    /// Version without the leading "v", e.g. "0.3.0".
    pub version: String,
    pub notes: String,
    /// Release page on github.com (fallback for a manual download).
    pub page: String,
    pub asset_url: String,
    pub asset_size: u64,
    /// SHA-256 GitHub computed for the asset, if it reports one.
    pub sha256: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(120))).build().into()
}

const USER_AGENT: &str = concat!("handwritten-file-loader/", env!("CARGO_PKG_VERSION"));

/// "v1.2.3" / "1.2.3" → (1, 2, 3).
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let mut it = s.split('.').map(|p| p.trim().parse::<u32>());
    let v = (it.next()?.ok()?, it.next().unwrap_or(Ok(0)).ok()?, it.next().unwrap_or(Ok(0)).ok()?);
    Some(v)
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Ask GitHub for the latest release. Ok(None) = already up to date (or no release yet).
pub fn check() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = agent()
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .config()
        .http_status_as_error(false)
        .build()
        .call()
        .map_err(|e| format!("Could not reach GitHub: {e}"))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(None); // no releases published yet
    }
    let body = resp.into_body().read_to_string().map_err(|e| format!("Could not read GitHub's reply: {e}"))?;
    if status != 200 {
        return Err(format!("GitHub answered {status}"));
    }
    let json: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("Unexpected reply from GitHub: {e}"))?;
    let tag = json["tag_name"].as_str().unwrap_or_default();
    if !is_newer(tag, CURRENT) {
        return Ok(None);
    }
    let asset = json["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"].as_str().is_some_and(|n| n.to_ascii_lowercase().ends_with(".exe"))))
        .ok_or_else(|| format!("Release {tag} has no .exe attached yet"))?;
    Ok(Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        notes: json["body"].as_str().unwrap_or_default().trim().to_string(),
        page: json["html_url"].as_str().unwrap_or_default().to_string(),
        asset_url: asset["browser_download_url"].as_str().unwrap_or_default().to_string(),
        asset_size: asset["size"].as_u64().unwrap_or(0),
        sha256: asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|d| d.to_ascii_lowercase()),
    }))
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    exe.with_file_name(name)
}

/// Download the release, check it, and put it in place of the running exe.
/// Returns the path to start. The running program keeps working until it exits.
pub fn install(rel: &Release, progress: &dyn Fn(u64, u64)) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Can't find the running program: {e}"))?;
    install_to(rel, exe, progress)
}

fn install_to(rel: &Release, exe: PathBuf, progress: &dyn Fn(u64, u64)) -> Result<PathBuf, String> {
    let new = sibling(&exe, ".new");
    let old = sibling(&exe, ".old");

    // 1. Download next to the exe.
    let resp = agent()
        .get(&rel.asset_url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;
    let mut reader = resp.into_body().into_reader();
    let mut file = std::fs::File::create(&new)
        .map_err(|e| format!("Can't write next to the program ({}): {e}", exe.parent().unwrap_or(&exe).display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut got = 0u64;
    let result = (|| -> std::io::Result<()> {
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            got += n as u64;
            progress(got, rel.asset_size);
        }
        file.sync_all()
    })();
    drop(file);
    let fail = |msg: String| {
        let _ = std::fs::remove_file(&new);
        Err(msg)
    };
    if let Err(e) = result {
        return fail(format!("Download failed: {e}"));
    }

    // 2. Check it is complete and unchanged.
    if rel.asset_size > 0 && got != rel.asset_size {
        return fail(format!("Download incomplete ({got} of {} bytes). Try again.", rel.asset_size));
    }
    let hash: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if let Some(want) = &rel.sha256
        && *want != hash
    {
        return fail("The downloaded file doesn't match the release checksum. Try again.".into());
    }

    // 3. Swap: Windows lets a running exe be renamed, not overwritten.
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        return fail(format!("Can't replace the program file: {e}. Download it from {}", rel.page));
    }
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return fail(format!("Can't put the new version in place: {e}"));
    }
    Ok(exe)
}

/// Start the new exe and quit this one.
pub fn restart(exe: &Path) -> ! {
    let _ = std::process::Command::new(exe).spawn();
    std::process::exit(0);
}

/// Remove the previous version left behind by an update (it may still be closing).
pub fn cleanup_old() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = sibling(&exe, ".old");
    if !old.exists() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..20 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.10"), Some((0, 10, 0)));
        assert!(is_newer("v0.10.0", "0.9.5"));
        assert!(is_newer("v1.0.0", "0.99.99"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("v0.1.9", "0.2.0"));
        assert!(!is_newer("nightly", "0.2.0"));
    }

    /// Downloads the real latest release into a temp folder and swaps it over a dummy exe.
    /// Run with: cargo test live_update -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_update() {
        let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
        let body = agent().get(&url).header("User-Agent", USER_AGENT).call().unwrap().into_body().read_to_string().unwrap();
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        let asset = &json["assets"][0];
        let rel = Release {
            version: json["tag_name"].as_str().unwrap().trim_start_matches('v').into(),
            notes: json["body"].as_str().unwrap_or_default().into(),
            page: json["html_url"].as_str().unwrap().into(),
            asset_url: asset["browser_download_url"].as_str().unwrap().into(),
            asset_size: asset["size"].as_u64().unwrap(),
            sha256: asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_string),
        };
        println!("{rel:#?}");
        let dir = std::env::temp_dir().join(format!("hfl_upd_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Handwritten File Loader.exe");
        std::fs::write(&exe, b"old version").unwrap();
        let out = install_to(&rel, exe.clone(), &|_, _| {}).unwrap();
        assert_eq!(out, exe);
        assert_eq!(std::fs::metadata(&exe).unwrap().len(), rel.asset_size);
        assert_eq!(std::fs::read(sibling(&exe, ".old")).unwrap(), b"old version");
        assert!(!sibling(&exe, ".new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
