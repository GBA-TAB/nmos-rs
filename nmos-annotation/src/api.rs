// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The HTTP side: `/x-nmos/annotation/v1.0/` (AMWA IS-13 AnnotationAPI.raml), with CORS on every
//! answer and `OPTIONS` everywhere.

use crate::{Entry, Refusal, Store, apply_entry, bump, core, merge, parse_patch, parse_version};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Someone other than the store owns some resources' labels (the Intercom: a channel's or panel's
/// label is its config name, renamed through the engine; proposal §4.4). `owns` says which; a PATCH
/// of such a label calls `rename` and stores nothing, and `label: null` there changes nothing.
pub trait LabelOwner: Send + Sync {
    fn owns(&self, kind: &str, id: &str) -> bool;
    /// Renames; `Err(reason)` becomes a 500 with that reason (e.g. "config core unreachable").
    fn rename(&self, kind: &str, id: &str, label: String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
}

type Resources = Arc<dyn Fn() -> Vec<(&'static str, Value)> + Send + Sync>;

#[derive(Clone)]
struct Ctx {
    store: Arc<Store>,
    resources: Resources,
    owner: Option<Arc<dyn LabelOwner>>,
}

/// The Annotation API over the app's own resources: `resources` returns the app's **computed**
/// IS-04 resources as `(type, json)` pairs, the node's type being `"node"` (the same callback as an
/// IS-04 Node API's); the store's overlay is laid over them here. Merge it into the app's HTTP
/// router.
pub fn router(
    store: Arc<Store>,
    resources: impl Fn() -> Vec<(&'static str, Value)> + Send + Sync + 'static,
    owner: Option<Arc<dyn LabelOwner>>,
) -> Router {
    let ctx = Ctx { store, resources: Arc::new(resources), owner };
    Router::new()
        .route("/x-nmos/annotation", any(handle))
        .route("/x-nmos/annotation/", any(handle))
        .route("/x-nmos/annotation/*rest", any(handle))
        .with_state(ctx)
}

fn cors(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, PATCH, OPTIONS"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Content-Type, Accept"));
    h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("3600"));
    r
}

fn json_ok(v: Value) -> Response {
    (StatusCode::OK, axum::Json(v)).into_response()
}

fn error(code: u16, error: &str) -> Response {
    let s = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (s, axum::Json(json!({ "code": code, "error": error, "debug": null }))).into_response()
}

fn kind_of(plural: &str) -> Option<&'static str> {
    match plural {
        "devices" => Some("device"),
        "sources" => Some("source"),
        "flows" => Some("flow"),
        "senders" => Some("sender"),
        "receivers" => Some("receiver"),
        _ => None,
    }
}

/// Seconds:nanoseconds since the epoch (UTC; only a floor for a version that had none).
fn now() -> (u64, u32) {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs(), d.subsec_nanos())
}

async fn handle(State(ctx): State<Ctx>, method: Method, uri: Uri, _h: HeaderMap, body: Bytes) -> Response {
    cors(route(&ctx, &method, uri.path(), &body).await)
}

async fn route(ctx: &Ctx, method: &Method, path: &str, body: &Bytes) -> Response {
    let rest = path.trim_start_matches("/x-nmos/annotation").trim_matches('/');
    let parts: Vec<&str> = if rest.is_empty() { vec![] } else { rest.split('/').collect() };
    let listing = |v: Value| if method == Method::OPTIONS { StatusCode::OK.into_response() } else { json_ok(v) };
    let write = method != Method::GET && method != Method::OPTIONS && method != Method::HEAD;
    match parts.as_slice() {
        [] if !write => listing(json!(["v1.0/"])),
        ["v1.0"] if !write => listing(json!(["node/"])),
        ["v1.0", "node"] if !write => {
            listing(json!(["self/", "sources/", "flows/", "devices/", "senders/", "receivers/"]))
        }
        ["v1.0", "node", "self"] => one(ctx, method, "node", None, body).await,
        ["v1.0", "node", plural] if kind_of(plural).is_some() && !write => {
            let k = kind_of(plural).unwrap();
            let ids: Vec<Value> = (ctx.resources)()
                .into_iter()
                .filter(|(t, _)| *t == k)
                .filter_map(|(_, r)| r["id"].as_str().map(|i| json!(format!("{i}/"))))
                .collect();
            listing(Value::Array(ids))
        }
        ["v1.0", "node", plural, id] if kind_of(plural).is_some() => {
            one(ctx, method, kind_of(plural).unwrap(), Some(id), body).await
        }
        [] | ["v1.0"] | ["v1.0", "node"] | ["v1.0", "node", _] => error(405, "method not allowed"),
        _ => error(404, "not found"),
    }
}

