//! The IS-12 transport: one WebSocket per controller session. Commands (messageType 0) get their
//! responses (1); a subscription (3) replaces the session's set of objects and is answered (4);
//! property changes of subscribed objects go out as notifications (2); an undecodable message
//! gets an error (5).
use std::collections::BTreeSet;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::device::{Ncp, status};
use crate::matrix::Caller;

/// Where the WebSocket is served.
pub const PATH: &str = "/x-nmos/ncp/v1.0/connect";

/// The IS-04 `Device.controls` entry advertising this device's IS-12 endpoint.
pub fn control(base_ws: &str) -> Value {
    json!({ "type": "urn:x-nmos:control:ncp/v1.0", "href": format!("{}{}", base_ws.trim_end_matches('/'), PATH) })
}

/// Decides who a session is from its upgrade request (headers, URI with its query): a caller, or
/// `None` to refuse the connection (401).
pub type AuthFn = std::sync::Arc<dyn Fn(HeaderMap, Uri) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Caller>> + Send>> + Send + Sync>;

/// An [`AuthFn`] from an async closure.
pub fn auth_fn<F, Fut>(f: F) -> AuthFn
where
    F: Fn(HeaderMap, Uri) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Option<Caller>> + Send + 'static,
{
    std::sync::Arc::new(move |h, u| Box::pin(f(h, u)))
}

/// The routes to merge into the application's HTTP server; every session anonymous.
pub fn router(ncp: Ncp) -> Router {
    router_with_auth(ncp, auth_fn(|_, _| async { Some(Caller::default()) }))
}

/// The routes, each session's caller from `auth` (IS-10 style: `Authorization: Bearer`, or the
/// `access_token` query parameter browsers must use for a WebSocket).
pub fn router_with_auth(ncp: Ncp, auth: AuthFn) -> Router {
    Router::new().route(PATH, get(upgrade)).with_state((ncp, auth))
}

