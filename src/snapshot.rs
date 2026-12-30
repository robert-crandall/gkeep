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
    /// The item this one is indented under.
    pub parent_id: Option<String>,
}

pub struct List {
    pub id: String,
    pub title: String,
    /// Email of the last apparent human editor of the list, not of any specific item.
    pub last_editor: Option<String>,
    /// In no particular order.
    pub items: Vec<Item>,
}

pub struct Snapshot {
    pub(crate) email: String,
    pub(crate) version: String,
    lists: BTreeMap<String, List>,
    wire_items: BTreeMap<String, Value>,
    skipped: Vec<Option<String>>,
}

pub(crate) enum Edit {
    Delete,
    Check(bool),
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("lists", &self.lists.len())
            .field("skipped", &self.skipped.len())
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

    /// One entry per unreadable node in this read: its ID, or `None` if that was unreadable too.
    /// These nodes may still exist in Keep, so don't treat them as removed.
    pub fn skipped_nodes(&self) -> &[Option<String>] {
        &self.skipped
    }

    pub(crate) fn edits<'a>(
        &self,
        list_id: &str,
        items: impl Iterator<Item = (&'a str, Edit)>,
    ) -> Result<Vec<Value>, Error> {
        self.list(list_id).ok_or(Error::Protocol)?;
        let now = Value::String(timestamp());
        let mut seen = HashSet::new();
        let mut nodes = Vec::new();
        for (id, edit) in items {
            if !seen.insert(id) {
                continue;
            }
            let mut node = self
                .wire_items
                .get(id)
                .filter(|node| node["parentId"] == list_id)
                .ok_or(Error::Protocol)?
                .clone();
            match edit {
                Edit::Delete => node["timestamps"]["deleted"] = now.clone(),
                Edit::Check(checked) => {
                    node["checked"] = Value::Bool(checked);
                    // Keep accepts old text, which would undo a rename made since the read.
                    if let Some(node) = node.as_object_mut() {
                        node.remove("text");
                    }
                    node["timestamps"]["updated"] = now.clone();
                    node["timestamps"]["userEdited"] = now.clone();
                }
            }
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
    pub truncated: Option<bool>,
    #[serde(default)]
    pub nodes: Vec<Box<RawValue>>,
    #[serde(default)]
    force_full_resync: bool,
    #[serde(default)]
    upgrade_recommended: bool,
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
            || page.truncated.is_none()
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
    skipped: Vec<Option<String>>,
}

/// Whether the node is neither deleted nor trashed, or `None` if a timestamp is unreadable.
fn active(node: &Value) -> Option<bool> {
    for key in ["deleted", "trashed"] {
        let value = &node["timestamps"][key];
        // The epoch means unset.
        if value.is_null() || value == "1970-01-01T00:00:00" {
            continue;
        }
        if DateTime::parse_from_rfc3339(value.as_str()?).ok()? != DateTime::UNIX_EPOCH {
            return Some(false);
        }
    }
    Some(true)
}

fn last_editor(node: &Value, reader: &str) -> Option<String> {
    let editor = node["lastModifierEmail"].as_str()?.trim();
    if editor.is_empty() {
        return None;
    }
    // Keep also credits the reading account for automated writes.
    if editor.eq_ignore_ascii_case(reader.trim()) {
        let times = &node["timestamps"];
        let updated = times["updated"].as_str()?;
        if updated.trim().is_empty() || updated != times["userEdited"].as_str()? {
            return None;
        }
    }
    Some(editor.to_owned())
}

impl Pending {
    pub fn apply(&mut self, nodes: Vec<Box<RawValue>>, reader: &str) {
        #[derive(Deserialize)]
        struct Identity {
            id: String,
        }
        for raw in nodes {
            // Read the ID independently so even an undecodable update supersedes older data.
            let Ok(Identity { id }) = serde_json::from_str(raw.get()) else {
                self.skipped.push(None);
                continue;
            };
            self.lists.remove(&id);
            let previous = self.items.remove(&id);
            let Ok(mut node) = serde_json::from_str::<Value>(raw.get()) else {
                self.skipped.push(Some(id));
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
                    .get("superListItemId")
                    .is_some_and(|parent| !parent.is_string() && !parent.is_null())
                || node
                    .get("checked")
                    .is_some_and(|checked| !checked.is_boolean())
            {
                self.skipped.push(Some(id));
                continue;
            }
            match active(&node) {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    self.skipped.push(Some(id));
                    continue;
                }
            }
            match node["type"].as_str() {
                Some("LIST") => {
                    let title = node["title"].as_str().unwrap_or_default().to_owned();
                    self.lists.insert(
                        id.clone(),
                        List {
                            id,
                            title,
                            last_editor: last_editor(&node, reader),
                            items: Vec::new(),
                        },
                    );
                }
                Some("LIST_ITEM") => {
                    // An update can leave these out when they haven't changed.
                    if let Some(previous) = previous {
                        for key in ["text", "serverId", "baseVersion", "sortValue", "timestamps"] {
                            if node.get(key).is_none() && previous.get(key).is_some() {
                                node[key] = previous[key].clone();
                            }
                        }
                    }
                    self.items.insert(id, node);
                }
                _ => {}
            }
        }
    }

    pub fn finish(mut self, email: String, version: String) -> Snapshot {
        self.items.retain(|id, node| {
            let list_id = node["parentId"].as_str().unwrap_or_default();
            let Some(list) = self.lists.get_mut(list_id) else {
                // The items of an unreadable list are just as uncertain as the list itself.
                if self
                    .skipped
                    .iter()
                    .flatten()
                    .any(|skipped| skipped == list_id)
                {
                    self.skipped.push(Some(id.clone()));
                }
                return false;
            };
            list.items.push(Item {
                id: id.clone(),
                text: node["text"].as_str().unwrap_or_default().to_owned(),
                checked: node["checked"].as_bool().unwrap_or(false),
                parent_id: node["superListItemId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned),
            });
            true
        });
        Snapshot {
            email,
            version,
            lists: self.lists,
            wire_items: self.items,
            skipped: self.skipped,
        }
    }
}
