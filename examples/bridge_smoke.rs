//! Developer smoke test for the page bridge (no GUI).
//!
//! 1. Start a Chromium-based browser with `--remote-debugging-port=9333`
//! 2. `cargo run --example bridge_smoke -- 9333`
//!
//! It attaches, installs ttw.js, prints who is logged in, fires one request
//! from the page and shows that the hook captured it.

use tiktok_wiper::model::PreparedRequest;
use tiktok_wiper::page::{CdpPage, TikTokPage};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(9333);
    let ws = tiktok_wiper::browser::wait_for_ws_url(port, std::time::Duration::from_secs(10))?;
    println!("ws: {ws}");
    let page = CdpPage::connect(&ws).await?;
    println!("whoami: {:?}", page.whoami().await?);
    println!("captcha visible: {}", page.captcha_visible().await?);
    let before = page.seq().await?;
    let resp = page
        .send(&PreparedRequest {
            transport: "fetch".into(),
            method: "GET".into(),
            url: "https://www.tiktok.com/api/bridge-smoke-test/?aid=1988".into(),
            headers: Default::default(),
            body: None,
            max_text: 200,
        })
        .await?;
    println!(
        "send → status {} error {:?} text {:.80}",
        resp.status, resp.error, resp.text
    );
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    for c in page.since(before).await? {
        println!(
            "captured #{} {} {} {} status={:?}",
            c.seq, c.transport, c.method, c.url, c.status
        );
    }
    Ok(())
}
