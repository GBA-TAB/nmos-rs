// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! NMOS IS-13 (Annotation API v1.0), the node side.
//!
//! The app keeps computing its IS-04 resources as before; those are the **defaults**. A [`Store`]
//! holds only what users changed (label, description, `urn:x-nmos:tag:user:*` tags), persisted in
//! the app's state directory. [`apply`] lays it over each resource before the app registers it, and
//! [`router`] serves `/x-nmos/annotation/v1.0/`. Design: mxl-orchestrator
//! PROPOSAL-2026-12-08-IS13-ANNOTATION.md (D1-D10).
//!
//! ```ignore
//! let store = Arc::new(Store::open(std::env::var("MXL_STATE_DIR")?)?);
//! let api = node_api(..).merge(nmos_annotation::router(store.clone(), resources, None));
//! // in the registrar, for every resource it wants registered:
//! nmos_annotation::apply(&store, &mut resource);
//! // and the node gets nmos_annotation::service_entry(base_href) in its "services".
//! ```

mod api;
mod store;

pub use api::{LabelOwner, router};
pub use store::{Entry, FILE, Store};

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The service type in the Node's `services`.
pub const SERVICE_TYPE: &str = "urn:x-nmos:service:annotation/v1.0";
/// The only tag namespace users may write (D6).
pub const USER_TAG_PREFIX: &str = "urn:x-nmos:tag:user:";

/// Our limits (D7), all in UTF-8 bytes; above IS-13's minimum (64 / 64 / 5 tags of 1 x 64).
pub const MAX_LABEL: usize = 256;
pub const MAX_DESCRIPTION: usize = 1024;
pub const MAX_USER_TAGS: usize = 16;
pub const MAX_TAG_VALUES: usize = 8;
pub const MAX_TAG_BYTES: usize = 256;

/// The Node `services` entry; `base` is the node's plant href, e.g. `http://172.30.3.132:9101`.
pub fn service_entry(base: &str) -> Value {
    json!({ "type": SERVICE_TYPE, "href": format!("{}/x-nmos/annotation/v1.0/", base.trim_end_matches('/')) })
}

/// Lays the user's changes over one IS-04 resource (by its `id`): label, description, user tags,
/// and a `version` never below the last PATCH's answer. A resource without an entry is unchanged.
pub fn apply(store: &Store, resource: &mut Value) {
    let Some(id) = resource["id"].as_str() else { return };
    if let Some(e) = store.get(id) {
        apply_entry(&e, resource, false);
    }
}

/// [`apply`] for an app with a [`LabelOwner`]: an owned resource's label is the owner's (its config
/// name), never a stored one, even a stale one from before the owner claimed the id.
pub fn apply_owned(store: &Store, kind: &str, resource: &mut Value, owner: &dyn LabelOwner) {
    let Some(id) = resource["id"].as_str() else { return };
    let owned = owner.owns(kind, id);
    if let Some(e) = store.get(id) {
        apply_entry(&e, resource, owned);
    }
}

pub(crate) fn apply_entry(e: &Entry, r: &mut Value, label_owned: bool) {
    let Some(o) = r.as_object_mut() else { return };
    if let (Some(l), false) = (&e.label, label_owned) {
        o.insert("label".into(), json!(l));
    }
    if let Some(d) = &e.description {
        o.insert("description".into(), json!(d));
    }
    if !e.tags.is_empty() {
        let tags = o.entry("tags").or_insert_with(|| json!({}));
        if !tags.is_object() {
            *tags = json!({});
        }
        let t = tags.as_object_mut().unwrap();
        for (k, v) in &e.tags {
            t.insert(k.clone(), json!(v));
        }
    }
    if let Some(v) = &e.version {
        if parse_version(v) > o.get("version").and_then(Value::as_str).and_then(parse_version) {
            o.insert("version".into(), json!(v));
        }
    }
}

/// Sets (`Some`) or clears (`None`: the app's label shows again) a resource's user label from a control
/// path other than the HTTP API: an IS-12 `SetUserLabel` on an object whose touchpoint is this resource
/// (D9, nmos-ncp). The version is bumped as a PATCH bumps it, so the registrar re-registers it.
/// An owned label is not for this: the caller checks [`LabelOwner::owns`] first.
pub fn set_label(store: &Store, id: &str, label: Option<&str>) -> Result<Entry, Refusal> {
    if let Some(l) = label.filter(|l| l.len() > MAX_LABEL) {
        return Err(refuse(500, format!("label is {} bytes, this node accepts at most {MAX_LABEL}", l.len())));
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    store
        .edit(id, |e| {
            if e.label.as_deref() != label {
                e.label = label.map(str::to_string);
                e.version = Some(bump(e.version.as_deref().and_then(parse_version), (now.as_secs(), now.subsec_nanos())));
            }
        })
        .map_err(|e| refuse(500, format!("could not persist the label: {e}")))
}

/// An IS-04 version `<seconds>:<nanoseconds>` as a comparable pair.
pub fn parse_version(v: &str) -> Option<(u64, u32)> {
    let (s, n) = v.split_once(':')?;
    Some((s.parse().ok()?, n.parse().ok()?))
}

/// The next version after `current` (+1 ns, or now if later; `now` in the same timescale as the
/// app's versions is best, but strictly increasing is what matters).
pub(crate) fn bump(current: Option<(u64, u32)>, now: (u64, u32)) -> String {
    let next = match current {
        Some((s, n)) if n >= 999_999_999 => (s + 1, 0),
        Some((s, n)) => (s, n + 1),
        None => now,
    };
    let (s, n) = next.max(now);
    format!("{s}:{n}")
}

/// One field of a PATCH body.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Field {
    Absent,
    Reset,
    Set(String),
}

