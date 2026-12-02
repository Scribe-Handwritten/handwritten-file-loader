//! The window: pick files, then load them card by card.

use crate::catalog::{self, BinFile, Kind, Media, SearchOutcome};
use crate::config::{Config, SourceFolder};
use crate::drives::{self, Card};
use crate::errorlog;
use crate::transfer::{self, Progress};
use crate::update::{self, Release};
use eframe::egui::{self, Color32, RichText};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const LETTERS_COLOR: Color32 = Color32::from_rgb(40, 110, 210);
const ENVELOPES_COLOR: Color32 = Color32::from_rgb(215, 120, 20);
const OK_COLOR: Color32 = Color32::from_rgb(30, 150, 60);
const BAD_COLOR: Color32 = Color32::from_rgb(210, 40, 40);
const WARN_COLOR: Color32 = Color32::from_rgb(200, 140, 0);
const MEDIA_COLOR: Color32 = Color32::from_rgb(90, 70, 160);
const OTHER_COLOR: Color32 = Color32::from_rgb(20, 135, 135);

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn kind_color(k: Kind) -> Color32 {
    match k {
        Kind::Letters => LETTERS_COLOR,
        Kind::Envelopes => ENVELOPES_COLOR,
        Kind::Other => OTHER_COLOR,
    }
}

fn kb(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.0} KB", bytes as f64 / 1e3)
    }
}

// ---------------------------------------------------------------- queue state

#[derive(Clone, Debug)]
enum Status {
    Pending,
    Done { card: String },
    Failed(String),
    Skipped,
}

struct Item {
    file: BinFile,
    status: Status,
    note: Option<String>,
    /// Position among this batch's files with the same series and number ("1 of 4").
    pos: usize,
    of: usize,
}

impl Item {
    /// What the operator sees and writes on the card, e.g. "2350 - 1 of 4".
    fn label(&self) -> String {
        format!("{} - {} of {}", self.file.tag(), self.pos, self.of)
    }
}

/// Number each file within its (series, name/number) group, in queue order.
fn number_items(items: &mut [Item]) {
    let mut totals: BTreeMap<(String, String), usize> = BTreeMap::new();
    for it in items.iter() {
        *totals.entry((it.file.series.clone(), it.file.tag())).or_default() += 1;
    }
    let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
    for it in items.iter_mut() {
        let key = (it.file.series.clone(), it.file.tag());
        let pos = seen.entry(key.clone()).or_default();
        *pos += 1;
        it.pos = *pos;
        it.of = totals[&key];
    }
}

enum Step {
    /// First screen of a batch: the operator picks which drive the cards go in.
    ChooseDrive,
    WaitInsert { note: Option<String> },
    /// `conflicts`: files on the card whose names are in the queue (name, queue index).
    Ready { card: Card, clear: Vec<String>, keep: Vec<String>, conflicts: Vec<(String, usize)> },
    Working { card: Card, rx: Receiver<Progress>, msg: String },
    /// `written`: the file we just put on the card (None if the card was skipped).
    WaitRemove { card: Card, written: Option<PathBuf> },
    Failed { card: Option<Card>, err: String },
    Finished,
}

struct Run {
    media: Media,
    kind: Kind,
    items: Vec<Item>,
    current: usize,
    step: Step,
    /// Drive letter chosen for this batch; every card goes through it.
    drive: Option<char>,
    confirm_cancel: bool,
    /// Label of the card that was just loaded and pulled, shown on the next insert screen.
    last_done: Option<String>,
}

impl Run {
    fn next_pending(&self) -> Option<usize> {
        (self.current + 1..self.items.len())
            .chain(0..=self.current)
            .find(|&i| matches!(self.items[i].status, Status::Pending))
    }
    fn count_done(&self) -> usize {
        self.items.iter().filter(|i| matches!(i.status, Status::Done { .. })).count()
    }
    /// Files that failed or were skipped.
    fn problems(&self) -> Vec<usize> {
        (0..self.items.len()).filter(|&i| matches!(self.items[i].status, Status::Failed(_) | Status::Skipped)).collect()
    }
    /// Make `i` the next file to load (from a Retry button).
    fn retry(&mut self, i: usize) {
        if matches!(self.step, Step::Working { .. } | Step::ChooseDrive) || i >= self.items.len() {
            return;
        }
        self.items[i].status = Status::Pending;
        self.current = i;
        self.last_done = None;
        self.confirm_cancel = false;
        self.step = Step::WaitInsert { note: None };
    }
}

enum Action {
    StartRun,
    LoadNow,
    Retry,
    Skip,
    CancelRun,
    CloseRun,
    RetryItem(usize),
    RetryAllProblems,
    OpenLog,
    UseDrive(char),
}

enum UpdMsg {
    Checked(Result<Option<Release>, String>),
    Progress(u64, u64),
    Installed(PathBuf),
    Failed(String),
}

/// How often to look for a new version while the app stays open.
const UPDATE_EVERY: Duration = Duration::from_secs(4 * 60 * 60);

// ---------------------------------------------------------------- app

pub struct LoaderApp {
    cfg: Config,
    settings: Option<Config>,
    settings_msg: Option<String>,
    /// When settings were last saved (shows "✔ Settings saved" for a moment).
    settings_saved_at: Option<Instant>,

    scan_rx: Option<(Receiver<catalog::ScanResult>, Instant)>,
    files: Vec<BinFile>,
    scan_summary: String,
    scan_problems: Vec<String>,
    /// Matches for the current search in the other chip types (shown when this type has none).
    other_kinds: Vec<(Kind, usize)>,
    /// Text the series filter was picked for; typing something new clears the filter.
    series_for: String,

    kind: Kind,
    series: Option<String>,
    numbers_input: String,
    search_key: String,
    search: SearchOutcome,
    search_error: Option<String>,
    selected: Vec<bool>,

    run: Option<Run>,
    cards: Vec<Card>,
    last_poll: Option<Instant>,

    upd_rx: Option<Receiver<UpdMsg>>,
    upd_latest: Option<Release>,
    upd_last_check: Option<Instant>,
    upd_status: String,
    upd_dialog: bool,
    upd_progress: Option<(u64, u64)>,
}

