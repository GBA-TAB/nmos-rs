// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The IS-08 v1.0 HTTP API. Every resource answers with and without its trailing slash: the spec
//! writes them with it, and some controllers leave it out (the reMOS router does).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::model::{ChannelMap, Input, Output, Parent};

/// Where the API is served on the device's HTTP port.
pub const BASE: &str = "/x-nmos/channelmapping/v1.0";

type S = Arc<ChannelMap>;

impl ChannelMap {
    /// The API, to merge into the device's HTTP router.
    pub fn router(self: Arc<Self>) -> Router {
        let routes: Vec<(String, MethodRouter<S>)> = vec![
            ("/x-nmos/channelmapping".into(), get(|| async { list(&["v1.0/"]) })),
            (BASE.into(), get(|| async { list(&["inputs/", "outputs/", "map/", "io/"]) })),
            (format!("{BASE}/io"), get(io)),
            (format!("{BASE}/inputs"), get(inputs)),
            (format!("{BASE}/inputs/:id"), get(input_res)),
            (format!("{BASE}/inputs/:id/:what"), get(input_part)),
            (format!("{BASE}/outputs"), get(outputs)),
            (format!("{BASE}/outputs/:id"), get(output_res)),
            (format!("{BASE}/outputs/:id/:what"), get(output_part)),
            (format!("{BASE}/map"), get(|| async { list(&["active/", "activations/"]) })),
            (format!("{BASE}/map/active"), get(active)),
            (format!("{BASE}/map/active/:output"), get(active_output)),
            (format!("{BASE}/map/activations"), get(pending).post(activate)),
            (format!("{BASE}/map/activations/:id"), get(pending_one).delete(cancel)),
        ];
        routes
            .into_iter()
            .fold(Router::new(), |r, (path, m)| r.route(&path, m.clone()).route(&format!("{path}/"), m))
            .with_state(self)
    }
}

fn list(items: &[&str]) -> Json<Value> {
    Json(json!(items))
}

fn error(code: u16, msg: impl Into<String>) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({ "code": code, "error": msg.into(), "debug": null }))).into_response()
}

fn channels_json(labels: &[String]) -> Value {
    json!(labels.iter().map(|l| json!({ "label": l })).collect::<Vec<_>>())
}

fn parent_json(i: &Input) -> Value {
    match &i.parent {
        Parent::Receiver(id) => json!({ "id": id, "type": "receiver" }),
        Parent::Source(id) => json!({ "id": id, "type": "source" }),
        Parent::None => json!({ "id": null, "type": null }),
    }
}

fn input_json(i: &Input) -> Value {
    json!({
        "properties": { "name": i.name, "description": i.description },
        "parent": parent_json(i),
        "channels": channels_json(&i.channels),
        "caps": { "reordering": i.reordering, "block_size": i.block_size },
    })
}

/// `routable_inputs`: the inputs it may take, plus `null` (an output channel may be left unmapped).
fn routable_json(o: &Output, all: &[Input]) -> Value {
    let mut r = vec![Value::Null];
    match &o.routable {
        Some(ids) => r.extend(ids.iter().map(|i| json!(i))),
        None => r.extend(all.iter().map(|i| json!(i.id))),
    }
    json!(r)
}

fn output_json(o: &Output, all: &[Input]) -> Value {
    json!({
        "properties": { "name": o.name, "description": o.description },
        "source_id": o.source_id,
        "channels": channels_json(&o.channels),
        "caps": { "routable_inputs": routable_json(o, all) },
    })
}

async fn io(State(m): State<S>) -> Json<Value> {
    let inputs = m.device.inputs();
    let outputs = m.device.outputs();
    Json(json!({
        "inputs": inputs.iter().map(|i| (i.id.clone(), input_json(i))).collect::<serde_json::Map<_, _>>(),
        "outputs": outputs.iter().map(|o| (o.id.clone(), output_json(o, &inputs))).collect::<serde_json::Map<_, _>>(),
    }))
}

async fn inputs(State(m): State<S>) -> Json<Value> {
    Json(json!(m.device.inputs().iter().map(|i| format!("{}/", i.id)).collect::<Vec<_>>()))
}

async fn outputs(State(m): State<S>) -> Json<Value> {
    Json(json!(m.device.outputs().iter().map(|o| format!("{}/", o.id)).collect::<Vec<_>>()))
}

async fn input_res(State(m): State<S>, Path(id): Path<String>) -> Response {
    if m.device.inputs().iter().any(|i| i.id == id) {
        list(&["properties/", "parent/", "channels/", "caps/"]).into_response()
    } else {
        error(404, format!("no input {id}"))
    }
}

async fn output_res(State(m): State<S>, Path(id): Path<String>) -> Response {
    if m.device.outputs().iter().any(|o| o.id == id) {
        list(&["properties/", "sourceid/", "channels/", "caps/"]).into_response()
    } else {
        error(404, format!("no output {id}"))
    }
}

async fn input_part(State(m): State<S>, Path((id, what)): Path<(String, String)>) -> Response {
    let Some(i) = m.device.inputs().into_iter().find(|i| i.id == id) else { return error(404, format!("no input {id}")) };
    let j = input_json(&i);
    match what.as_str() {
        "properties" | "parent" | "channels" | "caps" => Json(j[what.as_str()].clone()).into_response(),
        _ => error(404, format!("input {id} has no {what}")),
    }
}

