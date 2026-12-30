//! The run engine: takes a queue of items and replays a learned action for
//! each one, with adaptive throttling, pause/stop, captcha handling and
//! resumable progress.

use crate::listing;
use crate::model::{ActionKind, Item, RawResponse};
use crate::page::TikTokPage;
use crate::stats::{Snapshot, Stats};
use crate::store::Store;
use crate::template::RequestTemplate;
use crate::throttle::{Signal, Throttle, ThrottleConfig, Verdict};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Run,
    Pause,
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Ok,
    Failed(String),
    RateLimited(String),
    Captcha,
}

/// Decide what a response means.
pub fn classify(r: &RawResponse) -> Outcome {
    if let Some(e) = &r.error
        && r.status == 0
    {
        return Outcome::Failed(format!("network: {e}"));
    }
    // The bridge noticed an empty answer it could not fix (see ttw.js).
    if let Some(e) = &r.error
        && r.text.trim().is_empty()
    {
        return Outcome::Failed(e.clone());
    }
    let lower = r.text.to_ascii_lowercase();
    if lower.contains("captcha")
        || lower.contains("\"verify_event\"")
        || lower.contains("verifycenter")
    {
        return Outcome::Captcha;
    }
    if r.status == 429 {
        return Outcome::RateLimited("HTTP 429 (too many requests)".into());
    }
    if r.status >= 500 {
        return Outcome::RateLimited(format!("HTTP {} (server busy)", r.status));
    }
    if r.status >= 400 {
        return Outcome::Failed(format!("HTTP {}", r.status));
    }
    // Only TikTok's own JSON answer counts as a confirmation: a blank answer or
    // an HTML page says nothing about whether the item is gone.
    let Some(v) = serde_json::from_str::<serde_json::Value>(&r.text)
        .ok()
        .filter(|v| v.is_object())
    else {
        return Outcome::Failed("TikTok did not confirm it (blank or unreadable answer)".into());
    };
    {
        let code = listing::status_code(&v);
        if code != 0 {
            let msg = listing::status_msg(&v).unwrap_or_default();
            // 10000-ish / "too frequent" style answers are rate limits.
            let m = msg.to_ascii_lowercase();
            if m.contains("frequent")
                || m.contains("too many")
                || m.contains("limit")
                || m.contains("try again later")
            {
                return Outcome::RateLimited(format!("status_code {code}: {msg}"));
            }
            return Outcome::Failed(format!("status_code {code}: {msg}"));
        }
    }
    Outcome::Ok
}

#[derive(Debug, Clone)]
pub enum RunEvent {
    Log(String),
    Item {
        item: Item,
        outcome: Outcome,
        dry_run: bool,
    },
    Progress(Snapshot),
    /// Captcha on screen: the run is paused until Control::Run.
    CaptchaPaused,
    Finished(Summary),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub ok: usize,
    pub failed: usize,
    pub not_started: usize,
    pub stopped_reason: Option<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct RunSpec {
    pub action: ActionKind,
    pub queue: Vec<Item>,
    pub dry_run: bool,
    pub concurrency: usize,
    pub throttle: ThrottleConfig,
    /// Retries per item for rate limits / captcha before it counts as failed.
    pub max_retries: u32,
}

pub type Emit = Arc<dyn Fn(RunEvent) + Send + Sync>;

pub(crate) async fn wait_while_paused(ctrl: &mut watch::Receiver<Control>) -> Control {
    loop {
        let c = *ctrl.borrow_and_update();
        if c != Control::Pause {
            return c;
        }
        if ctrl.changed().await.is_err() {
            return Control::Stop;
        }
    }
}

/// Sleep, but wake early on Stop. Returns the control state afterwards.
pub(crate) async fn sleep_ctrl(d: Duration, ctrl: &mut watch::Receiver<Control>) -> Control {
    if d.is_zero() {
        return *ctrl.borrow();
    }
    let deadline = Instant::now() + d;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return *ctrl.borrow(),
            r = ctrl.changed() => {
                if r.is_err() || *ctrl.borrow() == Control::Stop { return Control::Stop; }
            }
        }
    }
}

