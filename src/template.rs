//! Learn-by-example: turn one captured request into a reusable template.
//!
//! The user performs an action once by hand. We pick the request it produced,
//! replace the item id with a placeholder, strip the signature parameters
//! (the page's own SDK adds fresh ones on replay) and store the result.

use crate::model::{ActionKind, Captured, PreparedRequest};
use anyhow::{Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

pub const ID_PLACEHOLDER: &str = "{{ITEM_ID}}";

/// Query parameters that are signatures. They are removed before replay so the
/// page's own JS signs the request again.
const SIGNATURE_PARAMS: &[&str] = &["x-bogus", "x-gnarly", "_signature", "x-tt-params"];

/// Headers we never replay (signatures, or headers the browser sets itself).
const STRIP_HEADERS: &[&str] = &[
    "x-bogus",
    "x-gnarly",
    "x-tt-params",
    "x-ss-stub",
    "content-length",
    "cookie",
    "host",
    "origin",
    "referer",
    "user-agent",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestTemplate {
    pub action: ActionKind,
    pub transport: String,
    pub method: String,
    /// URL with signature params stripped. Item actions contain `{{ITEM_ID}}`.
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<String>,
    /// The id that was in the example (for display only).
    pub example_id: Option<String>,
    pub learned_at: chrono::DateTime<chrono::Utc>,
}

/// Remove signature query parameters from a URL.
pub fn strip_signature_params(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw) else {
        return raw.to_string();
    };
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !SIGNATURE_PARAMS.contains(&k.to_ascii_lowercase().as_str()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear().extend_pairs(kept);
    }
    u.to_string()
}

fn clean_headers(h: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    h.iter()
        .filter(|(k, _)| !STRIP_HEADERS.contains(&k.to_ascii_lowercase().as_str()))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect()
}

/// Replace every standalone occurrence of `id` (not part of a longer number).
fn replace_id(haystack: &str, id: &str, with: &str) -> (String, usize) {
    let mut out = String::with_capacity(haystack.len());
    let mut count = 0;
    let bytes = haystack.as_bytes();
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(id) {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let end = i + id.len();
            let after_ok = end >= bytes.len() || !bytes[end].is_ascii_digit();
            if before_ok && after_ok {
                out.push_str(with);
                count += 1;
                i = end;
                continue;
            }
        }
        let ch = haystack[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, count)
}

/// Build a template for an item action (e.g. remove repost) from one example.
pub fn templatize(action: ActionKind, c: &Captured, item_id: &str) -> Result<RequestTemplate> {
    let item_id = item_id.trim();
    if item_id.is_empty() || !item_id.chars().all(|c| c.is_ascii_digit()) {
        bail!("the item id must be a number, got {item_id:?}");
    }
    let url = strip_signature_params(&c.url);
    let (url, n_url) = replace_id(&url, item_id, ID_PLACEHOLDER);
    let (body, n_body) = match &c.body {
        Some(b) => {
            let (b, n) = replace_id(b, item_id, ID_PLACEHOLDER);
            (Some(b), n)
        }
        None => (None, 0),
    };
    if n_url + n_body == 0 {
        bail!(
            "the id {item_id} does not appear in this request — pick another request or another id"
        );
    }
    Ok(RequestTemplate {
        action,
        transport: c.transport.clone(),
        method: c.method.clone(),
        url,
        headers: clean_headers(&c.headers),
        body,
        example_id: Some(item_id.to_string()),
        learned_at: chrono::Utc::now(),
    })
}

/// Build a template for a list action (cursor paging); no id placeholder.
pub fn templatize_list(action: ActionKind, c: &Captured) -> RequestTemplate {
    RequestTemplate {
        action,
        transport: c.transport.clone(),
        method: c.method.clone(),
        url: strip_signature_params(&c.url),
        headers: clean_headers(&c.headers),
        body: c.body.clone(),
        example_id: None,
        learned_at: chrono::Utc::now(),
    }
}

impl RequestTemplate {
    /// Fill in the item id.
    pub fn prepare(&self, item_id: &str) -> PreparedRequest {
        PreparedRequest {
            transport: self.transport.clone(),
            method: self.method.clone(),
            url: self.url.replace(ID_PLACEHOLDER, item_id),
            headers: self.headers.clone(),
            body: self
                .body
                .as_ref()
                .map(|b| b.replace(ID_PLACEHOLDER, item_id)),
            max_text: 20_000,
        }
    }

    /// For list templates: set `cursor` and `count` query parameters.
    pub fn prepare_page(&self, cursor: &str, count: Option<u32>) -> PreparedRequest {
        let url = match url::Url::parse(&self.url) {
            Ok(mut u) => {
                let mut pairs: Vec<(String, String)> = u
                    .query_pairs()
                    .filter(|(k, _)| k != "cursor" && !(count.is_some() && k == "count"))
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                pairs.push(("cursor".into(), cursor.into()));
                if let Some(n) = count {
                    pairs.push(("count".into(), n.to_string()));
                }
                u.query_pairs_mut().clear().extend_pairs(pairs);
                u.to_string()
            }
            Err(_) => self.url.clone(),
        };
        PreparedRequest {
            transport: self.transport.clone(),
            method: self.method.clone(),
            url,
            headers: self.headers.clone(),
            body: self.body.clone(),
            max_text: 20_000_000,
        }
    }
}

// ---------------------------------------------------------------------------
// Picking the right request out of everything the page sent while learning.
// ---------------------------------------------------------------------------

static VIDEO_IN_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/(?:video|photo)/(\d{8,25})").unwrap());
static LONG_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\d])(\d{15,25})(?:[^\d]|$)").unwrap());
static ID_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(item|aweme|video|object|group)_?id").unwrap());

