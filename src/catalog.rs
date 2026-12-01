//! Finding and understanding the chip files (.bin for SD cards, .saf for USB drives).
//!
//! File names look like:
//!   "Nurture 2345 FF Short Letters-1-250.bin"
//!   "Bulk Nurture 1106 AN Reversed Top Letters-251-500.bin"
//!   "Bulk QR 2306 A Return Envelopes-1-250.bin"
//!   "Bulk Nurture 1200 Top Letters Batch 2-1-250.bin"
//!   "Nurture 2059 Top Letters-1-250 - Copy.bin"
//!   "Nurture 2324 NEW Letters_500-251.saf"

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use walkdir::WalkDir;

/// What the files go onto. Old machines read SD cards (.bin), new machines read USB drives (.saf).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum Media {
    #[default]
    SdCard,
    UsbDrive,
}

impl Media {
    /// The only file type loaded onto, and cleared from, this media.
    pub fn ext(self) -> &'static str {
        match self {
            Media::SdCard => "bin",
            Media::UsbDrive => "saf",
        }
    }
    /// "SD card" / "USB drive".
    pub fn noun(self) -> &'static str {
        match self {
            Media::SdCard => "SD card",
            Media::UsbDrive => "USB drive",
        }
    }
    /// "card" / "drive", used in "Card 2 of 4".
    pub fn unit(self) -> &'static str {
        match self {
            Media::SdCard => "card",
            Media::UsbDrive => "drive",
        }
    }
    pub fn from_path(path: &Path) -> Option<Media> {
        let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
        [Media::SdCard, Media::UsbDrive].into_iter().find(|m| m.ext() == ext)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Letters,
    Envelopes,
    Other,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Letters => "Letters",
            Kind::Envelopes => "Envelopes",
            Kind::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BinFile {
    pub path: PathBuf,
    pub file_name: String,
    /// "Nurture", "Bulk Nurture", "Bulk QR", ...
    pub series: String,
    pub number: u32,
    /// Everything between the number and the record range, e.g. "FF Short Letters".
    pub description: String,
    pub kind: Kind,
    /// SD card (.bin) or USB drive (.saf).
    pub media: Media,
    /// Record range, e.g. (1, 250).
    pub range: Option<(u32, u32)>,
    pub size: u64,
    pub in_used_folder: bool,
    pub is_copy: bool,
}

impl BinFile {
    pub fn range_label(&self) -> String {
        match self.range {
            Some((a, b)) => format!("{a}-{b}"),
            None => "—".into(),
        }
    }

    /// Short text an operator can write on the card.
    pub fn card_label(&self) -> String {
        format!("{} {} {} {}", self.series, self.number, self.description, self.range_label())
    }
}

fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?P<pre>[a-z0-9]*\d[a-z0-9]*)\s+)?(?P<series>[a-z][a-z ]*?)\s+(?P<num>\d+)(?P<suffix>[a-z]?)\s+(?P<desc>.*?)(?:[\s_-]+(?P<start>\d+)-(?P<end>\d+))?(?P<copy>\s*-\s*copy(?:\s*\(\d+\))?)?\.(?:bin|saf)$",
        )
        .unwrap()
    })
}

/// Parse a file name. Returns None if it does not look like a chip file.
pub fn parse_name(file_name: &str) -> Option<(String, u32, String, Kind, Option<(u32, u32)>, bool)> {
    let c = name_re().captures(file_name.trim())?;
    let series = c["series"].split_whitespace().map(title_case).collect::<Vec<_>>().join(" ");
    let number: u32 = c["num"].parse().ok()?;
    let mut desc = c["desc"].trim().trim_end_matches('-').trim().to_string();
    // "1520A Envelopes" → number 1520, description "A Envelopes".
    if !c["suffix"].is_empty() {
        desc = format!("{} {desc}", c["suffix"].to_ascii_uppercase());
    }
    // "A7 Bulk Nurture 1998 Top Letters" → description "A7 Top Letters".
    if let Some(pre) = c.name("pre") {
        desc = format!("{} {desc}", pre.as_str());
    }
    let lower = desc.to_ascii_lowercase();
    let kind = if lower.contains("envelope") {
        Kind::Envelopes
    } else if lower.contains("letter") {
        Kind::Letters
    } else {
        Kind::Other
    };
    let range = match (c.name("start"), c.name("end")) {
        // .saf names write the range high-to-low ("500-251"), so normalise.
        (Some(a), Some(b)) => {
            let (a, b): (u32, u32) = (a.as_str().parse().ok()?, b.as_str().parse().ok()?);
            Some((a.min(b), a.max(b)))
        }
        _ => None,
    };
    Some((series, number, desc, kind, range, c.name("copy").is_some()))
}

