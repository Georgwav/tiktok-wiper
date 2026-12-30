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
- [x] Teach "Comments list" (video id is a second placeholder) and "Delete comment" (comment id + video id)
- [x] Find my comments: pasted links, dropped data export (only its comments section), reposts backups; resumable
- [x] Backup, dry run, order/range, resume, verify — same engine as reposts
- [ ] Replies under other people's comments that TikTok does not show inline
- [ ] Check against a real account (endpoint names may differ — learning by example covers that)

## Later
- [ ] Likes, favorites (same engine; `ActionKind::Unlike` / `Unfavorite` already exist)
- [x] Zen / Firefox via WebDriver BiDi (`page_bidi.rs`)
- [ ] CLI mode / scheduling (drive `worker::Cmd` without the window)
- [ ] Signed/notarized macOS release, AUR package
