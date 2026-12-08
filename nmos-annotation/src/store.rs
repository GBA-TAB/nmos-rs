// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The overlay store: what users changed, per resource id (and per IS-12 role path), persisted in one
//! JSON file. The app's own resources are the defaults; the store holds only differences, so a reset
//! is removing an entry (mxl-orchestrator PROPOSAL-2026-12-08-IS13-ANNOTATION D2, D3).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio::sync::watch;

/// The file the store keeps in its directory.
pub const FILE: &str = "annotations.json";

/// What a user set on one resource. `None` / absent = the app's default shows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// User tags (`urn:x-nmos:tag:user:*`) set by a user; replaces the app's value of that tag.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, Vec<String>>,
    /// The IS-04 version (`<s>:<ns>`) of the last change made here, so the resource's version never
    /// goes back below what a PATCH answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Fields a later version of this crate wrote: kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Entry {
    fn is_empty(&self) -> bool {
        self.label.is_none() && self.description.is_none() && self.tags.is_empty() && self.extra.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default = "one")]
    v: u32,
    #[serde(default)]
    resources: BTreeMap<String, Entry>,
    /// IS-12 objects without an NMOS touchpoint: role path -> user label (D9).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    objects: BTreeMap<String, String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn one() -> u32 {
    1
}

/// The persisted overlay. Cheap to share (`Arc<Store>`); every change is written before it is
/// answered, and announced on [`Store::changes`].
pub struct Store {
    path: Option<PathBuf>,
    data: Mutex<Data>,
    tx: watch::Sender<u64>,
}

impl Store {
    /// Opens (or starts) the store in `dir` (the app's `MXL_STATE_DIR`). A missing file is an empty
    /// store; a file that does not parse is an error (never silently replaced: it holds user work).
    pub fn open(dir: impl AsRef<Path>) -> std::io::Result<Store> {
        let path = dir.as_ref().join(FILE);
        let data = match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data { v: 1, ..Default::default() },
            Err(e) => return Err(e),
        };
        Ok(Store { path: Some(path), data: Mutex::new(data), tx: watch::channel(0).0 })
    }

    /// A store that is never written (tests, or an app run without a state directory: it then
    /// cannot meet IS-13's persistence rule and should not advertise the service).
    pub fn in_memory() -> Store {
        Store { path: None, data: Mutex::new(Data { v: 1, ..Default::default() }), tx: watch::channel(0).0 }
    }

    /// Whether changes survive a restart.
    pub fn persistent(&self) -> bool {
        self.path.is_some()
    }

    /// Fires (with a counter) after every persisted change: the app's registrar re-registers now.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.tx.subscribe()
    }

    /// The user's entry for `id`, if any.
    pub fn get(&self, id: &str) -> Option<Entry> {
        self.data.lock().unwrap().resources.get(id).cloned()
    }

    /// Ids with an entry that `known` does not contain (a resource gone, perhaps returning later):
    /// kept, never applied elsewhere; for `mxlctl annotations --orphans`.
    pub fn orphans(&self, known: &dyn Fn(&str) -> bool) -> Vec<String> {
        self.data.lock().unwrap().resources.keys().filter(|k| !known(k)).cloned().collect()
    }

    /// Deletes an entry by hand (an orphan). Returns whether there was one.
    pub fn remove(&self, id: &str) -> std::io::Result<bool> {
        self.update(|d| d.resources.remove(id).is_some())
    }

    /// The user label of an IS-12 object without a touchpoint, by role path.
    pub fn object_label(&self, role_path: &str) -> Option<String> {
        self.data.lock().unwrap().objects.get(role_path).cloned()
    }

    /// Sets (`Some`) or clears (`None`: the app's label shows again) an IS-12 object's user label.
    pub fn set_object_label(&self, role_path: &str, label: Option<&str>) -> std::io::Result<()> {
        self.update(|d| {
            let before = d.objects.get(role_path).cloned();
            match label {
                Some(l) => d.objects.insert(role_path.to_string(), l.to_string()),
                None => d.objects.remove(role_path),
            };
            before.as_deref() != label
        })
        .map(|_| ())
    }

    /// Replaces `id`'s entry with `f(entry)` (an empty result removes it), persists, announces.
    pub(crate) fn edit(&self, id: &str, f: impl FnOnce(&mut Entry)) -> std::io::Result<Entry> {
        let mut out = Entry::default();
        self.update(|d| {
            let mut e = d.resources.get(id).cloned().unwrap_or_default();
            f(&mut e);
            out = e.clone();
            let before = d.resources.get(id).cloned();
            if e.is_empty() && e.version.is_none() {
                d.resources.remove(id);
            } else {
                d.resources.insert(id.to_string(), e);
            }
            before != d.resources.get(id).cloned()
        })?;
        Ok(out)
    }

    /// Runs `f` on the data; when it reports a change, writes the file and announces it. On a write
    /// error the change is undone, so memory never holds what the file does not.
    fn update(&self, f: impl FnOnce(&mut Data) -> bool) -> std::io::Result<bool> {
        let mut d = self.data.lock().unwrap();
        let before = d.clone();
        if !f(&mut d) {
            return Ok(false);
        }
        if let Some(path) = &self.path {
            if let Err(e) = write_atomic(path, &serde_json::to_vec_pretty(&*d).expect("plain JSON")) {
                *d = before;
                return Err(e);
            }
        }
        drop(d);
        self.tx.send_modify(|n| *n += 1);
        Ok(true)
    }
}

/// Write beside, fsync, rename over, fsync the directory: a crash leaves the old file or the new
/// one, never half of either.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".{FILE}.tmp"));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()
}
