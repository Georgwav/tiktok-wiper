//! Everything that must survive a restart: learned templates, which items are
//! done, which failed, user settings. One JSON file, written atomically.

use crate::model::{ActionKind, Item};
use crate::selection::Selection;
use crate::template::RequestTemplate;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub browser_name: Option<String>,
    pub debug_port: u16,
    pub concurrency: usize,
    pub delay_ms: u64,
    pub dry_run: bool,
    pub selection: Selection,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            browser_name: None,
            debug_port: 9333,
            concurrency: 1,
            delay_ms: 400,
            dry_run: true,
            selection: Selection::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreData {
    pub version: u32,
    #[serde(default)]
    pub templates: BTreeMap<ActionKind, RequestTemplate>,
    /// Item ids that were successfully processed, per action.
    #[serde(default)]
    pub done: BTreeMap<ActionKind, BTreeSet<String>>,
    /// Item id → last error, per action.
    #[serde(default)]
    pub failed: BTreeMap<ActionKind, BTreeMap<String, String>>,
    #[serde(default)]
    pub settings: Settings,
    /// The last full list we read, so a restart does not need to re-read it.
    #[serde(default)]
    pub last_list: BTreeMap<ActionKind, Vec<Item>>,
    #[serde(default)]
    pub last_backup: Option<PathBuf>,
    /// The account this state belongs to (so we never mix two accounts).
    #[serde(default)]
    pub account: Option<String>,
}

impl Default for StoreData {
    fn default() -> Self {
        Self {
            version: 1,
            templates: Default::default(),
            done: Default::default(),
            failed: Default::default(),
            settings: Default::default(),
            last_list: Default::default(),
            last_backup: None,
            account: None,
        }
    }
}

#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    pub data: StoreData,
}

impl Store {
    /// Open (or create) the store. A corrupt file is kept aside, not deleted.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let data = match std::fs::read_to_string(&path) {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(d) => d,
                Err(e) => {
                    let aside = path.with_extension(format!(
                        "corrupt-{}.json",
                        chrono::Local::now().format("%Y%m%d-%H%M%S")
                    ));
                    let _ = std::fs::rename(&path, &aside);
                    eprintln!("state file unreadable ({e}); moved to {}", aside.display());
                    StoreData::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StoreData::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self { path, data })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write to a temp file, then rename: a crash never leaves a half-written file.
    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.data)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn done(&self, a: ActionKind) -> BTreeSet<String> {
        self.data.done.get(&a).cloned().unwrap_or_default()
    }

    pub fn mark_done(&mut self, a: ActionKind, id: &str) {
        self.data.done.entry(a).or_default().insert(id.to_string());
        if let Some(f) = self.data.failed.get_mut(&a) {
            f.remove(id);
        }
    }

    pub fn mark_failed(&mut self, a: ActionKind, id: &str, why: &str) {
        self.data
            .failed
            .entry(a)
            .or_default()
            .insert(id.to_string(), why.to_string());
    }

    /// Verify found an item still present although we thought it was done.
    pub fn unmark_done(&mut self, a: ActionKind, id: &str) {
        if let Some(d) = self.data.done.get_mut(&a) {
            d.remove(id);
        }
    }

    pub fn failed(&self, a: ActionKind) -> BTreeMap<String, String> {
        self.data.failed.get(&a).cloned().unwrap_or_default()
    }

    /// If a different account logs in, forget per-account progress.
    /// Returns true if something was reset.
    pub fn bind_account(&mut self, handle: &str) -> bool {
        match &self.data.account {
            Some(a) if a == handle => false,
            Some(_) => {
                self.data.done.clear();
                self.data.failed.clear();
                self.data.last_list.clear();
                self.data.templates.retain(|k, _| !k.is_list()); // list URLs contain the old account's id
                self.data.account = Some(handle.to_string());
                true
            }
            None => {
                self.data.account = Some(handle.to_string());
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_resume_state() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state.json");
        {
            let mut s = Store::open(&p).unwrap();
            s.mark_failed(ActionKind::RemoveRepost, "1", "boom");
            s.mark_done(ActionKind::RemoveRepost, "1");
            s.mark_done(ActionKind::RemoveRepost, "2");
            s.mark_failed(ActionKind::RemoveRepost, "3", "nope");
            s.data.settings.concurrency = 3;
            s.save().unwrap();
        }
        let s = Store::open(&p).unwrap();
        assert_eq!(
            s.done(ActionKind::RemoveRepost),
            ["1".to_string(), "2".to_string()].into()
        );
        assert_eq!(
            s.failed(ActionKind::RemoveRepost)
                .keys()
                .collect::<Vec<_>>(),
            ["3"]
        );
        assert_eq!(s.data.settings.concurrency, 3);
        assert!(s.done(ActionKind::DeleteComment).is_empty());
    }

    #[test]
    fn corrupt_file_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state.json");
        std::fs::write(&p, "{not json").unwrap();
        let s = Store::open(&p).unwrap();
        assert!(s.data.done.is_empty());
        assert!(!p.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn switching_account_resets_progress() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("s.json")).unwrap();
        assert!(!s.bind_account("me"));
        s.mark_done(ActionKind::RemoveRepost, "1");
        assert!(!s.bind_account("me"));
        assert_eq!(s.done(ActionKind::RemoveRepost).len(), 1);
        assert!(s.bind_account("someone_else"));
        assert!(s.done(ActionKind::RemoveRepost).is_empty());
    }
}