async fn output_part(State(m): State<S>, Path((id, what)): Path<(String, String)>) -> Response {
    let inputs = m.device.inputs();
    let Some(o) = m.device.outputs().into_iter().find(|o| o.id == id) else { return error(404, format!("no output {id}")) };
    let j = output_json(&o, &inputs);
    match what.as_str() {
        "properties" | "channels" | "caps" => Json(j[what.as_str()].clone()).into_response(),
        "sourceid" => Json(j["source_id"].clone()).into_response(),
        _ => error(404, format!("output {id} has no {what}")),
    }
}

async fn active(State(m): State<S>) -> Json<Value> {
    Json(m.active_json())
}

async fn active_output(State(m): State<S>, Path(output): Path<String>) -> Response {
    let a = m.active_json();
    match a["map"].get(&output) {
        Some(v) => Json(json!({ "activation": a["activation"], "map": { output: v } })).into_response(),
        None => error(404, format!("no output {output}")),
    }
}

async fn pending(State(m): State<S>) -> Json<Value> {
    Json(m.pending_json())
}

async fn pending_one(State(m): State<S>, Path(id): Path<String>) -> Response {
    match m.pending_json().get(&id) {
        Some(v) => Json(json!({ id: v })).into_response(),
        None => error(404, format!("no pending activation {id}")),
    }
}

async fn activate(State(m): State<S>, Json(body): Json<Value>) -> Response {
    match m.activate(&body) {
        Ok((code, v)) => (StatusCode::from_u16(code).unwrap_or(StatusCode::OK), Json(v)).into_response(),
        Err((code, e)) => error(code, e),
    }
}

async fn cancel(State(m): State<S>, Path(id): Path<String>) -> Response {
    if m.cancel(&id) { StatusCode::NO_CONTENT.into_response() } else { error(404, format!("no pending activation {id}")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::Fake;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn call(r: &Router, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty))
            .unwrap();
        let resp = r.clone().oneshot(req).await.unwrap();
        let code = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn every_resource_with_and_without_its_trailing_slash() {
        let r = ChannelMap::new(Fake::new(), None).router();
        for p in [
            "/x-nmos/channelmapping", "/x-nmos/channelmapping/v1.0", "/x-nmos/channelmapping/v1.0/io",
            "/x-nmos/channelmapping/v1.0/inputs", "/x-nmos/channelmapping/v1.0/inputs/in-rx-a",
            "/x-nmos/channelmapping/v1.0/inputs/in-rx-a/parent", "/x-nmos/channelmapping/v1.0/inputs/in-rx-a/channels",
            "/x-nmos/channelmapping/v1.0/inputs/in-rx-a/caps", "/x-nmos/channelmapping/v1.0/inputs/in-rx-a/properties",
            "/x-nmos/channelmapping/v1.0/outputs", "/x-nmos/channelmapping/v1.0/outputs/pool",
            "/x-nmos/channelmapping/v1.0/outputs/pool/sourceid", "/x-nmos/channelmapping/v1.0/outputs/pool/channels",
            "/x-nmos/channelmapping/v1.0/outputs/pool/caps", "/x-nmos/channelmapping/v1.0/outputs/pool/properties",
            "/x-nmos/channelmapping/v1.0/map", "/x-nmos/channelmapping/v1.0/map/active",
            "/x-nmos/channelmapping/v1.0/map/active/pool", "/x-nmos/channelmapping/v1.0/map/activations",
        ] {
            assert_eq!(call(&r, Method::GET, p, None).await.0, 200, "{p}");
            assert_eq!(call(&r, Method::GET, &format!("{p}/"), None).await.0, 200, "{p}/");
        }
        assert_eq!(call(&r, Method::GET, "/x-nmos/channelmapping/v1.0/inputs/nope/", None).await.0, 404);
        let (_, parent) = call(&r, Method::GET, "/x-nmos/channelmapping/v1.0/inputs/in-rx-b/parent/", None).await;
        assert_eq!(parent, json!({ "id": "rx-b", "type": "receiver" }));
        let (_, caps) = call(&r, Method::GET, "/x-nmos/channelmapping/v1.0/outputs/pool/caps/", None).await;
        assert_eq!(caps["routable_inputs"], json!([null, "in-rx-a", "in-rx-b"]));
        let (_, src) = call(&r, Method::GET, "/x-nmos/channelmapping/v1.0/outputs/pool/sourceid/", None).await;
        assert_eq!(src, Value::Null);
    }

    #[tokio::test]
    async fn an_activation_over_http() {
        let r = ChannelMap::new(Fake::new(), None).router();
        let body = json!({ "activation": { "mode": "activate_immediate" }, "action": { "pool": { "2": { "input": "in-rx-b", "channel_index": 5 } } } });
        let (code, v) = call(&r, Method::POST, "/x-nmos/channelmapping/v1.0/map/activations", Some(body)).await;
        assert_eq!(code, 200, "{v}");
        let (_, a) = call(&r, Method::GET, "/x-nmos/channelmapping/v1.0/map/active/", None).await;
        assert_eq!(a["map"]["pool"]["2"], json!({ "input": "in-rx-b", "channel_index": 5 }));
        assert_eq!(a["map"]["pool"]["0"], json!({ "input": null, "channel_index": null }));
        assert_eq!(a["activation"]["mode"], "activate_immediate");
        let bad = json!({ "activation": { "mode": "activate_immediate" }, "action": { "pool": { "2": { "input": "in-rx-b", "channel_index": 99 } } } });
        let (code, e) = call(&r, Method::POST, "/x-nmos/channelmapping/v1.0/map/activations/", Some(bad)).await;
        assert_eq!((code, e["code"].as_u64()), (400, Some(400)));
    }
}
