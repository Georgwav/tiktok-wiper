//! The background worker. The window sends commands; the worker talks to the
//! browser and sends events back. All TikTok traffic happens here, inside the
//! user's own browser tab.

use crate::backup;
use crate::browser::{self, BrowserInfo, Engine};
use crate::listing::{self, Pager, Step};
use crate::model::{ActionKind, Captured, Item, WhoAmI};
use crate::page::{CdpPage, TikTokPage};
use crate::page_bidi::{BidiOptions, BidiPage};
use crate::paths::Paths;
use crate::runner::{self, Control, RunEvent, RunSpec, Summary};
use crate::selection::{self, Range, Selection};
use crate::store::Store;
use crate::template;
use crate::throttle::ThrottleConfig;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone)]
pub struct RunRequest {
    /// `RemoveRepost` or `DeleteComment`.
    pub action: ActionKind,
    pub selection: Selection,
    pub dry_run: bool,
    pub concurrency: usize,
    pub delay_ms: u64,
    /// Safety: never process more than what the user confirmed. Does not limit
    /// reposts runs that include late ones (see `includes_late`).
    pub confirmed_max: usize,
    /// Retry mode: only these ids.
    pub only_ids: Option<BTreeSet<String>>,
}

impl RunRequest {
    /// Does this run also remove matching reposts that TikTok only shows later?
    /// Not for "first N" and retries: those mean exactly these items.
    pub fn includes_late(&self) -> bool {
        self.action == ActionKind::RemoveRepost
            && self.only_ids.is_none()
            && !matches!(self.selection.range, Range::FirstN(_))
    }
}

/// Complete reads in a row without leftovers before a run counts as finished.
const CLEAN_READS: usize = 3;
/// Reads after a run before giving up on a list that keeps changing.
const MAX_READS: usize = 15;
/// Removals of the same repost before it is reported as stuck.
const MAX_TRIES: u32 = 3;
const READ_PAUSE: Duration = Duration::from_secs(3);

/// One read of the reposts list.
struct Listed {
    items: Vec<Item>,
    /// TikTok said the list ended (as opposed to: we gave up).
    complete: bool,
}

/// Which reposts a run may remove when they are (still) in a later read.
struct Scope {
    /// Set for runs that include late reposts.
    selection: Option<Selection>,
    /// "All except the latest N": the N that were there at the start.
    keep: Vec<String>,
    /// What the first pass was asked to remove.
    targets: BTreeSet<String>,
}

impl Scope {
    fn new(r: &RunRequest, items: &[Item], queue: &[Item]) -> Self {
        let mut targets: BTreeSet<String> = queue.iter().map(|i| i.id.clone()).collect();
        if let Some(only) = &r.only_ids {
            targets.extend(only.difference(&r.selection.exclude).cloned());
        }
        let keep = match r.selection.range {
            Range::SkipLatest(n) => items.iter().take(n).map(|i| i.id.clone()).collect(),
            _ => vec![],
        };
        Self {
            selection: r.includes_late().then(|| r.selection.clone()),
            keep,
            targets,
        }
    }

    fn is_empty(&self) -> bool {
        self.selection.is_none() && self.targets.is_empty()
    }

    /// What to remove from this read, or `None` when it can't be told safely.
    fn leftovers(&self, items: &[Item]) -> Option<Vec<Item>> {
        let targeted = |i: &&Item| self.targets.contains(&i.id);
        let Some(sel) = &self.selection else {
            return Some(items.iter().filter(targeted).cloned().collect());
        };
        let Range::SkipLatest(n) = sel.range else {
            return Some(selection::build_queue(items, sel, &BTreeSet::new()));
        };
        // A late repost is only surely older than the N newest if it comes
        // after every one of them, so all N have to be in this read.
        let last_kept = self
            .keep
            .iter()
            .map(|id| items.iter().position(|i| i.id == *id))
            .collect::<Option<Vec<_>>>()
            .filter(|_| self.keep.len() == n);
        let Some(pos) = last_kept else {
            let left: Vec<Item> = items.iter().filter(targeted).cloned().collect();
            // Fewer than N at the start: nothing is ever due for removal.
            return (!left.is_empty() || self.keep.len() < n).then_some(left);
        };
        let first_old = pos.into_iter().max().map_or(0, |p| p + 1);
        let all = Selection {
            range: Range::All,
            ..sel.clone()
        };
        Some(selection::build_queue(
            &items[first_old..],
            &all,
            &BTreeSet::new(),
        ))
    }
}

#[derive(Debug, Clone)]
pub enum Cmd {
    Launch(BrowserInfo),
    /// Attach to an already-open browser of this kind.
    Connect(Engine, BidiOptions),
    CheckLogin,
    StartLearn(ActionKind),
    FinishLearn(ActionKind),
    CancelLearn,
    SaveTemplate {
        action: ActionKind,
        captured: Captured,
        item_id: Option<String>,
    },
    /// Read the full reposts list and write a backup.
    Collect,
    /// Look through these videos' comments for yours, then write a backup.
    ScanComments(ScanRequest),
    Run(RunRequest),
    /// Re-read and check what is still there (reposts or comments).
    Verify(ActionKind),
}

#[derive(Debug, Clone, Default)]
pub struct ScanRequest {
    /// Video ids typed, pasted or taken from a data export.
    pub videos: Vec<String>,
    /// Also every video in the reposts backups.
    pub include_repost_backups: bool,
    /// Also check videos that were already checked before.
    pub rescan: bool,
    /// Stop reading one video's comments after this many pages.
    pub max_pages_per_video: usize,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub score: i32,
    pub captured: Captured,
    pub ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum Ev {
    Log(String),
    Busy(Option<String>),
    Connected(bool),
    Login(WhoAmI),
    LearnStarted(ActionKind),
    LearnCandidates(ActionKind, Vec<Candidate>),
    TemplateSaved(ActionKind),
    CollectProgress(usize),
    Collected(Vec<Item>),
    Backup(PathBuf, PathBuf),
    RunStarted {
        total: usize,
        dry_run: bool,
    },
    Run(RunEvent),
    Verified {
        action: ActionKind,
        still_there: Vec<Item>,
        list_size: usize,
    },
    ScanProgress {
        videos_done: usize,
        videos_total: usize,
        found: usize,
    },
}

pub struct Handle {
    pub cmd: mpsc::UnboundedSender<Cmd>,
    pub ev: std::sync::mpsc::Receiver<Ev>,
    pub ctrl: watch::Sender<Control>,
}

struct Worker {
    paths: Paths,
    store: Arc<Mutex<Store>>,
    out: Arc<dyn Fn(Ev) + Send + Sync>,
    page: Option<Arc<dyn TikTokPage>>,
    who: Option<WhoAmI>,
    learn_seq: Option<(ActionKind, u64)>,
    ctrl: watch::Receiver<Control>,
    last_run_ids: Vec<String>,
    log_file: Option<std::fs::File>,
    signer_noted: bool,
    /// How comments are read: replaying the learned request, or (when TikTok
    /// does not answer that) opening each video in the tab.
    open_videos: bool,
    /// How many "no comments" pages were described in the log already.
    diag_logged: usize,
}

/// Start the worker thread. `repaint` wakes the window when events arrive.
pub fn spawn(
    paths: Paths,
    store: Arc<Mutex<Store>>,
    repaint: Arc<dyn Fn() + Send + Sync>,
) -> Handle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel::<Ev>();
    let (ctrl_tx, ctrl_rx) = watch::channel(Control::Run);

