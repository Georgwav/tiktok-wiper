//! Learn-by-example: turn one captured request into a reusable template.
//!
//! The user performs an action once by hand. We pick the request it produced,
//! replace the item id with a placeholder, strip the signature parameters
//! (the page's own SDK adds fresh ones on replay) and store the result.

use crate::model::{ActionKind, Captured, Item, PreparedRequest};
use anyhow::{Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

pub const ID_PLACEHOLDER: &str = "{{ITEM_ID}}";
/// Comments: the video the comment is on.
pub const VIDEO_PLACEHOLDER: &str = "{{VIDEO_ID}}";

/// Query parameters that are signatures. They are removed before replay so the
/// page's own JS signs the request again.
const SIGNATURE_PARAMS: &[&str] = &[
    "x-bogus",
    "x-gnarly",
    "x-dynosaur",
    "_signature",
    "x-tt-params",
];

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
    // A comment is deleted "on a video": that id changes per comment too.
    let (url, body) = if action == ActionKind::DeleteComment {
        match video_id_in(c, Some(item_id)) {
            Some(v) => {
                let (u, _) = replace_id(&url, &v, VIDEO_PLACEHOLDER);
                (u, body.map(|b| replace_id(&b, &v, VIDEO_PLACEHOLDER).0))
            }
            None => (url, body),
        }
    } else {
        (url, body)
    };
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

/// Build the template for a video's comment list: like a list template, but
/// the video id becomes `{{VIDEO_ID}}`.
pub fn templatize_comment_list(c: &Captured) -> Result<RequestTemplate> {
    let Some(video) = video_id_in(c, None) else {
        bail!("this request does not name a video — open a video's comments and teach again");
    };
    let mut t = templatize_list(ActionKind::ListComments, c);
    t.url = replace_id(&t.url, &video, VIDEO_PLACEHOLDER).0;
    t.body = t.body.map(|b| replace_id(&b, &video, VIDEO_PLACEHOLDER).0);
    if !t.url.contains(VIDEO_PLACEHOLDER)
        && !t.body.as_deref().unwrap_or("").contains(VIDEO_PLACEHOLDER)
    {
        bail!("the video id {video} does not appear in this request — pick another request");
    }
    t.example_id = Some(video);
    Ok(t)
}

impl RequestTemplate {
    /// Fill in the item id.
    pub fn prepare(&self, item_id: &str) -> PreparedRequest {
        self.fill(item_id, None)
    }

    /// Fill in the item id and, for comments, the video id.
    pub fn prepare_item(&self, item: &Item) -> PreparedRequest {
        self.fill(&item.id, item.parent_id.as_deref())
    }

    fn fill(&self, item_id: &str, video_id: Option<&str>) -> PreparedRequest {
        let f = |s: &str| {
            let s = s.replace(ID_PLACEHOLDER, item_id);
            match video_id {
                Some(v) => s.replace(VIDEO_PLACEHOLDER, v),
                None => s,
            }
        };
        PreparedRequest {
            transport: self.transport.clone(),
            method: self.method.clone(),
            // Templates learned before a new signature name was known still carry
            // an old, stale signature: never replay one.
            url: strip_signature_params(&f(&self.url)),
            headers: self.headers.clone(),
            body: self.body.as_deref().map(f),
            max_text: 20_000,
        }
    }

    /// For the comment-list template: one page of one video's comments.
    pub fn prepare_comments_page(&self, video_id: &str, cursor: &str) -> PreparedRequest {
        let mut p = self.prepare_page(cursor, None);
        p.url = p.url.replace(VIDEO_PLACEHOLDER, video_id);
        // `prepare_page` re-encodes the query: the braces may now be escaped.
        p.url = p.url.replace("%7B%7BVIDEO_ID%7D%7D", video_id);
        p.body = p.body.map(|b| b.replace(VIDEO_PLACEHOLDER, video_id));
        p
    }

    /// For list templates: set `cursor` and `count` query parameters.
    pub fn prepare_page(&self, cursor: &str, count: Option<u32>) -> PreparedRequest {
        let url = match url::Url::parse(&self.url) {
            Ok(mut u) => {
                let mut pairs: Vec<(String, String)> = u
                    .query_pairs()
                    .filter(|(k, _)| {
                        k != "cursor"
                            && !(count.is_some() && k == "count")
                            && !SIGNATURE_PARAMS.contains(&k.to_ascii_lowercase().as_str())
                    })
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
static COMMENT_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(cid|comment_?id|reply_?id)$").unwrap());

/// `key=value` / JSON pairs of the URL query and the body.
fn params(c: &Captured) -> Vec<(String, String)> {
    let mut out = vec![];
    if let Ok(u) = url::Url::parse(&c.url) {
        out.extend(
            u.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned())),
        );
    }
    if let Some(b) = &c.body {
        if let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(b) {
            for (k, v) in m {
                match v {
                    serde_json::Value::String(s) => out.push((k, s)),
                    serde_json::Value::Number(n) => out.push((k, n.to_string())),
                    _ => {}
                }
            }
        } else {
            out.extend(
                url::form_urlencoded::parse(b.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned())),
            );
        }
    }
    out
}

fn is_long_number(v: &str) -> bool {
    v.len() >= 8 && v.chars().all(|c| c.is_ascii_digit())
}

/// The video a request is about (not `except`, which is e.g. the comment id).
pub fn video_id_in(c: &Captured, except: Option<&str>) -> Option<String> {
    let mentioned = |id: &str| {
        Some(id) != except
            && (replace_id(&c.url, id, "").1 > 0
                || replace_id(c.body.as_deref().unwrap_or(""), id, "").1 > 0)
    };
    if let Some(m) = VIDEO_IN_URL.captures(&c.page_url)
        && mentioned(&m[1])
    {
        return Some(m[1].to_string());
    }
    params(c)
        .into_iter()
        .find(|(k, v)| ID_KEY.is_match(k) && is_long_number(v) && mentioned(v))
        .map(|(_, v)| v)
}

/// Ids that probably identify the item acted on, best first, for `action`.
/// For comments the comment id (`cid`) comes first, not the video.
pub fn id_candidates_for(action: ActionKind, c: &Captured) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    if action == ActionKind::DeleteComment {
        for (k, v) in params(c) {
            if COMMENT_KEY.is_match(&k) && is_long_number(&v) && !out.contains(&v) {
                out.push(v);
            }
        }
        let video = video_id_in(c, out.first().map(String::as_str));
        for id in id_candidates(c) {
            if !out.contains(&id) && Some(&id) != video.as_ref() {
                out.push(id);
            }
        }
        // The video id last: it is almost never the right answer here.
        out.extend(video);
        return out;
    }
    id_candidates(c)
}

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

    const VID: &str = "7300000000000000009";
    const CID: &str = "7400000000000000123";

    #[test]
    fn stale_signatures_are_never_replayed() {
        // A template saved before "X-Dynosaur" was known still contains one.
        let mut t = templatize_list(
            ActionKind::ListComments,
            &cap(
                "GET",
                "https://www.tiktok.com/api/comment/list/?aweme_id={{VIDEO_ID}}&cursor=0",
                None,
                "",
            ),
        );
        t.url = "https://www.tiktok.com/api/comment/list/?aweme_id={{VIDEO_ID}}&count=20&cursor=140&X-Dynosaur=abc%3D%3D&msToken=m".into();
        let p = t.prepare_comments_page("7300000000000000555", "0");
        assert_eq!(
            p.url,
            "https://www.tiktok.com/api/comment/list/?aweme_id=7300000000000000555&count=20&msToken=m&cursor=0"
        );
        t.url = "https://www.tiktok.com/api/comment/delete/?aweme_id={{VIDEO_ID}}&X-Dynosaur=abc"
            .into();
        let item = Item {
            id: "1".into(),
            parent_id: Some("7300000000000000555".into()),
            ..Default::default()
        };
        assert_eq!(
            t.prepare_item(&item).url,
            "https://www.tiktok.com/api/comment/delete/?aweme_id=7300000000000000555"
        );
    }

    #[test]
    fn delete_comment_template_has_both_ids() {
        let c = cap(
            "POST",
            &format!(
                "https://www.tiktok.com/api/comment/delete/?aid=1988&aweme_id={VID}&X-Bogus=1"
            ),
            Some(&format!("cid={CID}&aweme_id={VID}")),
            &format!("https://www.tiktok.com/@creator/video/{VID}"),
        );
        let ids = id_candidates_for(ActionKind::DeleteComment, &c);
        assert_eq!(ids.first().map(String::as_str), Some(CID));
        assert_eq!(ids.last().map(String::as_str), Some(VID));
        let t = templatize(ActionKind::DeleteComment, &c, CID).unwrap();
        assert_eq!(
            t.url,
            "https://www.tiktok.com/api/comment/delete/?aid=1988&aweme_id={{VIDEO_ID}}"
        );
        assert_eq!(
            t.body.as_deref(),
            Some("cid={{ITEM_ID}}&aweme_id={{VIDEO_ID}}")
        );
        let item = Item {
            id: "7400000000000000999".into(),
            parent_id: Some("7300000000000000555".into()),
            ..Default::default()
        };
        let p = t.prepare_item(&item);
        assert!(p.url.ends_with("aweme_id=7300000000000000555"));
        assert_eq!(
            p.body.as_deref(),
            Some("cid=7400000000000000999&aweme_id=7300000000000000555")
        );
    }

    #[test]
    fn comment_list_template_replaces_the_video() {
        let c = cap(
            "GET",
            &format!(
                "https://www.tiktok.com/api/comment/list/?aweme_id={VID}&count=20&cursor=0&X-Bogus=1"
            ),
            None,
            &format!("https://www.tiktok.com/@creator/video/{VID}"),
        );
        let t = templatize_comment_list(&c).unwrap();
        assert!(t.url.contains("aweme_id={{VIDEO_ID}}"));
        let p = t.prepare_comments_page("7300000000000000555", "40");
        assert_eq!(
            p.url,
            "https://www.tiktok.com/api/comment/list/?aweme_id=7300000000000000555&count=20&cursor=40"
        );
        let c = cap(
            "GET",
            "https://www.tiktok.com/api/comment/list/?count=20",
            None,
            "",
        );
        assert!(templatize_comment_list(&c).is_err());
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
