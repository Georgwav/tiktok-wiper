//! Reading lists (reposts) by replaying the learned list request with a cursor.

use crate::model::Item;
use anyhow::{Context, Result, bail};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ListPage {
    pub items: Vec<Item>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub status_code: i64,
    pub status_msg: Option<String>,
}

fn s(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn first<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| v.get(*k)).filter(|v| !v.is_null())
}

/// TikTok returns `statusCode` or `status_code`; 0 means OK.
pub fn status_code(v: &Value) -> i64 {
    first(v, &["statusCode", "status_code"])
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

pub fn status_msg(v: &Value) -> Option<String> {
    first(v, &["statusMsg", "status_msg", "message"])
        .and_then(s)
        .filter(|m| !m.is_empty())
}

/// Parse one page. `position_offset` = how many items came before this page.
pub fn parse_list_page(text: &str, position_offset: usize) -> Result<ListPage> {
    let v: Value = serde_json::from_str(text).context("list response is not JSON")?;
    let arr = first(&v, &["itemList", "item_list", "aweme_list", "items"])
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut items = Vec::with_capacity(arr.len());
    for (i, it) in arr.iter().enumerate() {
        let Some(id) = first(it, &["id", "aweme_id", "item_id"]).and_then(s) else {
            continue;
        };
        let author_obj = it.get("author");
        let author = author_obj
            .and_then(|a| first(a, &["uniqueId", "unique_id"]))
            .and_then(s)
            .or_else(|| it.get("author").and_then(s))
            .unwrap_or_default();
        let description = first(it, &["desc", "description", "title"])
            .and_then(s)
            .unwrap_or_default();
        let create_time = first(it, &["createTime", "create_time"])
            .and_then(|v| v.as_i64().or_else(|| s(v)?.parse().ok()));
        let url = if author.is_empty() {
            format!("https://www.tiktok.com/video/{id}")
        } else {
            format!("https://www.tiktok.com/@{author}/video/{id}")
        };
        items.push(Item {
            id,
            author,
            description,
            url,
            position: position_offset + i,
            create_time,
            parent_id: None,
        });
    }
    let has_more = first(&v, &["hasMore", "has_more"])
        .map(|h| h.as_bool().unwrap_or_else(|| h.as_i64().unwrap_or(0) != 0))
        .unwrap_or(false);
    let next_cursor = first(&v, &["cursor", "max_cursor", "next_cursor"]).and_then(s);
    // `{}` or some unrelated JSON is a hiccup, not "you have no reposts".
    if status_code(&v) == 0
        && first(&v, &["itemList", "item_list", "aweme_list", "items"]).is_none()
        && first(&v, &["hasMore", "has_more"]).is_none()
    {
        bail!("the answer contains no list");
    }
    Ok(ListPage {
        items,
        next_cursor,
        has_more,
        status_code: status_code(&v),
        status_msg: status_msg(&v),
    })
}

/// Who "me" is, to pick my own comments out of a video's comment list.
#[derive(Debug, Clone, Default)]
pub struct Me {
    pub unique_id: Option<String>,
    pub sec_uid: Option<String>,
    pub uid: Option<String>,
}

impl Me {
    fn is(&self, user: Option<&Value>) -> bool {
        let Some(u) = user else { return false };
        let field = |keys: &[&str]| first(u, keys).and_then(s);
        let eq = |mine: &Option<String>, theirs: Option<String>| match (mine, theirs) {
            (Some(a), Some(b)) => !a.is_empty() && a.eq_ignore_ascii_case(&b),
            _ => false,
        };
        eq(&self.unique_id, field(&["unique_id", "uniqueId"]))
            || eq(&self.sec_uid, field(&["sec_uid", "secUid"]))
            || eq(&self.uid, field(&["uid", "id"]))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommentPage {
    /// Only MY comments (top-level, plus replies TikTok shows inline).
    pub mine: Vec<Item>,
    /// How many comments the page had in total (to tell an empty page from a filtered one).
    pub seen: usize,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub status_code: i64,
    pub status_msg: Option<String>,
}

fn comment_item(c: &Value, video_id: &str) -> Option<Item> {
    let id = first(c, &["cid", "comment_id", "id"]).and_then(s)?;
    let video = first(c, &["aweme_id", "item_id"])
        .and_then(s)
        .unwrap_or_else(|| video_id.to_string());
    let author = c
        .get("user")
        .and_then(|u| first(u, &["unique_id", "uniqueId"]))
        .and_then(s)
        .unwrap_or_default();
    Some(Item {
        id,
        author,
        description: first(c, &["text", "comment", "content"])
            .and_then(s)
            .unwrap_or_default(),
        url: format!("https://www.tiktok.com/video/{video}"),
        position: 0,
        create_time: first(c, &["create_time", "createTime"])
            .and_then(|v| v.as_i64().or_else(|| s(v)?.parse().ok())),
        parent_id: Some(video),
    })
}

/// Parse one page of a video's comment list and keep only `me`'s comments.
pub fn parse_comment_page(text: &str, video_id: &str, me: &Me) -> Result<CommentPage> {
    let v: Value = serde_json::from_str(text).context("comment list response is not JSON")?;
    let arr = first(&v, &["comments", "commentList", "comment_list"])
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut mine = vec![];
    for c in &arr {
        if me.is(c.get("user"))
            && let Some(it) = comment_item(c, video_id)
        {
            mine.push(it);
        }
        // TikTok shows a few replies inline under each comment.
        for r in first(c, &["reply_comment", "replyComment"])
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if me.is(r.get("user"))
                && let Some(it) = comment_item(r, video_id)
            {
                mine.push(it);
            }
        }
    }
    let has_more = first(&v, &["has_more", "hasMore"])
        .map(|h| h.as_bool().unwrap_or_else(|| h.as_i64().unwrap_or(0) != 0))
        .unwrap_or(false);
    Ok(CommentPage {
        mine,
        seen: arr.len(),
        next_cursor: first(&v, &["cursor"]).and_then(s),
        has_more,
        status_code: status_code(&v),
        status_msg: status_msg(&v),
    })
}

/// Video ids in a file the user dropped or pasted: a TikTok "Download your
/// data" export (JSON: only the comments section is used, so watch history
/// does not end up in the list) or any text with video links.
/// Returns (video ids, comment entries without a video link).
pub fn videos_from_export(text: &str) -> (Vec<String>, usize) {
    let mut ids: Vec<String> = vec![];
    let mut push = |id: String| {
        if !ids.contains(&id) {
            ids.push(id);
        }
    };
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        // Plain text (e.g. "Comments.txt" from a TXT export, or pasted links):
        // only real video links count, not every number in the file.
        for m in VIDEO_LINK.captures_iter(text) {
            push(m[1].to_string());
        }
        return (ids, 0);
    };
    let mut no_link = 0;
    fn walk(v: &Value, in_comments: bool, out: &mut Vec<String>, no_link: &mut usize) {
        match v {
            Value::Object(m) => {
                // One comment entry: {"date": …, "comment": "…", "url": …}
                let is_entry = in_comments
                    && m.keys().any(|k| k.eq_ignore_ascii_case("comment"))
                    && !m.values().any(|x| x.is_object() || x.is_array());
                let before = out.len();
                for (k, x) in m {
                    let c = in_comments || k.to_ascii_lowercase().contains("comment");
                    walk(x, c, out, no_link);
                }
                if is_entry && out.len() == before {
                    *no_link += 1;
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, in_comments, out, no_link)),
            Value::String(st) if in_comments => {
                for m in VIDEO_LINK.captures_iter(st) {
                    out.push(m[1].to_string());
                }
            }
            _ => {}
        }
    }
    let mut found = vec![];
    walk(&v, false, &mut found, &mut no_link);
    for id in found {
        push(id);
    }
    (ids, no_link)
}

static VIDEO_LINK: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"/(?:video|v|photo)/(\d{15,22})").unwrap());

