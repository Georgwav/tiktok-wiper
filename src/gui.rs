//! The window. Everything here is presentation: the work happens in `worker`.

use crate::browser::{self, BrowserInfo};
use crate::model::{ActionKind, Item, WhoAmI};
use crate::paths::{self, Paths};
use crate::runner::{Control, Outcome, RunEvent};
use crate::selection::{self, Order, Range, Selection};
use crate::stats::{Snapshot, fmt_eta};
use crate::store::Store;
use crate::worker::{self, Candidate, Cmd, Ev, Handle, RunRequest};
use eframe::egui::{self, Color32, RichText};
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeKind {
    All,
    SkipLatest,
    OlderThan,
    FirstN,
}

pub struct App {
    paths: Paths,
    store: Arc<Mutex<Store>>,
    h: Handle,

    browsers: Vec<BrowserInfo>,
    browser_idx: usize,
    connected: bool,
    who: Option<WhoAmI>,
    busy: Option<String>,
    logs: VecDeque<String>,

    learning: Option<ActionKind>,
    candidates: Option<(ActionKind, Vec<Candidate>)>,
    cand_idx: usize,
    cand_id: String,

    collect_progress: usize,
    backup: Option<(PathBuf, PathBuf)>,

    order: Order,
    range_kind: RangeKind,
    range_n: usize,
    date_text: String,
    exclude_text: String,
    concurrency: usize,
    delay_ms: u64,
    dry_run: bool,

    confirm: Option<RunRequest>,
    running: bool,
    run_dry: bool,
    paused: bool,
    captcha: bool,
    snapshot: Snapshot,
    recent: VecDeque<(bool, String)>,
    verify: Option<(Vec<Item>, usize)>,
}