/// Ids that probably identify the item the user acted on, best first.
pub fn id_candidates(c: &Captured) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    // The video open in the tab is the strongest hint, if the request carries it.
    if let Some(m) = VIDEO_IN_URL.captures(&c.page_url) {
        let id = m[1].to_string();
        if c.url.contains(&id) || c.body.as_deref().unwrap_or("").contains(&id) {
            add(id);
        }
    }
    // Then parameters whose name looks like an item id.
    if let Ok(u) = url::Url::parse(&c.url) {
        for (k, v) in u.query_pairs() {
            if ID_KEY.is_match(&k) && v.len() >= 8 && v.chars().all(|c| c.is_ascii_digit()) {
                add(v.into_owned());
            }
        }
    }
    if let Some(b) = &c.body {
        for pair in b.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && ID_KEY.is_match(k)
                && v.len() >= 8
                && v.chars().all(|c| c.is_ascii_digit())
            {
                add(v.to_string());
            }
        }
        if let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(b) {
            for (k, v) in m {
                let s = match v {
                    serde_json::Value::String(s) => s,
                    serde_json::Value::Number(n) => n.to_string(),
                    _ => continue,
                };
                if ID_KEY.is_match(&k) && s.len() >= 8 && s.chars().all(|c| c.is_ascii_digit()) {
                    add(s);
                }
            }
        }
    }
    // Finally any long number in the path or body.
    let path_and_body = format!(
        "{} {}",
        url::Url::parse(&c.url)
            .map(|u| u.path().to_string())
            .unwrap_or_default(),
        c.body.as_deref().unwrap_or("")
    );
    for m in LONG_NUMBER.captures_iter(&path_and_body) {
        add(m[1].to_string());
    }
    out
}

/// Higher = more likely to be the request for `action`.
pub fn score(action: ActionKind, c: &Captured) -> i32 {
    let url = c.url.to_ascii_lowercase();
    let preview = c.response_preview.as_deref().unwrap_or("");
    let mut s = 0;
    match action {
        ActionKind::ListReposts => {
            if c.method != "GET" {
                s -= 20;
            }
            if url.contains("repost") {
                s += 20;
            } else {
                // Other feeds also return "itemList" (e.g. notifications).
                s -= 10;
            }
            if url.contains("item_list") {
                s += 10;
            }
            if url.contains("cursor=") {
                s += 3;
            }
            if preview.contains("\"itemList\"") || preview.contains("\"item_list\"") {
                s += 15;
            }
        }
        ActionKind::ListComments => {
            if c.method != "GET" {
                s -= 20;
            }
            if url.contains("comment") {
                s += 20;
            }
            if preview.contains("\"comments\"") {
                s += 10;
            }
        }
        _ => {
            if c.method == "GET" {
                s -= 15;
            } else {
                s += 5;
            }
            let words: &[&str] = match action {
                ActionKind::RemoveRepost => &["repost", "upvote"],
                ActionKind::CreateCollection => &["collection"],
                ActionKind::AddToCollection => &["collection", "collect"],
                ActionKind::DeleteComment => &["comment"],
                ActionKind::Unlike => &["digg", "like"],
                ActionKind::Unfavorite => &["collect", "favorite"],
                _ => &[],
            };
            if words.iter().any(|w| url.contains(w)) {
                s += 20;
            }
            if url.contains("delete") || url.contains("cancel") || url.contains("remove") {
                s += 5;
            }
            if !id_candidates(c).is_empty() {
                s += 5;
            }
        }
    }
    if matches!(c.status, Some(200..=299)) {
        s += 2;
    }
    s
}