/// One resource: GET, OPTIONS or PATCH.
async fn one(ctx: &Ctx, method: &Method, kind: &'static str, id: Option<&str>, body: &Bytes) -> Response {
    let found = (ctx.resources)().into_iter().find(|(t, r)| *t == kind && id.is_none_or(|i| r["id"] == i));
    let Some((_, app)) = found else {
        return error(404, if id.is_none() { "node not registered yet" } else { "no such resource on this node" });
    };
    let rid = app["id"].as_str().unwrap_or_default().to_string();
    if *method == Method::OPTIONS {
        return StatusCode::OK.into_response();
    }
    if *method == Method::GET || *method == Method::HEAD {
        let mut r = app.clone();
        if let Some(e) = ctx.store.get(&rid) {
            let owned = ctx.owner.as_ref().is_some_and(|o| o.owns(kind, &rid));
            apply_entry(&e, &mut r, owned);
        }
        return json_ok(core(&r));
    }
    if *method != Method::PATCH {
        return error(405, "method not allowed");
    }
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return error(400, &format!("the body is not JSON: {e}")),
    };
    match patch(ctx, kind, &rid, &app, &parsed).await {
        Ok(r) => json_ok(core(&r)),
        Err(Refusal { status, error: e }) => error(status, &e),
    }
}

/// One PATCH. The node's rules are checked before anything changes. An owned label is renamed by
/// its owner before the store is written: if persisting then fails, the owner's rename stands and
/// the answer is 500 (the label is the owner's config either way; the description/tags are not kept).
async fn patch(ctx: &Ctx, kind: &str, id: &str, app: &Value, body: &Value) -> Result<Value, Refusal> {
    let p = parse_patch(body)?;
    if !ctx.store.persistent() {
        return Err(Refusal { status: 500, error: "this node has no state directory: annotations would not persist".into() });
    }
    let owned = ctx.owner.as_ref().filter(|o| o.owns(kind, id)).cloned();
    // the node's rules first, on a copy, so a refusal changes nothing (not even the owner's config)
    let mut trial = ctx.store.get(id).unwrap_or_default();
    merge(&p, app, &mut trial, owned.is_some())?;
    let mut renamed = None;
    if let (Some(o), crate::Field::Set(l)) = (&owned, &p.label) {
        o.rename(kind, id, l.clone()).await.map_err(|e| Refusal { status: 500, error: e })?;
        renamed = Some(l.clone());
    }
    let app_version = app["version"].as_str().and_then(parse_version);
    let mut result = Ok(());
    let entry: Entry = ctx
        .store
        .edit(id, |e| {
            // merge checks everything before it changes anything: a refusal leaves the entry as it was
            result = merge(&p, app, e, owned.is_some());
            if owned.is_some() {
                // an owned label is never the store's: drop a stale one (be's review)
                e.label = None;
            }
            if result.is_ok() {
                let cur = app_version.max(e.version.as_deref().and_then(parse_version));
                e.version = Some(bump(cur, now()));
            }
        })
        .map_err(|e| Refusal { status: 500, error: format!("could not persist the annotation: {e}") })?;
    result?;
    let mut r = app.clone();
    apply_entry(&entry, &mut r, owned.is_some());
    if let Some(l) = renamed {
        // the owner's rename reaches the app's resources on its own path; answer what was asked
        r["label"] = json!(l);
    }
    Ok(r)
}
