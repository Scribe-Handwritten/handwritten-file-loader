//! The window: pick files, then load them card by card.

use crate::catalog::{self, BinFile, Kind, Media, SearchOutcome};
use crate::config::{Config, SourceFolder};
use crate::drives::{self, Card};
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
const EJECTED: &str = "Card ejected.";
const WARN_COLOR: Color32 = Color32::from_rgb(200, 140, 0);
const MEDIA_COLOR: Color32 = Color32::from_rgb(90, 70, 160);

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn kind_color(k: Kind) -> Color32 {
    match k {
        Kind::Letters => LETTERS_COLOR,
        Kind::Envelopes => ENVELOPES_COLOR,
        Kind::Other => Color32::GRAY,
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
}

enum Step {
    /// First screen of a batch: the operator picks which drive the cards go in.
    ChooseDrive,
    WaitInsert { note: Option<String> },
    /// `conflicts`: files on the card whose names are in the queue (name, queue index).
    Ready { card: Card, clear: Vec<String>, keep: Vec<String>, conflicts: Vec<(String, usize)> },
    Working { card: Card, rx: Receiver<Progress>, msg: String },
    /// `written`: the file we just put on the card (None if the card was skipped).
    WaitRemove { card: Card, written: Option<PathBuf>, eject_msg: Option<String> },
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
}

impl Run {
    fn next_pending(&self) -> Option<usize> {
        (self.current + 1..self.items.len())
            .chain(0..=self.current)
            .find(|&i| matches!(self.items[i].status, Status::Pending | Status::Failed(_)))
    }
    fn count_done(&self) -> usize {
        self.items.iter().filter(|i| matches!(i.status, Status::Done { .. })).count()
    }
}

enum Action {
    StartRun,
    LoadNow,
    Retry,
    Skip,
    CancelRun,
    CloseRun,
    Eject,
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

    scan_rx: Option<(Receiver<catalog::ScanResult>, Instant)>,
    files: Vec<BinFile>,
    scan_summary: String,
    scan_problems: Vec<String>,
    series_counts: BTreeMap<String, usize>,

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
        egui_extras::install_image_loaders(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(cfg.zoom.clamp(0.7, 2.5));
        let mut app = Self {
            cfg,
            settings: None,
            settings_msg: None,
            scan_rx: None,
            files: vec![],
            scan_summary: String::new(),
            scan_problems: vec![],
            series_counts: BTreeMap::new(),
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

        // Series list only counts files that fit the current SD/USB + letters/envelopes choice.
        self.series_counts.clear();
        for f in self.files.iter().filter(|f| {
            f.media == self.cfg.media
                && f.kind == self.kind
                && (self.cfg.include_used || !f.in_used_folder)
                && (self.cfg.include_copies || !f.is_copy)
        }) {
            *self.series_counts.entry(f.series.clone()).or_default() += 1;
        }
        if let Some(s) = &self.series
            && !self.series_counts.contains_key(s)
            && self.scan_rx.is_none()
        {
            self.series = None;
        }
        match catalog::parse_numbers(&self.numbers_input) {
            Ok(nums) => {
                self.search = catalog::search(
                    &self.files,
                    &nums,
                    self.cfg.media,
                    self.kind,
                    self.series.as_deref(),
                    self.cfg.include_used,
                    self.cfg.include_copies,
                );
            }
            Err(e) => {
                self.search = SearchOutcome::default();
                self.search_error = Some(e);
            }
        }
        self.selected = vec![true; self.search.matches.len()];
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
        let auto_eject = self.cfg.auto_eject;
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
                                start_load(run, &exts, auto_eject, ctx);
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
                                    Err(e) => format!("Could not move source to Used folder: {e}"),
                                });
                            }
                            let eject_msg = if report.ejected {
                                Some(report.eject_error.clone().unwrap_or_else(|| EJECTED.into()))
                            } else {
                                None
                            };
                            run.step = Step::WaitRemove { card, written: Some(report.written.clone()), eject_msg };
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
                    advance(run);
                }
            }
            Step::Failed { .. } | Step::Finished => {}
        }
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::StartRun => {
                let items: Vec<Item> = self
                    .search
                    .matches
                    .iter()
                    .zip(&self.selected)
                    .filter(|(_, s)| **s)
                    .map(|(f, _)| Item { file: f.clone(), status: Status::Pending, note: None })
                    .collect();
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
                });
            }
            Action::LoadNow => {
                let auto_eject = self.cfg.auto_eject;
                if let Some(run) = self.run.as_mut() {
                    let exts = vec![run.media.ext().to_string()];
                    start_load(run, &exts, auto_eject, ctx);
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
                    run.items[run.current].status = Status::Skipped;
                    let card = match &run.step {
                        Step::Ready { card, .. } | Step::Failed { card: Some(card), .. } => Some(card.clone()),
                        _ => None,
                    };
                    match card {
                        Some(card) => run.step = Step::WaitRemove { card, written: None, eject_msg: None },
                        None => advance(run),
                    }
                }
            }
            Action::UseDrive(letter) => {
                if let Some(run) = self.run.as_mut() {
                    run.drive = Some(letter);
                    run.step = Step::WaitInsert { note: None };
                }
                self.cfg.card_drive = letter.to_string();
                let _ = self.cfg.save();
            }
            Action::Eject => {
                if let Some(run) = self.run.as_mut()
                    && let Step::WaitRemove { card, eject_msg, .. } = &mut run.step
                {
                    *eject_msg = Some(match transfer::eject_card(card.letter) {
                        Ok(()) => EJECTED.into(),
                        Err(e) => e,
                    });
                }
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
            for k in [Kind::Letters, Kind::Envelopes] {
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
                if ui.add(btn).clicked() {
                    self.kind = k;
                }
            }
        });

        ui.add_space(8.0);
        egui::Grid::new("inputs").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label(RichText::new("3. Series").strong().size(16.0));
            let current = self.series.clone().unwrap_or_else(|| "All series".into());
            egui::ComboBox::from_id_salt("series").selected_text(current).width(260.0).show_ui(ui, |ui| {
                let total: usize = self.series_counts.values().sum();
                ui.selectable_value(&mut self.series, None, format!("All series  ({total} files)"));
                for (s, n) in &self.series_counts {
                    ui.selectable_value(&mut self.series, Some(s.clone()), format!("{s}  ({n} files)"));
                }
                if self.series_counts.is_empty() {
                    ui.label(RichText::new(format!("No {} .{} files found", self.kind.label().to_lowercase(), self.cfg.media.ext())).weak());
                }
            });
            ui.end_row();

            ui.label(RichText::new("4. File numbers").strong().size(16.0));
            ui.add(
                egui::TextEdit::singleline(&mut self.numbers_input)
                    .hint_text("e.g. 2345, 2347")
                    .desired_width(260.0)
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
            ui.label("Type one or more file numbers above to see the matching chip files.");
            return;
        }
        if self.scan_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Still scanning folders…");
            });
        }

        let blocking = !self.search.ambiguous.is_empty();
        for (n, series) in &self.search.ambiguous {
            ui.colored_label(
                BAD_COLOR,
                format!("⚠ {n} exists in more than one series ({}). Pick the series above.", series.join(", ")),
            );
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
                    let num = RichText::new(f.number.to_string()).strong();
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
        let unit_c = cap(unit);

        egui::Panel::left("queue").resizable(true).min_size(260.0).show(ui, |ui| {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Batch: {} {} → {}s", n, run.kind.label().to_uppercase(), noun.to_uppercase()))
                    .strong()
                    .color(color),
            );
            ui.label(format!("{} of {n} done", run.count_done()));
            ui.separator();
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (i, item) in run.items.iter().enumerate() {
                    let (icon, c) = match &item.status {
                        Status::Pending => ("○", ui.visuals().text_color()),
                        Status::Done { .. } => ("✔", OK_COLOR),
                        Status::Failed(_) => ("✖", BAD_COLOR),
                        Status::Skipped => ("⤼", Color32::GRAY),
                    };
                    let mut text = RichText::new(format!("{icon} {unit_c} {}: {}", i + 1, item.file.file_name)).color(c);
                    if i == run.current && !matches!(run.step, Step::Finished) {
                        text = text.strong().background_color(color.gamma_multiply(0.25));
                    }
                    let r = ui.label(text);
                    match &item.status {
                        Status::Done { card } => {
                            r.on_hover_text(format!("Loaded onto {card}"));
                        }
                        Status::Failed(e) => {
                            r.on_hover_text(e);
                        }
                        _ => {}
                    }
                    if let Some(note) = &item.note {
                        ui.label(RichText::new(format!("    {note}")).small().weak());
                    }
                }
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            // Banner so letters and envelopes can't be confused.
            egui::Frame::new().fill(color).inner_margin(10.0).corner_radius(6.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("LOADING {} ONTO {}S", run.kind.label().to_uppercase(), noun.to_uppercase()))
                            .size(26.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let busy = matches!(run.step, Step::Working { .. });
                        if matches!(run.step, Step::Finished) {
                            return;
                        }
                        if run.confirm_cancel {
                            if ui.button("No, keep going").clicked() {
                                run.confirm_cancel = false;
                            }
                            if ui.add_enabled(!busy, egui::Button::new("Yes, stop batch")).clicked() {
                                actions.push(Action::CancelRun);
                            }
                        } else if ui.add_enabled(!busy, egui::Button::new("Stop batch")).clicked() {
                            run.confirm_cancel = true;
                        }
                    });
                });
            });
            ui.add_space(14.0);

            let item = &run.items[run.current];
            let card_no = run.current + 1;
            let big = |s: String| RichText::new(s).size(28.0).strong();

            match &run.step {
                Step::ChooseDrive => {
                    ui.label(big(format!("Which drive is the {noun} in?")));
                    ui.label(
                        RichText::new(format!(
                            "Insert the first {noun}, then click its drive. Every {unit} in this batch will use that drive letter."
                        ))
                        .size(16.0),
                    );
                    ui.add_space(12.0);
                    if all_cards.is_empty() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(format!("Waiting for a {noun}…")).size(18.0));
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
                Step::WaitInsert { note } => {
                    ui.label(big(format!("{unit_c} {card_no} of {n}: insert a {noun}")));
                    ui.add_space(6.0);
                    file_box(ui, &item.file, color);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Waiting for a {noun}…"));
                    });
                    if let Some(note) = note {
                        ui.colored_label(BAD_COLOR, RichText::new(note).size(18.0));
                    }
                    ui.add_space(20.0);
                    if ui.button("Skip this file").clicked() {
                        actions.push(Action::Skip);
                    }
                }
                Step::Ready { card, clear, keep, conflicts } => {
                    ui.label(big(format!("{unit_c} {card_no} of {n}: {noun} detected")));
                    ui.label(RichText::new(card.describe()).size(16.0));
                    ui.add_space(6.0);
                    file_box(ui, &item.file, color);
                    ui.add_space(8.0);
                    if clear.is_empty() {
                        ui.label(format!("Nothing to remove — the {unit} has no old .{} files.", run.media.ext()));
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "Will DELETE from the {unit} after the new file is copied and verified ({}):",
                                clear.len()
                            ))
                            .strong(),
                        );
                        for c in clear.iter().take(12) {
                            ui.label(format!("   • {c}"));
                        }
                        if clear.len() > 12 {
                            ui.label(format!("   … and {} more", clear.len() - 12));
                        }
                    }
                    if !keep.is_empty() {
                        ui.label(RichText::new(format!("Will keep: {}", keep.join(", "))).weak());
                    }
                    ui.add_space(12.0);
                    if !conflicts.is_empty() {
                        egui::Frame::new().fill(BAD_COLOR).inner_margin(12.0).corner_radius(6.0).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!("✖ WRONG {} – it already has a file from this batch:", unit.to_uppercase()))
                                    .size(20.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            for (name, idx) in conflicts {
                                let state = match run.items[*idx].status {
                                    Status::Done { .. } => "already loaded",
                                    _ => "still to load",
                                };
                                ui.label(
                                    RichText::new(format!("   • {name}  ({unit} {}, {state})", idx + 1))
                                        .size(17.0)
                                        .color(Color32::WHITE),
                                );
                            }
                            ui.label(
                                RichText::new(format!("Remove this {unit} and insert a different one."))
                                    .size(18.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                        });
                    } else {
                        let btn = egui::Button::new(
                            RichText::new(format!("Load {unit} {card_no}")).size(24.0).strong().color(Color32::WHITE),
                        )
                        .fill(OK_COLOR)
                        .min_size(egui::vec2(300.0, 56.0));
                        if ui.add(btn).clicked() {
                            actions.push(Action::LoadNow);
                        }
                    }
                    ui.add_space(16.0);
                    if ui.button("Skip this file").clicked() {
                        actions.push(Action::Skip);
                    }
                }
                Step::Working { msg, .. } => {
                    ui.label(big(format!("{unit_c} {card_no} of {n}: loading…")));
                    ui.label(RichText::new(format!("Do not remove the {noun}.")).size(18.0).color(BAD_COLOR).strong());
                    ui.add_space(6.0);
                    file_box(ui, &item.file, color);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(msg);
                    });
                }
                Step::WaitRemove { card, eject_msg, .. } => {
                    let done = matches!(item.status, Status::Done { .. });
                    if done {
                        ui.label(big(format!("✔ {unit_c} {card_no} of {n} loaded and verified")).color(OK_COLOR));
                        ui.add_space(6.0);
                        file_box(ui, &item.file, color);
                        ui.add_space(8.0);
                        ui.label(RichText::new(format!("Label this {unit}:")).strong());
                        ui.label(RichText::new(item.file.card_label()).size(22.0).monospace());
                    } else {
                        ui.label(big(format!("{unit_c} {card_no} of {n} skipped")));
                    }
                    ui.add_space(10.0);
                    let ejected = eject_msg.as_deref() == Some(EJECTED);
                    match eject_msg {
                        Some(_) if ejected => {
                            ui.label(RichText::new(format!("⏏ {} ejected – safe to remove.", cap(noun))).size(18.0).color(OK_COLOR));
                        }
                        Some(m) => {
                            ui.colored_label(BAD_COLOR, RichText::new(m).size(16.0));
                        }
                        None => {}
                    }
                    if !ejected && ui.button(RichText::new(format!("⏏ Eject {unit}")).size(18.0)).clicked() {
                        actions.push(Action::Eject);
                    }
                    ui.add_space(10.0);
                    let next = match run.next_pending() {
                        Some(i) => format!(", then insert a new {noun} for: {}", run.items[i].file.file_name),
                        None => " to finish".into(),
                    };
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(format!("Remove the {noun} from {}:{next}", card.letter)).size(20.0).strong());
                    });
                }
                Step::Failed { err, .. } => {
                    ui.label(big(format!("✖ {unit_c} {card_no} of {n} FAILED")).color(BAD_COLOR));
                    ui.add_space(6.0);
                    file_box(ui, &item.file, color);
                    ui.add_space(8.0);
                    ui.colored_label(BAD_COLOR, RichText::new(err).size(16.0));
                    ui.label(format!("Retry with this {unit} or another one. The old file is only removed after a verified copy."));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(RichText::new("Retry").size(20.0)).min_size(egui::vec2(140.0, 44.0))).clicked() {
                            actions.push(Action::Retry);
                        }
                        if ui.add(egui::Button::new(RichText::new("Skip this file").size(20.0)).min_size(egui::vec2(180.0, 44.0))).clicked() {
                            actions.push(Action::Skip);
                        }
                    });
                }
                Step::Finished => {
                    let done = run.count_done();
                    let all = done == n;
                    ui.label(
                        big(format!("Batch finished: {done} of {n} {unit}s loaded"))
                            .color(if all { OK_COLOR } else { WARN_COLOR }),
                    );
                    ui.add_space(8.0);
                    for (i, it) in run.items.iter().enumerate() {
                        let (txt, c) = match &it.status {
                            Status::Done { .. } => ("loaded", OK_COLOR),
                            Status::Skipped => ("SKIPPED", WARN_COLOR),
                            Status::Failed(_) => ("FAILED", BAD_COLOR),
                            Status::Pending => ("not loaded", WARN_COLOR),
                        };
                        ui.horizontal(|ui| {
                            ui.label(format!("{unit_c} {}:", i + 1));
                            ui.label(&it.file.file_name);
                            ui.colored_label(c, txt);
                        });
                    }
                    ui.add_space(14.0);
                    if ui
                        .add(egui::Button::new(RichText::new("Start a new batch").size(20.0)).min_size(egui::vec2(240.0, 46.0)))
                        .clicked()
                    {
                        actions.push(Action::CloseRun);
                    }
                }
            }
        });
    }

    // ------------------------------------------------------------ UI: settings

    fn settings_ui(&mut self, ctx: &egui::Context) {
        let checking = self.upd_rx.is_some();
        let upd_status = self.upd_status.clone();
        let mut check_now = false;
        let Some(draft) = self.settings.as_mut() else { return };
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .default_width(720.0)
            .show(ctx, |ui| {
                ui.label(RichText::new("Folders to search for .bin and .saf files (subfolders included)").strong());
                let mut remove = None;
                for (i, src) in draft.sources.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut src.enabled, "");
                        ui.add(egui::TextEdit::singleline(&mut src.path).desired_width(480.0));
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

                ui.separator();
                ui.label(RichText::new("SD cards and USB drives").strong());
                ui.label(
                    RichText::new("SD cards get .bin files and USB drives get .saf files. Only that type is removed; other files (and anything named \"setup\") are left alone.")
                        .weak()
                        .small(),
                );
                ui.horizontal(|ui| {
                    ui.label("Default drive letter:");
                    ui.add(egui::TextEdit::singleline(&mut draft.card_drive).hint_text("e.g. D").desired_width(50.0));
                    ui.label(RichText::new("Highlighted when choosing the drive at the start of a batch. Updated each time you pick one.").weak().small());
                });
                ui.horizontal(|ui| {
                    ui.label("Never use these drive letters:");
                    ui.add(egui::TextEdit::singleline(&mut draft.excluded_drives).hint_text("e.g. E F").desired_width(100.0));
                });
                ui.checkbox(&mut draft.auto_load, "Load automatically as soon as a card or drive is inserted (no button click)");
                ui.checkbox(&mut draft.auto_eject, "Eject the card or drive after it is loaded");

                ui.separator();
                ui.label(RichText::new("After loading").strong());
                ui.checkbox(&mut draft.move_to_used, "Move each loaded source file into a \"Used\" folder next to it");
                ui.add_enabled_ui(draft.move_to_used, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Folder name if none exists yet:");
                        ui.add(egui::TextEdit::singleline(&mut draft.used_folder_name).desired_width(160.0));
                    });
                    ui.label(RichText::new("If a folder starting with \"Used\" already exists beside the file it is used instead.").weak().small());
                });

                ui.separator();
                ui.label(RichText::new("Updates").strong());
                ui.horizontal(|ui| {
                    ui.label(format!("Version {}", update::CURRENT));
                    if ui.add_enabled(!checking, egui::Button::new("Check for updates now")).clicked() {
                        check_now = true;
                    }
                    if checking {
                        ui.spinner();
                    }
                    ui.label(RichText::new(upd_status.as_str()).weak());
                });
                ui.label(
                    RichText::new(format!("New versions come from github.com/{}/releases and are checked automatically.", update::REPO))
                        .weak()
                        .small(),
                );

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Text size:");
                    ui.add(egui::Slider::new(&mut draft.zoom, 0.8..=2.0).step_by(0.1));
                });
                ui.label(
                    RichText::new(format!("Settings and load_log.csv are kept in {}", crate::config::app_dir().display()))
                        .weak()
                        .small(),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Save").strong()).clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                    if ui.button("Restore defaults").clicked() {
                        *draft = Config::default();
                    }
                });
            });

        if save {
            let draft = self.settings.take().unwrap();
            let rescan = draft.sources != self.cfg.sources;
            ctx.set_zoom_factor(draft.zoom.clamp(0.7, 2.5));
            self.cfg = draft;
            self.settings_msg = self.cfg.save().err().map(|e| format!("Could not save settings: {e}"));
            if rescan {
                self.start_scan(ctx);
            }
        } else if cancel || !open {
            self.settings = None;
        }
        if check_now {
            self.start_update_check(ctx);
        }
    }
}