fn title_case(w: &str) -> String {
    // Keep all-caps words (QR) as they are.
    if w.chars().all(|c| c.is_ascii_uppercase()) {
        return w.to_string();
    }
    let mut cs = w.chars();
    match cs.next() {
        Some(f) => f.to_uppercase().chain(cs.flat_map(|c| c.to_lowercase())).collect(),
        None => String::new(),
    }
}

fn is_used_dir(name: &str) -> bool {
    name.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case("used"))
}

pub struct ScanResult {
    pub files: Vec<BinFile>,
    pub unparsed: Vec<PathBuf>,
    pub errors: Vec<String>,
}

/// Recursively scan the given folders for .bin and .saf files.
pub fn scan(roots: &[PathBuf]) -> ScanResult {
    let mut files = Vec::new();
    let mut unparsed = Vec::new();
    let mut errors = Vec::new();
    for root in roots {
        if !root.is_dir() {
            errors.push(format!("Folder not found: {}", root.display()));
            continue;
        }
        for entry in WalkDir::new(root).follow_links(false) {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    errors.push(e.to_string());
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let Some(media) = Media::from_path(path) else { continue };
            let file_name = entry.file_name().to_string_lossy().to_string();
            let Some((series, number, description, kind, range, is_copy)) = parse_name(&file_name) else {
                unparsed.push(path.to_path_buf());
                continue;
            };
            let in_used_folder = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::parent)
                .is_some_and(|p| p.components().any(|c| is_used_dir(&c.as_os_str().to_string_lossy())));
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            files.push(BinFile {
                path: path.to_path_buf(),
                file_name,
                series,
                number,
                description,
                kind,
                media,
                range,
                size,
                in_used_folder,
                is_copy,
            });
        }
    }
    files.sort_by(sort_key);
    ScanResult { files, unparsed, errors }
}

fn sort_key(a: &BinFile, b: &BinFile) -> std::cmp::Ordering {
    (a.number, &a.series, &a.description, a.range.map(|r| r.0), a.in_used_folder, &a.file_name).cmp(&(
        b.number,
        &b.series,
        &b.description,
        b.range.map(|r| r.0),
        b.in_used_folder,
        &b.file_name,
    ))
}

/// Parse "2345, 2347 2350-2352" into a sorted list of numbers.
pub fn parse_numbers(input: &str) -> Result<Vec<u32>, String> {
    let mut out = BTreeSet::new();
    for tok in input.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|t| !t.is_empty()) {
        if let Some((a, b)) = tok.split_once('-') {
            let a: u32 = a.trim().parse().map_err(|_| format!("\"{tok}\" is not a number range"))?;
            let b: u32 = b.trim().parse().map_err(|_| format!("\"{tok}\" is not a number range"))?;
            if b < a || b - a > 200 {
                return Err(format!("Range \"{tok}\" is invalid (max 200 numbers)"));
            }
            out.extend(a..=b);
        } else {
            out.insert(tok.parse().map_err(|_| format!("\"{tok}\" is not a number"))?);
        }
    }
    Ok(out.into_iter().collect())
}

#[derive(Default)]
pub struct SearchOutcome {
    pub matches: Vec<BinFile>,
    /// Numbers with nothing found.
    pub missing: Vec<u32>,
    /// Numbers found in more than one series (when "All series" is picked).
    pub ambiguous: Vec<(u32, Vec<String>)>,
    /// Human-readable warnings about gaps/overlaps in record ranges.
    pub range_warnings: Vec<String>,
}