    std::thread::Builder::new()
        .name("worker".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let _ = std::fs::create_dir_all(paths.logs());
                let log_file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(paths.logs().join(format!(
                        "tiktok-wiper-{}.log",
                        chrono::Local::now().format("%Y-%m-%d")
                    )))
                    .ok();
                let out: Arc<dyn Fn(Ev) + Send + Sync> = Arc::new(move |e| {
                    let _ = ev_tx.send(e);
                    repaint();
                });
                let mut w = Worker {
                    paths,
                    store,
                    out,
                    page: None,
                    who: None,
                    learn_seq: None,
                    ctrl: ctrl_rx,
                    last_run_ids: vec![],
                    log_file,
                    signer_noted: false,
                    open_videos: false,
                    diag_logged: 0,
                };
                w.log(format!(
                    "TikTok Wiper {} started. Data folder: {}",
                    env!("CARGO_PKG_VERSION"),
                    w.paths.data.display()
                ));
                while let Some(cmd) = cmd_rx.recv().await {
                    let label = format!("{cmd:?}")
                        .split(['(', ' ', '{'])
                        .next()
                        .unwrap_or("")
                        .to_string();
                    (w.out)(Ev::Busy(Some(label)));
                    if let Err(e) = w.handle(cmd).await {
                        w.log(format!("ERROR: {e:#}"));
                    }
                    (w.out)(Ev::Busy(None));
                }
            });
        })
        .expect("spawn worker thread");

    Handle {
        cmd: cmd_tx,
        ev: ev_rx,
        ctrl: ctrl_tx,
    }
}

impl Worker {
    fn log(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if let Some(f) = self.log_file.as_mut() {
            let _ = writeln!(
                f,
                "{} {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                msg
            );
        }
        (self.out)(Ev::Log(msg));
    }

    fn page(&self) -> Result<Arc<dyn TikTokPage>> {
        self.page.clone().ok_or_else(|| {
            anyhow!("not connected to a browser yet — pick a browser and press Launch")
        })
    }

    fn template(&self, a: ActionKind) -> Result<template::RequestTemplate> {
        self.store
            .lock()
            .unwrap()
            .data
            .templates
            .get(&a)
            .cloned()
            .ok_or_else(|| anyhow!("\"{}\" has not been taught yet (step 3/4)", a.label()))
    }

    async fn handle(&mut self, cmd: Cmd) -> Result<()> {
        match cmd {
            Cmd::Launch(b) => self.launch(b).await,
            Cmd::Connect(e, o) => self.connect(e, o).await,
            Cmd::CheckLogin => self.check_login().await.map(|_| ()),
            Cmd::StartLearn(a) => {
                let seq = self.page()?.seq().await?;
                self.learn_seq = Some((a, seq));
                self.log(format!(
                    "Learning \"{}\": {}",
                    a.label(),
                    a.teach_instructions()
                ));
                (self.out)(Ev::LearnStarted(a));
                Ok(())
            }
            Cmd::CancelLearn => {
                self.learn_seq = None;
                Ok(())
            }
            Cmd::FinishLearn(a) => self.finish_learn(a).await,
            Cmd::SaveTemplate {
                action,
                captured,
                item_id,
            } => self.save_template(action, captured, item_id).await,
            Cmd::Collect => self.collect_and_backup().await.map(|_| ()),
            Cmd::ScanComments(r) => self.scan_comments(r).await,
            Cmd::Run(r) => self.run(r).await,
            Cmd::Verify(ActionKind::DeleteComment) => self.verify_comments().await,
            Cmd::Verify(_) => self.verify().await,
        }
    }

