# Architecture

## Principles

1. **Your browser does the talking.** All TikTok traffic is sent from inside a real TikTok tab, through the
   page's own `fetch` / `XMLHttpRequest`, so TikTok's own JS signs it (`X-Bogus`, `X-Gnarly`, `msToken`, CSRF).
   Rust never builds signatures and never sees a password.
2. **Learn by example, don't guess.** Every action is taught once by hand. The captured request becomes a
   template; the item id becomes `{{ITEM_ID}}`. Re-teach when TikTok changes.
3. **Rust orchestrates, JS executes.** Queueing, ordering, throttling, persistence, backup and logging are Rust
   (and unit-tested). The JS side (`src/js/ttw.js`) is small: hook, record, send.

## Modules

| File | Role |
|---|---|
| `src/browser.rs` | Detect Chrome/Brave/Edge/Chromium/Arc/Vivaldi; launch with `--user-data-dir` + `--remote-debugging-port`; read `/json/version`. |
| `src/page.rs` | `TikTokPage` trait (mockable) + `CdpPage` (chromiumoxide). Injects `ttw.js` with `Page.addScriptToEvaluateOnNewDocument` **and** `Runtime.evaluate`; every call re-installs it if a navigation lost it. |
| `src/js/ttw.js` | Wraps `fetch`/XHR, records TikTok API requests (ring buffer of 500, telemetry/media filtered), exposes `window.__TTW.{seq,since,whoami,send,captcha}`. `send` refreshes `msToken` / `tt-csrf-token` from cookies. |
| `src/template.rs` | Captured request → `RequestTemplate`: strips signature params/headers, replaces the id (only whole numbers), ranks candidates per action, guesses the id (open video URL > `item_id`-like params > long numbers). |
| `src/listing.rs` | Parses list pages (`itemList`/`cursor`/`hasMore`, tolerant to snake_case variants); merge with de-dupe. |
| `src/selection.rs` | Order / range / exclude / resume → work queue. |
| `src/throttle.rs` | Adaptive delay: ×2 on push-back (min 2 s, max 5 min), ×0.8 after 10 successes, hard stop after 8 problems in a row. |
| `src/runner.rs` | Run engine: concurrency (JoinSet), pause/stop (watch channel), captcha pause, retries for rate limits, `classify()` of responses, progress persisted after every item. |
| `src/store.rs` | `state.json` (atomic write): templates, done ids, failures, settings, last list, account binding. |
| `src/backup.rs` | JSON + CSV export. |
| `src/worker.rs` | Background thread + tokio runtime. Commands from the window, events back. Enforces "backup first" for real runs. |
| `src/gui.rs` | egui window. |

## Data flow of a real run

```
Start removing… ─► confirm dialog (count, order, selection)
   └► worker.run
        1. collect(): replay list template, cursor 0 → … → hasMore=false   (no scrolling)
        2. backup::write_backup(JSON + CSV)                                (always)
        3. selection::build_queue(list, selection, done)  ≤ confirmed count
        4. runner::run  ── for each item ──►  template.prepare(id) ─► page.send() ─► classify()
                │                                      ▲ TikTok's JS signs it here
                ├─ Ok         → store.done += id, saved immediately
                ├─ RateLimit  → retry later, throttle ×2
                ├─ Failed     → store.failed[id] = reason
                └─ Captcha    → pause, ask user, retry same item after Continue
        5. sweep (reposts): re-read the list, remove leftovers, until 3 complete
           reads in a row show none (max 15 reads, max 3 removals per repost)
```

## Selection semantics

Input list: index 0 = newest (TikTok's order). Applied in this order:

1. `SkipLatest(N)` / `OlderThan(date)` (independent of order)
2. remove `exclude` ids
3. sort by `order`
4. `FirstN(N)` (counted in the chosen order)
5. remove ids already done

**Late reposts.** TikTok does not show every repost on every read. For all / skip latest N / older than, the sweep also
removes matching reposts that only show up later (backed up first). With "skip latest N" the N kept at the start stay
protected, and a late one is only removed when it is listed after all of them. "First N" and retries never go beyond
their own items.

Step 5 after step 4 means resuming a "first 100" run that stopped at 40 does the remaining 60, not another 100.

`OlderThan` uses the **video's** upload date: TikTok's web list does not expose when *you* reposted it.

## Response classification

| Response | Meaning |
|---|---|
| network error / status 0 | failed |
| body mentions `captcha` / `verify_event` / `verifycenter`, or captcha visible in DOM | captcha → pause |
| HTTP 429, HTTP 5xx | rate limited |
| other HTTP 4xx | failed |
| JSON `status_code`/`statusCode` ≠ 0 with "frequent"/"limit"/"try again later" | rate limited |
| JSON `status_code` ≠ 0 otherwise | failed (code + message logged) |
| any other JSON object | ok |
| blank or non-JSON answer | failed (not confirmed) |

## Designed-for-later

- `ActionKind` already lists `CreateCollection`, `AddToCollection`, `ListComments`, `DeleteComment`, `Unlike`,
  `Unfavorite`. Each is "teach once → template → same runner", so likes/favorites are mostly UI work.
- `TikTokPage` is a trait: a Firefox (WebDriver BiDi) implementation can be added without touching the engine.
- `worker::Cmd` is UI-agnostic: a CLI / scheduler can drive the same commands.
