//! TikTok Wiper — clean your own public TikTok activity from your own browser.
//!
//! Module map:
//! - `browser`   find + launch a Chromium-based browser with a dedicated profile
//! - `page`      the CDP bridge into the TikTok tab (`js/ttw.js` runs inside it)
//! - `template`  learn-by-example: captured request → reusable template
//! - `listing`   read full lists via cursor paging
//! - `selection` order / range / exclude / resume filtering
//! - `throttle`  adaptive speed control
//! - `runner`    the run engine (queue, concurrency, captcha pause, persistence)
//! - `store`     state on disk (templates, done ids, failures, settings)
//! - `backup`    JSON + CSV export
//! - `worker`    async glue between the window and everything above
//! - `gui`       the window

pub mod backup;
pub mod browser;
pub mod gui;
pub mod listing;
pub mod model;
pub mod page;
pub mod page_bidi;
pub mod paths;
pub mod runner;
pub mod selection;
pub mod stats;
pub mod store;
pub mod template;
pub mod throttle;
pub mod worker;
