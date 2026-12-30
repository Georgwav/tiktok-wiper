# TikTok Wiper

A small desktop app (Rust, one window) that cleans up **your own** public TikTok activity by driving **your own browser**:

- ✅ **Back up** all your reposts (JSON + CSV) — always, before anything is removed
- ✅ **Remove reposts** — oldest → newest (default) or newest → oldest, all / first N / all except latest N / only older than a date, with an exclude list
- ✅ **Dry run** — shows exactly what would be removed and sends nothing
- ✅ **Resume** — stop any time; next start continues where it left off
- ✅ **Adaptive speed** — goes fast, slows down by itself when TikTok pushes back, stops before it gets dangerous
- ✅ **Verify** — after a reposts run the app re-reads your list several times and removes leftovers TikTok only shows later; "Verify" re-checks any time
- 🚧 Save reposts to a collection first (milestone 2)
- ✅ Remove comments: find your comments on the videos you name (pasted links, your TikTok data export, or every video from your reposts backups), back them up, delete them ([docs/COMMENTS.md](docs/COMMENTS.md))
- ✅ **Zen** and Firefox (WebDriver BiDi), plus Chrome, Brave, Edge, Chromium, Arc, Vivaldi
- 🔭 Later: likes & favorites, CLI / scheduling

![Main window](docs/screenshots/main-window.png)

> [!WARNING]
> **Disclaimer.** This tool uses **unofficial TikTok web endpoints** from your own logged-in browser.
> It is not affiliated with or endorsed by TikTok / ByteDance. Using it **may violate TikTok's Terms of Service**,
> may get your account rate-limited or restricted, and **can break at any time** when TikTok changes its website.
> Removals cannot be undone by the app. **Use at your own risk.** Provided "as is", without warranty (MIT license).

## Start (the easy way)

macOS: double-click **`start.command`** in the tiktok-wiper folder. It updates the app, starts it, and the app
starts its Zen window and connects by itself. Linux: run `./start.sh`.

## Safety & privacy

- It only acts on **the account that is logged in** in the browser window it opened.
- **You** log in to TikTok yourself, in the browser. The app never sees, asks for, or stores your password.
- **No telemetry.** Nothing is sent anywhere except to tiktok.com, from your own browser tab — exactly like clicking.
- A **backup** of your full reposts list is written before every real run.
- A **confirmation dialog** (count, order, selection) appears before anything destructive.
- **Captchas are never bypassed.** If TikTok shows one, the run pauses and asks you to solve it in the browser.

## How it works (short version)

```
┌────────────── TikTok Wiper (Rust, egui window) ──────────────┐
│ queue · order/range · throttling · resume state · backup · log │
└───────────────┬────────────────────────────────────────────────┘
                │ Chrome DevTools Protocol (localhost only)
┌───────────────▼─────────────── your browser, own profile ──────┐
│ TikTok tab  ◄── ttw.js injected: records & replays requests    │
│             TikTok's own JS signs every request (X-Bogus, …)   │
└────────────────────────────────────────────────────────────────┘
```

1. **Browser.** The app finds Zen, Firefox, Chrome, Brave, Edge, Chromium, Arc (macOS) or Vivaldi and starts it with a
   **separate profile** and a local remote-control port (Zen/Firefox: WebDriver BiDi; the others: Chrome DevTools Protocol).
   Zen/Firefox show a striped address bar / robot icon while under remote control — that's expected. Chrome 136+ refuses remote debugging on your normal profile anyway,
   and a separate profile keeps your everyday browsing untouched. You log in to TikTok there **once**; it stays logged in.
2. **Learn by example.** There are no hard-coded TikTok URLs to go stale. You do each action **once by hand**
   (open your Reposts tab; un-repost one video). A small script inside the page ([`src/js/ttw.js`](src/js/ttw.js))
   records the request your click produced. The app replaces the video id with a placeholder, strips the signature
   parameters, and saves it as a template. If TikTok changes something, press **Re-teach**.
3. **Replay from the page.** Every request is sent *from inside the TikTok tab* through the page's own `fetch`/`XMLHttpRequest`,
   so TikTok's own code signs it like a normal click (`X-Bogus`, `X-Gnarly`, `msToken`, CSRF). Rust only orchestrates.
