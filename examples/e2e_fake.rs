//! End-to-end run of the app against the FAKE TikTok server in
//! `dev/fake_tiktok/` (no real account involved). See dev/fake_tiktok/README.md.
//!
//!   cargo run --example e2e_fake -- <path-to-browser> <zen|firefox|chromium>
//!
//! It launches the browser headless with a throwaway profile, drives the same
//! worker the window uses, and plays the "user" by sending JavaScript to the
//! fake page through the server's control port.
//!
//! Scenario (7 fake reposts, newest = …01, oldest = …07):
//!   connect → login → teach list → read all + backup → teach remove (on the
//!   OLDEST repost) → dry run → real run "oldest first, keep the latest 2" →
//!   verify that exactly the 2 newest are left.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiktok_wiper::browser::{self, BrowserInfo, Engine, LaunchOptions};
use tiktok_wiper::model::ActionKind;
use tiktok_wiper::page_bidi::BidiOptions;
use tiktok_wiper::paths::Paths;
use tiktok_wiper::runner::{Control, RunEvent};
use tiktok_wiper::selection::{Order, Range, Selection};
use tiktok_wiper::store::Store;
use tiktok_wiper::worker::{self, Cmd, Ev, Handle, RunRequest};

const PORT: u16 = 9341;

fn wait_for(h: &Handle, what: &str, mut pred: impl FnMut(&Ev) -> bool) -> Vec<Ev> {
    let mut seen = vec![];
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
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

/// Play the user: run `js` in the fake TikTok page.
fn user(js: &str) {
    let q: String = url::form_urlencoded::byte_serialize(js.as_bytes()).collect();
    let mut s =
        std::net::TcpStream::connect(("127.0.0.1", 8081)).expect("fake server control port");
    write!(
        s,
        "GET /act?js={q} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut b = String::new();
    let _ = s.read_to_string(&mut b);
    std::thread::sleep(Duration::from_millis(1500));
}

fn candidates(evs: &[Ev]) -> Vec<worker::Candidate> {
    match evs.last() {
        Some(Ev::LearnCandidates(_, c)) => c.clone(),
        _ => unreachable!(),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: e2e_fake <browser-binary> <zen|firefox|chromium>");
    let kind = args.next().unwrap_or_else(|| "zen".into());
    let engine = if kind == "chromium" {
        Engine::Chromium
    } else {
        Engine::Firefox
    };

    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        data: dir.path().to_path_buf(),
    };
    let b = BrowserInfo {
        name: kind.clone(),
        engine,
        id: kind.clone(),
        path: path.into(),
    };
    let opts = match engine {
        Engine::Chromium => LaunchOptions {
            extra_args: vec![
                "--headless=new".into(),
                "--no-sandbox".into(),
                "--no-proxy-server".into(),
                "--ignore-certificate-errors".into(),
                "--host-resolver-rules=MAP www.tiktok.com 127.0.0.1".into(),
            ],
            ..Default::default()
        },
        Engine::Firefox => LaunchOptions {
            extra_args: vec!["--headless".into()],
            extra_prefs: vec![
                ("network.proxy.type".into(), "0".into()),
                ("network.trr.mode".into(), "5".into()),
                ("network.dns.forceResolve".into(), "\"127.0.0.1\"".into()),
            ],
            ..Default::default()
        },
    };
    let mut child = browser::launch_with(&b, &paths.profiles(), PORT, &opts).expect("launch");

    let store = Arc::new(Mutex::new(Store::open(paths.state()).unwrap()));
    store.lock().unwrap().data.settings.debug_port = PORT;
    // The fake TikTok, like the real one, does not answer the app's own
    // comment-list request: exercise the open-each-video fallback here.
    store.lock().unwrap().data.settings.open_videos_fallback = true;
    let h = worker::spawn(paths.clone(), store.clone(), Arc::new(|| {}));

    println!("== connect + login ({kind})");
    h.cmd
        .send(Cmd::Connect(
            engine,
            BidiOptions {
                accept_insecure_certs: true,
            },
        ))
        .unwrap();
    wait_for(&h, "login", |e| matches!(e, Ev::Login(w) if w.logged_in));

    println!("== reconnect (as if the user pressed Reconnect)");
    h.cmd
        .send(Cmd::Connect(
            engine,
            BidiOptions {
                accept_insecure_certs: true,
            },
        ))
        .unwrap();
    wait_for(
        &h,
        "login again",
        |e| matches!(e, Ev::Login(w) if w.logged_in),
    );

    // Like real TikTok: lots of requests before you open your profile, and
    // opening the profile is a full page load.
    user("for (let i = 0; i < 60; i++) fetch('/api/noise/' + i)");

    println!("== teach reposts list");
    h.cmd
        .send(Cmd::StartLearn(ActionKind::ListReposts))
        .unwrap();
    wait_for(&h, "learn start", |e| matches!(e, Ev::LearnStarted(_)));
    user("openReposts()");
    h.cmd
        .send(Cmd::FinishLearn(ActionKind::ListReposts))
        .unwrap();
    let c = candidates(&wait_for(&h, "candidates", |e| {
        matches!(e, Ev::LearnCandidates(..))
    }));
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

    println!("== teach remove repost (user un-reposts the OLDEST one)");
    h.cmd
        .send(Cmd::StartLearn(ActionKind::RemoveRepost))
        .unwrap();
    wait_for(&h, "learn start", |e| matches!(e, Ev::LearnStarted(_)));
    user("unrepost('7300000000000000007')");
    h.cmd
        .send(Cmd::FinishLearn(ActionKind::RemoveRepost))
        .unwrap();
    let c = candidates(&wait_for(&h, "candidates", |e| {
        matches!(e, Ev::LearnCandidates(..))
    }));
    println!(
        "  best: {} {} ids={:?}",
        c[0].captured.method, c[0].captured.url, c[0].ids
    );
    assert_eq!(c[0].ids[0], "7300000000000000007");
    h.cmd
        .send(Cmd::SaveTemplate {
            action: ActionKind::RemoveRepost,
            captured: c[0].captured.clone(),
            item_id: Some(c[0].ids[0].clone()),
        })
        .unwrap();
    wait_for(&h, "saved", |e| matches!(e, Ev::TemplateSaved(_)));
    let t = store
        .lock()
        .unwrap()
        .data
        .templates
        .get(&ActionKind::RemoveRepost)
        .cloned()
        .unwrap();
    println!("  template: {} body={:?}", t.url, t.body);
    assert!(!t.url.contains("X-Bogus"), "signature must be stripped");

    // Tonight's plan: oldest first, keep the newest N.
    let keep2 = Selection {
        order: Order::OldestFirst,
        range: Range::SkipLatest(2),
        ..Default::default()
    };
    println!("== dry run: oldest first, keep latest 2");
    h.ctrl.send(Control::Run).unwrap();
    h.cmd
        .send(Cmd::Run(RunRequest {
            action: ActionKind::RemoveRepost,
            selection: keep2.clone(),
            dry_run: true,
            concurrency: 1,
            delay_ms: 100,
            confirmed_max: 4,
            only_ids: None,
        }))
        .unwrap();
    wait_for(&h, "finished", |e| {
        matches!(e, Ev::Run(RunEvent::Finished(_)))
    });

    println!("== real run: oldest first, keep latest 2");
    h.cmd
        .send(Cmd::Run(RunRequest {
            action: ActionKind::RemoveRepost,
            selection: keep2,
            dry_run: false,
            concurrency: 2,
            delay_ms: 100,
            confirmed_max: 4,
            only_ids: None,
        }))
        .unwrap();
    let evs = wait_for(&h, "finished", |e| {
        matches!(e, Ev::Run(RunEvent::Finished(_)))
    });
    let order: Vec<String> = evs
        .iter()
        .filter_map(|e| match e {
            Ev::Run(RunEvent::Item {
                item,
                dry_run: false,
                ..
            }) => Some(item.id[17..].to_string()),
            _ => None,
        })
        .collect();
    let Some(Ev::Run(RunEvent::Finished(s))) = evs.last() else {
        unreachable!()
    };
    println!("  summary: {s:?}, order: {order:?}");
    assert_eq!((s.ok, s.failed), (4, 0));
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        ["03", "04", "05", "06"],
        "only the 4 oldest, never the newest 2"
    );

    println!("== verify");
    h.cmd.send(Cmd::Verify(ActionKind::RemoveRepost)).unwrap();
    let evs = wait_for(&h, "verified", |e| matches!(e, Ev::Verified { .. }));
    let Some(Ev::Verified {
        still_there,
        list_size,
        ..
    }) = evs.last()
    else {
        unreachable!()
    };
    assert!(still_there.is_empty());
    assert_eq!(*list_size, 2, "only the 2 newest are left");
    // ---------------------------------------------------------------- comments
    println!("== teach comments list (user opens a video)");
    h.cmd
        .send(Cmd::StartLearn(ActionKind::ListComments))
        .unwrap();
    wait_for(&h, "learn start", |e| matches!(e, Ev::LearnStarted(_)));
    user("openVideo('7350000000000000001')");
    h.cmd
        .send(Cmd::FinishLearn(ActionKind::ListComments))
        .unwrap();
    let c = candidates(&wait_for(&h, "candidates", |e| {
        matches!(e, Ev::LearnCandidates(..))
    }));
    println!("  best: {} {}", c[0].captured.method, c[0].captured.url);
    h.cmd
        .send(Cmd::SaveTemplate {
            action: ActionKind::ListComments,
            captured: c[0].captured.clone(),
            item_id: None,
        })
        .unwrap();
    wait_for(&h, "saved", |e| matches!(e, Ev::TemplateSaved(_)));
    let t = store.lock().unwrap().data.templates[&ActionKind::ListComments].clone();
    println!("  template: {}", t.url);
    assert!(t.url.contains("{{VIDEO_ID}}"));

    println!("== find my comments on 3 videos");
    h.ctrl.send(Control::Run).unwrap();
    h.cmd
        .send(Cmd::ScanComments(worker::ScanRequest {
            videos: (1..=3).map(|i| format!("735000000000000000{i}")).collect(),
            max_pages_per_video: 30,
            ..Default::default()
        }))
        .unwrap();
    wait_for(&h, "comments backup", |e| matches!(e, Ev::Backup(..)));
    let found: Vec<String> = store.lock().unwrap().data.last_list[&ActionKind::ListComments]
        .iter()
        .map(|i| i.id.clone())
        .collect();
    println!("  found: {found:?}");
    assert_eq!(
        found.len(),
        4,
        "2 on V1 (one on page 2), 1 inline reply on V2, 1 on V3"
    );

    println!("== teach delete comment (user deletes the one on V3)");
    h.cmd
        .send(Cmd::StartLearn(ActionKind::DeleteComment))
        .unwrap();
    wait_for(&h, "learn start", |e| matches!(e, Ev::LearnStarted(_)));
    user("deleteComment('7600000000000000031', '7350000000000000003')");
    h.cmd
        .send(Cmd::FinishLearn(ActionKind::DeleteComment))
        .unwrap();
    let c = candidates(&wait_for(&h, "candidates", |e| {
        matches!(e, Ev::LearnCandidates(..))
    }));
    println!(
        "  best: {} {} ids={:?}",
        c[0].captured.method, c[0].captured.url, c[0].ids
    );
    assert_eq!(c[0].ids[0], "7600000000000000031");
    h.cmd
        .send(Cmd::SaveTemplate {
            action: ActionKind::DeleteComment,
            captured: c[0].captured.clone(),
            item_id: Some(c[0].ids[0].clone()),
        })
        .unwrap();
    wait_for(&h, "saved", |e| matches!(e, Ev::TemplateSaved(_)));
    let t = store.lock().unwrap().data.templates[&ActionKind::DeleteComment].clone();
    println!("  template: {} body={:?}", t.url, t.body);
    assert!(t.url.contains("{{VIDEO_ID}}") && !t.url.contains("X-Bogus"));

    println!("== real run: delete all remaining comments, oldest first");
    h.cmd
        .send(Cmd::Run(RunRequest {
            action: ActionKind::DeleteComment,
            selection: Selection::default(),
            dry_run: false,
            concurrency: 2,
            delay_ms: 100,
            confirmed_max: 10,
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

    println!("== verify comments");
    h.cmd.send(Cmd::Verify(ActionKind::DeleteComment)).unwrap();
    let evs = wait_for(&h, "verified", |e| matches!(e, Ev::Verified { .. }));
    let Some(Ev::Verified {
        still_there,
        list_size,
        ..
    }) = evs.last()
    else {
        unreachable!()
    };
    assert!(still_there.is_empty(), "still there: {still_there:?}");
    assert_eq!(*list_size, 0, "none of my comments left");

    let backups = std::fs::read_dir(paths.backups()).unwrap().count();
    println!("== OK ({kind}). backups written: {backups} files");
    let _ = child.kill();
    let _ = child.wait();
}