/// All captured requests ranked for `action`, best first, obvious junk dropped.
pub fn rank(action: ActionKind, caps: &[Captured]) -> Vec<(i32, Captured)> {
    let mut v: Vec<(i32, Captured)> = caps
        .iter()
        .map(|c| (score(action, c), c.clone()))
        .filter(|(s, _)| *s > 0)
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.seq.cmp(&a.1.seq)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(method: &str, url: &str, body: Option<&str>, page: &str) -> Captured {
        Captured {
            seq: 1,
            ts: 0.0,
            transport: "fetch".into(),
            method: method.into(),
            url: url.into(),
            headers: BTreeMap::from([
                (
                    "content-type".into(),
                    "application/x-www-form-urlencoded".into(),
                ),
                ("x-bogus".into(), "abc".into()),
                ("tt-csrf-token".into(), "tok".into()),
            ]),
            body: body.map(Into::into),
            status: Some(200),
            response_preview: Some("{\"status_code\":0}".into()),
            page_url: page.into(),
        }
    }

    const ID: &str = "7312345678901234567";

    #[test]
    fn strips_signatures_but_keeps_other_params() {
        let u = strip_signature_params(
            "https://www.tiktok.com/a/b?aid=1988&X-Bogus=xyz&msToken=m&X-Gnarly=g&_signature=s",
        );
        assert_eq!(u, "https://www.tiktok.com/a/b?aid=1988&msToken=m");
    }

    #[test]
    fn templatize_replaces_id_in_query_and_body() {
        let c = cap(
            "POST",
            &format!(
                "https://www.tiktok.com/tiktok/v1/upvote/delete?item_id={ID}&aid=1988&X-Bogus=1"
            ),
            Some(&format!("item_id={ID}&other=1{ID}")),
            &format!("https://www.tiktok.com/@someone/video/{ID}"),
        );
        let t = templatize(ActionKind::RemoveRepost, &c, ID).unwrap();
        assert_eq!(
            t.url,
            "https://www.tiktok.com/tiktok/v1/upvote/delete?item_id={{ITEM_ID}}&aid=1988"
        );
        // "1{ID}" is a different, longer number: must not be touched.
        assert_eq!(
            t.body.as_deref(),
            Some(&*format!("item_id={{{{ITEM_ID}}}}&other=1{ID}"))
        );
        assert!(!t.headers.contains_key("x-bogus"));
        assert_eq!(
            t.headers.get("tt-csrf-token").map(String::as_str),
            Some("tok")
        );

        let p = t.prepare("42424242424242424");
        assert!(p.url.contains("item_id=42424242424242424"));
        assert!(p.body.unwrap().starts_with("item_id=42424242424242424&"));
    }

    #[test]
    fn templatize_rejects_missing_id() {
        let c = cap("POST", "https://www.tiktok.com/api/x?a=1", None, "");
        assert!(templatize(ActionKind::RemoveRepost, &c, ID).is_err());
        assert!(templatize(ActionKind::RemoveRepost, &c, "abc").is_err());
    }

    #[test]
    fn id_candidates_prefers_open_video() {
        let other = "7399999999999999999";
        let c = cap(
            "POST",
            &format!("https://www.tiktok.com/x?aweme_id={other}&item_id={ID}"),
            None,
            &format!("https://www.tiktok.com/@u/video/{ID}"),
        );
        let ids = id_candidates(&c);
        assert_eq!(ids[0], ID);
        assert!(ids.contains(&other.to_string()));
    }

    #[test]
    fn ranking_picks_repost_request() {
        let caps = vec![
            cap(
                "GET",
                "https://www.tiktok.com/api/recommend/item_list/?count=6",
                None,
                "",
            ),
            cap(
                "POST",
                &format!("https://www.tiktok.com/tiktok/v1/upvote/delete?item_id={ID}"),
                None,
                "",
            ),
            cap(
                "POST",
                "https://www.tiktok.com/api/commit/follow/user/",
                None,
                "",
            ),
        ];
        let r = rank(ActionKind::RemoveRepost, &caps);
        assert!(r[0].1.url.contains("upvote/delete"));
    }

    #[test]
    fn list_page_sets_cursor_and_count() {
        let c = cap(
            "GET",
            "https://www.tiktok.com/api/repost/item_list/?secUid=S&count=30&cursor=0&X-Bogus=1",
            None,
            "",
        );
        let t = templatize_list(ActionKind::ListReposts, &c);
        let p = t.prepare_page("1700000000000", None);
        assert_eq!(
            p.url,
            "https://www.tiktok.com/api/repost/item_list/?secUid=S&count=30&cursor=1700000000000"
        );
        let p = t.prepare_page("5", Some(16));
        assert!(p.url.ends_with("cursor=5&count=16"));
    }
}