/// Merge a page into the running list, skipping duplicates. Returns how many were new.
pub fn merge(
    all: &mut Vec<Item>,
    seen: &mut std::collections::HashSet<String>,
    page: Vec<Item>,
) -> usize {
    let mut added = 0;
    for mut it in page {
        if seen.insert(it.id.clone()) {
            it.position = all.len();
            all.push(it);
            added += 1;
        }
    }
    added
}

/// What to do after a list page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// TikTok says this was the last page.
    Done,
    /// Read the page at `Pager::cursor` (the next one, or the same one again).
    Read,
    /// TikTok says there is more but does not hand it out.
    GiveUp,
}

/// Walks through a list. TikTok sometimes answers a page with nothing new on
/// it although more pages follow, so only `hasMore = false` ends the list.
#[derive(Debug, Clone)]
pub struct Pager {
    pub cursor: String,
    barren: u32,
    pages: u32,
}

impl Default for Pager {
    fn default() -> Self {
        Self {
            cursor: "0".into(),
            barren: 0,
            pages: 0,
        }
    }
}

impl Pager {
    /// Pages in a row without anything new before giving up.
    const MAX_BARREN: u32 = 5;
    const MAX_PAGES: u32 = 2000;

    /// `added` = how many items of the page were new.
    pub fn step(&mut self, added: usize, has_more: bool, next: Option<String>) -> Step {
        self.pages += 1;
        if !has_more {
            return Step::Done;
        }
        self.barren = if added == 0 { self.barren + 1 } else { 0 };
        if self.barren >= Self::MAX_BARREN || self.pages >= Self::MAX_PAGES {
            return Step::GiveUp;
        }
        if let Some(n) = next.filter(|n| !n.is_empty()) {
            self.cursor = n;
        }
        Step::Read
    }

