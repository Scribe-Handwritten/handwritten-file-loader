//! Finding and understanding the chip files (.bin for SD cards, .saf for USB drives).
//!
//! File names look like:
//!   "Nurture 2345 FF Short Letters-1-250.bin"
//!   "Bulk Nurture 1106 AN Reversed Top Letters-251-500.bin"
//!   "Bulk QR 2306 A Return Envelopes-1-250.bin"
//!   "Bulk Nurture 1200 Top Letters Batch 2-1-250.bin"
//!   "Nurture 2059 Top Letters-1-250 - Copy.bin"
//!   "Nurture 2324 NEW Letters_500-251.saf"
//!
//! Files that don't follow "<Series> <Number> ..." (e.g. White Glove client files like
//! "Ashley Buck T1 Envelopes-1-162.bin") are still listed: their name without the record
//! range is used as the label, and they are found by typing part of the name.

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
    /// Name didn't follow "<Series> <Number> ..."; `number` is 0 and `description` holds the name.
    pub named: bool,
}

impl BinFile {
    /// Short name the operator uses: "2350" or "Ashley Buck T1 Envelopes".
    pub fn tag(&self) -> String {
        if self.named { self.description.clone() } else { self.number.to_string() }
    }

    pub fn range_label(&self) -> String {
        match self.range {
            // .saf files are named high-to-low ("500-251"); show them the same way.
            Some((a, b)) if self.media == Media::UsbDrive => format!("{b}-{a}"),
            Some((a, b)) => format!("{a}-{b}"),
            None => "—".into(),
        }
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

fn generic_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?P<base>.+?)(?:[\s_-]+(?P<start>\d+)-(?P<end>\d+))?(?P<copy>\s*-\s*copy(?:\s*\(\d+\))?)?\.(?:bin|saf)$",
        )
        .unwrap()
    })
}

/// Parse any chip file name as "<name>-<from>-<to>.bin". Returns (name, kind, range, is_copy).
pub fn parse_generic(file_name: &str) -> Option<(String, Kind, Option<(u32, u32)>, bool)> {
    let c = generic_re().captures(file_name.trim())?;
    let base = c["base"].trim().trim_end_matches('-').trim().to_string();
    if base.is_empty() {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    let kind = if lower.contains("envelope") {
        Kind::Envelopes
    } else if lower.contains("letter") {
        Kind::Letters
    } else {
        Kind::Other
    };
    let range = match (c.name("start"), c.name("end")) {
        (Some(a), Some(b)) => {
            let (a, b): (u32, u32) = (a.as_str().parse().ok()?, b.as_str().parse().ok()?);
            Some((a.min(b), a.max(b)))
        }
        _ => None,
    };
    Some((base, kind, range, c.name("copy").is_some()))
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
    // The same chip file can sit in two source folders; list it once.
    let mut seen: std::collections::HashSet<(String, u64)> = std::collections::HashSet::new();
    for root in roots {
        let root_name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Other".into());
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
            let (series, number, description, kind, range, is_copy, named) = match parse_name(&file_name) {
                Some((s, n, d, k, r, c)) => (s, n, d, k, r, c, false),
                None => match parse_generic(&file_name) {
                    Some((d, k, r, c)) => (root_name.clone(), 0, d, k, r, c, true),
                    None => {
                        unparsed.push(path.to_path_buf());
                        continue;
                    }
                },
            };
            let in_used_folder = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::parent)
                .is_some_and(|p| p.components().any(|c| is_used_dir(&c.as_os_str().to_string_lossy())));
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if !seen.insert((file_name.to_ascii_lowercase(), size)) {
                continue;
            }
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
                named,
            });
        }
    }
    files.sort_by(sort_key);
    ScanResult { files, unparsed, errors }
}

/// Order in which chips are loaded. SD cards go low-to-high (1-250 first); USB drives
/// for the new machines go high-to-low (500-251 first), matching how .saf files are named.
fn load_order(f: &BinFile) -> Option<i64> {
    f.range.map(|r| if f.media == Media::UsbDrive { -(r.1 as i64) } else { r.0 as i64 })
}