    async fn launch(&mut self, b: BrowserInfo) -> Result<()> {
        let port = self.store.lock().unwrap().data.settings.debug_port;
        if browser::port_open(port) {
            self.log(format!(
                "A browser is already listening on port {port}; connecting to it."
            ));
        } else {
            self.log(format!(
                "No browser window from this app is open — starting {} with its own TikTok Wiper profile…",
                b.name
            ));
            browser::launch(&b, &self.paths.profiles(), port)?;
        }
        match self.connect(b.engine, BidiOptions::default()).await {
            // Zen keeps the previous app run's connection and refuses a new one:
            // restart the app's own Zen window (your TikTok login is kept).
            Err(e) if e.to_string().contains("another remote-control session") => {
                self.log(format!(
                    "{} is still attached to the app's previous run — restarting its window (your TikTok login stays)…",
                    b.name
                ));
                browser::quit_app_browser(&b, &self.paths.profiles());
                for _ in 0..40 {
                    if !browser::port_open(port) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                browser::launch(&b, &self.paths.profiles(), port)?;
                self.connect(b.engine, BidiOptions::default()).await
            }
            r => r,
        }
    }

    async fn connect(&mut self, engine: Engine, opts: BidiOptions) -> Result<()> {
        let port = self.store.lock().unwrap().data.settings.debug_port;
        if let Some(old) = self.page.take() {
            old.close().await;
        }
        let page: Result<Arc<dyn TikTokPage>> = match engine {
            Engine::Chromium => {
                let ws = tokio::task::spawn_blocking(move || {
                    browser::wait_for_ws_url(port, Duration::from_secs(20))
                })
                .await??;
                CdpPage::connect(&ws).await.map(|p| Arc::new(p) as _)
            }
            Engine::Firefox => {
                tokio::task::spawn_blocking(move || {
                    browser::wait_for_port(port, Duration::from_secs(30))
                })
                .await??;
                // Firefox needs a moment after opening the port.
                tokio::time::sleep(Duration::from_millis(800)).await;
                BidiPage::connect(port, opts)
                    .await
                    .map(|p| Arc::new(p) as _)
            }
        };
        match page {
            Ok(p) => {
                self.page = Some(p);
                (self.out)(Ev::Connected(true));
                self.log("Connected to the browser. If you are not logged in to TikTok in that window yet, log in now, then press \"Check login\".");
                tokio::time::sleep(Duration::from_secs(2)).await;
                let _ = self.check_login().await;
                Ok(())
            }
            Err(e) => {
                (self.out)(Ev::Connected(false));
                Err(e)
            }
        }
    }

    async fn check_login(&mut self) -> Result<WhoAmI> {
        let who = self.page()?.whoami().await?;
        if who.logged_in {
            let handle = who.unique_id.clone().unwrap_or_default();
            self.log(format!(
                "Logged in as @{handle} (found via {}).",
                who.source
            ));
            let reset = {
                let mut s = self.store.lock().unwrap();
                let r = s.bind_account(&handle);
                let _ = s.save();
                r
            };
            if reset {
                self.log("This is a different account than last time: progress and the reposts-list lesson were reset for safety.");
            }
        } else {
            self.log("Not logged in. Log in to TikTok in the browser window that the app opened, then press \"Check login\".");
        }
        self.who = Some(who.clone());
        (self.out)(Ev::Login(who.clone()));
        Ok(who)
    }

    fn require_login(&self) -> Result<()> {
        match &self.who {
            Some(w) if w.logged_in => Ok(()),
            _ => bail!("not logged in yet — press \"Check login\" first"),
        }
    }

    async fn finish_learn(&mut self, a: ActionKind) -> Result<()> {
        let Some((la, seq)) = self.learn_seq.take() else {
            bail!("press \"Start\" first, then do the action in the browser")
        };
        if la != a {
            bail!(
                "you started learning \"{}\", not \"{}\"",
                la.label(),
                a.label()
            );
        }
        // Give the page a moment to receive the response.
        tokio::time::sleep(Duration::from_millis(800)).await;
        let caps = self.page()?.since(seq).await?;
        self.log(format!(
            "Captured {} request(s) while you did it.",
            caps.len()
        ));
        if a.is_list() {
            // Requirement: log every list endpoint seen, so it can be identified.
            for c in caps.iter().filter(|c| c.method == "GET") {
                let preview = c.response_preview.as_deref().unwrap_or("");
                if preview.contains("List\"")
                    || preview.contains("_list\"")
                    || c.url.contains("list")
                {
                    self.log(format!("  list endpoint seen: {} {}", c.method, c.path()));
                }
            }
        }
        let ranked = template::rank(a, &caps);
        if ranked.is_empty() {
            self.log("Nothing that looks right was captured. Make sure you used the tab the app opened, then try again.");
        }
        let cands: Vec<Candidate> = ranked
            .into_iter()
            .take(8)
            .map(|(score, c)| Candidate {
                score,
                ids: template::id_candidates_for(a, &c),
                captured: c,
            })
            .collect();
        (self.out)(Ev::LearnCandidates(a, cands));
        Ok(())
    }

    async fn save_template(
        &mut self,
        a: ActionKind,
        c: Captured,
        item_id: Option<String>,
    ) -> Result<()> {
        let t = if a == ActionKind::ListComments {
            template::templatize_comment_list(&c)?
        } else if a.is_list() {
            template::templatize_list(a, &c)
        } else {
            let id = item_id.ok_or_else(|| anyhow!("which id did you act on? pick or type one"))?;
            template::templatize(a, &c, &id)?
        };
        self.log(format!("Learned \"{}\": {} {}", a.label(), t.method, t.url));
        if let Some(b) = &t.body {
            self.log(format!("  body: {:.300}", b));
        }
        {
            let mut s = self.store.lock().unwrap();
            s.data.templates.insert(a, t.clone());
            // The repost you removed by hand while teaching is already gone.
            if a == ActionKind::RemoveRepost
                && let Some(id) = &t.example_id
            {
                s.mark_done(a, id);
                if let Some(list) = s.data.last_list.get_mut(&ActionKind::ListReposts) {
                    list.retain(|i| &i.id != id);
                }
            }
            // Same for the comment you deleted by hand.
            if a == ActionKind::DeleteComment
                && let Some(id) = &t.example_id
            {
                s.mark_done(a, id);
                if let Some(list) = s.data.last_list.get_mut(&ActionKind::ListComments) {
                    list.retain(|i| &i.id != id);
                }
            }
            s.save()?;
        }
        if a == ActionKind::ListComments {
            let video = t.example_id.clone().unwrap_or_default();
            match self.fetch_comments(&t, &video, "0").await {
                Ok(p) => self.log(format!(
                    "  test read OK: {} comment(s) on the first page of that video, {} of them yours",
                    p.seen,
                    p.mine.len()
                )),
                Err(e) if e.to_string().contains("empty answer") => {
                    self.log("  test read: TikTok sends an EMPTY answer when the app asks for a video's comments. TikTok only answers that request with its own fresh signatures, so the fast reposts-style scan can't read comments yet.");
                }
                Err(e) => self.log(format!(
                    "  test read FAILED ({e:#}). Try teaching again: open a video and let its comments load."
                )),
            }
        } else if a.is_list() {
            // Quick check: can we read page 1 with it?
            match self.fetch_page(&t, "0", 0).await {
                Ok(p) => self.log(format!(
                    "  test read OK: {} item(s) on the first page, more pages: {}",
                    p.items.len(),
                    p.has_more
                )),
                Err(e) => self.log(format!(
                    "  test read FAILED ({e:#}). Try teaching again from the Reposts tab."
                )),
            }
        }
        (self.out)(Ev::TemplateSaved(a));
        Ok(())
    }

    async fn fetch_page(
        &self,
        t: &template::RequestTemplate,
        cursor: &str,
        offset: usize,
    ) -> Result<listing::ListPage> {
        let resp = self.page()?.send(&t.prepare_page(cursor, None)).await?;
        if resp.status == 429 {
            bail!("HTTP 429 (rate limited)");
        }
        if resp.status != 200 {
            bail!("HTTP {} {}", resp.status, resp.error.unwrap_or_default());
        }
        let p = listing::parse_list_page(&resp.text, offset)
            .with_context(|| format!("answer was: {:.200}", resp.text))?;
        if p.status_code != 0 {
            bail!(
                "status_code {} {}",
                p.status_code,
                p.status_msg.clone().unwrap_or_default()
            );
        }
        Ok(p)
    }

    fn me(&self) -> listing::Me {
        let w = self.who.clone().unwrap_or_default();
        listing::Me {
            unique_id: w.unique_id,
            sec_uid: w.sec_uid,
            uid: None,
        }
    }

    async fn fetch_comments(
        &mut self,
        t: &template::RequestTemplate,
        video: &str,
        cursor: &str,
    ) -> Result<listing::CommentPage> {
        let resp = self
            .page()?
            .send(&t.prepare_comments_page(video, cursor))
            .await?;
        if resp.status == 429 {
            bail!("HTTP 429 (rate limited)");
        }
        if resp.status != 200 {
            bail!("HTTP {} {}", resp.status, resp.error.unwrap_or_default());
        }
        if resp.text.trim().is_empty() {
            bail!(
                "TikTok sent an empty answer{}",
                resp.error.map(|e| format!(" ({e})")).unwrap_or_default()
            );
        }
        if resp.signed && !self.signer_noted {
            self.signer_noted = true;
            (self.out)(Ev::Log(
                "  (TikTok wanted a fresh signature for this request; the page's own signer added it)".into(),
            ));
        }
        let p = listing::parse_comment_page(&resp.text, video, &self.me())
            .with_context(|| format!("answer was: {:.200}", resp.text))?;
        if p.status_code != 0 {
            bail!(
                "status_code {} {}",
                p.status_code,
                p.status_msg.clone().unwrap_or_default()
            );
        }
        Ok(p)
    }

    /// All of my comments on one video (up to `max_pages` pages).
    async fn comments_on(
        &mut self,
        t: &template::RequestTemplate,
        video: &str,
        max_pages: usize,
    ) -> Result<Vec<Item>> {
        if !self.open_videos {
            match self.comments_on_api(t, video, max_pages).await {
                Err(e)
                    if e.to_string().contains("empty answer")
                        && self
                            .store
                            .lock()
                            .unwrap()
                            .data
                            .settings
                            .open_videos_fallback =>
                {
                    self.open_videos = true;
                    self.log("TikTok does not answer the app's own request for comments. Switching to opening each video in the browser tab (slow).");
                }
                r => return r,
            }
        }
        self.comments_on_page(video, max_pages).await
    }

    /// Open the video in the TikTok tab and read the comment lists TikTok's
    /// own page loads (scrolling the comments for more pages).
    async fn comments_on_page(&mut self, video: &str, max_pages: usize) -> Result<Vec<Item>> {
        let page = self.page()?;
        let me = self.me();
        let mut last = page.seq().await?;
        let started = last;
        // The name in the link does not matter, the video id does.
        page.goto(&format!("https://www.tiktok.com/@_/video/{video}"))
            .await?;
        let step = Duration::from_millis(700);
        let mut mine = vec![];
        let mut pages = 0;
        let mut idle = Duration::ZERO;
        let mut clicked = false;
        loop {
            if *self.ctrl.borrow() == Control::Stop {
                bail!("stopped by you");
            }
            tokio::time::sleep(step).await;
            idle += step;
            // During the page load the tab can't answer for a moment: just wait.
            let Ok(mut got) = page.bodies(last).await else {
                continue;
            };
            if page.captcha_visible().await.unwrap_or(false) {
                self.wait_captcha().await?;
                idle = Duration::ZERO;
                continue;
            }
            got.sort_by_key(|b| b.seq);
            let mut more = true;
            let mut new_page = false;
            for b in got {
                last = last.max(b.seq);
                if !b.url.contains(video) {
                    continue;
                }
                if let Ok(p) = listing::parse_comment_page(&b.text, video, &me) {
                    pages += 1;
                    new_page = true;
                    more = p.has_more && p.seen > 0;
                    mine.extend(p.mine);
                }
            }
            if new_page {
                idle = Duration::ZERO;
                if !more || pages >= max_pages.max(1) {
                    break;
                }
                let _ = page.page_action("scrollComments").await;
                continue;
            }
            if pages == 0 && !clicked && idle >= Duration::from_secs(6) {
                clicked = true;
                let _ = page.page_action("openComments").await;
            }
            if pages > 0 && idle.as_millis() % 2100 < 700 {
                // Nudge again in case the first scroll came too early.
                let _ = page.page_action("scrollComments").await;
            }
            if idle >= Duration::from_secs(14) {
                if pages == 0 {
                    if self.diag_logged < 3 {
                        self.diag_logged += 1;
                        if let Ok(d) = page.diag(started).await {
                            self.log(format!("  what the tab shows: {d}"));
                        }
                    }
                    bail!(
                        "the video page showed no comments (deleted or private video, or comments turned off)"
                    );
                }
                break; // no more pages came
            }
        }
        // My comments can appear twice (inline reply preview + reply list).
        let mut seen = HashSet::new();
        mine.retain(|c: &Item| seen.insert(c.id.clone()));
        Ok(mine)
    }

    async fn comments_on_api(
        &mut self,
        t: &template::RequestTemplate,
        video: &str,
        max_pages: usize,
    ) -> Result<Vec<Item>> {
        let mut mine = vec![];
        let mut cursor = "0".to_string();
        let mut errors = 0;
        let mut pages = 0;
        while pages < max_pages.max(1) {
            if *self.ctrl.borrow() == Control::Stop {
                bail!("stopped by you");
            }
            self.wait_captcha().await?;
            match self.fetch_comments(t, video, &cursor).await {
                Ok(p) => {
                    errors = 0;
                    pages += 1;
                    mine.extend(p.mine);
                    let next = p.next_cursor.unwrap_or_default();
                    if !p.has_more || p.seen == 0 || next.is_empty() || next == cursor {
                        break;
                    }
                    cursor = next;
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                Err(e) => {
                    errors += 1;
                    // An empty answer does not get better by waiting.
                    let empty = e.to_string().contains("empty answer");
                    if errors > 4 || (empty && errors > 1) {
                        return Err(e);
                    }
                    let wait = 2u64.pow(errors) * 2;
                    self.log(format!(
                        "  reading comments of video {video} failed ({e:#}); retrying in {wait}s"
                    ));
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
            }
        }
        Ok(mine)
    }

    /// Video ids from every reposts backup in the backups folder.
    fn videos_in_repost_backups(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        let mut seen = HashSet::new();
        let Ok(dir) = std::fs::read_dir(self.paths.backups()) else {
            return out;
        };
        let mut files: Vec<PathBuf> = dir
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                n.starts_with("reposts-") && n.ends_with(".json")
            })
            .collect();
        files.sort();
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            for it in v["items"].as_array().into_iter().flatten() {
                if let Some(id) = it["id"].as_str()
                    && seen.insert(id.to_string())
                {
                    out.push(id.to_string());
                }
            }
        }
        out
    }

