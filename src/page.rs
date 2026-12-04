//! The bridge between Rust and the TikTok tab.
//!
//! `TikTokPage` is a trait so the run engine can be tested with a fake page.
//! `CdpPage` is the real thing: it talks to the browser over the Chrome
//! DevTools Protocol and calls the functions of the injected `ttw.js`.

use crate::model::{Captured, PreparedRequest, RawResponse, WhoAmI};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use chromiumoxide::Browser;
use chromiumoxide::Page;
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use futures::StreamExt;
use serde::de::DeserializeOwned;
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
}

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
            while let Some(ev) = handler.next().await {
                if ev.is_err() {
                    // Individual protocol errors are not fatal; the stream ends when the browser closes.
                    continue;
                }
            }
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

    /// Evaluate `call` (an expression using `window.__TTW`) and decode its JSON result.
    /// Re-installs the bridge first if the page lost it.
    async fn call<T: DeserializeOwned>(&self, call: &str) -> Result<T> {
        let expr = format!(
            "(async () => {{ if (!window.__TTW) {{ {BRIDGE_JS} }} return JSON.stringify(await ({call})); }})()"
        );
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
        let s: String = res
            .into_value()
            .map_err(|e| anyhow!("page returned nothing usable: {e}"))?;
        serde_json::from_str(&s).with_context(|| format!("decoding page answer: {:.200}", s))
    }
}

#[async_trait]
impl TikTokPage for CdpPage {
    async fn whoami(&self) -> Result<WhoAmI> {
        self.call("window.__TTW.whoami()").await
    }
    async fn seq(&self) -> Result<u64> {
        self.call("window.__TTW.seq()").await
    }
    async fn since(&self, seq: u64) -> Result<Vec<Captured>> {
        self.call(&format!("window.__TTW.since({seq})")).await
    }
    async fn send(&self, req: &PreparedRequest) -> Result<RawResponse> {
        let arg = serde_json::to_string(req)?;
        self.call(&format!("window.__TTW.send({arg})")).await
    }
    async fn captcha_visible(&self) -> Result<bool> {
        self.call("window.__TTW.captcha()").await
    }
}