impl LoaderApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let cfg = Config::load();
        errorlog::set_folder(&cfg.error_log_folder);
        std::thread::spawn(|| {
            let _ = errorlog::ensure_folder();
        });
        egui_extras::install_image_loaders(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(cfg.zoom.clamp(0.7, 2.5));
        let mut app = Self {
            cfg,
            settings: None,
            settings_msg: None,
            settings_saved_at: None,
            scan_rx: None,
            files: vec![],
            scan_summary: String::new(),
            scan_problems: vec![],
            other_kinds: vec![],
            series_for: String::new(),
            kind: Kind::Letters,
            series: None,
            numbers_input: String::new(),
            search_key: String::new(),
            search: SearchOutcome::default(),
            search_error: None,
            selected: vec![],
            run: None,
            cards: vec![],
            last_poll: None,
            upd_rx: None,
            upd_latest: None,
            upd_last_check: None,
            upd_status: String::new(),
            upd_dialog: false,
            upd_progress: None,
        };
        app.start_scan(&cc.egui_ctx);
        app
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let roots: Vec<PathBuf> =
            self.cfg.sources.iter().filter(|s| s.enabled).map(|s| PathBuf::from(s.path.trim())).collect();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(catalog::scan(&roots));
            ctx.request_repaint();
        });
        self.scan_rx = Some((rx, Instant::now()));
        self.scan_summary = "Scanning folders for .bin and .saf files…".into();
    }

    fn poll_scan(&mut self) {
        let Some((rx, started)) = &self.scan_rx else { return };
        let Ok(res) = rx.try_recv() else { return };
        let secs = started.elapsed().as_secs_f32();
        self.scan_rx = None;
        let saf = res.files.iter().filter(|f| f.media == Media::UsbDrive).count();
        self.scan_summary =
            format!("{} .bin and {saf} .saf files found in {:.1}s", res.files.len() - saf, secs);
        for e in &res.errors {
            errorlog::log("SCAN", "", "", e);
        }
        self.scan_problems = res.errors;
        if !res.unparsed.is_empty() {
            self.scan_problems.push(format!(
                "{} chip file(s) have names that don't match the \"<Series> <Number> <Description>-<From>-<To>.bin\" pattern and are hidden, e.g. {}",
                res.unparsed.len(),
                res.unparsed[0].file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        self.files = res.files;
        self.search_key.clear(); // force re-search
    }

    fn refresh_search(&mut self) {
        let key = format!(
            "{}|{:?}|{:?}|{:?}|{}|{}|{}",
            self.numbers_input,
            self.cfg.media,
            self.kind,
            self.series,
            self.cfg.include_used,
            self.cfg.include_copies,
            self.files.len()
        );
        if key == self.search_key {
            return;
        }
        self.search_key = key;
        self.search_error = None;

        // A series picked for one search doesn't carry over to the next.
        if self.series.is_some() && self.numbers_input.trim() != self.series_for {
            self.series = None;
        }
        self.other_kinds = [Kind::Letters, Kind::Envelopes, Kind::Other]
            .into_iter()
            .filter(|&k| k != self.kind)
            .filter_map(|k| {
                let n = self.find(k, None).map(|o| o.matches.len()).unwrap_or(0);
                (n > 0).then_some((k, n))
            })
            .collect();

        match self.find(self.kind, self.series.clone()) {
            Ok(o) => self.search = o,
            Err(e) => {
                self.search = SearchOutcome::default();
                self.search_error = Some(e);
            }
        }
        self.selected = vec![true; self.search.matches.len()];
    }

    /// Run the search box against one chip type. Letters in the box → by name; otherwise by number(s).
    fn find(&self, kind: Kind, series: Option<String>) -> Result<SearchOutcome, String> {
        let q = &self.numbers_input;
        let (media, used, copies) = (self.cfg.media, self.cfg.include_used, self.cfg.include_copies);
        if q.chars().any(|c| c.is_alphabetic()) {
            Ok(catalog::search_text(&self.files, q, media, kind, series.as_deref(), used, copies))
        } else {
            let nums = catalog::parse_numbers(q)?;
            Ok(catalog::search(&self.files, &nums, media, kind, series.as_deref(), used, copies))
        }
    }

    // ------------------------------------------------------------ updates

    fn start_update_check(&mut self, ctx: &egui::Context) {
        if self.upd_rx.is_some() {
            return;
        }
        self.upd_last_check = Some(Instant::now());
        self.upd_status = "Checking for updates…".into();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(UpdMsg::Checked(update::check()));
            ctx.request_repaint();
        });
        self.upd_rx = Some(rx);
    }

    fn start_install(&mut self, ctx: &egui::Context) {
        let Some(rel) = self.upd_latest.clone() else { return };
        if self.upd_rx.is_some() || self.run.is_some() {
            return;
        }
        self.upd_progress = Some((0, rel.asset_size));
        self.upd_status = format!("Downloading version {}…", rel.version);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let report = |got, total| {
                let _ = tx.send(UpdMsg::Progress(got, total));
                ctx.request_repaint();
            };
            let msg = match update::install(&rel, &report) {
                Ok(exe) => UpdMsg::Installed(exe),
                Err(e) => UpdMsg::Failed(e),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
        self.upd_rx = Some(rx);
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        if self.upd_rx.is_none() && self.upd_last_check.is_none_or(|t| t.elapsed() >= UPDATE_EVERY) {
            self.start_update_check(ctx);
        }
        let Some(rx) = &self.upd_rx else { return };
        let mut done = false;
        while let Ok(m) = rx.try_recv() {
            match m {
                UpdMsg::Checked(Ok(Some(rel))) => {
                    self.upd_status = format!("Version {} is available.", rel.version);
                    self.upd_latest = Some(rel);
                    done = true;
                }
                UpdMsg::Checked(Ok(None)) => {
                    self.upd_status = format!("Up to date (version {}).", update::CURRENT);
                    done = true;
                }
                UpdMsg::Checked(Err(e)) => {
                    self.upd_status = e;
                    done = true;
                }
                UpdMsg::Progress(got, total) => self.upd_progress = Some((got, total)),
                UpdMsg::Installed(exe) => update::restart(&exe),
                UpdMsg::Failed(e) => {
                    errorlog::log("UPDATE FAILED", "", "", &e);
                    self.upd_status = format!("Update failed: {e}");
                    self.upd_progress = None;
                    done = true;
                }
            }
        }
        if done {
            self.upd_rx = None;
        }
    }

    fn update_dialog(&mut self, ctx: &egui::Context) {
        if !self.upd_dialog {
            return;
        }
        let Some(rel) = self.upd_latest.clone() else {
            self.upd_dialog = false;
            return;
        };
        let mut open = true;
        let mut install = false;
        let mut later = false;
        let busy = self.upd_progress.is_some();
        egui::Window::new("Update available")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Version {}  →  {}", update::CURRENT, rel.version)).size(20.0).strong(),
                );
                ui.add_space(6.0);
                if rel.notes.is_empty() {
                    ui.label(RichText::new("No release notes.").weak());
                } else {
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        ui.label(&rel.notes);
                    });
                }
                ui.hyperlink_to("View on GitHub", &rel.page);
                ui.add_space(10.0);
                if let Some((got, total)) = self.upd_progress {
                    let frac = if total > 0 { got as f32 / total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(frac).text(format!("{} of {}", kb(got), kb(total))));
                    ui.label("The app will restart by itself when the download finishes.");
                } else {
                    if self.upd_status.starts_with("Update failed") {
                        ui.colored_label(BAD_COLOR, &self.upd_status);
                    }
                    if self.run.is_some() {
                        ui.colored_label(WARN_COLOR, "Finish or stop the current batch before updating.");
                    }
                    ui.horizontal(|ui| {
                        let btn = egui::Button::new(RichText::new("Update and restart").size(18.0).strong().color(Color32::WHITE))
                            .fill(OK_COLOR)
                            .min_size(egui::vec2(220.0, 40.0));
                        if ui.add_enabled(self.run.is_none(), btn).clicked() {
                            install = true;
                        }
                        if ui.button("Later").clicked() {
                            later = true;
                        }
                    });
                }
            });
        if install {
            self.start_install(ctx);
        }
        if (later || !open) && !busy {
            self.upd_dialog = false;
        }
    }

    // ------------------------------------------------------------ queue engine

    fn tick(&mut self, ctx: &egui::Context) {
        let due = self.last_poll.is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
        if due {
            self.cards = drives::inserted_cards(&self.cfg.excluded_letters());
            self.last_poll = Some(Instant::now());
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        let auto_load = self.cfg.auto_load;
        let Some(run) = self.run.as_mut() else { return };
        let exts = vec![run.media.ext().to_string()];
        // Once a drive is chosen, cards in any other drive are ignored.
        let cards: Vec<Card> = match run.drive {
            Some(l) => self.cards.iter().filter(|c| c.letter == l).cloned().collect(),
            None => self.cards.clone(),
        };

        let queue_names: Vec<String> = run.items.iter().map(|i| i.file.file_name.clone()).collect();
        let queue_refs: Vec<&str> = queue_names.iter().map(String::as_str).collect();
        let inspect = |card: &Card| -> Result<(Vec<String>, Vec<String>, Vec<(String, usize)>), String> {
            let root = PathBuf::from(card.root());
            let clear = transfer::files_to_clear(&root, &exts).map_err(|e| format!("Can't read drive {}: {e}", card.letter))?;
            Ok((
                clear.iter().map(|p| p.strip_prefix(&root).unwrap_or(p).display().to_string()).collect(),
                transfer::files_kept(&root, &exts),
                transfer::queued_names_on_card(&root, &exts, &queue_refs),
            ))
        };

        match &mut run.step {
            Step::ChooseDrive => {}
            Step::WaitInsert { note } => {
                if cards.len() > 1 {
                    let list: Vec<String> = cards.iter().map(|c| format!("{}:", c.letter)).collect();
                    *note = Some(format!("More than one {} detected ({}). Remove all but one.", run.media.noun(), list.join(", ")));
                } else if let Some(card) = cards.first() {
                    match inspect(card) {
                        Ok((clear, keep, conflicts)) => {
                            let ok = conflicts.is_empty();
                            run.step = Step::Ready { card: card.clone(), clear, keep, conflicts };
                            if auto_load && ok {
                                start_load(run, &exts, ctx);
                            }
                        }
                        Err(e) => *note = Some(e),
                    }
                } else {
                    *note = None;
                }
            }
            Step::Ready { card, clear, keep, conflicts } => {
                let still_there = cards.len() == 1 && cards[0].letter == card.letter;
                if !still_there {
                    run.step = Step::WaitInsert { note: None };
                } else if due {
                    // The same drive letter can hold a different card: re-read it.
                    *card = cards[0].clone();
                    if let Ok((c, k, q)) = inspect(card) {
                        (*clear, *keep, *conflicts) = (c, k, q);
                    }
                }
            }
            Step::Working { card, rx, msg } => {
                while let Ok(p) = rx.try_recv() {
                    match p {
                        Progress::Step(s) => *msg = s,
                        Progress::Done(report) => {
                            let card = card.clone();
                            let item = &mut run.items[run.current];
                            item.status = Status::Done { card: card.describe() };
                            transfer::log_load(&[
                                &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                                "OK",
                                &item.file.path.display().to_string(),
                                &format!("{}:", card.letter),
                                &format!("{:08X}", card.serial),
                                &format!(
                                    "wrote {} ({} bytes, sha256 {}); removed: {}",
                                    report.written.display(),
                                    report.bytes,
                                    report.sha256,
                                    report.removed.join("; ")
                                ),
                            ]);
                            if self.cfg.move_to_used {
                                item.note = Some(match transfer::move_to_used(&item.file.path, &self.cfg.used_folder_name) {
                                    Ok(p) => format!("Moved source to {}", p.parent().unwrap_or(&p).display()),
                                    Err(e) => {
                                        errorlog::log("MOVE TO USED FAILED", &item.file.path.display().to_string(), "", &e);
                                        format!("Could not move source to Used folder: {e}")
                                    }
                                });
                            }
                            run.step = Step::WaitRemove { card, written: Some(report.written.clone()) };
                            break;
                        }
                        Progress::Failed(err) => {
                            let card = card.clone();
                            let item = &mut run.items[run.current];
                            item.status = Status::Failed(err.clone());
                            transfer::log_load(&[
                                &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                                "FAILED",
                                &item.file.path.display().to_string(),
                                &format!("{}:", card.letter),
                                &format!("{:08X}", card.serial),
                                &err,
                            ]);
                            errorlog::log(
                                "LOAD FAILED",
                                &item.file.path.display().to_string(),
                                &format!("{}: (serial {:08X})", card.letter, card.serial),
                                &err,
                            );
                            run.step = Step::Failed { card: Some(card), err };
                            break;
                        }
                    }
                }
            }
            Step::WaitRemove { card, written, .. } => {
                // Cards can share a drive letter AND a serial number, so the card counts as
                // swapped when the letter has no card, the serial changed, or the file we
                // wrote is no longer there.
                let swapped = match cards.iter().find(|c| c.letter == card.letter) {
                    None => true,
                    Some(c) => c.serial != card.serial || written.as_ref().is_some_and(|w| !w.exists()),
                };
                if swapped {
                    let it = &run.items[run.current];
                    run.last_done = matches!(it.status, Status::Done { .. }).then(|| it.label());
                    advance(run);
                }
            }
            Step::Failed { .. } | Step::Finished => {}
        }
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::StartRun => {
                let mut items: Vec<Item> = self
                    .search
                    .matches
                    .iter()
                    .zip(&self.selected)
                    .filter(|(_, s)| **s)
                    .map(|(f, _)| Item { file: f.clone(), status: Status::Pending, note: None, pos: 0, of: 0 })
                    .collect();
                number_items(&mut items);
                if items.is_empty() {
                    return;
                }
                self.run = Some(Run {
                    media: self.cfg.media,
                    kind: self.kind,
                    items,
                    current: 0,
                    step: Step::ChooseDrive,
                    drive: None,
                    confirm_cancel: false,
                    last_done: None,
                });
            }
            Action::LoadNow => {
                if let Some(run) = self.run.as_mut() {
                    let exts = vec![run.media.ext().to_string()];
                    start_load(run, &exts, ctx);
                }
            }
            Action::Retry => {
                if let Some(run) = self.run.as_mut() {
                    run.items[run.current].status = Status::Pending;
                    run.step = Step::WaitInsert { note: None };
                }
            }
            Action::Skip => {
                if let Some(run) = self.run.as_mut() {
                    let item = &mut run.items[run.current];
                    if !matches!(item.status, Status::Failed(_)) {
                        item.status = Status::Skipped;
                        transfer::log_load(&[
                            &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                            "SKIPPED",
                            &item.file.path.display().to_string(),
                            "",
                            "",
                            "skipped by operator",
                        ]);
                    }
                    let card = match &run.step {
                        Step::Ready { card, .. } | Step::Failed { card: Some(card), .. } => Some(card.clone()),
                        _ => None,
                    };
                    match card {
                        Some(card) => run.step = Step::WaitRemove { card, written: None },
                        None => advance(run),
                    }
                }
            }
            Action::RetryItem(i) => {
                if let Some(run) = self.run.as_mut() {
                    run.retry(i);
                }
            }
            Action::RetryAllProblems => {
                if let Some(run) = self.run.as_mut()
                    && let Some(&first) = run.problems().first()
                {
                    for i in run.problems() {
                        run.items[i].status = Status::Pending;
                    }
                    run.retry(first);
                }
            }
            Action::OpenLog => transfer::open_log(),
            Action::UseDrive(letter) => {
                if let Some(run) = self.run.as_mut() {
                    run.drive = Some(letter);
                    run.step = Step::WaitInsert { note: None };
                }
                self.cfg.card_drive = letter.to_string();
                let _ = self.cfg.save();
            }
            Action::CancelRun | Action::CloseRun => {
                if let Some(run) = &self.run {
                    if matches!(run.step, Step::Working { .. }) {
                        return; // never abandon a card mid-write
                    }
                }
                self.run = None;
                self.search_key.clear();
            }
        }
    }

    // ------------------------------------------------------------ UI: selection

    fn selection_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        self.refresh_search();

        ui.add_space(4.0);
        ui.label(RichText::new("1. SD Card or USB Drive?").strong().size(16.0));
        ui.horizontal(|ui| {
            for (m, hint) in [(Media::SdCard, "old machines · .bin files"), (Media::UsbDrive, "new machines · .saf files")] {
                let sel = self.cfg.media == m;
                let text = RichText::new(m.noun().to_uppercase()).size(22.0).strong().color(if sel {
                    Color32::WHITE
                } else {
                    MEDIA_COLOR
                });
                let mut btn = egui::Button::new(text).min_size(egui::vec2(200.0, 46.0));
                if sel {
                    btn = btn.fill(MEDIA_COLOR);
                }
                ui.vertical(|ui| {
                    if ui.add(btn).clicked() && !sel {
                        self.cfg.media = m;
                        let _ = self.cfg.save();
                    }
                    ui.label(RichText::new(hint).weak());
                });
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("2. What are you loading?").strong().size(16.0));
        });
        ui.horizontal(|ui| {
            for k in [Kind::Letters, Kind::Envelopes, Kind::Other] {
                let sel = self.kind == k;
                let text = RichText::new(k.label().to_uppercase()).size(22.0).strong().color(if sel {
                    Color32::WHITE
                } else {
                    kind_color(k)
                });
                let mut btn = egui::Button::new(text).min_size(egui::vec2(200.0, 46.0));
                if sel {
                    btn = btn.fill(kind_color(k));
                }
                let r = ui.add(btn);
                if k == Kind::Other {
                    r.clone().on_hover_text("Chips that are neither letters nor envelopes: names, signatures, greetings…");
                }
                if r.clicked() {
                    self.kind = k;
                }
            }
        });

        ui.add_space(8.0);
        egui::Grid::new("inputs").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label(RichText::new("3. Number or name").strong().size(16.0));
            ui.add(
                egui::TextEdit::singleline(&mut self.numbers_input)
                    .hint_text("e.g. 2345, 2347  or  Ashley Buck T1")
                    .desired_width(420.0)
                    .font(egui::TextStyle::Heading),
            );
            ui.end_row();
        });
        ui.horizontal(|ui| {
            let mut changed = ui.checkbox(&mut self.cfg.include_used, "Include files in \"Used\" folders").changed();
            changed |= ui.checkbox(&mut self.cfg.include_copies, "Include \"- Copy\" files").changed();
            if changed {
                let _ = self.cfg.save();
            }
        });

        ui.separator();

        if let Some(e) = &self.search_error {
            ui.colored_label(BAD_COLOR, e);
            return;
        }
        if self.numbers_input.trim().is_empty() {
            ui.label("Type file numbers (2345, 2347) or part of a file name (Ashley Buck T1) to see the matching chip files.");
            return;
        }
        if self.scan_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Still scanning folders…");
            });
        }

        if let Some(sr) = self.series.clone() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Showing only {sr}")).strong());
                if ui.small_button("✕ Show all series").clicked() {
                    self.series = None;
                }
            });
        }
        let blocking = !self.search.ambiguous.is_empty();
        let mut pick: Option<String> = None;
        for (n, series) in &self.search.ambiguous {
            ui.horizontal(|ui| {
                ui.colored_label(BAD_COLOR, format!("⚠ {n} is in more than one series. Which one?"));
                for sr in series {
                    if ui.button(RichText::new(format!("Only {sr}")).strong()).clicked() {
                        pick = Some(sr.clone());
                    }
                }
            });
        }
        if let Some(sr) = pick {
            self.series = Some(sr);
            self.series_for = self.numbers_input.trim().to_string();
        }
        let by_name = self.numbers_input.chars().any(|c| c.is_alphabetic());
        if self.search.matches.is_empty() && self.scan_rx.is_none() {
            if by_name {
                ui.colored_label(
                    WARN_COLOR,
                    format!(
                        "⚠ No {} .{} files have \"{}\" in their name.",
                        self.kind.label().to_lowercase(),
                        self.cfg.media.ext(),
                        self.numbers_input.trim()
                    ),
                );
            }
            // Point to the type that does have it, e.g. the file is an envelope, not a letter.
            let mut switch = None;
            for &(k, n) in &self.other_kinds {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Found {n} in {}:", k.label().to_uppercase())).size(17.0));
                    let btn = egui::Button::new(RichText::new(format!("Show {}", k.label().to_uppercase())).strong().color(Color32::WHITE))
                        .fill(kind_color(k));
                    if ui.add(btn).clicked() {
                        switch = Some(k);
                    }
                });
            }
            if let Some(k) = switch {
                self.kind = k;
            }
            if by_name && self.other_kinds.is_empty() {
                ui.label("Check the spelling, or try fewer words (e.g. just the last name).");
            }
        }
        if !self.search.missing.is_empty() {
            let list: Vec<String> = self.search.missing.iter().map(|n| n.to_string()).collect();
            ui.colored_label(
                WARN_COLOR,
                format!(
                    "⚠ No {} .{} files found for: {}",
                    self.kind.label().to_lowercase(),
                    self.cfg.media.ext(),
                    list.join(", ")
                ),
            );
        }
        for w in &self.search.range_warnings {
            ui.colored_label(WARN_COLOR, format!("⚠ {w}"));
        }

        let selected_count = self.selected.iter().filter(|s| **s).count();
        let total = self.search.matches.len();

        egui::Panel::bottom("start_bar").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let text = format!(
                    "Load {selected_count} {} file(s) → {selected_count} {}(s)",
                    self.kind.label().to_lowercase(),
                    self.cfg.media.noun()
                );
                let btn = egui::Button::new(RichText::new(text).size(20.0).strong().color(Color32::WHITE))
                    .fill(if blocking || selected_count == 0 { Color32::GRAY } else { kind_color(self.kind) })
                    .min_size(egui::vec2(380.0, 48.0));
                if ui.add_enabled(!blocking && selected_count > 0, btn).clicked() {
                    actions.push(Action::StartRun);
                }
                if total > 0 {
                    if ui.button("Select all").clicked() {
                        self.selected.iter_mut().for_each(|s| *s = true);
                    }
                    if ui.button("Select none").clicked() {
                        self.selected.iter_mut().for_each(|s| *s = false);
                    }
                }
            });
            ui.add_space(6.0);
        });

        if total == 0 {
            return;
        }
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("results").striped(true).num_columns(7).spacing([14.0, 6.0]).show(ui, |ui| {
                for h in ["Load", "Number", "Series", "Description", "Records", "Size", "Folder"] {
                    ui.label(RichText::new(h).strong());
                }
                ui.end_row();
                let mut prev_group: Option<(u32, &str, &str)> = None;
                for (i, f) in self.search.matches.iter().enumerate() {
                    let group = (f.number, f.series.as_str(), f.description.as_str());
                    let first_in_group = prev_group != Some(group);
                    prev_group = Some(group);
                    ui.checkbox(&mut self.selected[i], "");
                    let num = RichText::new(if f.named { "—".to_string() } else { f.number.to_string() }).strong();
                    ui.label(if first_in_group { num } else { num.weak() });
                    ui.label(&f.series);
                    ui.label(&f.description);
                    ui.label(RichText::new(f.range_label()).monospace());
                    ui.label(kb(f.size));
                    let folder = f.path.parent().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy();
                    let mut flags = folder.to_string();
                    if f.in_used_folder {
                        flags.push_str("  [USED]");
                    }
                    if f.is_copy {
                        flags.push_str("  [COPY]");
                    }
                    let lbl = if f.in_used_folder || f.is_copy {
                        RichText::new(flags).color(WARN_COLOR)
                    } else {
                        RichText::new(flags).weak()
                    };
                    ui.label(lbl).on_hover_text(f.path.display().to_string());
                    ui.end_row();
                }
            });
        });
    }

    // ------------------------------------------------------------ UI: loading

    fn run_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let all_cards = self.cards.clone();
        let default_letter = self.cfg.card_letter();
        let Some(run) = self.run.as_mut() else { return };
        let exts = vec![run.media.ext().to_string()];
        let color = kind_color(run.kind);
        let n = run.items.len();
        let noun = run.media.noun();
        let unit = run.media.unit();
        let done_count = run.count_done();

        // ---------------------------------------------------------------- queue (left)
        egui::Panel::left("queue").resizable(true).min_size(250.0).default_size(280.0).show(ui, |ui| {
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!("{}  →  {}s", run.kind.label().to_uppercase(), cap(noun)))
                    .size(18.0)
                    .strong()
                    .color(color),
            );
            ui.add_space(6.0);
            let problem_count = run.problems().len();
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{done_count} of {n} loaded")).size(16.0).strong());
                if problem_count > 0 {
                    ui.label(RichText::new(format!("·  {problem_count} not loaded")).size(16.0).strong().color(BAD_COLOR));
                }
            });
            ui.add(egui::ProgressBar::new(done_count as f32 / n.max(1) as f32).fill(OK_COLOR).desired_height(10.0));
            ui.add_space(8.0);
            ui.separator();
            let busy = matches!(run.step, Step::Working { .. } | Step::ChooseDrive);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let mut prev: Option<(String, String)> = None;
                for (i, item) in run.items.iter().enumerate() {
                    let key = (item.file.series.clone(), item.file.tag());
                    if prev.as_ref() != Some(&key) {
                        ui.add_space(8.0);
                        if item.file.named {
                            ui.label(RichText::new(item.file.tag()).size(18.0).strong());
                            ui.label(RichText::new(&item.file.series).weak());
                        } else {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(item.file.tag()).size(20.0).strong());
                                ui.label(RichText::new(format!("{} · {}", item.file.series, item.file.description)).weak());
                            });
                        }
                        prev = Some(key);
                    }
                    let current = i == run.current && !matches!(run.step, Step::Finished);
                    let (icon, c) = match &item.status {
                        Status::Pending if current => ("→", color),
                        Status::Pending => ("○", ui.visuals().weak_text_color()),
                        Status::Done { .. } => ("✔", OK_COLOR),
                        Status::Failed(_) => ("✖", BAD_COLOR),
                        Status::Skipped => ("⤼", WARN_COLOR),
                    };
                    let fill = if current { color.gamma_multiply(0.18) } else { Color32::TRANSPARENT };
                    let r = egui::Frame::new().fill(fill).corner_radius(4.0).inner_margin(egui::Margin::symmetric(8, 3)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(icon).size(16.0).color(c));
                            let t = RichText::new(format!("{} of {}", item.pos, item.of)).size(16.0);
                            ui.label(if current { t.strong().color(color) } else { t });
                            ui.label(RichText::new(format!("records {}", item.file.range_label())).weak());
                            let can_retry = matches!(item.status, Status::Failed(_) | Status::Skipped)
                                && !busy
                                && !(current && matches!(run.step, Step::Failed { .. }));
                            if can_retry {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button("↻ Retry").on_hover_text("Load this file next").clicked() {
                                        actions.push(Action::RetryItem(i));
                                    }
                                });
                            }
                        });
                        match &item.status {
                            Status::Failed(e) => {
                                ui.label(RichText::new(short_error(e)).small().color(BAD_COLOR));
                            }
                            Status::Skipped => {
                                ui.label(RichText::new("Skipped").small().color(WARN_COLOR));
                            }
                            _ => {}
                        }
                    });
                    let hover = match &item.status {
                        Status::Done { card } => format!("{}\nLoaded onto {card}", item.file.file_name),
                        Status::Failed(e) => format!("{}\n{e}", item.file.file_name),
                        _ => item.file.file_name.clone(),
                    };
                    r.response.on_hover_text(hover);
                    if let Some(note) = &item.note {
                        ui.label(RichText::new(format!("      {note}")).small().weak());
                    }
                }
            });
        });

        // ---------------------------------------------------------------- main area
        egui::CentralPanel::default().show(ui, |ui| {
            // Banner so letters and envelopes can't be confused.
            egui::Frame::new().fill(color).inner_margin(egui::Margin::symmetric(14, 8)).corner_radius(6.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("LOADING {} ONTO {}S", run.kind.label().to_uppercase(), noun.to_uppercase()))
                            .size(20.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let busy = matches!(run.step, Step::Working { .. });
                        if matches!(run.step, Step::Finished) {
                            if ui.button(RichText::new("New batch").strong()).clicked() {
                                actions.push(Action::CloseRun);
                            }
                            return;
                        }
                        if run.confirm_cancel {
                            if ui.button("No, keep going").clicked() {
                                run.confirm_cancel = false;
                            }
                            if ui.add_enabled(!busy, egui::Button::new("Yes, stop batch")).clicked() {
                                actions.push(Action::CancelRun);
                            }
                            ui.label(RichText::new("Stop this batch?").color(Color32::WHITE));
                        } else if ui.add_enabled(!busy, egui::Button::new("Stop batch")).clicked() {
                            run.confirm_cancel = true;
                        }
                    });
                });
            });
            ui.add_space(18.0);

            let item = &run.items[run.current];
            let label = item.label();
            let next_label = run.next_pending().filter(|&i| i != run.current).map(|i| run.items[i].label());

            match &run.step {
                Step::ChooseDrive => {
                    ui.label(RichText::new(format!("Which drive is the {noun} in?")).size(28.0).strong());
                    ui.label(
                        RichText::new(format!(
                            "Insert the first {noun}, then click its drive. Every {unit} in this batch will use that drive letter.",
                        ))
                        .size(16.0)
                        .weak(),
                    );
                    ui.add_space(14.0);
                    if all_cards.is_empty() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(format!("Waiting for {}…", a_noun(noun))).size(18.0));
                        });
                    }
                    for c in &all_cards {
                        let last = default_letter == Some(c.letter);
                        let title = format!("{}:   {}", c.letter, if c.label.is_empty() { "No label" } else { &c.label });
                        let mut btn = egui::Button::new(
                            RichText::new(title).size(22.0).strong().color(if last { Color32::WHITE } else { color }),
                        )
                        .min_size(egui::vec2(320.0, 52.0));
                        if last {
                            btn = btn.fill(color);
                        }
                        ui.horizontal(|ui| {
                            if ui.add(btn).clicked() {
                                actions.push(Action::UseDrive(c.letter));
                            }
                            ui.vertical(|ui| {
                                ui.label(format!(
                                    "{}, {:.1} GB{}",
                                    c.file_system,
                                    c.total_bytes as f64 / 1e9,
                                    if last { "  ·  used last time" } else { "" }
                                ));
                                let on_card = transfer::files_to_clear(Path::new(&c.root()), &exts).unwrap_or_default();
                                let names: Vec<String> = on_card
                                    .iter()
                                    .take(3)
                                    .map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string())
                                    .collect();
                                ui.label(
                                    RichText::new(if names.is_empty() {
                                        format!("No .{} files on it", run.media.ext())
                                    } else {
                                        format!("Has: {}", names.join(", "))
                                    })
                                    .weak(),
                                );
                            });
                        });
                        ui.add_space(8.0);
                    }
                }

                Step::Finished => {
                    let problems = run.problems();
                    let all = problems.is_empty() && done_count == n;
                    ui.vertical_centered(|ui| {
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(if all { "✔ Batch complete" } else { "Batch finished with problems" })
                                .size(40.0)
                                .strong()
                                .color(if all { OK_COLOR } else { BAD_COLOR }),
                        );
                        ui.label(RichText::new(format!("{done_count} of {n} {unit}s loaded")).size(20.0));
                        ui.add_space(14.0);
                        // Main action first, so it's on screen however long the batch was.
                        ui.horizontal(|ui| {
                            ui.add_space((ui.available_width() - 520.0).max(0.0) / 2.0);
                            let new_batch = egui::Button::new(RichText::new("Start a new batch").size(22.0).strong().color(Color32::WHITE))
                                .fill(if all { OK_COLOR } else { color })
                                .corner_radius(8.0)
                                .min_size(egui::vec2(300.0, 56.0));
                            if ui.add(new_batch).clicked() {
                                actions.push(Action::CloseRun);
                            }
                            if ui.add(egui::Button::new(RichText::new("Open load log").size(18.0)).min_size(egui::vec2(180.0, 56.0))).clicked() {
                                actions.push(Action::OpenLog);
                            }
                        });
                        ui.add_space(16.0);
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        if !problems.is_empty() {
                            let lines: Vec<String> = problems
                                .iter()
                                .map(|&i| {
                                    let it = &run.items[i];
                                    match &it.status {
                                        Status::Failed(e) => format!("✖ {}: {}", it.label(), short_error(e)),
                                        _ => format!("⤼ {}: skipped", it.label()),
                                    }
                                })
                                .collect();
                            alert(
                                ui,
                                BAD_COLOR,
                                &format!(
                                    "{} chip file{} NOT loaded\n{}",
                                    problems.len(),
                                    if problems.len() == 1 { "" } else { "s" },
                                    lines.join("\n")
                                ),
                            );
                            ui.add_space(12.0);
                            if big_button(ui, &format!("↻ Retry {} not loaded", problems.len()), color, 360.0).clicked() {
                                actions.push(Action::RetryAllProblems);
                            }
                            ui.add_space(14.0);
                        }
                        egui::Grid::new("summary").spacing([24.0, 6.0]).show(ui, |ui| {
                            for (i, it) in run.items.iter().enumerate() {
                                let (txt, c) = match &it.status {
                                    Status::Done { .. } => ("✔ loaded", OK_COLOR),
                                    Status::Skipped => ("⤼ skipped", WARN_COLOR),
                                    Status::Failed(_) => ("✖ failed", BAD_COLOR),
                                    Status::Pending => ("not loaded", WARN_COLOR),
                                };
                                ui.label(RichText::new(it.label()).size(17.0).strong());
                                ui.label(RichText::new(format!("records {}", it.file.range_label())).weak());
                                let r = ui.colored_label(c, txt);
                                if let Status::Failed(e) = &it.status {
                                    r.on_hover_text(e);
                                }
                                if matches!(it.status, Status::Done { .. }) {
                                    ui.label("");
                                } else if ui.small_button("↻ Retry").clicked() {
                                    actions.push(Action::RetryItem(i));
                                }
                                ui.end_row();
                            }
                        });
                        });
                    });
                }

                step => {
                    // 1 Insert → 2 Load → 3 Remove
                    let stage = match step {
                        Step::WaitInsert { .. } => 0,
                        Step::Ready { .. } | Step::Working { .. } | Step::Failed { .. } => 1,
                        _ => 2,
                    };
                    ui.vertical_centered(|ui| {
                        step_strip(ui, stage, noun, color);
                        ui.add_space(18.0);

                        // The file this card gets, big and unmistakable.
                        let hero = if label.chars().count() <= 16 { 56.0 } else if label.chars().count() <= 32 { 40.0 } else { 30.0 };
                        ui.label(RichText::new(&label).size(hero).strong().color(color));
                        ui.label(
                            RichText::new(format!(
                                "{} · {} · records {} · {}",
                                item.file.series,
                                item.file.description,
                                item.file.range_label(),
                                kb(item.file.size)
                            ))
                            .size(17.0),
                        );
                        ui.label(RichText::new(&item.file.file_name).weak());
                        ui.add_space(22.0);

                        match step {
                            Step::WaitInsert { note } => {
                                if let Some(prev) = &run.last_done {
                                    ui.label(
                                        RichText::new(format!("✔ {prev} is done. Make sure it's labeled."))
                                            .size(18.0)
                                            .color(OK_COLOR),
                                    );
                                    ui.add_space(10.0);
                                }
                                ui.horizontal(|ui| {
                                    ui.add_space((ui.available_width() - 380.0).max(0.0) / 2.0);
                                    ui.add(egui::Spinner::new().size(24.0));
                                    let drive = run.drive.map(|d| format!(" into {d}:")).unwrap_or_default();
                                    ui.label(RichText::new(format!("Insert {}{drive}", a_noun(noun))).size(24.0).strong());
                                });
                                if let Some(note) = note {
                                    ui.add_space(10.0);
                                    alert(ui, BAD_COLOR, note);
                                }
                            }
                            Step::Ready { card, clear, keep, conflicts } => {
                                if conflicts.is_empty() {
                                    let btn = big_button(ui, &format!("Load  {label}"), OK_COLOR, 460.0);
                                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    if btn.clicked() || enter {
                                        actions.push(Action::LoadNow);
                                    }
                                    ui.label(RichText::new("or press Enter").weak());
                                    ui.add_space(14.0);
                                    let replaced = if clear.is_empty() {
                                        format!("{}: has no old .{} file", card.letter, run.media.ext())
                                    } else {
                                        format!("{}: old file removed after the copy is verified: {}", card.letter, clear.join(", "))
                                    };
                                    ui.label(RichText::new(replaced).weak());
                                    if !keep.is_empty() {
                                        ui.label(RichText::new(format!("Kept: {}", keep.join(", "))).weak());
                                    }
                                } else {
                                    let lines: Vec<String> = conflicts
                                        .iter()
                                        .map(|(_, idx)| {
                                            let state = match run.items[*idx].status {
                                                Status::Done { .. } => "already loaded",
                                                _ => "still to load",
                                            };
                                            format!("This {unit} already has {} ({state}).", run.items[*idx].label())
                                        })
                                        .collect();
                                    alert(
                                        ui,
                                        BAD_COLOR,
                                        &format!("✖ WRONG {}\n{}\nRemove it and insert a different one.", unit.to_uppercase(), lines.join("\n")),
                                    );
                                }
                            }
                            Step::Working { msg, .. } => {
                                ui.horizontal(|ui| {
                                    ui.add_space((ui.available_width() - 300.0).max(0.0) / 2.0);
                                    ui.add(egui::Spinner::new().size(24.0));
                                    ui.label(RichText::new(msg).size(22.0).strong());
                                });
                                ui.add_space(8.0);
                                ui.label(RichText::new(format!("Don't remove the {noun}.")).size(18.0).color(BAD_COLOR).strong());
                            }
                            Step::Failed { err, .. } => {
                                alert(ui, BAD_COLOR, &format!("✖ {label} failed\n{err}"));
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("The card's old file is only removed after a verified copy. This error is saved in the load log.")
                                        .weak(),
                                );
                                ui.add_space(12.0);
                                if big_button(ui, "Try again", color, 300.0).clicked() {
                                    actions.push(Action::Retry);
                                }
                            }
                            Step::WaitRemove { card, .. } => {
                                let ok = matches!(item.status, Status::Done { .. });
                                if ok {
                                    alert(
                                        ui,
                                        OK_COLOR,
                                        &format!("✔ {label} loaded and verified\nWrite on the {unit}:  {label}\nYou can pull it out now."),
                                    );
                                } else {
                                    alert(ui, WARN_COLOR, &format!("⤼ {label} skipped"));
                                }
                                ui.add_space(18.0);
                                ui.horizontal(|ui| {
                                    ui.add_space((ui.available_width() - 420.0).max(0.0) / 2.0);
                                    ui.add(egui::Spinner::new().size(24.0));
                                    ui.label(RichText::new(format!("Pull the {noun} out of {}:", card.letter)).size(24.0).strong());
                                });
                                ui.add_space(6.0);
                                match &next_label {
                                    Some(next) => {
                                        ui.label(RichText::new("then insert the next one for").size(17.0));
                                        ui.label(RichText::new(next).size(30.0).strong().color(color));
                                    }
                                    None => {
                                        ui.label(RichText::new("That was the last one. Remove it to finish.").size(17.0));
                                    }
                                }
                            }
                            _ => {}
                        }

                        // Secondary action, out of the way.
                        if matches!(step, Step::WaitInsert { .. } | Step::Ready { .. } | Step::Failed { .. }) {
                            ui.add_space(28.0);
                            if ui.button(RichText::new(format!("Skip {label}")).size(15.0)).clicked() {
                                actions.push(Action::Skip);
                            }
                        }
                    });
                }
            }
        });
    }

    // ------------------------------------------------------------ UI: settings

    /// Settings as a full page: scrollable sections, and a bar pinned to the bottom that shows
    /// unsaved changes with Save / Discard, so it's always reachable at any text size.
    fn settings_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let saved = self.cfg.clone();
        let checking = self.upd_rx.is_some();
        let upd_status = self.upd_status.clone();
        let mut check_now = false;
        let mut save = false;
        let mut discard = false;
        let mut close = false;
        let just_saved = self.settings_saved_at.is_some_and(|t| t.elapsed() < Duration::from_secs(4));
        let Some(draft) = self.settings.as_mut() else { return };
        let dirty = *draft != saved;

        // ---------------------------------------------------------------- pinned bar
        let bar_fill = if dirty { WARN_COLOR.gamma_multiply(0.18) } else { ui.visuals().panel_fill };
        egui::Panel::bottom("settings_bar").frame(egui::Frame::new().fill(bar_fill).inner_margin(egui::Margin::symmetric(16, 10))).show(ui, |ui| {
            ui.horizontal(|ui| {
                if dirty {
                    ui.label(RichText::new("● Unsaved changes").size(20.0).strong().color(WARN_COLOR));
                    ui.label(RichText::new("Press Save settings to keep them.").size(16.0));
                } else if just_saved {
                    ui.label(RichText::new("✔ Settings saved").size(20.0).strong().color(OK_COLOR));
                } else {
                    ui.label(RichText::new("No changes").size(16.0).weak());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if dirty {
                        let btn = egui::Button::new(RichText::new("Save settings").size(20.0).strong().color(Color32::WHITE))
                            .fill(OK_COLOR)
                            .corner_radius(8.0)
                            .min_size(egui::vec2(200.0, 48.0));
                        if ui.add(btn).clicked() {
                            save = true;
                        }
                        if ui.add(egui::Button::new(RichText::new("Discard changes").size(17.0)).min_size(egui::vec2(160.0, 48.0))).clicked() {
                            discard = true;
                        }
                    } else {
                        let btn = egui::Button::new(RichText::new("← Back").size(20.0).strong()).corner_radius(8.0).min_size(egui::vec2(160.0, 48.0));
                        if ui.add(btn).clicked() {
                            close = true;
                        }
                    }
                });
            });
            if let Some(m) = &self.settings_msg {
                ui.colored_label(BAD_COLOR, m);
            }
        });

        // ---------------------------------------------------------------- sections
        let section = |ui: &mut egui::Ui, title: &str, changed: bool, body: &mut dyn FnMut(&mut egui::Ui)| {
            egui::Frame::new()
                .stroke(egui::Stroke::new(if changed { 2.0 } else { 1.0 }, if changed { WARN_COLOR } else { ui.visuals().widgets.noninteractive.bg_stroke.color }))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).size(20.0).strong());
                        if changed {
                            ui.label(RichText::new("changed").strong().color(WARN_COLOR));
                        }
                    });
                    ui.add_space(6.0);
                    body(ui);
                });
            ui.add_space(12.0);
        };

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("Settings").size(28.0).strong());
                ui.add_space(10.0);

                section(ui, "Folders to search", draft.sources != saved.sources, &mut |ui| {
                    ui.label(RichText::new("Subfolders are included. Untick a folder to skip it without removing it.").weak());
                    let mut remove = None;
                    for (i, src) in draft.sources.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut src.enabled, "");
                            ui.add(egui::TextEdit::singleline(&mut src.path).desired_width((ui.available_width() - 260.0).max(240.0)));
                            if ui.button("Browse…").clicked()
                                && let Some(p) = rfd::FileDialog::new().set_directory(&src.path).pick_folder()
                            {
                                src.path = p.display().to_string();
                            }
                            if ui.button("Remove").clicked() {
                                remove = Some(i);
                            }
                            if !Path::new(src.path.trim()).is_dir() {
                                ui.colored_label(BAD_COLOR, "not found");
                            }
                        });
                    }
                    if let Some(i) = remove {
                        draft.sources.remove(i);
                    }
                    if ui.button("➕ Add folder…").clicked()
                        && let Some(p) = rfd::FileDialog::new().pick_folder()
                    {
                        draft.sources.push(SourceFolder { path: p.display().to_string(), enabled: true });
                    }
                });

                let drives_changed = draft.card_drive != saved.card_drive
                    || draft.excluded_drives != saved.excluded_drives
                    || draft.auto_load != saved.auto_load;
                section(ui, "SD cards and USB drives", drives_changed, &mut |ui| {
                    ui.label(
                        RichText::new("SD cards get .bin files and USB drives get .saf files. Only that type is removed; other files (and anything named \"setup\") are left alone.")
                            .weak(),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Default drive letter:");
                        ui.add(egui::TextEdit::singleline(&mut draft.card_drive).hint_text("e.g. D").desired_width(50.0));
                        ui.label(RichText::new("Highlighted when choosing the drive. Updated each time you pick one.").weak());
                    });
                    ui.horizontal(|ui| {
                        ui.label("Never use these drive letters:");
                        ui.add(egui::TextEdit::singleline(&mut draft.excluded_drives).hint_text("e.g. E F").desired_width(100.0));
                    });
                    ui.checkbox(&mut draft.auto_load, "Load automatically as soon as a card or drive is inserted (no button click)");
                });

                let after_changed = draft.move_to_used != saved.move_to_used || draft.used_folder_name != saved.used_folder_name;
                section(ui, "After loading", after_changed, &mut |ui| {
                    ui.checkbox(&mut draft.move_to_used, "Move each loaded source file into a \"Used\" folder next to it");
                    ui.add_enabled_ui(draft.move_to_used, |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Folder name if none exists yet:");
                            ui.add(egui::TextEdit::singleline(&mut draft.used_folder_name).desired_width(160.0));
                        });
                        ui.label(RichText::new("If a folder starting with \"Used\" already exists beside the file, it is used instead.").weak());
                    });
                });

                section(ui, "Text size", draft.zoom != saved.zoom, &mut |ui| {
                    ui.horizontal(|ui| {
                        if ui.add_enabled(draft.zoom > 0.85, egui::Button::new(RichText::new("A−").size(18.0)).min_size(egui::vec2(48.0, 36.0))).clicked() {
                            draft.zoom = ((draft.zoom - 0.1) * 10.0).round() / 10.0;
                        }
                        ui.label(RichText::new(format!("{:.0}%", draft.zoom * 100.0)).size(20.0).strong());
                        if ui.add_enabled(draft.zoom < 1.95, egui::Button::new(RichText::new("A+").size(18.0)).min_size(egui::vec2(48.0, 36.0))).clicked() {
                            draft.zoom = ((draft.zoom + 0.1) * 10.0).round() / 10.0;
                        }
                        ui.label(RichText::new("Changes show right away. Save to keep it.").weak());
                    });
                });

                section(ui, "Updates", false, &mut |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Version {}", update::CURRENT)).strong());
                        if ui.add_enabled(!checking, egui::Button::new("Check for updates now")).clicked() {
                            check_now = true;
                        }
                        if checking {
                            ui.spinner();
                        }
                        ui.label(RichText::new(upd_status.as_str()).weak());
                    });
                    ui.label(RichText::new(format!("New versions come from github.com/{}/releases and are checked automatically.", update::REPO)).weak());
                });

                section(ui, "Error log", draft.error_log_folder != saved.error_log_folder, &mut |ui| {
                    ui.label(
                        RichText::new(
                            "Failed loads, folders that can't be read, failed updates and crashes are written here, one file per computer per month. A copy is always kept on this computer too.",
                        )
                        .weak(),
                    );
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut draft.error_log_folder).desired_width((ui.available_width() - 330.0).max(240.0)));
                        if ui.button("Browse…").clicked()
                            && let Some(p) = rfd::FileDialog::new().pick_folder()
                        {
                            draft.error_log_folder = p.display().to_string();
                        }
                        if ui.button("Open error log").clicked() {
                            errorlog::open();
                        }
                    });
                    if draft.error_log_folder.trim().is_empty() {
                        ui.label(RichText::new("Empty: errors are only kept on this computer.").color(WARN_COLOR));
                    } else if !Path::new(draft.error_log_folder.trim()).is_dir() {
                        ui.label(RichText::new("Folder doesn't exist yet. It's created when you save (Google Drive must be running).").color(WARN_COLOR));
                    }
                    let mine = errorlog::shared_file(Path::new("x"));
                    ui.label(RichText::new(format!("This computer writes to: {}", mine.file_name().unwrap_or_default().to_string_lossy())).weak());
                });

                section(ui, "Files", false, &mut |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Settings and load_log.csv are kept in {}", crate::config::app_dir().display())).weak());
                        if ui.button("Open load log").clicked() {
                            transfer::open_log();
                        }
                    });
                });

                if ui.button("Restore default settings").on_hover_text("Fills in the defaults. Nothing is saved until you press Save settings.").clicked() {
                    let card_drive = draft.card_drive.clone();
                    *draft = Config { card_drive, ..Config::default() };
                }
                ui.add_space(20.0);
            });
        });

        // Preview the text size while editing; put it back if the change is discarded.
        let zoom = self.settings.as_ref().map(|d| d.zoom).unwrap_or(saved.zoom);
        if (ctx.zoom_factor() - zoom).abs() > 0.001 && !discard && !close {
            ctx.set_zoom_factor(zoom.clamp(0.7, 2.5));
        }

        if save {
            let draft = self.settings.clone().unwrap();
            let rescan = draft.sources != self.cfg.sources;
            self.cfg = draft;
            errorlog::set_folder(&self.cfg.error_log_folder);
            self.settings_msg = self.cfg.save().err().map(|e| format!("Could not save settings: {e}"));
            if self.settings_msg.is_none() {
                self.settings_msg = errorlog::ensure_folder().err().map(|e| format!("Error log folder: {e}"));
            }
            if self.settings_msg.is_none() {
                self.settings_saved_at = Some(Instant::now());
            }
            if rescan {
                self.start_scan(ctx);
            }
        } else if discard {
            self.settings = Some(self.cfg.clone());
            ctx.set_zoom_factor(self.cfg.zoom.clamp(0.7, 2.5));
        } else if close {
            self.settings = None;
            self.settings_saved_at = None;
            ctx.set_zoom_factor(self.cfg.zoom.clamp(0.7, 2.5));
        }
        if check_now {
            self.start_update_check(ctx);
        }
    }
}

