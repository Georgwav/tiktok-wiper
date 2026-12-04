# Roadmap

## ✅ Milestone 1 — vertical slice (this version)
- [x] Browser picker (Chrome, Brave, Edge, Chromium, Arc, Vivaldi) + launch with own profile + debugging port
- [x] Logged-in check (detects @handle)
- [x] Learn-by-example: reposts list, remove repost
- [x] Read the full reposts list via cursor paging (no scrolling)
- [x] Backup JSON + CSV, automatically before every real run
- [x] Remove reposts: order, all / first N / skip latest N / older than date, exclude list
- [x] Dry run
- [x] Resume (progress saved after every item), account binding
- [x] Adaptive throttling, concurrency, live rate / ETA / counts, hard stop
- [x] Captcha detection → pause → Continue
- [x] Verify + Retry failed
- [x] Log panel + log file
- [x] Unit tests (selection, throttle, store, template, listing, backup, runner with mock page)
- [x] Fake-TikTok end-to-end harness
- [ ] **Your real test with 3 reposts** ← next

## Milestone 2 — collections
- [ ] Teach "Create collection" and "Add to collection"
- [ ] "Put the latest N reposts (default 100) into collection ___" (create if missing)
- [ ] Option: exclude those from removal (feeds the exclude list automatically)

## Milestone 3 — comments
- [ ] See [COMMENTS.md](COMMENTS.md)

## Later
- [ ] Likes, favorites (same engine; `ActionKind::Unlike` / `Unfavorite` already exist)
- [ ] Firefox via WebDriver BiDi (new `TikTokPage` implementation)
- [ ] CLI mode / scheduling (drive `worker::Cmd` without the window)
- [ ] Signed/notarized macOS release, AUR package
