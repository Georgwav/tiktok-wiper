# Your first test — step by step (no programming needed)

Goal of this first test: connect, back up everything, then remove **exactly 3** reposts —
first as a dry run (nothing happens), then for real. Takes about 10 minutes.

You need: a Mac or an Arch Linux PC, and Zen (or Firefox, Chrome, Brave, Edge, Chromium, Vivaldi) installed.

---

## 0. Start the app

Open a terminal in the project folder and run:

```bash
cargo run --release
```

The first build takes a few minutes. A window called **TikTok Wiper** opens.

## 1. Browser

- In box **1 · Browser**, pick a browser from the dropdown (e.g. *Zen*).
- Press **Launch**. A new browser window opens on tiktok.com.
  It looks empty/logged out: that's normal, it's a fresh profile only for this app.
- The dot next to the buttons turns green: **● connected**.

✅ *Check:* green "connected". ❌ *If not:* close every window of that browser, press **Launch** again.

## 2. Log in

- In that **new browser window**, log in to TikTok as you normally would.
- Back in the app, press **Check login**.

✅ *Check:* it says **● logged in as @yourname** — with *your* name.

## 3. Teach the reposts list + make the backup

- Press **Teach "Reposts list"**. A box with instructions appears.
- In the browser: click your profile picture → your profile → the **Reposts** tab. Scroll down a bit.
- In the app: press **I did it**. A short list of requests appears; the best guess is already selected. Press **Save**.
- The log should say `test read OK: … item(s) on the first page`.
- Press **Read all reposts + write backup**. Wait until it says `Found N repost(s)`.

✅ *Check:* N is about the number of reposts you have (~2,000).
Press **Open backups folder**: there is a `.csv` file you can open in Numbers/Excel/LibreOffice. Look at it — that's your safety copy.

❌ *If N is much too small:* copy the log lines and send them to me.

## 4. Teach "remove repost"

- Press **Teach "Remove repost"**.
- In the browser: open one of your reposted videos and click its **Repost** button so it is **no longer** reposted.
  (This one is removed for real — it's in your backup.)
- In the app: press **I did it**. Check that the **Video id** field is filled with a long number. Press **Save**.

✅ *Check:* the log shows `Learned "Remove repost": POST …{{ITEM_ID}}…`.

## 5a. Dry run with 3

- In **5 · Remove reposts**: Order **oldest → newest**, Which **only the first N**, set **N = 3**.
- Make sure **Dry run** is ticked. Press **Start dry run**.

✅ *Check:* the log lists **3** lines starting with `would remove`, each with a link. Nothing was sent.
Open one of the links: it is still reposted.

## 5b. Real run with 3

- Untick **Dry run**. Press **Start removing…**.
- A confirmation box shows: 3 reposts, your @name, the order. Press **Yes, remove 3**.
- The app first writes a fresh backup, then removes 3.

✅ *Check:* the counters show **✔ 3  ✘ 0**. Press **Verify**: it should say **all targeted reposts are gone**.
In the browser, reload your Reposts tab and scroll to the very bottom: the 3 oldest are gone.

## 6. Tell me how it went

Send me:
1. Did each ✅ check pass?
2. The log — press **Open log folder**, send today's `.log` file.
   (It contains your TikTok username and video links, but never your password.)

Only after this works do we run the big one (all ~2,000) and build collections + comments.

---

### If something goes wrong

| You see | Do this |
|---|---|
| Captcha / puzzle in the browser | Solve it yourself, then press **Continue** in the app |
| `problems in a row — stopping` | TikTok is slowing you down. Wait 30–60 min, press Start again. It continues where it stopped. |
| Every item says `FAILED` | Press **Re-teach "Remove repost"**, try N = 1 again, then send me the log |
| The app crashed or you closed it | Just start it again. Progress is saved after every single item. |

## Comments (Comments tab)

1. Steps 1–2 as above (browser + login).
2. **3 · Teach "Comments list"**: press Teach, open any video in the browser window so its comments load, press "I did it", Save.
   The log should say `test read OK: N comment(s) on the first page`.
3. **4 · Find your comments**: paste 2–3 links of videos where you know you commented, press "Find my comments + write backup".
   The log lists each video where it found comments of yours.
4. **5 · Teach "Delete comment"**: delete ONE of those comments by hand in the browser, press "I did it". The suggested
   id should be the comment's id (not the video's). Save.
5. **6 · Delete comments**: dry run first, then a small real run (e.g. "only the first N", N = 2), then Verify.