fn start_load(run: &mut Run, exts: &[String], ctx: &egui::Context) {
    let Step::Ready { card, .. } = &run.step else { return };
    let card = card.clone();
    let src = run.items[run.current].file.path.clone();
    let root = PathBuf::from(card.root());
    let exts = exts.to_vec();
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let report = |p: Progress| {
            let _ = tx.send(p);
            ctx.request_repaint();
        };
        let result = transfer::load_card(&src, &root, &exts, &report);
        report(match result {
            Ok(r) => Progress::Done(r),
            Err(e) => Progress::Failed(e),
        });
    });
    run.confirm_cancel = false;
    run.step = Step::Working { card, rx, msg: "Starting…".into() };
}

fn advance(run: &mut Run) {
    match run.next_pending() {
        Some(i) => {
            run.current = i;
            run.step = Step::WaitInsert { note: None };
        }
        None => run.step = Step::Finished,
    }
}

/// First line of an error, shortened for the queue list.
fn short_error(e: &str) -> String {
    let first = e.lines().next().unwrap_or(e);
    if first.chars().count() > 90 { format!("{}…", first.chars().take(90).collect::<String>()) } else { first.to_string() }
}

/// "an SD card" / "a USB drive".
fn a_noun(noun: &str) -> String {
    let article = if noun.starts_with(['S', 'A', 'E', 'I', 'O', 'U']) { "an" } else { "a" };
    format!("{article} {noun}")
}