async fn upgrade(ws: WebSocketUpgrade, State((ncp, auth)): State<(Ncp, AuthFn)>, headers: HeaderMap, uri: Uri) -> Response {
    match auth(headers, uri).await {
        Some(caller) => ws.on_upgrade(move |socket| session(socket, ncp, caller)),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// One message's answer (None: nothing to send back).
pub async fn handle(ncp: &Ncp, caller: &Caller, text: &str, subscriptions: &mut BTreeSet<u64>) -> Option<Value> {
    let Ok(msg) = serde_json::from_str::<Value>(text) else {
        return Some(json!({ "messageType": 5, "status": status::BAD_COMMAND_FORMAT, "errorMessage": "not JSON" }));
    };
    match msg["messageType"].as_u64() {
        Some(0) => {
            // IS-12 Protocol messaging: a command's handle is an integer 1..65535. A response can't carry
            // another handle, so a message with one gets an error message (AMWA IS-12-01 test_04/05).
            let commands = msg["commands"].as_array().map(Vec::as_slice).unwrap_or_default();
            if commands.iter().any(|c| !c["handle"].as_u64().is_some_and(|h| (1..=65535).contains(&h))) {
                return Some(json!({ "messageType": 5, "status": status::BAD_COMMAND_FORMAT,
                    "errorMessage": "command handle must be an integer 1..65535" }));
            }
            let mut responses: Vec<Value> = Vec::new();
            for c in msg["commands"].as_array().into_iter().flatten() {
                let method = (c["methodId"]["level"].as_i64().unwrap_or(0), c["methodId"]["index"].as_i64().unwrap_or(0));
                let args = c.get("arguments").cloned().unwrap_or(json!({}));
                let result = match c["oid"].as_u64() {
                    Some(oid) => ncp.invoke_async(oid, method, caller, &args).await,
                    None => crate::device::MethodResult::err(status::BAD_COMMAND_FORMAT, "no oid"),
                };
                responses.push(json!({ "handle": c["handle"], "result": result.to_json() }));
            }
            Some(json!({ "messageType": 1, "responses": responses }))
        }
        Some(3) => {
            *subscriptions = msg["subscriptions"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
            Some(json!({ "messageType": 4, "subscriptions": subscriptions.iter().collect::<Vec<_>>() }))
        }
        _ => Some(json!({ "messageType": 5, "status": status::BAD_COMMAND_FORMAT, "errorMessage": "unknown messageType" })),
    }
}

async fn session(socket: WebSocket, ncp: Ncp, caller: Caller) {
    let (mut tx, mut rx) = socket.split();
    let mut changes = ncp.subscribe_changes();
    let mut subscriptions = BTreeSet::new();
    loop {
        tokio::select! {
            m = rx.next() => {
                let Some(Ok(m)) = m else { break };
                let text = match m {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    _ => continue,
                };
                if let Some(answer) = handle(&ncp, &caller, &text, &mut subscriptions).await {
                    if tx.send(Message::Text(answer.to_string())).await.is_err() {
                        break;
                    }
                }
            }
            c = changes.recv() => {
                let c = match c {
                    Ok(c) => c,
                    Err(RecvError::Lagged(n)) => {
                        tracing::debug!(n, "IS-12 session fell behind the changes");
                        continue;
                    }
                    Err(RecvError::Closed) => break,
                };
                if !subscriptions.contains(&c.oid) {
                    continue;
                }
                let data = if c.event == crate::device::PROPERTY_CHANGED {
                    json!({
                        "propertyId": { "level": c.property.0, "index": c.property.1 },
                        "changeType": 0,
                        "value": c.value,
                        "sequenceItemIndex": null,
                    })
                } else {
                    c.value
                };
                let n = json!({ "messageType": 2, "notifications": [{
                    "oid": c.oid,
                    "eventId": { "level": c.event.0, "index": c.event.1 },
                    "eventData": data,
                }]});
                if tx.send(Message::Text(n.to_string())).await.is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceInfo;
    use crate::monitor::{Domain, Kind, Status};

    fn device() -> Ncp {
        Ncp::new(DeviceInfo {
            manufacturer: "GBA".into(),
            product: "test".into(),
            product_key: "test".into(),
            revision: "0".into(),
            serial: "1".into(),
            device_name: "dev".into(),
        })
    }

    #[tokio::test]
    async fn commands_and_subscriptions() {
        let ncp = device();
        let mut subs = BTreeSet::new();
        let r = handle(&ncp, &Caller::default(), r#"{"messageType":0,"commands":[{"handle":7,"oid":1,"methodId":{"level":1,"index":1},"arguments":{"id":{"level":1,"index":5}}}]}"#, &mut subs).await.unwrap();
        assert_eq!(r["messageType"], 1);
        assert_eq!(r["responses"][0]["handle"], 7);
        assert_eq!(r["responses"][0]["result"], json!({ "status": 200, "value": "root" }));
        let s = handle(&ncp, &Caller::default(), r#"{"messageType":3,"subscriptions":[1,4]}"#, &mut subs).await.unwrap();
        assert_eq!(s, json!({ "messageType": 4, "subscriptions": [1, 4] }));
        assert_eq!(handle(&ncp, &Caller::default(), "nope", &mut subs).await.unwrap()["messageType"], 5);
    }

    #[tokio::test]
    async fn a_bad_command_handle_is_an_error_message() {
        let ncp = device();
        let mut subs = BTreeSet::new();
        for h in ["0", "65536", "999999999", "\"NOT A HANDLE\"", "null", "-1", "1.5"] {
            let text = format!(r#"{{"messageType":0,"commands":[{{"handle":{h},"oid":1,"methodId":{{"level":1,"index":1}},"arguments":{{"id":{{"level":1,"index":5}}}}}}]}}"#);
            let r = handle(&ncp, &Caller::default(), &text, &mut subs).await.unwrap();
            assert_eq!(r["messageType"], 5, "handle {h}");
            assert_eq!(r["status"], status::BAD_COMMAND_FORMAT, "handle {h}");
        }
        let ok = r#"{"messageType":0,"commands":[{"handle":65535,"oid":1,"methodId":{"level":1,"index":1},"arguments":{"id":{"level":1,"index":5}}}]}"#;
        assert_eq!(handle(&ncp, &Caller::default(), ok, &mut subs).await.unwrap()["responses"][0]["handle"], 65535);
    }

    #[tokio::test]
    async fn over_a_real_websocket_with_notifications() {
        let ncp = device();
        let m = ncp.add_monitor(Kind::Sender, "s00-out", "sender-id", 2);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, router(ncp.clone())).into_future());
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{PATH}")).await.unwrap();
        use tokio_tungstenite::tungstenite::Message as T;
        ws.send(T::Text(json!({ "messageType": 3, "subscriptions": [m.oid] }).to_string())).await.unwrap();
        let ack: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(ack["messageType"], 4);
        m.set_status(Domain::Connection, Status::Healthy, None);
        // transmissionStatus, then overallStatus
        let mut seen = Vec::new();
        for _ in 0..2 {
            let n: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(n["messageType"], 2);
            let e = &n["notifications"][0]["eventData"];
            seen.push((e["propertyId"]["level"].as_i64().unwrap(), e["propertyId"]["index"].as_i64().unwrap(), e["value"].clone()));
        }
        assert!(seen.contains(&(4, 4, json!(1))));
        assert!(seen.contains(&(3, 1, json!(1))));
    }
}