    fn write_comments_backup(&mut self) -> Result<()> {
        let items = self
            .store
            .lock()
            .unwrap()
            .data
            .last_list
            .get(&ActionKind::ListComments)
            .cloned()
            .unwrap_or_default();
        let account = self.who.as_ref().and_then(|w| w.unique_id.clone());
        let (j, c) = backup::write_backup(
            &self.paths.backups(),
            "comments",
            account.as_deref(),
            &items,
        )?;
        self.log(format!(
            "Backup of {} comment(s) written:\n  {}\n  {}",
            items.len(),
            j.display(),
            c.display()
        ));
        {
            let mut s = self.store.lock().unwrap();
            s.data.last_backup = Some(j.clone());
            s.save()?;
        }
        (self.out)(Ev::Backup(j, c));
        Ok(())
    }

    /// Find my comments by reading the comment lists of the given videos.
    async fn scan_comments(&mut self, r: ScanRequest) -> Result<()> {
        self.require_login()?;
        let t = self.template(ActionKind::ListComments)?;
        let mut videos: Vec<String> = vec![];
        let mut seen = HashSet::new();
        let from_backups = if r.include_repost_backups {
            self.videos_in_repost_backups()
        } else {
            vec![]
        };
        if r.include_repost_backups {
            self.log(format!(
                "{} video(s) found in your reposts backups.",
                from_backups.len()
            ));
        }
        for v in r.videos.iter().chain(&from_backups) {
            if seen.insert(v.clone()) {
                videos.push(v.clone());
            }
        }
        let already = self.store.lock().unwrap().data.scanned_videos.clone();
        let skipped = if r.rescan {
            0
        } else {
            let before = videos.len();
            videos.retain(|v| !already.contains(v));
            before - videos.len()
        };
        self.log(format!(
            "Looking for your comments on {} video(s){}…",
            videos.len(),
            if skipped > 0 {
                format!(" ({skipped} checked before, skipped)")
            } else {
                String::new()
            }
        ));
        let total = videos.len();
        let mut found = 0;
        let mut failed = 0;
        let mut streak = 0;
        for (i, v) in videos.iter().enumerate() {
            if *self.ctrl.borrow() == Control::Stop {
                self.log("Stopped by you. Press Find again to continue where it stopped.");
                break;
            }
            match self.comments_on(&t, v, r.max_pages_per_video).await {
                Ok(mine) => {
                    streak = 0;
                    let n = mine.len();
                    let mut s = self.store.lock().unwrap();
                    found += s.add_comments(mine);
                    s.data.scanned_videos.insert(v.clone());
                    let _ = s.save();
                    drop(s);
                    if n > 0 {
                        self.log(format!("  {n} comment(s) of yours on video {v}"));
                    }
                }
                Err(e) if e.to_string().contains("stopped by you") => {
                    self.log("Stopped by you. Press Find again to continue where it stopped.");
                    break;
                }
                Err(e) => {
                    failed += 1;
                    streak += 1;
                    self.log(format!("  could not read the comments of video {v}: {e:#}"));
                    if failed >= 2 && failed == i + 1 && e.to_string().contains("empty answer") {
                        self.log("TikTok answers the app's comment requests with nothing (it only answers its own signed ones) — stopping instead of wasting time.");
                        break;
                    }
                    if streak >= 30 {
                        self.log("30 videos in a row failed — stopping. Check the browser window (logged out? captcha?) and press Find again; it continues where it stopped.");
                        break;
                    }
                }
            }
            (self.out)(Ev::ScanProgress {
                videos_done: i + 1,
                videos_total: total,
                found,
            });
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let known = self
            .store
            .lock()
            .unwrap()
            .data
            .last_list
            .get(&ActionKind::ListComments)
            .map(Vec::len)
            .unwrap_or(0);
        self.log(format!(
            "Done looking: {found} new comment(s) of yours found ({known} known in total).{}",
            if failed > 0 {
                format!(
                    " {failed} video(s) could not be read (deleted or private videos are normal)."
                )
            } else {
                String::new()
            }
        ));
        self.write_comments_backup()?;
        Ok(())
    }

    /// Re-check the videos of the comments the last run targeted.
    async fn verify_comments(&mut self) -> Result<()> {
        self.require_login()?;
        let t = self.template(ActionKind::ListComments)?;
        let (known, done) = {
            let s = self.store.lock().unwrap();
            (
                s.data
                    .last_list
                    .get(&ActionKind::ListComments)
                    .cloned()
                    .unwrap_or_default(),
                s.done(ActionKind::DeleteComment),
            )
        };
        let targets: BTreeSet<String> = if self.last_run_ids.is_empty() {
            done
        } else {
            self.last_run_ids.iter().cloned().collect()
        };
        // Which videos to look at: those of the targeted comments.
        let mut videos: Vec<String> = known
            .iter()
            .filter(|i| targets.contains(&i.id))
            .filter_map(|i| i.parent_id.clone())
            .collect();
        videos.sort();
        videos.dedup();
        self.log(format!(
            "Verify: re-reading the comments of {} video(s)…",
            videos.len()
        ));
        let mut still = vec![];
        let mut present = vec![];
        for v in &videos {
            let mine = self.comments_on(&t, v, 50).await?;
            still.extend(mine.iter().filter(|c| targets.contains(&c.id)).cloned());
            present.extend(mine);
        }
        {
            let mut s = self.store.lock().unwrap();
            for i in &still {
                s.unmark_done(ActionKind::DeleteComment, &i.id);
            }
            // Comments that are really gone leave the known list.
            if let Some(list) = s.data.last_list.get_mut(&ActionKind::ListComments) {
                list.retain(|i| !targets.contains(&i.id) || present.iter().any(|p| p.id == i.id));
            }
            s.save()?;
        }
        let list_size = self
            .store
            .lock()
            .unwrap()
            .data
            .last_list
            .get(&ActionKind::ListComments)
            .map(Vec::len)
            .unwrap_or(0);
        self.log(format!(
            "Verify: {} of {} targeted comment(s) are gone, {} still there. {} comment(s) of yours still known.",
            targets.len() - still.len().min(targets.len()),
            targets.len(),
            still.len(),
            list_size
        ));
        (self.out)(Ev::Verified {
            action: ActionKind::DeleteComment,
            still_there: still,
            list_size,
        });
        Ok(())
    }

    /// Wait (up to 15 minutes) while a captcha is on screen.
    async fn wait_captcha(&mut self) -> Result<()> {
        let page = self.page()?;
        if !page.captcha_visible().await.unwrap_or(false) {
            return Ok(());
        }
        self.log("TikTok is showing a captcha. Please solve it in the browser window — the app waits and continues by itself.");
        for _ in 0..300 {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if *self.ctrl.borrow() == Control::Stop {
                bail!("stopped by you");
            }
            if !page.captcha_visible().await.unwrap_or(false) {
                self.log("Captcha gone, continuing.");
                return Ok(());
            }
        }
        bail!("the captcha was not solved within 15 minutes")
    }

    /// Read the entire reposts list via the learned list request (no scrolling).
    async fn collect(&mut self) -> Result<Listed> {
        self.require_login()?;
        let t = self.template(ActionKind::ListReposts)?;
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        let mut pager = Pager::default();
        let mut complete = false;
        let mut pages = 0;
        let mut errors = 0;
        self.log("Reading your full reposts list…");
        loop {
            if *self.ctrl.borrow() == Control::Stop {
                bail!("stopped by you");
            }
            self.wait_captcha().await?;
            match self.fetch_page(&t, &pager.cursor, all.len()).await {
                Ok(p) => {
                    errors = 0;
                    pages += 1;
                    let added = listing::merge(&mut all, &mut seen, p.items);
                    (self.out)(Ev::CollectProgress(all.len()));
                    match pager.step(added, p.has_more, p.next_cursor) {
                        Step::Done => {
                            complete = true;
                            break;
                        }
                        Step::GiveUp => {
                            self.log("  TikTok says there are more reposts but does not show them right now.");
                            break;
                        }
                        Step::Read => {}
                    }
                    let wait = if pager.is_barren() { 2000 } else { 500 };
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                Err(e) => {
                    errors += 1;
                    if errors > 5 {
                        return Err(e.context(format!(
                            "reading the list failed 6 times in a row (got {} so far)",
                            all.len()
                        )));
                    }
                    let wait = 2u64.pow(errors) * 2;
                    self.log(format!("  page read failed ({e:#}); retrying in {wait}s"));
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
            }
        }
        self.log(format!(
            "Found {} repost(s) in {} page(s).",
            all.len(),
            pages
        ));
        // Whatever is in the list right now is not removed, whatever we thought.
        {
            let mut s = self.store.lock().unwrap();
            for i in &all {
                s.unmark_done(ActionKind::RemoveRepost, &i.id);
            }
        }
        Ok(Listed {
            items: all,
            complete,
        })
    }

    async fn collect_and_backup(&mut self) -> Result<Vec<Item>> {
        let items = self.collect().await?.items;
        self.backup_reposts(&items)?;
        Ok(items)
    }

    fn backup_reposts(&mut self, items: &[Item]) -> Result<()> {
        let account = self.who.as_ref().and_then(|w| w.unique_id.clone());
        let (j, c) =
            backup::write_backup(&self.paths.backups(), "reposts", account.as_deref(), items)?;
        self.log(format!(
            "Backup written:\n  {}\n  {}",
            j.display(),
            c.display()
        ));
        {
            let mut s = self.store.lock().unwrap();
            s.data
                .last_list
                .insert(ActionKind::ListReposts, items.to_vec());
            s.data.last_backup = Some(j.clone());
            s.save()?;
        }
        (self.out)(Ev::Backup(j, c));
        (self.out)(Ev::Collected(items.to_vec()));
        Ok(())
    }

    async fn run(&mut self, r: RunRequest) -> Result<()> {
        self.require_login()?;
        let action = r.action;
        let tpl = self.template(action)?;
        let noun = if action == ActionKind::DeleteComment {
            "comment"
        } else {
            "repost"
        };
        // Step 1 of every real run: backup. Reposts: fresh list + backup.
        // Comments: the list of your comments that were found (re-reading every
        // video again would take hours) is written out again right now.
        let items = if action == ActionKind::DeleteComment {
            if !r.dry_run {
                self.log("Step 1: backup before deleting anything.");
                self.write_comments_backup()?;
            }
            self.store
                .lock()
                .unwrap()
                .data
                .last_list
                .get(&ActionKind::ListComments)
                .cloned()
                .unwrap_or_default()
        } else if r.dry_run {
            let cached = self
                .store
                .lock()
                .unwrap()
                .data
                .last_list
                .get(&ActionKind::ListReposts)
                .cloned();
            match cached {
                Some(v) => v,
                None => self.collect_and_backup().await?,
            }
        } else {
            self.log("Step 1: backup before removing anything.");
            self.collect_and_backup().await?
        };
        let done = self.store.lock().unwrap().done(action);
        let mut queue = selection::build_queue(&items, &r.selection, &done);
        if let Some(only) = &r.only_ids {
            queue.retain(|i| only.contains(&i.id));
        }
        // "All", "all except the latest N" and "older than" also cover reposts
        // TikTok only shows later (the confirm dialog says so).
        let sweeps = action == ActionKind::RemoveRepost && !r.dry_run;
        if queue.len() > r.confirmed_max && !(sweeps && r.includes_late()) {
            self.log(format!(
                "The fresh list gives {} items but you confirmed {}; only doing {}.",
                queue.len(),
                r.confirmed_max,
                r.confirmed_max
            ));
            queue.truncate(r.confirmed_max);
        }
        self.log(format!(
            "{} {} {noun}(s): {}. Already done earlier (skipped): {}.",
            if r.dry_run { "Dry run for" } else { "Removing" },
            queue.len(),
            r.selection.describe(),
            done.len()
        ));
        self.last_run_ids = queue.iter().map(|i| i.id.clone()).collect();
        (self.out)(Ev::RunStarted {
            total: queue.len(),
            dry_run: r.dry_run,
        });

        let scope = Scope::new(&r, &items, &queue);
        let mut tally = Summary {
            dry_run: r.dry_run,
            ..Default::default()
        };
        let result = async {
            self.run_pass(&r, &tpl, queue, &mut tally).await?;
            if sweeps && tally.stopped_reason.is_none() {
                self.sweep(&r, &tpl, &scope, &mut tally).await?;
            }
            Ok(())
        }
        .await;
        self.log(format!(
            "Run finished: {} ok, {} failed, {} not started{}.",
            tally.ok,
            tally.failed,
            tally.not_started,
            tally
                .stopped_reason
                .as_ref()
                .map(|r| format!(" — {r}"))
                .unwrap_or_default()
        ));
        if !r.dry_run && !sweeps && tally.ok > 0 {
            self.log("Tip: press \"Verify\" to re-read the list and check what is still there.");
        }
        // Sent once, at the very end: the window shows Pause/Stop until then.
        (self.out)(Ev::Run(RunEvent::Finished(tally)));
        result
    }

    /// Send one queue through the run engine and add the result to `tally`.
    async fn run_pass(
        &mut self,
        r: &RunRequest,
        tpl: &template::RequestTemplate,
        queue: Vec<Item>,
        tally: &mut Summary,
    ) -> Result<()> {
        let spec = RunSpec {
            action: r.action,
            queue,
            dry_run: r.dry_run,
            concurrency: r.concurrency,
            throttle: ThrottleConfig {
                base_delay_ms: r.delay_ms,
                ..Default::default()
            },
            max_retries: 4,
        };
        let out = self.out.clone();
        let (ok, failed) = (tally.ok, tally.failed);
        let emit: runner::Emit = Arc::new(move |e| match e {
            RunEvent::Finished(_) => {}
            RunEvent::Progress(mut s) => {
                s.ok += ok;
                s.failed += failed;
                s.total += ok + failed;
                out(Ev::Run(RunEvent::Progress(s)));
            }
            e => out(Ev::Run(e)),
        });
        let s = runner::run(
            self.page()?,
            tpl.clone(),
            spec,
            self.store.clone(),
            self.ctrl.clone(),
            emit,
        )
        .await;
        tally.ok += s.ok;
        tally.failed += s.failed;
        tally.not_started = s.not_started;
        tally.stopped_reason = s.stopped_reason;
        Ok(())
    }

    /// TikTok does not always show every repost, so one look at the list is no
    /// proof. Re-read it and remove leftovers until several complete reads in a
    /// row show nothing that should be gone.
    async fn sweep(
        &mut self,
        r: &RunRequest,
        tpl: &template::RequestTemplate,
        scope: &Scope,
        tally: &mut Summary,
    ) -> Result<()> {
        if scope.is_empty() {
            return Ok(());
        }
        self.log("Checking for leftovers (TikTok sometimes hides reposts for a while)…");
        let mut tries: HashMap<String, u32> =
            scope.targets.iter().map(|id| (id.clone(), 1)).collect();
        let mut stuck: BTreeMap<String, Item> = BTreeMap::new();
        let mut clean = 0;
        let mut size = 0;
        for _ in 0..MAX_READS {
            let mut ctrl = self.ctrl.clone();
            if runner::sleep_ctrl(READ_PAUSE, &mut ctrl).await == Control::Stop
                || runner::wait_while_paused(&mut ctrl).await == Control::Stop
            {
                tally.stopped_reason = Some("stopped by you".into());
                return Ok(());
            }
            let list = self.collect().await?;
            size = list.items.len();
            let Some(left) = scope.leftovers(&list.items) else {
                continue; // too patchy to tell what may be removed
            };
            let (todo, given_up): (Vec<Item>, Vec<Item>) = left
                .into_iter()
                .partition(|i| tries.get(&i.id).copied().unwrap_or(0) < MAX_TRIES);
            stuck.extend(given_up.into_iter().map(|i| (i.id.clone(), i)));
            if todo.is_empty() {
                clean += usize::from(list.complete);
                if clean >= CLEAN_READS {
                    break;
                }
                continue;
            }
            clean = 0;
            self.log(format!("{} repost(s) still there, removing.", todo.len()));
            self.backup_reposts(&list.items)?;
            for i in &todo {
                *tries.entry(i.id.clone()).or_default() += 1;
                if !self.last_run_ids.contains(&i.id) {
                    self.last_run_ids.push(i.id.clone());
                }
            }
            self.run_pass(r, tpl, todo, tally).await?;
            if tally.stopped_reason.is_some() {
                return Ok(());
            }
        }
        {
            let mut s = self.store.lock().unwrap();
            for id in tries.keys() {
                if stuck.contains_key(id) {
                    s.unmark_done(r.action, id);
                    s.mark_failed(r.action, id, "still in your list after several removals");
                } else if clean >= CLEAN_READS {
                    // Not confirmed at the time, but it is gone.
                    s.mark_done(r.action, id);
                }
            }
            s.save()?;
        }
        if clean < CLEAN_READS {
            self.log("Could not confirm that everything is gone: TikTok's list keeps changing. Press \"Verify\" later.");
            return Ok(());
        }
        self.log(format!(
            "Checked {CLEAN_READS} times in a row: {} Your list now has {size} repost(s).",
            if stuck.is_empty() {
                "nothing left to remove.".to_string()
            } else {
                format!("{} could not be removed.", stuck.len())
            }
        ));
        (self.out)(Ev::Verified {
            action: r.action,
            still_there: stuck.into_values().collect(),
            list_size: size,
        });
        Ok(())
    }

    async fn verify(&mut self) -> Result<()> {
        // Everything the app ever tried to remove, not only the last run.
        // (Taken first: reading the list un-marks what is still there.)
        let targets: BTreeSet<String> = {
            let s = self.store.lock().unwrap();
            let mut t = s.done(ActionKind::RemoveRepost);
            t.extend(s.failed(ActionKind::RemoveRepost).into_keys());
            t
        };
        let items = self.collect().await?.items;
        let present: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
        let still: Vec<Item> = items
            .iter()
            .filter(|i| targets.contains(&i.id))
            .cloned()
            .collect();
        {
            let mut s = self.store.lock().unwrap();
            s.data
                .last_list
                .insert(ActionKind::ListReposts, items.clone());
            s.save()?;
        }
        let gone = targets
            .iter()
            .filter(|id| !present.contains(id.as_str()))
            .count();
        self.log(format!(
            "Verify: {} of {} targeted repost(s) are gone, {} still there. Your list now has {} repost(s).",
            gone,
            targets.len(),
            still.len(),
            items.len()
        ));
        (self.out)(Ev::Collected(items.clone()));
        (self.out)(Ev::Verified {
            action: ActionKind::RemoveRepost,
            still_there: still,
            list_size: items.len(),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PreparedRequest, RawResponse};
    use async_trait::async_trait;

    /// A TikTok account whose list and remove answers can misbehave.
    #[derive(Default)]
    struct Fake {
        items: Mutex<Vec<String>>,
        /// Ids hidden from the list for this many more full reads.
        hidden: Mutex<HashMap<String, usize>>,
        /// Answer this many removals of an id with OK without removing it.
        ignore: Mutex<HashMap<String, usize>>,
        /// Page 2 is empty (but "more" follows) this many times.
        empty_page: Mutex<usize>,
        /// Removals work but are answered with an HTML page.
        no_confirmation: bool,
        removed: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl TikTokPage for Fake {
        async fn whoami(&self) -> Result<WhoAmI> {
            Ok(WhoAmI::default())
        }
        async fn seq(&self) -> Result<u64> {
            Ok(0)
        }
        async fn since(&self, _: u64) -> Result<Vec<Captured>> {
            Ok(vec![])
        }
        async fn captcha_visible(&self) -> Result<bool> {
            Ok(false)
        }
        async fn send(&self, req: &PreparedRequest) -> Result<RawResponse> {
            let u = url::Url::parse(&req.url).unwrap();
            let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
            let mut items = self.items.lock().unwrap();
            let text = if u.path().contains("delete") {
                let id = &q["item_id"];
                self.removed.lock().unwrap().push(id.clone());
                match self.ignore.lock().unwrap().get_mut(id) {
                    Some(n) if *n > 0 => *n -= 1,
                    _ => items.retain(|i| i != id),
                }
                if self.no_confirmation {
                    "<html></html>".to_string()
                } else {
                    r#"{"status_code":0}"#.to_string()
                }
            } else {
                let cur: usize = q["cursor"].parse().unwrap();
                let mut hidden = self.hidden.lock().unwrap();
                let vis: Vec<&String> = items
                    .iter()
                    .filter(|i| hidden.get(*i).is_none_or(|n| *n == 0))
                    .collect();
                let more = cur + 3 < vis.len();
                let mut empty = self.empty_page.lock().unwrap();
                let page: Vec<_> = if cur == 3 && *empty > 0 {
                    *empty -= 1;
                    vec![]
                } else {
                    vis.iter().skip(cur).take(3).collect()
                };
                let skipped = page.is_empty() && more;
                let page: Vec<_> = page
                    .into_iter()
                    .map(|i| serde_json::json!({"id": i, "createTime": 1}))
                    .collect();
                if !more {
                    hidden.values_mut().for_each(|n| *n = n.saturating_sub(1));
                }
                let next = if skipped { cur } else { cur + 3 };
                serde_json::json!({"statusCode": 0, "itemList": page,
                    "cursor": next.to_string(), "hasMore": more})
                .to_string()
            };
            Ok(RawResponse {
                status: 200,
                text,
                ..Default::default()
            })
        }
    }

    fn id(n: usize) -> String {
        (10_000_000 + n).to_string()
    }
    fn ids(n: impl IntoIterator<Item = usize>) -> Vec<String> {
        n.into_iter().map(id).collect()
    }

    struct Bench {
        w: Worker,
        fake: Arc<Fake>,
        ev: Arc<Mutex<Vec<Ev>>>,
        _dir: tempfile::TempDir,
        _ctrl: watch::Sender<Control>,
    }

    fn bench(fake: Fake) -> Bench {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            data: dir.path().to_path_buf(),
        };
        let mut store = Store::open(paths.state()).unwrap();
        for (action, url) in [
            (
                ActionKind::ListReposts,
                "https://www.tiktok.com/api/repost/item_list/?count=3&cursor=0",
            ),
            (
                ActionKind::RemoveRepost,
                "https://www.tiktok.com/tiktok/v1/upvote/delete?item_id={{ITEM_ID}}",
            ),
        ] {
            store.data.templates.insert(
                action,
                template::RequestTemplate {
                    action,
                    transport: "fetch".into(),
                    method: "GET".into(),
                    url: url.into(),
                    headers: Default::default(),
                    body: None,
                    example_id: None,
                    learned_at: Default::default(),
                },
            );
        }
        let fake = Arc::new(fake);
        let ev = Arc::new(Mutex::new(vec![]));
        let sink = ev.clone();
        let (tx, rx) = watch::channel(Control::Run);
        let w = Worker {
            paths,
            store: Arc::new(Mutex::new(store)),
            out: Arc::new(move |e| sink.lock().unwrap().push(e)),
            page: Some(fake.clone()),
            who: Some(WhoAmI {
                logged_in: true,
                ..Default::default()
            }),
            learn_seq: None,
            ctrl: rx,
            last_run_ids: vec![],
            log_file: None,
            signer_noted: false,
            open_videos: false,
            diag_logged: 0,
        };
        Bench {
            w,
            fake,
            ev,
            _dir: dir,
            _ctrl: tx,
        }
    }

    fn req(range: Range, confirmed_max: usize) -> RunRequest {
        RunRequest {
            action: ActionKind::RemoveRepost,
            selection: Selection {
                range,
                ..Default::default()
            },
            dry_run: false,
            concurrency: 1,
            delay_ms: 1,
            confirmed_max,
            only_ids: None,
        }
    }

    impl Bench {
        fn left(&self) -> Vec<String> {
            self.fake.items.lock().unwrap().clone()
        }
        fn verified(&self) -> Option<usize> {
            self.ev.lock().unwrap().iter().find_map(|e| match e {
                Ev::Verified { still_there, .. } => Some(still_there.len()),
                _ => None,
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_page_does_not_end_the_list() {
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..7)),
            empty_page: Mutex::new(2),
            ..Default::default()
        });
        let l = b.w.collect().await.unwrap();
        assert_eq!((l.items.len(), l.complete), (7, true));
    }

    #[tokio::test(start_paused = true)]
    async fn reposts_that_show_up_late_are_removed_too() {
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..7)),
            hidden: Mutex::new([(id(5), 3)].into()),
            ..Default::default()
        });
        // 6 are visible and confirmed; the 7th appears two reads later.
        b.w.run(req(Range::All, 6)).await.unwrap();
        assert!(b.left().is_empty());
        assert_eq!(b.verified(), Some(0));
        let ev = b.ev.lock().unwrap();
        let finished = |e: &Ev| matches!(e, Ev::Run(RunEvent::Finished(_)));
        assert_eq!(ev.iter().filter(|e| finished(e)).count(), 1);
        assert!(finished(ev.last().unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn wrongly_confirmed_removals_are_repeated_then_reported() {
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..4)),
            ignore: Mutex::new([(id(1), 1), (id(2), 99)].into()),
            ..Default::default()
        });
        b.w.run(req(Range::All, 4)).await.unwrap();
        assert_eq!(b.left(), ids([2]));
        assert_eq!(b.verified(), Some(1));
        let n = |i| {
            let r = b.fake.removed.lock().unwrap();
            r.iter().filter(|x| **x == id(i)).count()
        };
        assert_eq!((n(0), n(1), n(2)), (1, 2, 3));
        let s = b.w.store.lock().unwrap();
        assert!(!s.done(ActionKind::RemoveRepost).contains(&id(2)));
        assert!(s.failed(ActionKind::RemoveRepost).contains_key(&id(2)));
    }

