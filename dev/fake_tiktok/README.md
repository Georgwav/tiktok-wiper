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
cd dev/fake_tiktok && openssl req -x509 -newkey rsa:2048 -nodes -keyout key.pem -out cert.pem -days 30 -subj "/CN=www.tiktok.com" && python3 server.py
```

In a second terminal, start a throwaway Chromium that resolves www.tiktok.com to the fake server:

```bash
chromium --headless=new --no-proxy-server --ignore-certificate-errors --host-resolver-rules="MAP www.tiktok.com 127.0.0.1:8443" --remote-debugging-port=9334 --user-data-dir=/tmp/ttw-fake-profile https://www.tiktok.com/
```

In a third terminal:

```bash
cargo run --example e2e_fake -- 9334
```

It ends with `== OK` when connect → login → teach list → read + backup → teach remove → dry run → remove 3 → verify all work.
Restart the server to reset the 7 reposts.

⚠️ Only use `--ignore-certificate-errors` with a throwaway profile like above, never with your real browser.
