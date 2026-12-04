//! Backup export (JSON + CSV). Always written before any real removal.

use crate::model::Item;
use anyhow::Result;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
struct BackupFile<'a> {
    kind: &'a str,
    account: Option<&'a str>,
    exported_at: String,
    count: usize,
    note: &'a str,
    items: &'a [Item],
}

/// Write `<dir>/<kind>-<timestamp>.json` and `.csv`. Returns both paths.
pub fn write_backup(
    dir: &Path,
    kind: &str,
    account: Option<&str>,
    items: &[Item],
) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let json_path = dir.join(format!("{kind}-{stamp}.json"));
    let csv_path = dir.join(format!("{kind}-{stamp}.csv"));

    let file = BackupFile {
        kind,
        account,
        exported_at: chrono::Local::now().to_rfc3339(),
        count: items.len(),
        note: "position 0 = newest. create_time is the video's upload time (unix seconds), not when you reposted it.",
        items,
    };
    std::fs::write(&json_path, serde_json::to_vec_pretty(&file)?)?;

    let mut w = csv::Writer::from_path(&csv_path)?;
    w.write_record([
        "position",
        "id",
        "author",
        "description",
        "url",
        "video_date",
    ])?;
    for it in items {
        let date = it
            .create_time
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        w.write_record([
            it.position.to_string(),
            it.id.clone(),
            it.author.clone(),
            it.description.clone(),
            it.url.clone(),
            date,
        ])?;
    }
    w.flush()?;
    Ok((json_path, csv_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_json_and_csv() {
        let dir = tempfile::tempdir().unwrap();
        let items = crate::listing::parse_list_page(
            include_str!("../tests/fixtures/repost_list_page.json"),
            0,
        )
        .unwrap()
        .items;
        let (j, c) = write_backup(dir.path(), "reposts", Some("me"), &items).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(j).unwrap()).unwrap();
        assert_eq!(v["count"], 3);
        assert_eq!(v["items"][1]["author"], "bob");
        let csv = std::fs::read_to_string(c).unwrap();
        assert_eq!(csv.lines().count(), 4);
        assert!(csv.contains("\"second, with \"\"quotes\"\", and commas\""));
    }
}