fn sort_key(a: &BinFile, b: &BinFile) -> std::cmp::Ordering {
    (a.number, &a.series, &a.description, load_order(a), a.in_used_folder, &a.file_name).cmp(&(
        b.number,
        &b.series,
        &b.description,
        load_order(b),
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

/// Does `name` (without its record range) contain every word of `query`?
/// Words with digits ("T1", "2350") must match a whole word, so "T1" doesn't find "T10";
/// plain words may be the start of a word ("ash" finds "Ashley").
pub fn name_matches(file_name: &str, query: &str) -> bool {
    let base = generic_re()
        .captures(file_name.trim())
        .map(|c| c["base"].to_string())
        .unwrap_or_else(|| file_name.to_string())
        .to_ascii_lowercase();
    let words: Vec<&str> = base.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let query = query.to_ascii_lowercase();
    let wanted: Vec<&str> = query.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    !wanted.is_empty()
        && wanted.iter().all(|q| {
            if q.chars().any(|c| c.is_ascii_digit()) {
                words.iter().any(|w| w == q)
            } else {
                words.iter().any(|w| w.starts_with(q))
            }
        })
}

/// Find files whose name contains every word of `query` (case-insensitive),
/// e.g. "ashley buck t1" or "2350 short".
pub fn search_text(
    files: &[BinFile],
    query: &str,
    media: Media,
    kind: Kind,
    series: Option<&str>,
    include_used: bool,
    include_copies: bool,
) -> SearchOutcome {
    let mut out = SearchOutcome::default();
    out.matches = files
        .iter()
        .filter(|f| f.media == media && f.kind == kind)
        .filter(|f| series.is_none_or(|s| f.series.eq_ignore_ascii_case(s)))
        .filter(|f| include_used || !f.in_used_folder)
        .filter(|f| include_copies || !f.is_copy)
        .filter(|f| name_matches(&f.file_name, query))
        .cloned()
        .collect();
    out.matches.sort_by(sort_key);
    out.range_warnings = range_warnings(&out.matches);
    out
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
    out.range_warnings = range_warnings(&out.matches);
    out
}

/// Gaps / overlaps inside each (series, number, description) group.
fn range_warnings(matches: &[BinFile]) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut groups: BTreeMap<(String, u32, String), Vec<(u32, u32)>> = BTreeMap::new();
    for f in matches {
        if let Some(r) = f.range {
            groups.entry((f.series.clone(), f.number, f.description.clone())).or_default().push(r);
        }
    }
    for ((s, n, d), mut ranges) in groups {
        ranges.sort();
        let who = if n == 0 { d.clone() } else { format!("{s} {n} {d}") };
        if ranges[0].0 != 1 {
            warnings.push(format!("{who}: first file starts at {} (expected 1)", ranges[0].0));
        }
        for w in ranges.windows(2) {
            let (prev, next) = (w[0], w[1]);
            if next.0 == prev.0 {
                warnings.push(format!("{who}: two files for records {}-{}", next.0, next.1));
            } else if next.0 > prev.1 + 1 {
                warnings.push(format!("{who}: records {}-{} missing", prev.1 + 1, next.0 - 1));
            } else if next.0 <= prev.1 {
                warnings.push(format!("{who}: ranges {}-{} and {}-{} overlap", prev.0, prev.1, next.0, next.1));
            }
        }
    }
    warnings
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
    fn parses_white_glove_names() {
        let (d, k, r, c) = parse_generic("Ashley Buck T1 Envelopes-163-324.bin").unwrap();
        assert_eq!((d.as_str(), k, r, c), ("Ashley Buck T1 Envelopes", Kind::Envelopes, Some((163, 324)), false));
        let (d, k, r, _) = parse_generic("Allison Williamson T1 B8 - Short Letters-1-27.bin").unwrap();
        assert_eq!((d.as_str(), k, r), ("Allison Williamson T1 B8 - Short Letters", Kind::Letters, Some((1, 27))));
        let (d, k, r, _) = parse_generic("Ryan Despres T2 Domestic Signatures-387-578.bin").unwrap();
        assert_eq!((d.as_str(), k, r), ("Ryan Despres T2 Domestic Signatures", Kind::Other, Some((387, 578))));
        let (d, _, r, _) = parse_generic("Allison Williamson T2 Bin 1 Short Letters.bin").unwrap();
        assert_eq!((d.as_str(), r), ("Allison Williamson T2 Bin 1 Short Letters", None));
        // White Glove names never look like "<Series> <Number>".
        assert!(parse_name("Ashley Buck T1 Envelopes-1-162.bin").is_none());
        assert!(parse_name("Zach and Lucca T10 Drop 1 Mailing Envelopes-1-177.bin").is_none());
    }

    #[test]
    fn searches_by_name() {
        let named = |name: &str| {
            let (description, kind, range, is_copy) = parse_generic(name).unwrap();
            BinFile {
                path: name.into(),
                file_name: name.into(),
                series: "White Glove Service".into(),
                number: 0,
                description,
                kind,
                media: Media::SdCard,
                range,
                size: 1,
                in_used_folder: false,
                is_copy,
                named: true,
            }
        };
        let files = vec![
            named("Ashley Buck T1 Envelopes-1-162.bin"),
            named("Ashley Buck T1 Envelopes-163-324.bin"),
            named("Ashley Buck T2 Envelopes-1-100.bin"),
            named("Amy Mosely T1 Envelopes-1-150.bin"),
            named("Ashley Buck T10 Envelopes-1-120.bin"),
            named("Zach and Lucca T10 Drop 1 Mailing Envelopes-351-525.bin"),
            named("Zach and Lucca T10 Drop 2 Mailing Envelopes-1-177.bin"),
            f("Nurture 2345 FF Return Envelopes-1-250.bin", false),
        ];
        let r = search_text(&files, "ashley  buck t1", Media::SdCard, Kind::Envelopes, None, false, false);
        let names: Vec<&str> = r.matches.iter().map(|f| f.file_name.as_str()).collect();
        assert_eq!(names, ["Ashley Buck T1 Envelopes-1-162.bin", "Ashley Buck T1 Envelopes-163-324.bin"]);
        assert!(r.range_warnings.is_empty(), "{:?}", r.range_warnings);
        assert_eq!(r.matches[0].tag(), "Ashley Buck T1 Envelopes");
        let r = search_text(&files, "2345 return", Media::SdCard, Kind::Envelopes, None, false, false);
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].tag(), "2345");
        assert!(search_text(&files, "ashley", Media::SdCard, Kind::Letters, None, false, false).matches.is_empty());
        let r = search_text(&files, "zach lucca t10 drop 2", Media::SdCard, Kind::Envelopes, None, false, false);
        assert_eq!(r.matches.len(), 1, "the 2 in records 351-525 must not count");
        assert_eq!(search_text(&files, "ash t10", Media::SdCard, Kind::Envelopes, None, false, false).matches.len(), 1);
    }

    /// Scans the real shared-drive folders. Run with: cargo test real_scan -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_scan() {
        let cfg = crate::config::Config::default();
        let roots: Vec<PathBuf> = cfg.sources.iter().map(|s| PathBuf::from(&s.path)).collect();
        let r = scan(&roots);
        let mut by: BTreeMap<(String, Kind, bool), usize> = BTreeMap::new();
        for f in &r.files {
            *by.entry((f.series.clone(), f.kind, f.named)).or_default() += 1;
        }
        println!("files {} unparsed {} errors {:?}", r.files.len(), r.unparsed.len(), r.errors);
        for (k, n) in by {
            println!("  {k:?}: {n}");
        }
        for q in ["ashley buck t1", "zach lucca t10 drop 2", "ryan despres t2 signatures"] {
            for kind in [Kind::Letters, Kind::Envelopes, Kind::Other] {
                let s = search_text(&r.files, q, Media::SdCard, kind, None, false, false);
                if !s.matches.is_empty() {
                    println!("{q:?} {kind:?}: {} files, first {:?} ({}), warnings {:?}", s.matches.len(), s.matches[0].file_name, s.matches[0].tag(), s.range_warnings);
                }
            }
        }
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
        BinFile { path: name.into(), file_name: name.into(), series, number, description, kind, media, range, size: 1, in_used_folder: used, is_copy, named: false }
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

    #[test]
    fn usb_drives_load_high_range_first() {
        let files = vec![
            f("Nurture 2383 NEW Letters_250-001.saf", false),
            f("Nurture 2383 NEW Letters_500-251.saf", false),
            f("Nurture 2383 NEW Letters-1-250.bin", false),
            f("Nurture 2383 NEW Letters-251-500.bin", false),
        ];
        let r = search(&files, &[2383], Media::UsbDrive, Kind::Letters, None, false, false);
        let names: Vec<_> = r.matches.iter().map(|m| m.file_name.as_str()).collect();
        assert_eq!(names, ["Nurture 2383 NEW Letters_500-251.saf", "Nurture 2383 NEW Letters_250-001.saf"]);
        assert_eq!(r.matches[0].range_label(), "500-251");
        assert!(r.range_warnings.is_empty(), "{:?}", r.range_warnings);

        let r = search(&files, &[2383], Media::SdCard, Kind::Letters, None, false, false);
        assert_eq!(r.matches[0].file_name, "Nurture 2383 NEW Letters-1-250.bin");
        assert_eq!(r.matches[0].range_label(), "1-250");
    }
}