/// A large, full-colour primary button.
fn big_button(ui: &mut egui::Ui, text: &str, fill: Color32, width: f32) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(28.0).strong().color(Color32::WHITE))
            .fill(fill)
            .corner_radius(8.0)
            .min_size(egui::vec2(width, 72.0)),
    )
}

/// A coloured message box; the first line is the headline.
fn alert(ui: &mut egui::Ui, color: Color32, text: &str) {
    let mut lines = text.lines();
    egui::Frame::new()
        .fill(color.gamma_multiply(0.15))
        .stroke(egui::Stroke::new(2.0, color))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(20, 12))
        .show(ui, |ui| {
            ui.set_max_width(640.0);
            if let Some(first) = lines.next() {
                ui.label(RichText::new(first).size(22.0).strong().color(color));
            }
            for l in lines {
                ui.label(RichText::new(l).size(17.0));
            }
        });
}

/// "1 Insert → 2 Load → 3 Remove" with the current stage highlighted.
fn step_strip(ui: &mut egui::Ui, active: usize, noun: &str, color: Color32) {
    let steps = [format!("Insert {noun}"), "Load".to_string(), format!("Remove {noun}")];
    let width = 3.0 * 190.0;
    ui.horizontal(|ui| {
        ui.add_space((ui.available_width() - width).max(0.0) / 2.0);
        for (i, s) in steps.iter().enumerate() {
            let (fg, bg) = if i == active {
                (Color32::WHITE, color)
            } else if i < active {
                (OK_COLOR, Color32::TRANSPARENT)
            } else {
                (ui.visuals().weak_text_color(), Color32::TRANSPARENT)
            };
            let mark = if i < active { "✔".to_string() } else { (i + 1).to_string() };
            egui::Frame::new().fill(bg).corner_radius(16.0).inner_margin(egui::Margin::symmetric(14, 6)).show(ui, |ui| {
                ui.label(RichText::new(format!("{mark}  {s}")).size(16.0).strong().color(fg));
            });
            if i < 2 {
                ui.label(RichText::new("→").size(16.0).color(ui.visuals().weak_text_color()));
            }
        }
    });
}

