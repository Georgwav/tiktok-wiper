# Removing comments

**Status: built, tested against the fake TikTok in Zen. Not yet tried on a real account.**

## The problem

The TikTok **mobile app** has *Settings → Activity center → Comments* (your comment history).
tiktok.com has **no "my comments" page or list endpoint** that we know of. Deleting a comment on the web is a normal
request (learnable by example) — **finding** your comments is the hard part.

## How the app finds them

It reads the comment list of each video you point it to and keeps the comments written by you
(matched by your @handle / secUid).

On a real account (Dec 2026) TikTok answers the app's own replay of the comment-list request with an **empty
body**, even when signed by the page's `frontierSign`: the web app adds a signature the page does not hand out.
So the app switches automatically to **opening each video in the tab** (`/@_/video/<id>`, muted) and reading the
comment-list answers TikTok's own page receives, scrolling the comment list for more pages. A few seconds per video.

Where the videos come from:

| Source | How | Notes |
|---|---|---|
| Pasted links | Paste video links into step 4 | Best when you know where you commented |
| **TikTok "Download your data"** | Drop `user_data_tiktok.json` (or `Comments.txt`) on the window | Only the comments section is used (not your watch history). Entries without a video link are counted and reported — they can't be found this way |
| Reposts backups | Tick "also check every video from my reposts backups" | Thousands of videos → slow, made for overnight. Resumable: checked videos are remembered |

Limits, shown in the app too:
- replies you wrote under other people's comments are only found if TikTok shows them inline;
- on videos with huge comment sections your comment may be past the page limit (adjustable, default 30 pages);
- deleted comments cannot be restored by anyone — the backup keeps their text and video link.

## Steps (Comments tab)

3. **Teach "Comments list"** — open any video and let its comments load.
4. **Find your comments + backup** — writes `comments-<time>.json/.csv`.
5. **Teach "Delete comment"** — delete one of your comments by hand.
6. **Delete comments** — same order / range / exclude / dry-run / speed controls as reposts; a real run writes a
   backup first, then asks for confirmation. **Verify** re-reads the affected videos.