const GREEN: Color32 = Color32::from_rgb(40, 160, 80);
const RED: Color32 = Color32::from_rgb(210, 60, 60);
const AMBER: Color32 = Color32::from_rgb(220, 150, 30);

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let paths = Paths::resolve();
        let store = Arc::new(Mutex::new(Store::open(paths.state()).unwrap_or_else(|e| {
            eprintln!("could not open state: {e:#}");
            Store::open(std::env::temp_dir().join("tiktok-wiper-state.json")).expect("temp state")
        })));
        let ctx = cc.egui_ctx.clone();
        let h = worker::spawn(
            paths.clone(),
            store.clone(),
            Arc::new(move || ctx.request_repaint()),
        );

        let s = store.lock().unwrap().data.settings.clone();
        let browsers = browser::detect();
        let browser_idx = s
            .browser_name
            .as_ref()
            .and_then(|n| browsers.iter().position(|b| &b.name == n))
            .unwrap_or(0);
        let (range_kind, range_n, date_text) = match s.selection.range {
            Range::All => (RangeKind::All, 100, String::new()),
            Range::SkipLatest(n) => (RangeKind::SkipLatest, n, String::new()),
            Range::FirstN(n) => (RangeKind::FirstN, n, String::new()),
            Range::OlderThan(t) => (
                RangeKind::OlderThan,
                100,
                chrono::DateTime::from_timestamp(t, 0)
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_default(),
            ),
        };
        let exclude_text = s
            .selection
            .exclude
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");

        Self {
            paths,
            store,
            h,
            browsers,
            browser_idx,
            connected: false,
            who: None,
            busy: None,
            logs: VecDeque::new(),
            learning: None,
            candidates: None,
            cand_idx: 0,
            cand_id: String::new(),
            collect_progress: 0,
            backup: None,
            order: s.selection.order,
            range_kind,
            range_n,
            date_text,
            exclude_text,
            concurrency: s.concurrency,
            delay_ms: s.delay_ms,
            dry_run: true, // always start in dry-run mode
            confirm: None,
            running: false,
            run_dry: true,
            paused: false,
            captcha: false,
            snapshot: Snapshot::default(),
            recent: VecDeque::new(),
            verify: None,
        }
    }

    fn send(&self, c: Cmd) {
        let _ = self.h.cmd.send(c);
    }

    fn log(&mut self, s: String) {
        self.logs.push_back(format!(
            "{}  {}",
            chrono::Local::now().format("%H:%M:%S"),
            s
        ));
        while self.logs.len() > 3000 {
            self.logs.pop_front();
        }
    }

    fn drain(&mut self) {
        while let Ok(ev) = self.h.ev.try_recv() {
            match ev {
                Ev::Log(s) => self.log(s),
                Ev::Busy(b) => self.busy = b,
                Ev::Connected(c) => self.connected = c,
                Ev::Login(w) => self.who = Some(w),
                Ev::LearnStarted(a) => {
                    self.learning = Some(a);
                    self.candidates = None;
                }
                Ev::LearnCandidates(a, c) => {
                    self.learning = None;
                    self.cand_idx = 0;
                    self.cand_id = c
                        .first()
                        .and_then(|c| c.ids.first().cloned())
                        .unwrap_or_default();
                    self.candidates = Some((a, c));
                }
                Ev::TemplateSaved(_) => self.candidates = None,
                Ev::CollectProgress(n) => self.collect_progress = n,
                Ev::Collected(_) => {}
                Ev::Backup(j, c) => self.backup = Some((j, c)),
                Ev::RunStarted { total, dry_run } => {
                    self.running = true;
                    self.run_dry = dry_run;
                    self.paused = false;
                    self.captcha = false;
                    self.recent.clear();
                    self.verify = None;
                    self.snapshot = Snapshot {
                        total,
                        ..Default::default()
                    };
                }
                Ev::Run(e) => match e {
                    RunEvent::Log(s) => self.log(s),
                    RunEvent::Item {
                        item,
                        outcome,
                        dry_run,
                    } => {
                        let (ok, what) = match &outcome {
                            Outcome::Ok if dry_run => (true, "would remove".to_string()),
                            Outcome::Ok => (true, "removed".to_string()),
                            Outcome::Failed(w) => (false, format!("FAILED: {w}")),
                            Outcome::RateLimited(w) => (false, format!("slowed down: {w}")),
                            Outcome::Captcha => (false, "captcha".to_string()),
                        };
                        let line = format!(
                            "{what} — @{} — {} — {}",
                            item.author,
                            truncate(&item.description, 60),
                            item.url
                        );
                        if dry_run || !ok {
                            self.log(line.clone());
                        }
                        self.recent.push_front((ok, line));
                        self.recent.truncate(300);
                    }
                    RunEvent::Progress(s) => self.snapshot = s,
                    RunEvent::CaptchaPaused => {
                        self.captcha = true;
                        self.paused = true;
                        let _ = self.h.ctrl.send(Control::Pause);
                    }
                    RunEvent::Finished(_) => {
                        self.running = false;
                        self.paused = false;
                        self.captcha = false;
                    }
                },
                Ev::Verified {
                    still_there,
                    list_size,
                } => self.verify = Some((still_there, list_size)),
            }
        }
    }

    fn selection(&self) -> Result<Selection, String> {
        let range = match self.range_kind {
            RangeKind::All => Range::All,
            RangeKind::SkipLatest => Range::SkipLatest(self.range_n),
            RangeKind::FirstN => Range::FirstN(self.range_n),
            RangeKind::OlderThan => {
                let d = chrono::NaiveDate::parse_from_str(self.date_text.trim(), "%Y-%m-%d")
                    .map_err(|_| "type the date as YYYY-MM-DD".to_string())?;
                Range::OlderThan(d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp())
            }
        };
        Ok(Selection {
            order: self.order,
            range,
            exclude: selection::parse_id_list(&self.exclude_text),
        })
    }

    fn save_settings(&self) {
        let mut s = self.store.lock().unwrap();
        s.data.settings.browser_name = self.browsers.get(self.browser_idx).map(|b| b.name.clone());
        s.data.settings.concurrency = self.concurrency;
        s.data.settings.delay_ms = self.delay_ms;
        if let Ok(sel) = self.selection() {
            s.data.settings.selection = sel;
        }
        let _ = s.save();
    }

    // ------------------------------------------------------------------ steps

    fn step_browser(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.browsers.is_empty() {
                ui.colored_label(RED, "No Chromium-based browser found (Chrome, Brave, Edge, Chromium, Arc, Vivaldi).");
            } else {
                egui::ComboBox::from_id_salt("browser")
                    .selected_text(self.browsers[self.browser_idx.min(self.browsers.len() - 1)].name.clone())
                    .show_ui(ui, |ui| {
                        for (i, b) in self.browsers.iter().enumerate() {
                            ui.selectable_value(&mut self.browser_idx, i, &b.name).on_hover_text(b.path.display().to_string());
                        }
                    });
                if ui.button("Launch").on_hover_text("Opens the browser with its own TikTok Wiper profile").clicked() {
                    self.save_settings();
                    let b = self.browsers[self.browser_idx.min(self.browsers.len() - 1)].clone();
                    self.send(Cmd::Launch(b));
                }
            }
            if ui.button("Rescan").clicked() {
                self.browsers = browser::detect();
                self.browser_idx = 0;
            }
            if ui.button("Reconnect").on_hover_text("Attach to the browser if it is already open").clicked() {
                let engine = self
                    .browsers
                    .get(self.browser_idx)
                    .map(|b| b.engine)
                    .unwrap_or(browser::Engine::Chromium);
                self.send(Cmd::Connect(engine, Default::default()));
            }
            status_dot(ui, self.connected, if self.connected { "connected" } else { "not connected" });
        });
        ui.small("Uses a separate browser profile just for this app. Your normal browser profile and passwords are never touched.");
    }

    fn step_login(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.connected, egui::Button::new("Check login"))
                .clicked()
            {
                self.send(Cmd::CheckLogin);
            }
            match &self.who {
                Some(w) if w.logged_in => {
                    status_dot(
                        ui,
                        true,
                        &format!("logged in as @{}", w.unique_id.clone().unwrap_or_default()),
                    );
                }
                Some(_) => status_dot(
                    ui,
                    false,
                    "not logged in — log in inside the browser window, then press Check login",
                ),
                None => {
                    ui.label("–");
                }
            }
        });
    }

    fn teach_row(&mut self, ui: &mut egui::Ui, a: ActionKind, enabled: bool) {
        let learned = self
            .store
            .lock()
            .unwrap()
            .data
            .templates
            .get(&a)
            .map(|t| t.learned_at);
        ui.horizontal(|ui| {
            let text = if learned.is_some() {
                format!("Re-teach \"{}\"", a.label())
            } else {
                format!("Teach \"{}\"", a.label())
            };
            if ui
                .add_enabled(enabled && self.learning.is_none(), egui::Button::new(text))
                .clicked()
            {
                self.send(Cmd::StartLearn(a));
            }
            match learned {
                Some(t) => status_dot(
                    ui,
                    true,
                    &format!(
                        "learned {}",
                        t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
                    ),
                ),
                None => status_dot(ui, false, "not learned yet"),
            }
        });
        if self.learning == Some(a) {
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .show(ui, |ui| {
                    ui.label(RichText::new(a.teach_instructions()).strong());
                    ui.horizontal(|ui| {
                        if ui.button("I did it").clicked() {
                            self.send(Cmd::FinishLearn(a));
                        }
                        if ui.button("Cancel").clicked() {
                            self.learning = None;
                            self.send(Cmd::CancelLearn);
                        }
                    });
                });
        }
        let mut save: Option<Cmd> = None;
        let mut cancel = false;
        if let Some((ca, cands)) = &self.candidates
            && *ca == a
        {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                    if cands.is_empty() {
                        ui.colored_label(AMBER, "Nothing matching was captured. Press Teach again and make sure you use the tab the app opened.");
                        if ui.button("OK").clicked() {
                            cancel = true;
                        }
                        return;
                    }
                    ui.label("Which request was it? The best guess is selected.");
                    for (i, c) in cands.iter().enumerate() {
                        let label = format!(
                            "{}  {}   (HTTP {}, score {})",
                            c.captured.method,
                            c.captured.path(),
                            c.captured.status.map(|s| s.to_string()).unwrap_or("?".into()),
                            c.score
                        );
                        if ui.radio(self.cand_idx == i, label).on_hover_text(&c.captured.url).clicked() {
                            self.cand_idx = i;
                            self.cand_id = c.ids.first().cloned().unwrap_or_default();
                        }
                    }
                    let chosen = &cands[self.cand_idx.min(cands.len() - 1)];
                    if !a.is_list() {
                        ui.horizontal(|ui| {
                            ui.label("Video id you acted on:");
                            ui.text_edit_singleline(&mut self.cand_id);
                            for id in chosen.ids.iter().take(3) {
                                if ui.small_button(id).clicked() {
                                    self.cand_id = id.clone();
                                }
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            save = Some(Cmd::SaveTemplate {
                                action: a,
                                captured: chosen.captured.clone(),
                                item_id: (!a.is_list()).then(|| self.cand_id.trim().to_string()),
                            });
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }
        if let Some(c) = save {
            self.send(c);
        }
        if cancel {
            self.candidates = None;
        }
    }

    fn logged_in(&self) -> bool {
        self.who.as_ref().is_some_and(|w| w.logged_in)
    }

    fn step_list(&mut self, ui: &mut egui::Ui) {
        let li = self.logged_in();
        self.teach_row(ui, ActionKind::ListReposts, li);
        let has_list_tpl = self
            .store
            .lock()
            .unwrap()
            .data
            .templates
            .contains_key(&ActionKind::ListReposts);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    li && has_list_tpl && !self.running,
                    egui::Button::new("Read all reposts + write backup"),
                )
                .clicked()
            {
                self.collect_progress = 0;
                let _ = self.h.ctrl.send(Control::Run);
                self.send(Cmd::Collect);
            }
            let n = self
                .store
                .lock()
                .unwrap()
                .data
                .last_list
                .get(&ActionKind::ListReposts)
                .map(Vec::len);
            if self.busy.as_deref() == Some("Collect") {
                ui.spinner();
                ui.label(format!("{} read so far…", self.collect_progress));
            } else if let Some(n) = n {
                ui.label(format!("{n} reposts in the last list read"));
            }
        });
        let last = self.store.lock().unwrap().data.last_backup.clone();
        if let Some(b) = self.backup.as_ref().map(|b| b.0.clone()).or(last) {
            ui.horizontal(|ui| {
                ui.small(format!("Backup: {}", b.display()));
                if ui.small_button("Open backups folder").clicked() {
                    paths::open_folder(&self.paths.backups());
                }
            });
        }
    }

    fn step_teach_remove(&mut self, ui: &mut egui::Ui) {
        let has_backup = self.store.lock().unwrap().data.last_backup.is_some();
        if !has_backup {
            ui.colored_label(
                AMBER,
                "Do step 3 first: the backup must exist before you un-repost anything.",
            );
        }
        let en = self.logged_in() && has_backup;
        self.teach_row(ui, ActionKind::RemoveRepost, en);
    }

    fn step_run(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(!self.running, |ui| {
            ui.horizontal(|ui| {
                ui.label("Order:");
                ui.radio_value(&mut self.order, Order::OldestFirst, Order::OldestFirst.label());
                ui.radio_value(&mut self.order, Order::NewestFirst, Order::NewestFirst.label());
            });
            ui.horizontal(|ui| {
                ui.label("Which:");
                ui.radio_value(&mut self.range_kind, RangeKind::All, "all");
                ui.radio_value(&mut self.range_kind, RangeKind::FirstN, "only the first N");
                ui.radio_value(&mut self.range_kind, RangeKind::SkipLatest, "all except the latest N");
                ui.radio_value(&mut self.range_kind, RangeKind::OlderThan, "only videos older than");
            });
            ui.horizontal(|ui| match self.range_kind {
                RangeKind::FirstN | RangeKind::SkipLatest => {
                    ui.label("N =");
                    ui.add(egui::DragValue::new(&mut self.range_n).range(1..=100_000));
                }
                RangeKind::OlderThan => {
                    ui.label("date (YYYY-MM-DD):");
                    ui.text_edit_singleline(&mut self.date_text);
                    ui.small("(the video's upload date — TikTok's web list doesn't say when you reposted)");
                }
                RangeKind::All => {}
            });
            ui.collapsing("Never remove these (ids or video links, one per line)", |ui| {
                ui.add(egui::TextEdit::multiline(&mut self.exclude_text).desired_rows(3).desired_width(f32::INFINITY));
                ui.small(format!("{} id(s) excluded", selection::parse_id_list(&self.exclude_text).len()));
            });
            ui.horizontal(|ui| {
                ui.label("Speed:");
                ui.add(egui::Slider::new(&mut self.concurrency, 1..=8).text("parallel"));
                ui.add(egui::Slider::new(&mut self.delay_ms, 0..=5000).logarithmic(true).suffix(" ms").text("pause between"));
                if ui.button("Max speed").clicked() {
                    self.concurrency = 3;
                    self.delay_ms = 0;
                }
                if ui.button("Gentle").clicked() {
                    self.concurrency = 1;
                    self.delay_ms = 1500;
                }
            });
            ui.small("TikTok's rate limit is the real speed limit, not this app. If TikTok pushes back, the app slows down by itself and speeds up again later.");
            ui.checkbox(&mut self.dry_run, RichText::new("Dry run (only show what would be removed, send nothing)").strong());
        });

        let list = self
            .store
            .lock()
            .unwrap()
            .data
            .last_list
            .get(&ActionKind::ListReposts)
            .cloned()
            .unwrap_or_default();
        let done = self.store.lock().unwrap().done(ActionKind::RemoveRepost);
        let failed = self.store.lock().unwrap().failed(ActionKind::RemoveRepost);
        let ready_tpl = self
            .store
            .lock()
            .unwrap()
            .data
            .templates
            .contains_key(&ActionKind::RemoveRepost);
        let sel = self.selection();
        let preview = sel
            .as_ref()
            .ok()
            .map(|s| selection::build_queue(&list, s, &done));

        ui.horizontal(|ui| match (&sel, &preview) {
            (Err(e), _) => {
                ui.colored_label(RED, e);
            }
            (Ok(s), Some(q)) => {
                ui.label(format!(
                    "→ {} repost(s) to process ({}). Done earlier: {}.",
                    q.len(),
                    s.describe(),
                    done.len()
                ));
            }
            _ => {}
        });

        let can_start = !self.running
            && self.logged_in()
            && ready_tpl
            && preview.as_ref().is_some_and(|q| !q.is_empty());
        ui.horizontal(|ui| {
            let label = if self.dry_run {
                "Start dry run"
            } else {
                "Start removing…"
            };
            if ui
                .add_enabled(can_start, egui::Button::new(RichText::new(label).strong()))
                .clicked()
            {
                self.save_settings();
                let req = RunRequest {
                    selection: sel.clone().unwrap(),
                    dry_run: self.dry_run,
                    concurrency: self.concurrency,
                    delay_ms: self.delay_ms,
                    confirmed_max: preview.as_ref().map(Vec::len).unwrap_or(0),
                    only_ids: None,
                };
                if self.dry_run {
                    let _ = self.h.ctrl.send(Control::Run);
                    self.send(Cmd::Run(req));
                } else {
                    self.confirm = Some(req);
                }
            }
            if self.running {
                if self.paused {
                    if ui.button("Continue").clicked() {
                        self.paused = false;
                        self.captcha = false;
                        let _ = self.h.ctrl.send(Control::Run);
                    }
                } else if ui.button("Pause").clicked() {
                    self.paused = true;
                    let _ = self.h.ctrl.send(Control::Pause);
                }
                if ui.button("Stop").clicked() {
                    let _ = self.h.ctrl.send(Control::Stop);
                }
            }
            if !ready_tpl {
                ui.small("(teach \"Remove repost\" first)");
            }
        });

        if self.captcha {
            egui::Frame::group(ui.style()).fill(Color32::from_rgb(90, 60, 10)).show(ui, |ui| {
                ui.colored_label(Color32::WHITE, "TikTok is showing a captcha. Solve it yourself in the browser window, then press Continue. The app never tries to solve or bypass captchas.");
            });
        }

        if self.running || self.snapshot.total > 0 {
            let s = &self.snapshot;
            let frac = if s.total == 0 {
                0.0
            } else {
                (s.ok + s.failed) as f32 / s.total as f32
            };
            ui.add(egui::ProgressBar::new(frac).show_percentage());
            ui.horizontal(|ui| {
                ui.colored_label(GREEN, format!("✔ {}", s.ok));
                ui.colored_label(RED, format!("✘ {}", s.failed));
                ui.label(format!("of {}", s.total));
                if !self.run_dry {
                    ui.label(format!(
                        "| {:.1} / min | ETA {} | pause {:.1}s",
                        s.per_minute,
                        fmt_eta(s.eta_secs),
                        s.delay_ms as f64 / 1000.0
                    ));
                } else {
                    ui.label("| dry run");
                }
            });
            egui::CollapsingHeader::new(format!("Items ({} latest)", self.recent.len()))
                .default_open(self.run_dry)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .id_salt("recent")
                        .show(ui, |ui| {
                            for (ok, l) in &self.recent {
                                ui.colored_label(
                                    if *ok { ui.visuals().text_color() } else { RED },
                                    l,
                                );
                            }
                        });
                });
        }

        ui.separator();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.running && self.logged_in(),
                    egui::Button::new("Verify"),
                )
                .on_hover_text("Re-read the list and check what is still there")
                .clicked()
            {
                let _ = self.h.ctrl.send(Control::Run);
                self.send(Cmd::Verify);
            }
            let mut retry: BTreeSet<String> = failed.keys().cloned().collect();
            if let Some((still, _)) = &self.verify {
                retry.extend(still.iter().map(|i| i.id.clone()));
            }
            let n = retry.len();
            if ui
                .add_enabled(
                    !self.running && n > 0 && ready_tpl,
                    egui::Button::new(format!("Retry failed ({n})")),
                )
                .clicked()
            {
                let req = RunRequest {
                    selection: Selection {
                        order: self.order,
                        range: Range::All,
                        exclude: selection::parse_id_list(&self.exclude_text),
                    },
                    dry_run: self.dry_run,
                    concurrency: self.concurrency,
                    delay_ms: self.delay_ms,
                    confirmed_max: n,
                    only_ids: Some(retry),
                };
                if self.dry_run {
                    let _ = self.h.ctrl.send(Control::Run);
                    self.send(Cmd::Run(req));
                } else {
                    self.confirm = Some(req);
                }
            }
            if let Some((still, size)) = &self.verify {
                if still.is_empty() {
                    status_dot(
                        ui,
                        true,
                        &format!("all targeted reposts are gone ({size} left in your list)"),
                    );
                } else {
                    status_dot(
                        ui,
                        false,
                        &format!("{} still there ({size} in your list)", still.len()),
                    );
                }
            }
        });
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(req) = self.confirm.clone() else {
            return;
        };
        let handle = self
            .who
            .as_ref()
            .and_then(|w| w.unique_id.clone())
            .unwrap_or_default();
        let mut close = false;
        egui::Modal::new(egui::Id::unique("tiktok-wiper-confirm")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading("Really remove reposts?");
            ui.add_space(6.0);
            ui.label(format!("Account: @{handle}"));
            ui.label(RichText::new(format!("Reposts to remove: {}", req.confirmed_max)).strong());
            ui.label(format!("Selection: {}", req.selection.describe()));
            ui.label(format!("Speed: {} parallel, {} ms pause (self-adjusting)", req.concurrency, req.delay_ms));
            ui.add_space(6.0);
            ui.label("Step 1 is automatic: your full reposts list is read again and saved as a backup (JSON + CSV) before anything is removed.");
            ui.label("This can't be undone by the app — you would have to re-repost by hand from the backup.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new(format!("Yes, remove {}", req.confirmed_max)).color(RED).strong()).clicked() {
                    let _ = self.h.ctrl.send(Control::Run);
                    self.send(Cmd::Run(req.clone()));
                    close = true;
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.confirm = None;
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if t.len() < s.len() {
        format!("{t}…")
    } else {
        t
    }
}

fn status_dot(ui: &mut egui::Ui, ok: bool, text: &str) {
    ui.colored_label(if ok { GREEN } else { AMBER }, format!("● {text}"));
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).heading().size(17.0));
            ui.add_space(4.0);
            add(ui);
        });
    ui.add_space(6.0);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain();
        let ctx = ui.ctx().clone();

        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("TikTok Wiper");
                ui.small(env!("CARGO_PKG_VERSION"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(b) = &self.busy {
                        ui.spinner();
                        ui.label(format!("working: {b}"));
                    }
                });
            });
        });

        egui::Panel::bottom("log")
            .resizable(true)
            .default_size(200.0)
            .min_size(80.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong("Log");
                    if ui.small_button("Open log folder").clicked() {
                        paths::open_folder(&self.paths.logs());
                    }
                    if ui.small_button("Open data folder").clicked() {
                        paths::open_folder(&self.paths.data);
                    }
                    if ui.small_button("Clear").clicked() {
                        self.logs.clear();
                    }
                });
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for l in &self.logs {
                            ui.add(
                                egui::Label::new(RichText::new(l).monospace().size(12.0)).wrap(),
                            );
                        }
                    });
            });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                section(ui, "1 · Browser", |ui| self.step_browser(ui));
                section(ui, "2 · Log in to TikTok (in the browser window)", |ui| self.step_login(ui));
                section(ui, "3 · Read your reposts + backup", |ui| self.step_list(ui));
                section(ui, "4 · Teach \"remove repost\"", |ui| self.step_teach_remove(ui));
                section(ui, "5 · Remove reposts", |ui| self.step_run(ui));
                ui.small("Uses unofficial TikTok web endpoints from your own logged-in browser. May break at any time and may violate TikTok's terms. Use at your own risk.");
            });
        });

        self.confirm_dialog(&ctx);
    }

    fn on_exit(&mut self) {
        self.save_settings();
        let _ = self.h.ctrl.send(Control::Stop);
    }
}