impl eframe::App for LoaderApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_scan();
        self.tick(ctx);
        self.poll_update(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut actions = Vec::new();
        let running = self.run.is_some();

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::Image::new(egui::include_image!("../assets/logo.svg"))
                        .fit_to_exact_size(egui::vec2(73.0, 30.0)),
                );
                ui.label(RichText::new("Handwritten File Loader").size(20.0).strong());
                ui.separator();
                if self.scan_rx.is_some() {
                    ui.spinner();
                }
                ui.label(&self.scan_summary);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!running && self.settings.is_none(), egui::Button::new("⚙ Settings")).clicked() {
                        self.settings = Some(self.cfg.clone());
                        self.settings_saved_at = None;
                        self.settings_msg = None;
                    }
                    if ui.add_enabled(!running && self.scan_rx.is_none(), egui::Button::new("⟳ Rescan")).clicked() {
                        self.start_scan(&ctx);
                    }
                    if let Some(rel) = &self.upd_latest {
                        let btn = egui::Button::new(
                            RichText::new(format!("⬇ Update to {}", rel.version)).strong().color(Color32::WHITE),
                        )
                        .fill(OK_COLOR);
                        if ui.add(btn).on_hover_text("A new version is available. Click to see what's new.").clicked() {
                            self.upd_dialog = true;
                        }
                    }
                    ui.label(RichText::new(format!("v{}", update::CURRENT)).weak());
                });
            });
            for p in self.scan_problems.iter() {
                ui.colored_label(WARN_COLOR, p);
            }
            ui.add_space(4.0);
        });

        let run_drive = self.run.as_ref().and_then(|r| r.drive);
        egui::Panel::bottom("cards").show(ui, |ui| {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if let Some(l) = run_drive {
                    ui.label(RichText::new(format!("This batch uses drive {l}:")).strong());
                    ui.separator();
                }
                let shown: Vec<&Card> = self.cards.iter().filter(|c| run_drive.is_none_or(|l| c.letter == l)).collect();
                if shown.is_empty() {
                    ui.label(RichText::new("No SD card or USB drive inserted").weak());
                } else {
                    for c in shown {
                        ui.label(RichText::new(c.describe()).strong());
                    }
                }
            });
            ui.add_space(3.0);
        });

        if running {
            self.run_ui(ui, &mut actions);
        } else if self.settings.is_some() {
            self.settings_page(ui, &ctx);
        } else {
            egui::CentralPanel::default().show(ui, |ui| self.selection_ui(ui, &mut actions));
        }

        self.update_dialog(&ctx);

        for a in actions {
            self.apply(a, &ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> Item {
        let (series, number, description, kind, range, is_copy) = catalog::parse_name(name).unwrap();
        let file = BinFile {
            path: name.into(),
            file_name: name.into(),
            series,
            number,
            description,
            kind,
            media: Media::SdCard,
            range,
            size: 1,
            in_used_folder: false,
            is_copy,
            named: false,
        };
        Item { file, status: Status::Pending, note: None, pos: 0, of: 0 }
    }

    fn run(names: &[&str]) -> Run {
        let mut items: Vec<Item> = names.iter().map(|n| item(n)).collect();
        number_items(&mut items);
        Run {
            media: Media::SdCard,
            kind: Kind::Letters,
            items,
            current: 0,
            step: Step::WaitInsert { note: None },
            drive: Some('D'),
            confirm_cancel: false,
            last_done: None,
        }
    }

    #[test]
    fn labels_count_within_each_number() {
        let r = run(&[
            "Bulk Nurture 2350 Short Letters-1-150.bin",
            "Bulk Nurture 2350 Short Letters-151-300.bin",
            "Bulk Nurture 2363 Top Letters-1-165.bin",
            "Bulk Nurture 2350 Short Letters-301-450.bin",
        ]);
        let labels: Vec<String> = r.items.iter().map(Item::label).collect();
        assert_eq!(labels, ["2350 - 1 of 3", "2350 - 2 of 3", "2363 - 1 of 1", "2350 - 3 of 3"]);
    }

    #[test]
    fn failed_files_wait_for_an_explicit_retry() {
        let mut r = run(&["Nurture 1 Top Letters-1-250.bin", "Nurture 1 Top Letters-251-500.bin", "Nurture 1 Top Letters-501-750.bin"]);
        r.items[0].status = Status::Failed("Copy to card failed".into());
        r.items[1].status = Status::Done { card: "D:".into() };
        r.items[2].status = Status::Skipped;
        r.current = 1;
        assert_eq!(r.next_pending(), None, "failed/skipped files are not picked up again by themselves");
        assert_eq!(r.problems(), vec![0, 2]);

        r.retry(2);
        assert_eq!(r.current, 2);
        assert!(matches!(r.items[2].status, Status::Pending));
        assert!(matches!(r.step, Step::WaitInsert { .. }));

        r.step = Step::Working { card: dummy_card(), rx: mpsc::channel().1, msg: String::new() };
        r.retry(0);
        assert_eq!(r.current, 2, "never jump away from a card that is being written");
    }

    fn dummy_card() -> Card {
        Card { letter: 'D', label: String::new(), file_system: "FAT32".into(), serial: 1, total_bytes: 1, free_bytes: 1 }
    }
}