/// A parsed, schema-valid PATCH body (`resource_core_patch.json`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Patch {
    pub label: Field,
    pub description: Field,
    /// `None`: tags absent. `Some(None)`: `tags: null` (reset every user tag). `Some(Some(m))`: per
    /// key, `None` = reset that tag.
    pub tags: Option<Option<BTreeMap<String, Option<Vec<String>>>>>,
}

/// A refusal: HTTP status and the reason (the IS-13 error body's `error`).
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub status: u16,
    pub error: String,
}

fn refuse(status: u16, error: impl Into<String>) -> Refusal {
    Refusal { status, error: error.into() }
}

/// Schema check (400): an object with only label, description, tags; strings or null; tags an
/// object of arrays of strings or null.
pub(crate) fn parse_patch(body: &Value) -> Result<Patch, Refusal> {
    let o = body.as_object().ok_or_else(|| refuse(400, "the body is not a JSON object"))?;
    if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "label" | "description" | "tags")) {
        return Err(refuse(400, format!("unknown property '{k}' (only label, description, tags)")));
    }
    let field = |k: &str| -> Result<Field, Refusal> {
        match o.get(k) {
            None => Ok(Field::Absent),
            Some(Value::Null) => Ok(Field::Reset),
            Some(Value::String(s)) => Ok(Field::Set(s.clone())),
            Some(_) => Err(refuse(400, format!("'{k}' must be a string or null"))),
        }
    };
    let tags = match o.get("tags") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::Object(m)) => {
            let mut out = BTreeMap::new();
            for (k, v) in m {
                let vals = match v {
                    Value::Null => None,
                    Value::Array(a) => Some(
                        a.iter()
                            .map(|x| x.as_str().map(str::to_string))
                            .collect::<Option<Vec<_>>>()
                            .ok_or_else(|| refuse(400, format!("tag '{k}': values must be strings")))?,
                    ),
                    _ => return Err(refuse(400, format!("tag '{k}' must be an array of strings or null"))),
                };
                out.insert(k.clone(), vals);
            }
            Some(Some(out))
        }
        Some(_) => return Err(refuse(400, "'tags' must be an object or null")),
    };
    Ok(Patch { label: field("label")?, description: field("description")?, tags })
}

/// Applies a schema-valid patch to `entry` against the app's own resource `app` (its defaults and
/// its read-only tags). Node rules (500): read-only tags, sizes. `label_elsewhere`: the label is
/// owned by someone else (the Intercom engine config, §4.4); the entry's label is then left alone.
pub(crate) fn merge(patch: &Patch, app: &Value, entry: &mut Entry, label_elsewhere: bool) -> Result<(), Refusal> {
    let size = |what: &str, s: &str, max: usize| {
        if s.len() > max {
            Err(refuse(500, format!("{what} is {} bytes, this node accepts at most {max}", s.len())))
        } else {
            Ok(())
        }
    };
    if let Field::Set(l) = &patch.label {
        size("label", l, MAX_LABEL)?;
    }
    if let Field::Set(d) = &patch.description {
        size("description", d, MAX_DESCRIPTION)?;
    }
    let app_tags: Map<String, Value> = app["tags"].as_object().cloned().unwrap_or_default();
    let mut tags = entry.tags.clone();
    match &patch.tags {
        None => {}
        Some(None) => tags.clear(),
        Some(Some(m)) => {
            for (k, v) in m {
                if !k.starts_with(USER_TAG_PREFIX) {
                    // a read-only tag: sending it back unchanged (a client echoing what it read), or
                    // resetting it to the default it already has, is no change; anything else is refused
                    let same = match v {
                        None => true,
                        Some(vals) => app_tags.get(k) == Some(&json!(vals)),
                    };
                    if same {
                        continue;
                    }
                    return Err(refuse(500, format!("tag '{k}' is read-only on this node (only {USER_TAG_PREFIX}* can be written)")));
                }
                match v {
                    None => {
                        tags.remove(k);
                    }
                    Some(vals) => {
                        size("tag name", k, MAX_TAG_BYTES)?;
                        if vals.len() > MAX_TAG_VALUES {
                            return Err(refuse(500, format!("tag '{k}' has {} values, this node accepts at most {MAX_TAG_VALUES}", vals.len())));
                        }
                        for x in vals {
                            size("a tag value", x, MAX_TAG_BYTES)?;
                        }
                        tags.insert(k.clone(), vals.clone());
                    }
                }
            }
        }
    }
    let user_tags = app_tags.keys().filter(|k| k.starts_with(USER_TAG_PREFIX) && !tags.contains_key(*k)).count() + tags.len();
    if user_tags > MAX_USER_TAGS {
        return Err(refuse(500, format!("{user_tags} user tags, this node accepts at most {MAX_USER_TAGS}")));
    }
    if !label_elsewhere {
        match &patch.label {
            Field::Absent => {}
            Field::Reset => entry.label = None,
            Field::Set(l) => entry.label = Some(l.clone()),
        }
    }
    match &patch.description {
        Field::Absent => {}
        Field::Reset => entry.description = None,
        Field::Set(d) => entry.description = Some(d.clone()),
    }
    entry.tags = tags;
    Ok(())
}

/// The resource as the Annotation API shows it (`resource_core.json`).
pub(crate) fn core(r: &Value) -> Value {
    json!({
        "id": r["id"],
        "version": r["version"],
        "label": r.get("label").cloned().unwrap_or(json!("")),
        "description": r.get("description").cloned().unwrap_or(json!("")),
        "tags": r.get("tags").cloned().filter(Value::is_object).unwrap_or(json!({})),
    })
}

#[cfg(test)]
mod tests;