fn start_load(run: &mut Run, exts: &[String], auto_eject: bool, ctx: &egui::Context) {
    let Step::Ready { card, .. } = &run.step else { return };
    let card = card.clone();
    let src = run.items[run.current].file.path.clone();
    let root = PathBuf::from(card.root());
    let letter = card.letter;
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
            Ok(mut r) => {
                if auto_eject {
                    report(Progress::Step("Ejecting…".into()));
                    r.ejected = true;
                    r.eject_error = transfer::eject_card(letter).err();
                }
                Progress::Done(r)
            }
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

fn file_box(ui: &mut egui::Ui, f: &BinFile, color: Color32) {
    egui::Frame::new()
        .stroke(egui::Stroke::new(2.0, color))
        .inner_margin(10.0)
        .corner_radius(6.0)
        .show(ui, |ui| {
            ui.label(RichText::new(&f.file_name).size(20.0).strong());
            ui.label(
                RichText::new(format!(
                    "{} {} · {} · records {} · {}",
                    f.series,
                    f.number,
                    f.description,
                    f.range_label(),
                    kb(f.size)
                ))
                .weak(),
            );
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
            for p in self.scan_problems.iter().chain(self.settings_msg.iter()) {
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
        } else {
            egui::CentralPanel::default().show(ui, |ui| self.selection_ui(ui, &mut actions));
        }

        self.settings_ui(&ctx);
        self.update_dialog(&ctx);

        for a in actions {
            self.apply(a, &ctx);
        }
    }
}
