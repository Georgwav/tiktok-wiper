//! Zen / Firefox: talk to the TikTok tab over WebDriver BiDi.
//!
//! Firefox (and Zen, which is built on it) no longer speaks the Chrome
//! DevTools Protocol. Started with `--remote-debugging-port`, it accepts a
//! WebDriver BiDi WebSocket at `ws://127.0.0.1:<port>/session`. We only need
//! four commands:
//! - `session.new`                 start a session
//! - `browsingContext.getTree`     find the TikTok tab (or `create` + `navigate`)
//! - `script.addPreloadScript`     run ttw.js before TikTok's own JS on every page load
//! - `script.evaluate`             call `window.__TTW.*` in the page's own realm

use crate::page::{BRIDGE_JS, JsEval};
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

#[derive(Debug, Clone, Default)]
pub struct BidiOptions {
    /// Only for the fake-TikTok test harness (self-signed certificate).
    pub accept_insecure_certs: bool,
}

pub struct BidiPage {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next_id: AtomicU64,
    context: Mutex<String>,
    _tasks: [tokio::task::JoinHandle<()>; 2],
}

impl BidiPage {
    pub async fn connect(port: u16, opts: BidiOptions) -> Result<Self> {
        let url = format!("ws://127.0.0.1:{port}/session");
        let (ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .with_context(|| format!("connecting to the browser at {url}"))?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));

        let writer = tokio::spawn(async move {
            while let Some(m) = out_rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
        });
        let p2 = pending.clone();
        let reader = tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let Message::Text(t) = msg else { continue };
                let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                    continue;
                };
                // Events have no id; we don't need them.
                let Some(id) = v.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                let answer = if v.get("type").and_then(Value::as_str) == Some("error") {
                    Err(format!(
                        "{}: {}",
                        v.get("error").and_then(Value::as_str).unwrap_or("error"),
                        v.get("message").and_then(Value::as_str).unwrap_or("")
                    ))
                } else {
                    Ok(v.get("result").cloned().unwrap_or(Value::Null))
                };
                if let Some(tx) = p2.lock().unwrap().remove(&id) {
                    let _ = tx.send(answer);
                }
            }
            // Connection gone: fail everything still waiting.
            for (_, tx) in p2.lock().unwrap().drain() {
                let _ = tx.send(Err("the browser closed the connection".into()));
            }
        });

        let me = Self {
            out,
            pending,
            next_id: AtomicU64::new(1),
            context: Mutex::new(String::new()),
            _tasks: [writer, reader],
        };

        // A session left over from a previous run of the app can take a moment
        // to be cleaned up after its connection closed: retry briefly.
        let mut attempt = 0;
        loop {
            attempt += 1;
            match me.new_session(&opts).await {
                Err(e) if attempt < 6 && e.to_string().contains("session not created") => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                r => break r?,
            }
        }

        // ttw.js before TikTok's own code, on every page in this profile.
        me.cmd(
            "script.addPreloadScript",
            json!({ "functionDeclaration": format!("() => {{\n{BRIDGE_JS}\n}}") }),
        )
        .await
        .context("installing the page bridge")?;

        me.pick_context().await?;
        // And right now, for a page that is already open.
        let _ = me.eval_raw(BRIDGE_JS.to_string()).await;
        Ok(me)
    }

    async fn new_session(&self, opts: &BidiOptions) -> Result<()> {
        self.cmd(
            "session.new",
            json!({ "capabilities": { "alwaysMatch": { "acceptInsecureCerts": opts.accept_insecure_certs } } }),
        )
        .await
        .map_err(|e| {
            if e.to_string().contains("session not created") {
                anyhow!(
                    "the browser already has another remote-control session ({e}). \
                     Close the browser window the app opened, then press Launch again."
                )
            } else {
                e
            }
        })?;
        Ok(())
    }

    async fn cmd(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = json!({ "id": id, "method": method, "params": params }).to_string();
        self.out
            .send(Message::Text(msg.into()))
            .map_err(|_| anyhow!("the browser connection is closed"))?;
        match tokio::time::timeout(Duration::from_secs(180), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(anyhow!("{method} failed: {e}")),
            Ok(Err(_)) => Err(anyhow!("the browser connection is closed")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(anyhow!("{method}: the browser did not answer in time"))
            }
        }
    }

    /// Use the TikTok tab if there is one; otherwise open TikTok in a blank tab or a new one.
    async fn pick_context(&self) -> Result<()> {
        let tree = self
            .cmd("browsingContext.getTree", json!({ "maxDepth": 0 }))
            .await?;
        let contexts: Vec<(String, String)> = tree
            .get("contexts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|c| {
                        Some((
                            c.get("context")?.as_str()?.to_string(),
                            c.get("url")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let ctx = if let Some((c, _)) = contexts.iter().find(|(_, u)| u.contains("tiktok.com")) {
            c.clone()
        } else {
            let blank = contexts
                .iter()
                .find(|(_, u)| {
                    u == "about:blank"
                        || u.starts_with("about:newtab")
                        || u.starts_with("about:home")
                })
                .map(|(c, _)| c.clone());
            let c = match blank {
                Some(c) => c,
                None => self
                    .cmd("browsingContext.create", json!({ "type": "tab" }))
                    .await?
                    .get("context")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("could not open a tab"))?
                    .to_string(),
            };
            self.cmd(
                "browsingContext.navigate",
                json!({ "context": c, "url": "https://www.tiktok.com/", "wait": "interactive" }),
            )
            .await
            .context("opening tiktok.com")?;
            c
        };
        let _ = self
            .cmd("browsingContext.activate", json!({ "context": ctx }))
            .await;
        *self.context.lock().unwrap() = ctx;
        Ok(())
    }

    async fn eval_raw(&self, expr: String) -> Result<String> {
        let ctx = self.context.lock().unwrap().clone();
        let r = self
            .cmd(
                "script.evaluate",
                json!({
                    "expression": expr,
                    "target": { "context": ctx },
                    "awaitPromise": true,
                    "resultOwnership": "none",
                }),
            )
            .await?;
        match r.get("type").and_then(Value::as_str) {
            Some("success") => Ok(r
                .pointer("/result/value")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()),
            Some("exception") => bail!(
                "page call failed: {}",
                r.pointer("/exceptionDetails/text")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            ),
            _ => bail!("unexpected answer from the browser: {r:.200}"),
        }
    }
}

impl Drop for BidiPage {
    /// Close the WebSocket so the browser ends our session (Reconnect works).
    fn drop(&mut self) {
        for t in &self._tasks {
            t.abort();
        }
    }
}

#[async_trait]
impl JsEval for BidiPage {
    async fn close_session(&self) {
        let _ =
            tokio::time::timeout(Duration::from_secs(3), self.cmd("session.end", json!({}))).await;
    }

    async fn eval_string(&self, expr: String) -> Result<String> {
        match self.eval_raw(expr.clone()).await {
            // The tab was closed: find (or open) a TikTok tab again, once.
            Err(e) if e.to_string().contains("no such frame") => {
                self.pick_context().await?;
                self.eval_raw(expr).await
            }
            r => r,
        }
    }
}
