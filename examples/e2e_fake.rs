//! End-to-end run of the vertical slice against the FAKE TikTok server in
//! `dev/fake_tiktok/` (no real account involved). See dev/fake_tiktok/README.md.
//!
//! It drives the same worker the window uses, and plays the "user" by
//! clicking in the fake page through a second DevTools connection.

use chromiumoxide::Browser;
use futures::StreamExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiktok_wiper::model::ActionKind;
use tiktok_wiper::paths::Paths;
use tiktok_wiper::runner::{Control, RunEvent};
use tiktok_wiper::selection::{Range, Selection};
use tiktok_wiper::store::Store;
use tiktok_wiper::worker::{self, Cmd, Ev, Handle, RunRequest};

fn wait_for(h: &Handle, what: &str, mut pred: impl FnMut(&Ev) -> bool) -> Vec<Ev> {
    let mut seen = vec![];
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if let Ok(ev) = h.ev.recv_timeout(Duration::from_millis(200)) {
            match &ev {
                Ev::Log(l) => println!("  log: {l}"),
                Ev::Run(RunEvent::Log(l)) => println!("  run: {l}"),
                Ev::Run(RunEvent::Item {
                    item,
                    outcome,
                    dry_run,
                }) => println!("  item {} {:?} dry={dry_run}", item.id, outcome),
                _ => {}
            }
            let hit = pred(&ev);
            seen.push(ev);
            if hit {
                return seen;
            }
        }
    }
    panic!("timed out waiting for {what}");
}

async fn user_eval(port: u16, js: &str) {
    let ws = tiktok_wiper::browser::wait_for_ws_url(port, Duration::from_secs(5)).unwrap();
    let (mut b, mut hd) = Browser::connect(ws).await.unwrap();
    let t = tokio::spawn(async move { while hd.next().await.is_some() {} });
    let _ = b.fetch_targets().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for p in b.pages().await.unwrap() {
        if p.url()
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
            .contains("tiktok.com")
        {
            p.evaluate(js).await.unwrap();
            break;
        }
    }
    t.abort();
}

fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(9334);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        data: dir.path().to_path_buf(),
    };
    let store = Arc::new(Mutex::new(Store::open(paths.state()).unwrap()));
    store.lock().unwrap().data.settings.debug_port = port;
    let h = worker::spawn(paths.clone(), store.clone(), Arc::new(|| {}));

    println!("== connect + login");
    h.cmd.send(Cmd::Connect).unwrap();
    wait_for(&h, "login", |e| matches!(e, Ev::Login(w) if w.logged_in));

    println!("== teach reposts list");
    h.cmd
        .send(Cmd::StartLearn(ActionKind::ListReposts))
        .unwrap();
    wait_for(&h, "learn start", |e| matches!(e, Ev::LearnStarted(_)));
    rt.block_on(user_eval(port, "openReposts()"));
    h.cmd
        .send(Cmd::FinishLearn(ActionKind::ListReposts))
        .unwrap();
    let evs = wait_for(&h, "candidates", |e| matches!(e, Ev::LearnCandidates(..)));
    let Some(Ev::LearnCandidates(_, c)) = evs.last() else {
        unreachable!()
    };
    println!("  best: {} {}", c[0].captured.method, c[0].captured.url);
    h.cmd
        .send(Cmd::SaveTemplate {
            action: ActionKind::ListReposts,
            captured: c[0].captured.clone(),
            item_id: None,
        })
        .unwrap();
    wait_for(&h, "saved", |e| matches!(e, Ev::TemplateSaved(_)));

    println!("== read all + backup");
    h.cmd.send(Cmd::Collect).unwrap();
    let evs = wait_for(&h, "collected", |e| matches!(e, Ev::Collected(_)));
    let n = evs
        .iter()
        .find_map(|e| {
            if let Ev::Collected(v) = e {
                Some(v.len())
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(n, 7, "all 7 fake reposts read across 3 pages");

    println!("== teach remove repost (user un-reposts the newest one)");
    h.cmd
        .send(Cmd::StartLearn(ActionKind::RemoveRepost))
        .unwrap();
    wait_for(&h, "learn start", |e| matches!(e, Ev::LearnStarted(_)));
    rt.block_on(user_eval(port, "unrepost('7300000000000000001')"));
    h.cmd
        .send(Cmd::FinishLearn(ActionKind::RemoveRepost))
        .unwrap();
    let evs = wait_for(&h, "candidates", |e| matches!(e, Ev::LearnCandidates(..)));
    let Some(Ev::LearnCandidates(_, c)) = evs.last() else {
        unreachable!()
    };
    println!(
        "  best: {} {} ids={:?}",
        c[0].captured.method, c[0].captured.url, c[0].ids
    );
    assert_eq!(c[0].ids[0], "7300000000000000001");
    h.cmd
        .send(Cmd::SaveTemplate {
            action: ActionKind::RemoveRepost,
            captured: c[0].captured.clone(),
            item_id: Some(c[0].ids[0].clone()),
        })
        .unwrap();
    wait_for(&h, "saved", |e| matches!(e, Ev::TemplateSaved(_)));
    println!(
        "  template: {:?}",
        store
            .lock()
            .unwrap()
            .data
            .templates
            .get(&ActionKind::RemoveRepost)
            .map(|t| (&t.url, &t.body))
    );

    let first3 = Selection {
        range: Range::FirstN(3),
        ..Default::default()
    };
    println!("== dry run, first 3");
    h.ctrl.send(Control::Run).unwrap();
    h.cmd
        .send(Cmd::Run(RunRequest {
            selection: first3.clone(),
            dry_run: true,
            concurrency: 1,
            delay_ms: 100,
            confirmed_max: 3,
            only_ids: None,
        }))
        .unwrap();
    wait_for(&h, "finished", |e| {
        matches!(e, Ev::Run(RunEvent::Finished(_)))
    });

    println!("== real run, first 3");
    h.cmd
        .send(Cmd::Run(RunRequest {
            selection: first3,
            dry_run: false,
            concurrency: 1,
            delay_ms: 100,
            confirmed_max: 3,
            only_ids: None,
        }))
        .unwrap();
    let evs = wait_for(&h, "finished", |e| {
        matches!(e, Ev::Run(RunEvent::Finished(_)))
    });
    let Some(Ev::Run(RunEvent::Finished(s))) = evs.last() else {
        unreachable!()
    };
    println!("  summary: {s:?}");
    assert_eq!((s.ok, s.failed), (3, 0));

    println!("== verify");
    h.cmd.send(Cmd::Verify).unwrap();
    let evs = wait_for(&h, "verified", |e| matches!(e, Ev::Verified { .. }));
    let Some(Ev::Verified {
        still_there,
        list_size,
    }) = evs.last()
    else {
        unreachable!()
    };
    assert!(still_there.is_empty());
    assert_eq!(*list_size, 3, "7 - 1 (taught) - 3 (run) = 3 left");
    let backups = std::fs::read_dir(paths.backups()).unwrap().count();
    println!("== OK. backups written: {backups} files");
}