pub fn search(
    files: &[BinFile],
    numbers: &[u32],
    media: Media,
    kind: Kind,
    series: Option<&str>,
    include_used: bool,
    include_copies: bool,
) -> SearchOutcome {
    let mut out = SearchOutcome::default();
    for &n in numbers {
        let hits: Vec<&BinFile> = files
            .iter()
            .filter(|f| f.number == n && f.kind == kind && f.media == media)
            .filter(|f| series.is_none_or(|s| f.series.eq_ignore_ascii_case(s)))
            .filter(|f| include_used || !f.in_used_folder)
            .filter(|f| include_copies || !f.is_copy)
            .collect();
        if hits.is_empty() {
            out.missing.push(n);
            continue;
        }
        let series_set: BTreeSet<&str> = hits.iter().map(|f| f.series.as_str()).collect();
        if series_set.len() > 1 {
            out.ambiguous.push((n, series_set.iter().map(|s| s.to_string()).collect()));
        }
        out.matches.extend(hits.into_iter().cloned());
    }
    out.matches.sort_by(sort_key);

    // Look for gaps / overlaps inside each (series, number, description) group.
    let mut groups: BTreeMap<(String, u32, String), Vec<(u32, u32)>> = BTreeMap::new();
    for f in &out.matches {
        if let Some(r) = f.range {
            groups.entry((f.series.clone(), f.number, f.description.clone())).or_default().push(r);
        }
    }
    for ((s, n, d), mut ranges) in groups {
        ranges.sort();
        if ranges[0].0 != 1 {
            out.range_warnings.push(format!("{s} {n} {d}: first file starts at {} (expected 1)", ranges[0].0));
        }
        for w in ranges.windows(2) {
            let (prev, next) = (w[0], w[1]);
            if next.0 == prev.0 {
                out.range_warnings.push(format!("{s} {n} {d}: two files for records {}-{}", next.0, next.1));
            } else if next.0 > prev.1 + 1 {
                out.range_warnings.push(format!("{s} {n} {d}: records {}-{} missing", prev.1 + 1, next.0 - 1));
            } else if next.0 <= prev.1 {
                out.range_warnings.push(format!("{s} {n} {d}: ranges {}-{} and {}-{} overlap", prev.0, prev.1, next.0, next.1));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_names() {
        let (s, n, d, k, r, c) = parse_name("Nurture 2345 FF Short Letters-1-250.bin").unwrap();
        assert_eq!((s.as_str(), n, d.as_str(), k, r, c), ("Nurture", 2345, "FF Short Letters", Kind::Letters, Some((1, 250)), false));

        let (s, n, d, k, r, _) = parse_name("Bulk Nurture 1106 AN Reversed Top Letters-251-500.bin").unwrap();
        assert_eq!((s.as_str(), n, d.as_str(), k, r), ("Bulk Nurture", 1106, "AN Reversed Top Letters", Kind::Letters, Some((251, 500))));

        let (s, n, d, k, r, _) = parse_name("Bulk QR 2306 A Return Envelopes-1-250.bin").unwrap();
        assert_eq!((s.as_str(), n, d.as_str(), k, r), ("Bulk QR", 2306, "A Return Envelopes", Kind::Envelopes, Some((1, 250))));
    }

    #[test]
    fn parses_odd_names() {
        let (_, n, d, _, r, _) = parse_name("Bulk Nurture 1200 Top Letters Batch 2-1-250.bin").unwrap();
        assert_eq!((n, d.as_str(), r), (1200, "Top Letters Batch 2", Some((1, 250))));

        let (_, n, d, _, r, c) = parse_name("Nurture 2059 REDO 2 Top Letters-1-18 - Copy.bin").unwrap();
        assert_eq!((n, d.as_str(), r, c), (2059, "REDO 2 Top Letters", Some((1, 18)), true));

        let (_, n, d, _, r, _) = parse_name("Nurture 2015 A7 Reversed Top Letters 251-500.bin").unwrap();
        assert_eq!((n, d.as_str(), r), (2015, "A7 Reversed Top Letters", Some((251, 500))));

        let (_, _, _, k, r, _) = parse_name("Nurture 12 Mailing Envelopes.bin").unwrap();
        assert_eq!((k, r), (Kind::Envelopes, None));

        let (_, n, d, _, r, _) = parse_name("Bulk Nurture 1520A Envelopes-170-338.bin").unwrap();
        assert_eq!((n, d.as_str(), r), (1520, "A Envelopes", Some((170, 338))));

        let (s, n, d, _, _, _) = parse_name("A7 Bulk Nurture 1998 Top Letters-1-180.bin").unwrap();
        assert_eq!((s.as_str(), n, d.as_str()), ("Bulk Nurture", 1998, "A7 Top Letters"));

        assert!(parse_name("random.bin").is_none());

        let (s, n, d, k, r, _) = parse_name("Nurture 2324 NEW Letters_500-251.saf").unwrap();
        assert_eq!((s.as_str(), n, d.as_str(), k, r), ("Nurture", 2324, "NEW Letters", Kind::Letters, Some((251, 500))));
        let (_, _, d, _, r, _) = parse_name("Nurture 2327 FF NEW Letters_250-001.saf").unwrap();
        assert_eq!((d.as_str(), r), ("FF NEW Letters", Some((1, 250))));
    }

    /// Run with: BIN_LIST=path\to\list.txt cargo test real_names -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_names() {
        let list = std::fs::read_to_string(std::env::var("BIN_LIST").unwrap()).unwrap();
        let mut bad = vec![];
        let mut kinds = BTreeMap::new();
        for line in list.lines() {
            let name = line.rsplit('/').next().unwrap();
            match parse_name(name) {
                Some((_, _, _, k, r, _)) => {
                    *kinds.entry((k, r.is_some())).or_insert(0) += 1;
                }
                None => bad.push(name),
            }
        }
        println!("kinds: {kinds:?}");
        println!("unparsed ({}): {:?}", bad.len(), &bad[..bad.len().min(20)]);
    }

    #[test]
    fn parses_number_lists() {
        assert_eq!(parse_numbers("2345, 2347").unwrap(), vec![2345, 2347]);
        assert_eq!(parse_numbers("10-12 5;5").unwrap(), vec![5, 10, 11, 12]);
        assert!(parse_numbers("abc").is_err());
    }

    fn f(name: &str, used: bool) -> BinFile {
        let (series, number, description, kind, range, is_copy) = parse_name(name).unwrap();
        let media = Media::from_path(Path::new(name)).unwrap();
        BinFile { path: name.into(), file_name: name.into(), series, number, description, kind, media, range, size: 1, in_used_folder: used, is_copy }
    }

    #[test]
    fn search_filters_and_warns() {
        let files = vec![
            f("Nurture 2345 FF Short Letters-1-250.bin", false),
            f("Nurture 2345 FF Short Letters-251-500.bin", false),
            f("Nurture 2345 FF Return Envelopes-1-250.bin", false),
            f("Nurture 2347 FF Short Letters-1-250.bin", false),
            f("Nurture 2347 FF Short Letters-501-750.bin", false),
            f("Nurture 2347 FF Short Letters-251-500.bin", true),
            f("Bulk Nurture 2345 Top Letters-1-250.bin", false),
            f("Nurture 2345 FF Short Letters_250-001.saf", false),
        ];
        let r = search(&files, &[2345, 2347, 9999], Media::SdCard, Kind::Letters, Some("Nurture"), false, false);
        assert_eq!(r.matches.len(), 4);
        assert_eq!(r.missing, vec![9999]);
        assert!(r.ambiguous.is_empty());
        assert_eq!(r.range_warnings.len(), 1, "{:?}", r.range_warnings);

        let r = search(&files, &[2345], Media::SdCard, Kind::Letters, None, false, false);
        assert_eq!(r.ambiguous.len(), 1);

        let r = search(&files, &[2345], Media::UsbDrive, Kind::Letters, None, false, false);
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].file_name, "Nurture 2345 FF Short Letters_250-001.saf");
    }
}
