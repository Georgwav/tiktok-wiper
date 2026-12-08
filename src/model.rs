//! Plain data types shared by the whole app.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Every kind of request the app can learn by example.
///
/// v1 uses `ListReposts` and `RemoveRepost`. The other variants are part of the
/// design (same learn/replay engine) and are wired up in later milestones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// GET: one page of the profile's "Reposts" tab (cursor paging).
    ListReposts,
    /// POST: un-repost one video.
    RemoveRepost,
    /// POST: create a collection (milestone 2).
    CreateCollection,
    /// POST: add a video to a collection (milestone 2).
    AddToCollection,
    /// GET: a list that contains your own comments (milestone 3).
    ListComments,
    /// POST: delete one of your comments (milestone 3).
    DeleteComment,
    /// Later: likes and favorites.
    Unlike,
    Unfavorite,
}

impl ActionKind {
    pub fn label(self) -> &'static str {
        match self {
            ActionKind::ListReposts => "Reposts list",
            ActionKind::RemoveRepost => "Remove repost",
            ActionKind::CreateCollection => "Create collection",
            ActionKind::AddToCollection => "Add to collection",
            ActionKind::ListComments => "Comments list",
            ActionKind::DeleteComment => "Delete comment",
            ActionKind::Unlike => "Unlike",
            ActionKind::Unfavorite => "Remove favorite",
        }
    }

    /// List actions are replayed with a cursor; item actions with an item id.
    pub fn is_list(self) -> bool {
        matches!(self, ActionKind::ListReposts | ActionKind::ListComments)
    }

    /// Plain-language instructions shown while learning.
    pub fn teach_instructions(self) -> &'static str {
        match self {
            ActionKind::ListReposts => {
                "In the browser window: click your profile picture (top right) → open YOUR profile → click the \"Reposts\" tab. \
                 Scroll down a little so a few more reposts load. Then come back here and click \"I did it\"."
            }
            ActionKind::RemoveRepost => {
                "In the browser window: open ONE OLD reposted video (scroll down in the Reposts tab and click an old one, \
                 not one of the newest you want to keep). Click the Repost button on that video so it is no longer reposted. \
                 Then come back here and click \"I did it\". (This removes that one repost for real — it is already in your backup.)"
            }
            ActionKind::ListComments => {
                "In the browser window: open any video that has comments (for example one you commented on) and open its \
                 comments so they load. Then come back here and click \"I did it\"."
            }
            ActionKind::DeleteComment => {
                "In the browser window: open a video where you left a comment you want gone, find YOUR comment, \
                 open its menu (… or long-press) and choose Delete. Then come back here and click \"I did it\". \
                 (This deletes that one comment for real — it is already in your backup if the scan found it.)"
            }
            _ => "Perform this action once by hand in the browser window, then click \"I did it\".",
        }
    }
}

/// One request recorded by the in-page hook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Captured {
    pub seq: u64,
    #[serde(default)]
    pub ts: f64,
    pub transport: String,
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub response_preview: Option<String>,
    #[serde(default)]
    pub page_url: String,
}

impl Captured {
    /// The path part of the URL, for display.
    pub fn path(&self) -> String {
        url::Url::parse(&self.url)
            .map(|u| u.path().to_string())
            .unwrap_or_else(|_| self.url.clone())
    }
}

/// A request ready to be sent from the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreparedRequest {
    pub transport: String,
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<String>,
    pub max_text: usize,
}

/// What came back from the page after sending a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RawResponse {
    pub status: u16,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub error: Option<String>,
    /// The page's own signer had to sign it (see ttw.js `pageSign`).
    #[serde(default)]
    pub signed: bool,
}

/// The full answer of one of TikTok's own comment-list requests, as the page received it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Body {
    pub seq: u64,
    pub url: String,
    pub text: String,
}

/// Who is logged in, as read from the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WhoAmI {
    pub logged_in: bool,
    pub unique_id: Option<String>,
    pub sec_uid: Option<String>,
    pub nickname: Option<String>,
    #[serde(default)]
    pub source: String,
}

/// One entry of a list: a repost (id = video id) or one of your comments
/// (id = comment id, `parent_id` = video id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Item {
    pub id: String,
    pub author: String,
    pub description: String,
    pub url: String,
    /// Position in the list as TikTok returned it. 0 = newest.
    pub position: usize,
    /// Unix seconds. For reposts this is the VIDEO's upload time; TikTok's web
    /// list does not say when you reposted it.
    pub create_time: Option<i64>,
    /// For comments: the video the comment is on. `None` for reposts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}
