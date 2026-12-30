//! The bridge between Rust and the TikTok tab.
//!
//! `TikTokPage` is a trait so the run engine can be tested with a fake page.
//! Two real implementations, both of which only evaluate JavaScript in the tab
//! and call the functions of the injected `ttw.js`:
//! - `CdpPage`  — Chrome, Brave, Edge, Chromium, Arc, Vivaldi (Chrome DevTools Protocol)
//! - `BidiPage` — Zen, Firefox (WebDriver BiDi), in `page_bidi.rs`

use crate::model::{Body, Captured, PreparedRequest, RawResponse, WhoAmI};
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chromiumoxide::Browser;
use chromiumoxide::Page;
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use futures::StreamExt;
use std::time::Duration;

pub const BRIDGE_JS: &str = include_str!("js/ttw.js");

#[async_trait]
pub trait TikTokPage: Send + Sync {
    async fn whoami(&self) -> Result<WhoAmI>;
    /// Sequence number of the newest captured request.
    async fn seq(&self) -> Result<u64>;
    /// Captured requests newer than `seq`.
    async fn since(&self, seq: u64) -> Result<Vec<Captured>>;
    /// Send a request from page context (so TikTok's SDK signs it).
    async fn send(&self, req: &PreparedRequest) -> Result<RawResponse>;
    /// Is a captcha / verification puzzle on screen?
    async fn captcha_visible(&self) -> Result<bool>;
    /// End the remote-control session cleanly (before reconnecting).
    async fn close(&self) {}
    /// Open `url` in the TikTok tab (a full page load).
    async fn goto(&self, _url: &str) -> Result<()> {
        bail!("this page cannot navigate")
    }
    /// Comment-list answers TikTok's own page received after `seq`.
    async fn bodies(&self, _since: u64) -> Result<Vec<Body>> {
        Ok(vec![])
    }
    /// Run one of the bridge's page helpers (`scrollComments`, `openComments`).
    async fn page_action(&self, _name: &str) -> Result<String> {
        Ok(String::new())
    }
    /// A short description of what the tab shows (for the log).
    async fn diag(&self, _since: u64) -> Result<serde_json::Value> {
        Ok(serde_json::Value::Null)
    }
}

/// Something that can evaluate a JavaScript expression in the TikTok tab
/// (awaiting promises) and return the resulting string.
#[async_trait]
pub trait JsEval: Send + Sync {
    async fn eval_string(&self, expr: String) -> Result<String>;
    async fn close_session(&self) {}
}

/// Wrap a `window.__TTW` call: re-install the bridge if the page lost it, and
/// return the result as a JSON string.
pub fn wrap_call(call: &str) -> String {
    format!(
        "(async () => {{ if (!window.__TTW) {{ {BRIDGE_JS} }} return JSON.stringify(await ({call})); }})()"
    )
}

async fn call<T: serde::de::DeserializeOwned>(js: &(impl JsEval + ?Sized), c: &str) -> Result<T> {
    let s = js.eval_string(wrap_call(c)).await?;
    serde_json::from_str(&s).with_context(|| format!("decoding page answer: {:.200}", s))
}

#[async_trait]
impl<T: JsEval> TikTokPage for T {
    async fn whoami(&self) -> Result<WhoAmI> {
        call(self, "window.__TTW.whoami()").await
    }
    async fn seq(&self) -> Result<u64> {
        call(self, "window.__TTW.seq()").await
    }
    async fn since(&self, seq: u64) -> Result<Vec<Captured>> {
        call(self, &format!("window.__TTW.since({seq})")).await
    }
    async fn send(&self, req: &PreparedRequest) -> Result<RawResponse> {
        let arg = serde_json::to_string(req)?;
        call(self, &format!("window.__TTW.send({arg})")).await
    }
    async fn captcha_visible(&self) -> Result<bool> {
        call(self, "window.__TTW.captcha()").await
    }
    async fn close(&self) {
        self.close_session().await
    }
    async fn goto(&self, url: &str) -> Result<()> {
        let arg = serde_json::to_string(url)?;
        let _: bool = call(self, &format!("window.__TTW.goto({arg})")).await?;
        Ok(())
    }
    async fn bodies(&self, since: u64) -> Result<Vec<Body>> {
        call(self, &format!("window.__TTW.bodies({since})")).await
    }
    async fn page_action(&self, name: &str) -> Result<String> {
        if !name.chars().all(|c| c.is_ascii_alphanumeric()) {
            bail!("bad page action {name:?}");
        }
        call(self, &format!("window.__TTW.{name}()")).await
    }
    async fn diag(&self, since: u64) -> Result<serde_json::Value> {
        call(self, &format!("window.__TTW.diag({since})")).await
    }
}

// ---------------------------------------------------------------------------
// Chromium: Chrome DevTools Protocol
// ---------------------------------------------------------------------------

pub struct CdpPage {
    _browser: Browser,
    page: Page,
    _handler: tokio::task::JoinHandle<()>,
}

impl CdpPage {
    /// Attach to the browser at `ws_url`, pick (or open) a TikTok tab, install the bridge.
    pub async fn connect(ws_url: &str) -> Result<Self> {
        let (mut browser, mut handler) = Browser::connect(ws_url)
            .await
            .context("connecting to the browser")?;
        let handler_task = tokio::spawn(async move {
            // Individual protocol errors are not fatal; the stream ends when the browser closes.
            while handler.next().await.is_some() {}
        });
        let _ = browser.fetch_targets().await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        let mut chosen = None;
        for p in browser.pages().await.unwrap_or_default() {
            if let Ok(Some(u)) = p.url().await
                && u.contains("tiktok.com")
            {
                chosen = Some(p);
                break;
            }
        }
        let page = match chosen {
            Some(p) => p,
            None => browser
                .new_page("https://www.tiktok.com/")
                .await
                .context("opening a TikTok tab")?,
        };

        // Runs before TikTok's JS on every future navigation in this tab…
        page.evaluate_on_new_document(BRIDGE_JS.to_string())
            .await
            .context("installing the page bridge")?;
        // …and right now for the page that is already open.
        let _ = page
            .evaluate_expression(Self::params(BRIDGE_JS.to_string()))
            .await;

        Ok(Self {
            _browser: browser,
            page,
            _handler: handler_task,
        })
    }

    fn params(expr: String) -> EvaluateParams {
        EvaluateParams::builder()
            .expression(expr)
            .await_promise(true)
            .return_by_value(true)
            .build()
            .expect("valid evaluate params")
    }
}

#[async_trait]
impl JsEval for CdpPage {
    async fn eval_string(&self, expr: String) -> Result<String> {
        let res = self
            .page
            .evaluate_expression(Self::params(expr))
            .await
            .map_err(|e| match &e {
                chromiumoxide::error::CdpError::JavascriptException(ex) => anyhow!(
                    "page call failed: {}",
                    ex.exception
                        .as_ref()
                        .and_then(|o| o.description.clone())
                        .unwrap_or_else(|| ex.text.clone())
                ),
                _ => anyhow!("page call failed: {e}"),
            })?;
        res.into_value()
            .map_err(|e| anyhow!("page returned nothing usable: {e}"))
    }
}