    #[tokio::test(start_paused = true)]
    async fn unconfirmed_but_gone_counts_as_done() {
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..2)),
            no_confirmation: true,
            ..Default::default()
        });
        b.w.run(req(Range::All, 2)).await.unwrap();
        let s = b.w.store.lock().unwrap();
        assert_eq!(s.done(ActionKind::RemoveRepost).len(), 2);
        assert!(s.failed(ActionKind::RemoveRepost).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn keep_latest_never_touches_newer_late_ones() {
        // Newest first. Keep 2: 0 is hidden at first, so 1 and 2 are kept.
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..7)),
            hidden: Mutex::new([(id(0), 2), (id(5), 3)].into()),
            ..Default::default()
        });
        b.w.run(req(Range::SkipLatest(2), 3)).await.unwrap();
        assert_eq!(b.left(), ids(0..3), "late old one gone, late new one kept");
        assert_eq!(b.verified(), Some(0));
    }

    #[tokio::test(start_paused = true)]
    async fn keep_latest_is_not_confirmed_while_a_kept_one_is_missing() {
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..4)),
            ..Default::default()
        });
        let r = req(Range::SkipLatest(2), 2);
        let all: Vec<Item> = ids(0..4)
            .into_iter()
            .map(|id| Item {
                id,
                ..Default::default()
            })
            .collect();
        let scope = Scope::new(&r, &all, &all[2..]);
        // 1 (kept) is missing: 9 could be newer than it.
        let late = Item {
            id: id(9),
            ..Default::default()
        };
        assert!(scope.leftovers(&[all[0].clone(), late]).is_none());
        b.w.run(r).await.unwrap();
        assert_eq!(b.left(), ids(0..2));
    }

    #[tokio::test(start_paused = true)]
    async fn first_n_removes_only_those() {
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..7)),
            hidden: Mutex::new([(id(6), 2)].into()),
            ..Default::default()
        });
        b.w.run(req(Range::FirstN(2), 2)).await.unwrap();
        // Oldest first: 5 and 4 were the oldest visible ones.
        assert_eq!(b.left(), ids([0, 1, 2, 3, 6]));
    }

    #[tokio::test(start_paused = true)]
    async fn verify_covers_everything_ever_removed() {
        let mut b = bench(Fake {
            items: Mutex::new(ids(0..3)),
            ..Default::default()
        });
        {
            let mut s = b.w.store.lock().unwrap();
            s.mark_done(ActionKind::RemoveRepost, &id(1));
        }
        b.w.last_run_ids = ids([8]);
        b.w.verify().await.unwrap();
        assert_eq!(b.verified(), Some(1));
        let s = b.w.store.lock().unwrap();
        assert!(s.done(ActionKind::RemoveRepost).is_empty());
    }
}