    /// Did the last page bring nothing new?
    pub fn is_barren(&self) -> bool {
        self.barren > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture() {
        let text = include_str!("../tests/fixtures/repost_list_page.json");
        let p = parse_list_page(text, 30).unwrap();
        assert_eq!(p.items.len(), 3);
        assert_eq!(p.items[0].id, "7300000000000000001");
        assert_eq!(p.items[0].author, "alice");
        assert_eq!(p.items[0].position, 30);
        assert_eq!(
            p.items[0].url,
            "https://www.tiktok.com/@alice/video/7300000000000000001"
        );
        assert_eq!(p.items[2].create_time, Some(1_690_000_000));
        assert!(p.has_more);
        assert_eq!(p.next_cursor.as_deref(), Some("1699999999000"));
        assert_eq!(p.status_code, 0);
    }

    #[test]
    fn handles_empty_and_error_pages() {
        let p = parse_list_page(
            r#"{"statusCode":10201,"statusMsg":"rate","hasMore":false}"#,
            0,
        )
        .unwrap();
        assert!(p.items.is_empty());
        assert_eq!(p.status_code, 10201);
        assert_eq!(p.status_msg.as_deref(), Some("rate"));
        assert!(parse_list_page("<html>", 0).is_err());
        assert!(parse_list_page("{}", 0).is_err(), "not an empty list");
        let p = parse_list_page(r#"{"statusCode":0,"hasMore":false}"#, 0).unwrap();
        assert!(p.items.is_empty() && !p.has_more);
    }

    #[test]
    fn pager_reads_past_empty_pages_and_gives_up_eventually() {
        let mut p = Pager::default();
        assert_eq!(p.step(3, true, Some("3".into())), Step::Read);
        assert_eq!(p.step(0, true, Some("6".into())), Step::Read);
        assert_eq!(p.cursor, "6");
        // No usable cursor: the same page is read again.
        assert_eq!(p.step(0, true, None), Step::Read);
        assert_eq!(p.cursor, "6");
        assert_eq!(p.step(2, true, Some("9".into())), Step::Read);
        assert!(!p.is_barren());
        assert_eq!(p.step(0, false, None), Step::Done);

        let mut p = Pager::default();
        let steps: Vec<_> = (0..5).map(|_| p.step(0, true, Some("0".into()))).collect();
        assert_eq!(steps[3], Step::Read);
        assert_eq!(steps[4], Step::GiveUp);
    }

    fn me() -> Me {
        Me {
            unique_id: Some("TestUser".into()),
            sec_uid: Some("SEC123".into()),
            uid: None,
        }
    }

    #[test]
    fn comment_page_keeps_only_mine_including_inline_replies() {
        let text = r#"{"status_code":0,"cursor":20,"has_more":1,"comments":[
            {"cid":"7400000000000000101","text":"first!","create_time":1700000000,"aweme_id":"7300000000000000009","user":{"unique_id":"someone"},
             "reply_comment":[{"cid":"7400000000000000102","text":"my reply","create_time":1700000100,"user":{"unique_id":"other","sec_uid":"SEC123"}}]},
            {"cid":"7400000000000000103","text":"mine","create_time":"1700000200","user":{"unique_id":"testuser"}}
        ]}"#;
        let p = parse_comment_page(text, "7300000000000000009", &me()).unwrap();
        assert_eq!(p.seen, 2);
        assert!(p.has_more);
        assert_eq!(p.next_cursor.as_deref(), Some("20"));
        let ids: Vec<_> = p.mine.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["7400000000000000102", "7400000000000000103"]);
        assert_eq!(p.mine[1].create_time, Some(1_700_000_200));
        assert_eq!(p.mine[1].parent_id.as_deref(), Some("7300000000000000009"));
        assert_eq!(p.mine[1].description, "mine");
        // `comments: null` is how TikTok says "no comments".
        let p = parse_comment_page(
            r#"{"status_code":0,"comments":null,"has_more":0}"#,
            "1",
            &me(),
        )
        .unwrap();
        assert_eq!((p.seen, p.has_more), (0, false));
    }

    #[test]
    fn export_uses_only_the_comments_section() {
        let text = r#"{"Activity":{"Video Browsing History":{"VideoList":[{"Date":"x","Link":"https://www.tiktokv.com/share/video/7111111111111111111/"}]}},
            "Comment":{"Comments":{"CommentsList":[
              {"date":"2024-01-01 10:00:00","comment":"nice","url":"https://www.tiktok.com/@a/video/7222222222222222222"},
              {"date":"2024-01-02 10:00:00","comment":"no link here"}]}}}"#;
        let (ids, no_link) = videos_from_export(text);
        assert_eq!(ids, ["7222222222222222222"]);
        assert_eq!(no_link, 1);
        let (ids, _) = videos_from_export(
            "https://www.tiktok.com/@a/video/7333333333333333333\nhttps://www.tiktok.com/@b/video/7444444444444444444?lang=en",
        );
        assert_eq!(ids, ["7333333333333333333", "7444444444444444444"]);
    }

    #[test]
    fn merge_dedupes_and_renumbers() {
        let mk = |id: &str| Item {
            id: id.into(),
            author: String::new(),
            description: String::new(),
            url: String::new(),
            position: 99,
            create_time: None,
            parent_id: None,
        };
        let mut all = vec![];
        let mut seen = Default::default();
        assert_eq!(merge(&mut all, &mut seen, vec![mk("1"), mk("2")]), 2);
        assert_eq!(merge(&mut all, &mut seen, vec![mk("2"), mk("3")]), 1);
        assert_eq!(
            all.iter().map(|i| i.position).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }
}
