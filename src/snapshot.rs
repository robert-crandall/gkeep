use std::{
    collections::{BTreeMap, HashSet},
    fmt,
};

use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use crate::{Error, timestamp};

pub struct Item {
    pub id: String,
    pub text: String,
    pub checked: bool,
}

pub struct List {
    pub id: String,
    pub title: String,
    pub items: Vec<Item>,
}

pub struct Snapshot {
    pub(crate) version: String,
    lists: BTreeMap<String, List>,
    wire_items: BTreeMap<String, Value>,
    skipped: usize,
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("lists", &self.lists.len())
            .field("skipped", &self.skipped)
            .finish_non_exhaustive()
    }
}

impl Snapshot {
    pub fn lists(&self) -> impl Iterator<Item = &List> {
        self.lists.values()
    }

    pub fn list(&self, id: &str) -> Option<&List> {
        self.lists.get(id)
    }

    /// Nodes that could not be decoded across all pages of this read.
    pub fn skipped_nodes(&self) -> usize {
        self.skipped
    }

    pub(crate) fn deletions(&self, list_id: &str, ids: &[&str]) -> Result<Vec<Value>, Error> {
        self.list(list_id).ok_or(Error::Protocol)?;
        let deleted = Value::String(timestamp());
        let mut seen = HashSet::new();
        let mut nodes = Vec::new();
        for &id in ids {
            if !seen.insert(id) {
                continue;
            }
            let mut node = self
                .wire_items
                .get(id)
                .filter(|node| node["parentId"] == list_id)
                .ok_or(Error::Protocol)?
                .clone();
            node["timestamps"]["deleted"] = deleted.clone();
            node["parentServerId"] = Value::Null;
            nodes.push(node);
        }
        Ok(nodes)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Page {
    #[serde(default)]
    pub to_version: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub nodes: Vec<Box<RawValue>>,
    #[serde(default)]
    force_full_resync: bool,
    #[serde(default)]
    upgrade_recommended: bool,
    merge_conflict: Option<Box<RawValue>>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct ApiError {
    code: u16,
}

impl Page {
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let page: Self = serde_json::from_slice(bytes).map_err(|_| Error::Protocol)?;
        if let Some(error) = page.error {
            return Err(Error::Api(error.code));
        }
        if page.to_version.trim().is_empty()
            || page.force_full_resync
            || page.upgrade_recommended
            || page.merge_conflict.is_some()
        {
            return Err(Error::Protocol);
        }
        // Check conflicts even in write acknowledgements and nodes with invalid text.
        #[derive(Deserialize)]
        struct Flags {
            #[serde(rename = "mergeConflict")]
            conflict: Option<Box<RawValue>>,
        }
        for raw in &page.nodes {
            if serde_json::from_str::<Flags>(raw.get()).is_ok_and(|flags| flags.conflict.is_some())
            {
                return Err(Error::Protocol);
            }
        }
        Ok(page)
    }
}

#[derive(Default)]
pub(crate) struct Pending {
    lists: BTreeMap<String, List>,
    items: BTreeMap<String, Value>,
    skipped: usize,
}

fn active(node: &Value) -> bool {
    let times = &node["timestamps"];
    ["deleted", "trashed"].iter().all(|key| {
        let value = &times[*key];
        value.is_null()
            || value.as_str().is_some_and(|s| {
                s == "1970-01-01T00:00:00"
                    || DateTime::parse_from_rfc3339(s).is_ok_and(|dt| dt == DateTime::UNIX_EPOCH)
            })
    })
}

impl Pending {
    pub fn apply(&mut self, nodes: Vec<Box<RawValue>>) {
        #[derive(Deserialize)]
        struct Identity {
            id: String,
        }
        for raw in nodes {
            // Read the ID independently so even an undecodable update supersedes older data.
            let Ok(Identity { id }) = serde_json::from_str(raw.get()) else {
                self.skipped += 1;
                continue;
            };
            self.lists.remove(&id);
            self.items.remove(&id);
            let Ok(node) = serde_json::from_str::<Value>(raw.get()) else {
                self.skipped += 1;
                continue;
            };
            if node.get("parentId").is_none() {
                continue;
            }
            if id.is_empty()
                || !node["parentId"].is_string()
                || !node["type"].is_string()
                || node
                    .get("timestamps")
                    .is_some_and(|t| !t.is_object() && !t.is_null())
                || node.get("title").is_some_and(|title| !title.is_string())
                || node.get("text").is_some_and(|text| !text.is_string())
                || node
                    .get("checked")
                    .is_some_and(|checked| !checked.is_boolean())
            {
                self.skipped += 1;
                continue;
            }
            if !active(&node) {
                continue;
            }
            match node["type"].as_str() {
                Some("LIST") => {
                    let title = node["title"].as_str().unwrap_or_default().to_owned();
                    self.lists.insert(
                        id.clone(),
                        List {
                            id,
                            title,
                            items: Vec::new(),
                        },
                    );
                }
                Some("LIST_ITEM") => {
                    self.items.insert(id, node);
                }
                _ => {}
            }
        }
    }

    pub fn finish(mut self, version: String) -> Snapshot {
        self.items.retain(|id, node| {
            let Some(list) = node["parentId"]
                .as_str()
                .and_then(|id| self.lists.get_mut(id))
            else {
                return false;
            };
            list.items.push(Item {
                id: id.clone(),
                text: node["text"].as_str().unwrap_or_default().to_owned(),
                checked: node["checked"].as_bool().unwrap_or(false),
            });
            true
        });
        Snapshot {
            version,
            lists: self.lists,
            wire_items: self.items,
            skipped: self.skipped,
        }
    }
}
