//! Which items get processed, and in which order.
//!
//! Input: the full list as TikTok returns it (index 0 = newest).
//! Steps, in this order:
//!   1. range filter that does not depend on order (skip latest N, older than date)
//!   2. remove excluded ids (e.g. the ones saved to a collection)
//!   3. sort by the chosen order
//!   4. "only first N" (counted in the chosen order)
//!   5. remove ids that are already done (resume)
//!
//! Step 5 comes after step 4 on purpose: if a "first 100" run stopped after 40,
//! restarting it does the remaining 60 — not another 100.

use crate::model::Item;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Order {
    NewestFirst,
    /// Default: start with your oldest reposts.
    #[default]
    OldestFirst,
}

impl Order {
    pub fn label(self) -> &'static str {
        match self {
            Order::NewestFirst => "newest → oldest",
            Order::OldestFirst => "oldest → newest",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Range {
    #[default]
    All,
    /// Keep the N newest, process the rest.
    SkipLatest(usize),
    /// Only items whose date is before this unix time (seconds).
    OlderThan(i64),
    /// Only the first N in the chosen order.
    FirstN(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Selection {
    pub order: Order,
    pub range: Range,
    pub exclude: BTreeSet<String>,
}

impl Selection {
    pub fn describe(&self) -> String {
        let r = match self.range {
            Range::All => "all".to_string(),
            Range::SkipLatest(n) => format!("all except the latest {n}"),
            Range::OlderThan(t) => format!(
                "only items older than {}",
                chrono::DateTime::from_timestamp(t, 0)
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_default()
            ),
            Range::FirstN(n) => format!("only the first {n}"),
        };
        let ex = if self.exclude.is_empty() {
            String::new()
        } else {
            format!(", {} excluded", self.exclude.len())
        };
        format!("{r}, {}{ex}", self.order.label())
    }
}

/// Build the work queue. `items` must be newest-first (as TikTok lists them).
pub fn build_queue(items: &[Item], sel: &Selection, done: &BTreeSet<String>) -> Vec<Item> {
    let mut v: Vec<Item> = items.to_vec();
    v.sort_by_key(|i| i.position);

    match sel.range {
        Range::SkipLatest(n) => {
            v = v.into_iter().skip(n).collect();
        }
        Range::OlderThan(t) => v.retain(|i| i.create_time.is_some_and(|c| c < t)),
        Range::All | Range::FirstN(_) => {}
    }

    v.retain(|i| !sel.exclude.contains(&i.id));

    if sel.order == Order::OldestFirst {
        v.reverse();
    }

    if let Range::FirstN(n) = sel.range {
        v.truncate(n);
    }

    v.retain(|i| !done.contains(&i.id));
    v
}

/// Parse an exclude list typed or pasted by the user: ids or video URLs,
/// separated by anything that is not a digit.
pub fn parse_id_list(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // URL like https://www.tiktok.com/@x/video/123 → 123
        let candidate = line.rsplit("/video/").next().unwrap_or(line);
        let digits: String = candidate
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.len() >= 8 {
            out.insert(digits);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(n: usize) -> Vec<Item> {
        // position 0 = newest, with decreasing dates.
        (0..n)
            .map(|i| Item {
                id: format!("{}", 1000 + i),
                author: "a".into(),
                description: String::new(),
                url: String::new(),
                position: i,
                create_time: Some(1_000_000 - i as i64 * 10),
                parent_id: None,
            })
            .collect()
    }

    fn ids(v: &[Item]) -> Vec<&str> {
        v.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn default_is_all_oldest_first() {
        let q = build_queue(&items(4), &Selection::default(), &BTreeSet::new());
        assert_eq!(ids(&q), ["1003", "1002", "1001", "1000"]);
    }

    #[test]
    fn oldest_first_reverses() {
        let sel = Selection {
            order: Order::OldestFirst,
            ..Default::default()
        };
        let q = build_queue(&items(4), &sel, &BTreeSet::new());
        assert_eq!(ids(&q), ["1003", "1002", "1001", "1000"]);
    }

    #[test]
    fn input_order_does_not_matter() {
        let mut it = items(4);
        it.reverse();
        let q = build_queue(&it, &Selection::default(), &BTreeSet::new());
        assert_eq!(ids(&q), ["1003", "1002", "1001", "1000"]);
    }

    #[test]
    fn skip_latest_keeps_newest_regardless_of_order() {
        for order in [Order::NewestFirst, Order::OldestFirst] {
            let sel = Selection {
                order,
                range: Range::SkipLatest(2),
                ..Default::default()
            };
            let mut q = ids(&build_queue(&items(5), &sel, &BTreeSet::new()))
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>();
            q.sort();
            assert_eq!(q, ["1002", "1003", "1004"]);
        }
    }

    #[test]
    fn first_n_counts_in_chosen_order() {
        let sel = Selection {
            order: Order::OldestFirst,
            range: Range::FirstN(2),
            ..Default::default()
        };
        assert_eq!(
            ids(&build_queue(&items(5), &sel, &BTreeSet::new())),
            ["1004", "1003"]
        );
        let sel = Selection {
            order: Order::NewestFirst,
            range: Range::FirstN(3),
            ..Default::default()
        };
        assert_eq!(
            ids(&build_queue(&items(5), &sel, &BTreeSet::new())),
            ["1000", "1001", "1002"]
        );
    }

    #[test]
    fn older_than_uses_date_and_drops_unknown_dates() {
        let mut it = items(5);
        it[4].create_time = None;
        // dates: 1_000_000, 999_990, 999_980, 999_970, None
        let sel = Selection {
            range: Range::OlderThan(999_985),
            order: Order::NewestFirst,
            ..Default::default()
        };
        assert_eq!(
            ids(&build_queue(&it, &sel, &BTreeSet::new())),
            ["1002", "1003"]
        );
    }

    #[test]
    fn exclude_list_is_respected() {
        let sel = Selection {
            exclude: ["1001".to_string(), "1003".to_string()].into(),
            order: Order::NewestFirst,
            ..Default::default()
        };
        assert_eq!(
            ids(&build_queue(&items(4), &sel, &BTreeSet::new())),
            ["1000", "1002"]
        );
    }

    #[test]
    fn exclude_applies_before_first_n() {
        // "first 2" with the newest excluded → the next two.
        let sel = Selection {
            range: Range::FirstN(2),
            exclude: ["1000".to_string()].into(),
            order: Order::NewestFirst,
        };
        assert_eq!(
            ids(&build_queue(&items(4), &sel, &BTreeSet::new())),
            ["1001", "1002"]
        );
    }

    #[test]
    fn resume_skips_done_without_extending_first_n() {
        let sel = Selection {
            range: Range::FirstN(3),
            order: Order::NewestFirst,
            ..Default::default()
        };
        let done: BTreeSet<String> = ["1000".to_string(), "1001".to_string()].into();
        // First 3 = 1000,1001,1002; two are done → only 1002 left (not 1003, 1004).
        assert_eq!(ids(&build_queue(&items(5), &sel, &done)), ["1002"]);
    }

    #[test]
    fn parse_ids_and_urls() {
        let s = "7300000000000000001, https://www.tiktok.com/@a/video/7300000000000000002?is_from_webapp=1\n  12 junk 7300000000000000003;";
        let got: Vec<String> = parse_id_list(s).into_iter().collect();
        assert_eq!(
            got,
            [
                "7300000000000000001",
                "7300000000000000002",
                "7300000000000000003"
            ]
        );
    }
}