4. **Lists via API, not scrolling.** Your whole reposts list is read by replaying the list request with a cursor —
   2,000 reposts is ~70 quick requests, so "oldest first" does not need scrolling to the bottom.

More detail: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Install

### Option A — download (once releases exist)
Grab the build for your system from the GitHub Actions artifacts / Releases page.
You still need one of: Zen, Firefox, Chrome, Brave, Edge, Chromium, Vivaldi (or Arc on macOS).

### Option B — build from source

**macOS**
```bash
xcode-select --install
```
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```
```bash
git clone https://github.com/<you>/tiktok-wiper.git && cd tiktok-wiper && cargo build --release
```
```bash
./target/release/tiktok-wiper
```
(An unsigned app may be blocked the first time: right-click → Open, or allow it in System Settings → Privacy & Security.)

**Arch Linux**
```bash
sudo pacman -S --needed rustup base-devel git libxkbcommon-x11 && rustup default stable
```
```bash
git clone https://github.com/<you>/tiktok-wiper.git && cd tiktok-wiper && cargo build --release
```
```bash
./target/release/tiktok-wiper
```
Browser: `sudo pacman -S chromium`, or Brave / Chrome / Vivaldi from the AUR.

**Windows** (nice-to-have, not tested yet): install Rust from <https://rustup.rs>, then the same `cargo build --release`.

## Using it

1. **Browser** — pick a browser, press **Launch**. A browser window opens on tiktok.com.
2. **Log in** to TikTok *in that window*, then press **Check login**. You should see `logged in as @yourname`.
3. **Read your reposts + backup** — press **Teach "Reposts list"**, follow the instruction (open your profile → Reposts tab),
   press **I did it** → **Save**. Then **Read all reposts + write backup**.
4. **Teach "remove repost"** — press it, un-repost **one** video by hand, **I did it** → check the video id → **Save**.
5. **Remove reposts** — choose order and range, keep **Dry run** ticked first, press **Start dry run**, read the list.
   Untick Dry run, press **Start removing…**, confirm. Then press **Verify**.

👉 A slow, step-by-step first test (3 reposts) is in **[docs/TESTING.md](docs/TESTING.md)**.

### Speed

`parallel` = requests in flight at once, `pause between` = wait between starts. **Max speed** = 3 parallel, no pause.
TikTok's rate limit is the real ceiling, not Rust. On HTTP 429, an error `status_code`, a captcha, or a run of failures,
the pause doubles (exponential back-off), then shrinks again after 10 successes. After 8 problems in a row the run
stops and tells you; just press Start again later — it resumes.

### Where files are

| What | macOS | Linux |
|---|---|---|
| Data folder | `~/Library/Application Support/dev.tiktok-wiper.TikTok-Wiper/` | `~/.local/share/tiktok-wiper/` |
| Browser profile | `<data>/tiktok-wiper-profile/<browser>/` | same |
| Backups (JSON + CSV) | `<data>/backups/` | same |
| Log files | `<data>/logs/` | same |
| Progress, lessons, settings | `<data>/state.json` | same |

Set `TTW_DATA_DIR=/some/folder` to use another folder. The window has buttons to open these folders.

## Troubleshooting

- **"did not open its debugging port"** — the browser was already running with this profile without the port.
  Close all its windows, press **Launch** again.
- **Teach finds nothing** — make sure you clicked in the tab the app opened (other tabs are not watched).
- **Every removal fails** — TikTok may have changed something. Press **Re-teach "Remove repost"**, then try 1 item.
  If it still fails, open an issue with the log lines (they contain no password, but do contain your username).
- **Captcha** — solve it in the browser, press **Continue**.

## Development

```bash
cargo test
```
```bash
cargo clippy --all-targets -- -D warnings
```
- Unit tests cover the queue / order / range / exclude / resume logic, throttling, templates, parsing, backups, and the run
  engine against a mocked page bridge (`runner.rs` tests).
- `dev/fake_tiktok/` contains a tiny fake TikTok server + `examples/e2e_fake.rs`, which runs the whole vertical slice
  (connect → login → teach list → read + backup → teach remove → dry run → remove 3 → verify) in a real headless
  Chromium without touching any real account. See [dev/fake_tiktok/README.md](dev/fake_tiktok/README.md).

Roadmap: [docs/ROADMAP.md](docs/ROADMAP.md).

## License

[MIT](LICENSE).
