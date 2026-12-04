//! Reading lists (reposts) by replaying the learned list request with a cursor.

use crate::model::Item;
use anyhow::{Context, Result};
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
        });
    }
    let has_more = first(&v, &["hasMore", "has_more"])
        .map(|h| h.as_bool().unwrap_or_else(|| h.as_i64().unwrap_or(0) != 0))
        .unwrap_or(false);
    let next_cursor = first(&v, &["cursor", "max_cursor", "next_cursor"]).and_then(s);
    Ok(ListPage {
        items,
        next_cursor,
        has_more,
        status_code: status_code(&v),
        status_msg: status_msg(&v),
    })
}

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
