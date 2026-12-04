# Removing comments — what the web exposes (milestone 3 notes)

**Status: not built yet.** This page records what we know and the plan, so the limitation is documented up front.

## The problem

The TikTok **mobile app** has *Settings → Activity center → Comments* (your comment history, sortable).
As far as we know, **tiktok.com has no equivalent "my comments" page or list endpoint**. Deleting a comment on the
web is easy (it's a normal request, learnable by example) — **finding** all your comments is the hard part.

## Candidate sources (to be verified against a real account)

| Source | Gives | Downsides |
|---|---|---|
| **A. TikTok "Download your data"** (Settings → Privacy → Download your data, JSON format) | Your full comment history with dates and text; recent exports may include links | Takes hours–days to be ready; may not include the video id for every comment |
| **B. Per-video comment lists** (the list request the web app makes when you open a video's comments) | Comment ids (`cid`) for one video, can be filtered to your user id | You must know *which* videos you commented on; one or more requests per video |
| **C. Activity / notification feeds on web** | Sometimes replies to your comments | Incomplete |

## Plan

1. Teach **"Delete comment"** by example (delete one comment by hand) → template with `{{ITEM_ID}}` = comment id.
2. Teach **"Comments list"** by example (open a video's comments) → list template where the video id is a second placeholder.
3. Build the target list:
   - import the "Download your data" JSON (A) if the user has it, to get the videos you commented on, **and/or**
   - scan likely videos (your reposts backup, likes, your own videos) with (B), keeping only comments whose author is you.
4. Same order/range/dry-run/resume/backup engine as reposts; backup = your comment texts + links.

The app will say clearly in the UI how many comments it could *find*, since it cannot guarantee it found all of them
without source A.
