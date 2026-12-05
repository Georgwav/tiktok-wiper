# Fake TikTok (for development only)

A ~70-line Python server that pretends to be the few TikTok endpoints the vertical slice uses, so the whole flow
can be tested in a real (headless) Chromium **without a real account**. It is deliberately strict in one way that
matters: it rejects requests that were not "signed" by the page's own JS (it checks for the `X-Bogus` parameter its
fake signer adds), which proves that replays go through the page's signer.

- 7 fake reposts, served 3 per page with a cursor
- `POST /tiktok/v1/upvote/delete?item_id=…` removes one
- The page has `openReposts()` and `unrepost(id)` helpers that play the user

## Run it (Linux)

```bash
cd dev/fake_tiktok && openssl req -x509 -newkey rsa:2048 -nodes -keyout key.pem -out cert.pem -days 30 -subj "/CN=www.tiktok.com" && sudo python3 server.py 443
```

In a second terminal (the example launches the browser itself, headless, with a throwaway profile):

```bash
cargo run --example e2e_fake -- /path/to/zen zen
```

```bash
cargo run --example e2e_fake -- /path/to/chromium chromium
```

It ends with `== OK` when connect → login → teach list → read + backup → teach remove → dry run →
"oldest first, keep the newest 2" → verify all work. Restart the server to reset the 7 reposts.
The test browser is told to accept the fake server's self-signed certificate; the real app never does that.