pub async fn run(
    page: Arc<dyn TikTokPage>,
    template: RequestTemplate,
    spec: RunSpec,
    store: Arc<Mutex<Store>>,
    mut ctrl: watch::Receiver<Control>,
    emit: Emit,
) -> Summary {
    let started = Instant::now();
    let now = || started.elapsed().as_secs_f64();
    let mut stats = Stats::new(spec.queue.len());
    let mut summary = Summary {
        dry_run: spec.dry_run,
        ..Default::default()
    };

    if spec.dry_run {
        emit(RunEvent::Log(format!(
            "DRY RUN — nothing is sent. {} item(s) would be processed:",
            spec.queue.len()
        )));
        for item in &spec.queue {
            stats.record(true, now());
            emit(RunEvent::Item {
                item: item.clone(),
                outcome: Outcome::Ok,
                dry_run: true,
            });
        }
        summary.ok = spec.queue.len();
        emit(RunEvent::Progress(stats.snapshot(now(), 0)));
        emit(RunEvent::Finished(summary.clone()));
        return summary;
    }

    let mut throttle = Throttle::new(spec.throttle);
    let mut queue: VecDeque<Item> = spec.queue.into();
    let mut retries: HashMap<String, u32> = HashMap::new();
    let mut inflight: JoinSet<(Item, Outcome)> = JoinSet::new();
    let concurrency = spec.concurrency.max(1);
    let mut first = true;
    let mut stop_reason: Option<String> = None;

    'outer: loop {
        // Launch as many as allowed.
        while stop_reason.is_none() && inflight.len() < concurrency && !queue.is_empty() {
            if wait_while_paused(&mut ctrl).await == Control::Stop {
                stop_reason = Some("stopped by you".into());
                break;
            }
            if !first {
                if sleep_ctrl(throttle.delay(), &mut ctrl).await == Control::Stop {
                    stop_reason = Some("stopped by you".into());
                    break;
                }
                if *ctrl.borrow() == Control::Pause {
                    continue;
                }
            }
            first = false;
            let item = queue.pop_front().expect("checked non-empty");
            let req = template.prepare_item(&item);
            let p = page.clone();
            inflight.spawn(async move {
                let outcome = match p.send(&req).await {
                    Ok(r) => {
                        let o = classify(&r);
                        if o == Outcome::Ok && p.captcha_visible().await.unwrap_or(false) {
                            Outcome::Captcha
                        } else {
                            o
                        }
                    }
                    Err(e) => Outcome::Failed(format!("bridge error: {e}")),
                };
                (item, outcome)
            });
        }

        let Some(joined) = inflight.join_next().await else {
            break 'outer;
        };
        let Ok((item, outcome)) = joined else {
            continue;
        };

        let signal = match &outcome {
            Outcome::Ok => {
                stats.record(true, now());
                summary.ok += 1;
                let mut s = store.lock().unwrap();
                s.mark_done(spec.action, &item.id);
                let _ = s.save();
                Some(Signal::Success)
            }
            Outcome::Captcha => {
                // Put it back, pause, and wait for the user to solve it.
                queue.push_front(item.clone());
                emit(RunEvent::Log("TikTok is showing a captcha / verification. The run is PAUSED. Solve it in the browser window, then press Continue.".into()));
                emit(RunEvent::CaptchaPaused);
                None
            }
            Outcome::RateLimited(why) => {
                let n = retries.entry(item.id.clone()).or_insert(0);
                *n += 1;
                if *n <= spec.max_retries {
                    queue.push_front(item.clone());
                    emit(RunEvent::Log(format!(
                        "slowing down: {why} — will retry {}",
                        item.id
                    )));
                } else {
                    stats.record(false, now());
                    summary.failed += 1;
                    let mut s = store.lock().unwrap();
                    s.mark_failed(spec.action, &item.id, why);
                    let _ = s.save();
                }
                Some(Signal::RateLimited)
            }
            Outcome::Failed(why) => {
                stats.record(false, now());
                summary.failed += 1;
                let mut s = store.lock().unwrap();
                s.mark_failed(spec.action, &item.id, why);
                let _ = s.save();
                Some(Signal::Failure)
            }
        };
        let captcha = outcome == Outcome::Captcha;
        emit(RunEvent::Item {
            item,
            outcome,
            dry_run: false,
        });

        if let Some(sig) = signal {
            let before = throttle.delay_ms();
            if let Verdict::Stop(why) = throttle.on(sig) {
                emit(RunEvent::Log(why.clone()));
                stop_reason = Some(why);
            } else if throttle.delay_ms() > before {
                emit(RunEvent::Log(format!(
                    "TikTok pushed back — waiting {:.1}s between requests now",
                    throttle.delay_ms() as f64 / 1000.0
                )));
            }
        }
        if captcha {
            // Wait for the user to press Continue (a fresh `Run`) or Stop.
            ctrl.borrow_and_update();
            loop {
                if ctrl.changed().await.is_err() {
                    stop_reason.get_or_insert_with(|| "stopped".into());
                    break;
                }
                match *ctrl.borrow() {
                    Control::Run => break,
                    Control::Stop => {
                        stop_reason.get_or_insert_with(|| "stopped by you".into());
                        break;
                    }
                    Control::Pause => {}
                }
            }
        }
        emit(RunEvent::Progress(
            stats.snapshot(now(), throttle.delay_ms()),
        ));

        if stop_reason.is_some() && inflight.is_empty() {
            break;
        }
    }

    summary.not_started = queue.len();
    summary.stopped_reason = stop_reason;
    emit(RunEvent::Progress(
        stats.snapshot(now(), throttle.delay_ms()),
    ));
    emit(RunEvent::Finished(summary.clone()));
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Captured, PreparedRequest, WhoAmI};
    use crate::template::templatize;
    use async_trait::async_trait;
    use std::collections::BTreeMap;

    /// A fake TikTok tab: answers each send from a script keyed by item id.
    struct MockPage {
        /// id → list of responses, used in order (last one repeats).
        script: Mutex<HashMap<String, VecDeque<RawResponse>>>,
        sent: Mutex<Vec<String>>,
    }

    impl MockPage {
        fn new() -> Self {
            Self {
                script: Mutex::new(HashMap::new()),
                sent: Mutex::new(vec![]),
            }
        }
        fn on(self, id: &str, responses: Vec<RawResponse>) -> Self {
            self.script
                .lock()
                .unwrap()
                .insert(id.into(), responses.into());
            self
        }
        fn sent(&self) -> Vec<String> {
            self.sent.lock().unwrap().clone()
        }
    }

    fn ok() -> RawResponse {
        RawResponse {
            status: 200,
            text: r#"{"status_code":0}"#.into(),
            error: None,
            signed: false,
        }
    }
    fn r429() -> RawResponse {
        RawResponse {
            status: 429,
            text: String::new(),
            error: None,
            signed: false,
        }
    }
    fn bad() -> RawResponse {
        RawResponse {
            status: 200,
            text: r#"{"status_code":8,"status_msg":"no"}"#.into(),
            error: None,
            signed: false,
        }
    }
    fn captcha() -> RawResponse {
        RawResponse {
            status: 200,
            text: r#"{"code":"captcha required"}"#.into(),
            error: None,
            signed: false,
        }
    }

    #[async_trait]
    impl TikTokPage for MockPage {
        async fn whoami(&self) -> anyhow::Result<WhoAmI> {
            Ok(WhoAmI::default())
        }
        async fn seq(&self) -> anyhow::Result<u64> {
            Ok(0)
        }
        async fn since(&self, _: u64) -> anyhow::Result<Vec<Captured>> {
            Ok(vec![])
        }
        async fn send(&self, req: &PreparedRequest) -> anyhow::Result<RawResponse> {
            let id = url::Url::parse(&req.url)
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "item_id")
                .unwrap()
                .1
                .into_owned();
            self.sent.lock().unwrap().push(id.clone());
            let mut s = self.script.lock().unwrap();
            let q = s.entry(id).or_insert_with(|| VecDeque::from([ok()]));
            Ok(if q.len() > 1 {
                q.pop_front().unwrap()
            } else {
                q.front().cloned().unwrap()
            })
        }
        async fn captcha_visible(&self) -> anyhow::Result<bool> {
            Ok(false)
        }
    }

    fn template() -> RequestTemplate {
        let c = Captured {
            seq: 1,
            ts: 0.0,
            transport: "fetch".into(),
            method: "POST".into(),
            url: "https://www.tiktok.com/tiktok/v1/upvote/delete?item_id=7000000000000000000&aid=1988".into(),
            headers: BTreeMap::new(),
            body: None,
            status: Some(200),
            response_preview: None,
            page_url: String::new(),
        };
        templatize(ActionKind::RemoveRepost, &c, "7000000000000000000").unwrap()
    }

    fn item(id: &str, pos: usize) -> Item {
        Item {
            id: id.into(),
            author: "a".into(),
            description: String::new(),
            url: String::new(),
            position: pos,
            create_time: None,
            parent_id: None,
        }
    }

    fn spec(ids: &[&str], dry: bool, conc: usize) -> RunSpec {
        RunSpec {
            action: ActionKind::RemoveRepost,
            queue: ids.iter().enumerate().map(|(i, id)| item(id, i)).collect(),
            dry_run: dry,
            concurrency: conc,
            throttle: ThrottleConfig {
                base_delay_ms: 10,
                min_backoff_ms: 50,
                ..Default::default()
            },
            max_retries: 3,
        }
    }

    fn store() -> (tempfile::TempDir, Arc<Mutex<Store>>) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path().join("s.json")).unwrap();
        (d, Arc::new(Mutex::new(s)))
    }

    fn collect() -> (Emit, Arc<Mutex<Vec<RunEvent>>>) {
        let ev = Arc::new(Mutex::new(vec![]));
        let e2 = ev.clone();
        (Arc::new(move |e| e2.lock().unwrap().push(e)), ev)
    }

    #[tokio::test(start_paused = true)]
    async fn dry_run_sends_nothing_and_marks_nothing() {
        let page = Arc::new(MockPage::new());
        let (_d, st) = store();
        let (_tx, rx) = watch::channel(Control::Run);
        let (emit, _) = collect();
        let s = run(
            page.clone(),
            template(),
            spec(&["11111111", "22222222", "33333333"], true, 1),
            st.clone(),
            rx,
            emit,
        )
        .await;
        assert_eq!(s.ok, 3);
        assert!(page.sent().is_empty());
        assert!(st.lock().unwrap().done(ActionKind::RemoveRepost).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn real_run_processes_in_order_and_persists() {
        let page = Arc::new(MockPage::new().on("22222222", vec![bad()]));
        let (_d, st) = store();
        let (_tx, rx) = watch::channel(Control::Run);
        let (emit, _) = collect();
        let s = run(
            page.clone(),
            template(),
            spec(&["11111111", "22222222", "33333333"], false, 1),
            st.clone(),
            rx,
            emit,
        )
        .await;
        assert_eq!(page.sent(), ["11111111", "22222222", "33333333"]);
        assert_eq!((s.ok, s.failed), (2, 1));
        let st = st.lock().unwrap();
        assert_eq!(
            st.done(ActionKind::RemoveRepost),
            ["11111111".to_string(), "33333333".to_string()].into()
        );
        assert!(st.failed(ActionKind::RemoveRepost)["22222222"].contains("status_code 8"));
        // The file on disk has it too (resume after a crash).
        let again = Store::open(st.path()).unwrap();
        assert_eq!(again.done(ActionKind::RemoveRepost).len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limit_is_retried_then_succeeds() {
        let page = Arc::new(MockPage::new().on("11111111", vec![r429(), r429(), ok()]));
        let (_d, st) = store();
        let (_tx, rx) = watch::channel(Control::Run);
        let (emit, _) = collect();
        let s = run(
            page.clone(),
            template(),
            spec(&["11111111", "22222222"], false, 1),
            st,
            rx,
            emit,
        )
        .await;
        assert_eq!(s.ok, 2);
        assert_eq!(
            page.sent(),
            ["11111111", "11111111", "11111111", "22222222"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn hard_stop_after_failure_streak() {
        let ids: Vec<String> = (0..20).map(|i| format!("{}", 10_000_000 + i)).collect();
        let mut page = MockPage::new();
        for id in &ids {
            page = page.on(id, vec![bad()]);
        }
        let page = Arc::new(page);
        let (_d, st) = store();
        let (_tx, rx) = watch::channel(Control::Run);
        let (emit, _) = collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let s = run(
            page.clone(),
            template(),
            spec(&refs, false, 1),
            st,
            rx,
            emit,
        )
        .await;
        assert_eq!(s.failed, 8);
        assert_eq!(s.not_started, 12);
        assert!(s.stopped_reason.unwrap().contains("in a row"));
    }

    #[tokio::test(start_paused = true)]
    async fn stop_button_stops_and_resume_continues() {
        let page = Arc::new(MockPage::new());
        let (_d, st) = store();
        let (tx, rx) = watch::channel(Control::Run);
        let (emit, _) = collect();
        // Stop after the first item is done.
        let tx2 = tx.clone();
        let emit_stop: Emit = Arc::new(move |e| {
            if let RunEvent::Item { .. } = e {
                let _ = tx2.send(Control::Stop);
            }
            emit(e);
        });
        let ids = ["11111111", "22222222", "33333333"];
        let s = run(
            page.clone(),
            template(),
            spec(&ids, false, 1),
            st.clone(),
            rx,
            emit_stop,
        )
        .await;
        assert_eq!(s.ok, 1);
        assert_eq!(s.not_started, 2);

        // Restart with the same selection: done ids are filtered out by build_queue.
        let all: Vec<Item> = ids.iter().enumerate().map(|(i, id)| item(id, i)).collect();
        let done = st.lock().unwrap().done(ActionKind::RemoveRepost);
        let newest_first = crate::selection::Selection {
            order: crate::selection::Order::NewestFirst,
            ..Default::default()
        };
        let q = crate::selection::build_queue(&all, &newest_first, &done);
        assert_eq!(
            q.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["22222222", "33333333"]
        );
        let (_tx, rx) = watch::channel(Control::Run);
        let (emit, _) = collect();
        let mut sp = spec(&[], false, 1);
        sp.queue = q;
        let s = run(page.clone(), template(), sp, st.clone(), rx, emit).await;
        assert_eq!(s.ok, 2);
        assert_eq!(page.sent(), ["11111111", "22222222", "33333333"]);
    }

    #[tokio::test(start_paused = true)]
    async fn captcha_pauses_until_continue() {
        let page = Arc::new(MockPage::new().on("11111111", vec![captcha(), ok()]));
        let (_d, st) = store();
        let (tx, rx) = watch::channel(Control::Run);
        let (emit, events) = collect();
        let tx2 = tx.clone();
        let emit2: Emit = Arc::new(move |e| {
            if let RunEvent::CaptchaPaused = e {
                // The GUI sets Pause, the user solves it, then presses Continue.
                let tx3 = tx2.clone();
                tokio::spawn(async move {
                    let _ = tx3.send(Control::Pause);
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    let _ = tx3.send(Control::Run);
                });
            }
            emit(e);
        });
        let s = run(
            page.clone(),
            template(),
            spec(&["11111111", "22222222"], false, 1),
            st,
            rx,
            emit2,
        )
        .await;
        assert_eq!(s.ok, 2);
        assert_eq!(page.sent(), ["11111111", "11111111", "22222222"]);
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, RunEvent::CaptchaPaused))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn concurrency_processes_everything_once() {
        let page = Arc::new(MockPage::new());
        let (_d, st) = store();
        let (_tx, rx) = watch::channel(Control::Run);
        let (emit, _) = collect();
        let ids: Vec<String> = (0..25).map(|i| format!("{}", 20_000_000 + i)).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let s = run(
            page.clone(),
            template(),
            spec(&refs, false, 4),
            st,
            rx,
            emit,
        )
        .await;
        assert_eq!(s.ok, 25);
        let mut sent = page.sent();
        sent.sort();
        assert_eq!(sent, ids);
    }

    #[test]
    fn classify_responses() {
        assert_eq!(classify(&ok()), Outcome::Ok);
        assert!(matches!(classify(&r429()), Outcome::RateLimited(_)));
        assert!(matches!(classify(&bad()), Outcome::Failed(_)));
        assert_eq!(classify(&captcha()), Outcome::Captcha);
        assert!(matches!(
            classify(&RawResponse {
                status: 200,
                text: r#"{"status_code":1,"status_msg":"Too frequent, try again later"}"#.into(),
                error: None,
                signed: false
            }),
            Outcome::RateLimited(_)
        ));
        for text in ["", "<html></html>", "null"] {
            assert!(
                matches!(
                    classify(&RawResponse {
                        status: 200,
                        text: text.into(),
                        error: None,
                        signed: false
                    }),
                    Outcome::Failed(_)
                ),
                "not a confirmation: {text:?}"
            );
        }
        assert!(matches!(
            classify(&RawResponse {
                status: 0,
                text: String::new(),
                error: Some("x".into()),
                signed: false
            }),
            Outcome::Failed(_)
        ));
    }
}
