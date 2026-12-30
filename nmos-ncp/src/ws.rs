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

use crate::device::{MethodResult, Ncp, status};
use crate::matrix::Caller;
use crate::writers::WriterPolicy;

/// Where the WebSocket is served.
pub const PATH: &str = "/x-nmos/ncp/v1.0/connect";

/// How long one write to a session's socket may take. A controller that stops reading fills its socket and the
/// write blocks; past this the session is closed like one that lagged (counted in
/// [`SessionStats::write_timeouts`](crate::SessionStats)), so a stuck controller never holds a session task.
pub const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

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

/// The routes to merge into the application's HTTP server: reads open to every session, writes only from the
/// writers [`WriterPolicy::from_env`] names (`NCP_WRITERS`, C-CTL-6; unset: every session may write, as before).
pub fn router(ncp: Ncp) -> Router {
    router_with_writers(ncp, WriterPolicy::from_env())
}

/// The routes with the given writers: a session is a writer when it presents one's token, else anonymous and
/// reads only (a write gets 401 Unauthorized).
pub fn router_with_writers(ncp: Ncp, writers: WriterPolicy) -> Router {
    let gate = Gate { auth: auth_fn(|_, _| async { Some(Caller::default()) }), writers: Some(std::sync::Arc::new(writers)) };
    Router::new().route(PATH, get(upgrade)).with_state((ncp, gate))
}

/// The routes, each session's caller from `auth` (IS-10 style: `Authorization: Bearer`, or the
/// `access_token` query parameter browsers must use for a WebSocket). The application decides what each caller
/// may write (its `set`, its own C-CTL-6 check); the library refuses nothing.
pub fn router_with_auth(ncp: Ncp, auth: AuthFn) -> Router {
    Router::new().route(PATH, get(upgrade)).with_state((ncp, Gate { auth, writers: None }))
}

#[derive(Clone)]
struct Gate {
    auth: AuthFn,
    writers: Option<std::sync::Arc<WriterPolicy>>,
}

async fn upgrade(ws: WebSocketUpgrade, State((ncp, gate)): State<(Ncp, Gate)>, headers: HeaderMap, uri: Uri) -> Response {
    if let Some(writers) = &gate.writers {
        let s = writers.session(&headers, &uri);
        return ws.on_upgrade(move |socket| session(socket, ncp, s.caller, s.may_write));
    }
    match (gate.auth)(headers, uri).await {
        Some(caller) => ws.on_upgrade(move |socket| session(socket, ncp, caller, true)),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// One message's answer (None: nothing to send back), for a session that may write.
pub async fn handle(ncp: &Ncp, caller: &Caller, text: &str, subscriptions: &mut BTreeSet<u64>) -> Option<Value> {
    handle_as(ncp, caller, true, text, subscriptions).await
}

/// One message's answer; `may_write` false: a method that is not a read gets 401 Unauthorized (C-CTL-6).
pub async fn handle_as(ncp: &Ncp, caller: &Caller, may_write: bool, text: &str, subscriptions: &mut BTreeSet<u64>) -> Option<Value> {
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
                    Some(oid) if !may_write && !ncp.is_read_method(oid, method) => MethodResult::err(
                        status::UNAUTHORIZED,
                        "C-CTL-6: writes only from the configured controllers (present a writer's bearer token)",
                    ),
                    Some(oid) => ncp.invoke_async(oid, method, caller, &args).await,
                    None => MethodResult::err(status::BAD_COMMAND_FORMAT, "no oid"),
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

/// One write to a session's socket, at most [`WRITE_TIMEOUT`] long. `false`: the session is over (the socket
/// failed, or the write timed out: then logged, counted and closed as the Lagged close is).
async fn write(tx: &mut futures_util::stream::SplitSink<WebSocket, Message>, m: Message, ncp: &Ncp, id: u64, caller: &Caller) -> bool {
    match tokio::time::timeout(WRITE_TIMEOUT, tx.send(m)).await {
        Ok(r) => r.is_ok(),
        Err(_) => {
            let total = ncp.session_write_timed_out();
            let principal = caller.principal.as_deref().unwrap_or("anonymous");
            tracing::warn!(session = id, %principal, timeout_ms = WRITE_TIMEOUT.as_millis() as u64, write_timeouts = total,
                "IS-12 session's controller stopped reading (a write timed out): closed, its controller reads again");
            // the socket is full: the Close waits only briefly, then the session drops it
            let _ = tokio::time::timeout(std::time::Duration::from_millis(100), tx.send(Message::Close(None))).await;
            false
        }
    }
}

async fn session(socket: WebSocket, ncp: Ncp, caller: Caller, may_write: bool) {
    let (mut tx, mut rx) = socket.split();
    let mut changes = ncp.subscribe_changes();
    let id = ncp.session_opened();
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
                if let Some(answer) = handle_as(&ncp, &caller, may_write, &text, &mut subscriptions).await {
                    if !write(&mut tx, Message::Text(answer.to_string()), &ncp, id, &caller).await {
                        break;
                    }
                }
            }
            c = changes.recv() => {
                let c = match c {
                    Ok(c) => c,
                    // the session lost notifications: its controller's copy is wrong from here on. Closed, so the
                    // controller reconnects and reads again (STRIPS-IS12 §4: meters must not leave a gain stale)
                    Err(RecvError::Lagged(n)) => {
                        let total = ncp.session_lag_closed();
                        let principal = caller.principal.as_deref().unwrap_or("anonymous");
                        tracing::warn!(session = id, %principal, n, lag_closes = total, "IS-12 session fell behind the changes: closed, its controller reads again");
                        let _ = tokio::time::timeout(WRITE_TIMEOUT, tx.send(Message::Close(None))).await;
                        break;
                    }
                    Err(RecvError::Closed) => break,
                };
                if !subscriptions.contains(&c.oid) {
                    continue;
                }
                let data = if c.event == crate::device::PROPERTY_CHANGED {
                    json!({
                        "propertyId": { "level": c.property.0, "index": c.property.1 },
                        "changeType": if c.sequence_item.is_some() { 2 } else { 0 },
                        "value": c.value,
                        "sequenceItemIndex": c.sequence_item,
                    })
                } else {
                    c.value
                };
                let n = json!({ "messageType": 2, "notifications": [{
                    "oid": c.oid,
                    "eventId": { "level": c.event.0, "index": c.event.1 },
                    "eventData": data,
                }]});
                if !write(&mut tx, Message::Text(n.to_string()), &ncp, id, &caller).await {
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
    async fn only_writers_may_write_reads_stay_open() {
        use crate::writers::token_hash_hex;
        use tokio_tungstenite::tungstenite::Message as T;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let ncp = device();
        let writers = WriterPolicy::parse(&format!("router:{}", token_hash_hex("r-secret"))).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, router_with_writers(ncp.clone(), writers)).into_future());
        // 1m1 Get userLabel (1p6), 1m2 Set userLabel, 2m1 GetMemberDescriptors on the root block
        let get = json!({ "messageType": 0, "commands": [{ "handle": 1, "oid": 1, "methodId": { "level": 1, "index": 1 }, "arguments": { "id": { "level": 1, "index": 6 } } }] });
        let set = json!({ "messageType": 0, "commands": [{ "handle": 2, "oid": 1, "methodId": { "level": 1, "index": 2 }, "arguments": { "id": { "level": 1, "index": 6 }, "value": "renamed" } }] });
        let members = json!({ "messageType": 0, "commands": [{ "handle": 3, "oid": 1, "methodId": { "level": 2, "index": 1 }, "arguments": { "recurse": false } }] });
        async fn ask(ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>, m: &Value) -> Value {
            ws.send(T::Text(m.to_string())).await.unwrap();
            let r: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            r["responses"][0]["result"].clone()
        }
        // anonymous: reads answer, the write is refused and changes nothing
        let (mut anon, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{PATH}")).await.unwrap();
        assert_eq!(ask(&mut anon, &get).await["status"], 200);
        assert_eq!(ask(&mut anon, &members).await["status"], 200);
        assert_eq!(ask(&mut anon, &set).await["status"], status::UNAUTHORIZED);
        assert_ne!(ask(&mut anon, &get).await["value"], "renamed");
        // a wrong token is anonymous
        let mut bad = format!("ws://{addr}{PATH}").into_client_request().unwrap();
        bad.headers_mut().insert("authorization", "Bearer nope".parse().unwrap());
        let (mut bad, _) = tokio_tungstenite::connect_async(bad).await.unwrap();
        assert_eq!(ask(&mut bad, &set).await["status"], status::UNAUTHORIZED);
        // the writer, by header and by query
        let mut req = format!("ws://{addr}{PATH}").into_client_request().unwrap();
        req.headers_mut().insert("authorization", "Bearer r-secret".parse().unwrap());
        let (mut w, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        assert_eq!(ask(&mut w, &set).await["status"], 200);
        assert_eq!(ask(&mut anon, &get).await["value"], "renamed");
        let (mut q, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{PATH}?access_token=r-secret")).await.unwrap();
        assert_eq!(ask(&mut q, &set).await["status"], 200);
    }

    #[tokio::test]
    async fn a_session_that_falls_behind_is_closed_and_counted() {
        use tokio_tungstenite::tungstenite::Message as T;
        let ncp = device();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, router(ncp.clone())).into_future());
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{PATH}")).await.unwrap();
        // answered: the session runs and follows the changes
        ws.send(T::Text(json!({ "messageType": 3, "subscriptions": [] }).to_string())).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap()["messageType"], 4);
        assert_eq!(ncp.session_stats(), crate::device::SessionStats { opened: 1, lag_closes: 0, write_timeouts: 0 });
        // more changes than the channel holds before the session runs again (this thread's runtime)
        for i in 0..3000 {
            ncp.set_object_user_label(crate::device::ROOT_OID, Some(&format!("l{i}")));
        }
        loop {
            match ws.next().await {
                Some(Ok(T::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => continue,
            }
        }
        assert_eq!(ncp.session_stats(), crate::device::SessionStats { opened: 1, lag_closes: 1, write_timeouts: 0 });
    }

    #[tokio::test]
    async fn a_controller_that_stops_reading_is_closed_after_the_write_timeout() {
        use tokio_tungstenite::tungstenite::Message as T;
        let ncp = device();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, router(ncp.clone())).into_future());
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{PATH}")).await.unwrap();
        ws.send(T::Text(json!({ "messageType": 3, "subscriptions": [crate::device::ROOT_OID] }).to_string())).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap()["messageType"], 4);
        // from here the controller reads nothing: 128 KiB labels at a pace the session keeps up with (never Lagged)
        // until its socket is full and a write blocks
        let feeder = {
            let ncp = ncp.clone();
            tokio::spawn(async move {
                let big = "x".repeat(128 * 1024);
                let mut i = 0u64;
                loop {
                    ncp.set_object_user_label(crate::device::ROOT_OID, Some(&format!("{i}{big}")));
                    i += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
        };
        // timed from the start: filling the loopback buffers (a few MiB at ~50 MB/s) takes well under a second
        let start = std::time::Instant::now();
        let closed_after = loop {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let s = ncp.session_stats();
            assert_eq!(s.lag_closes, 0, "the session kept up until its socket was full");
            if s.write_timeouts == 1 {
                break start.elapsed();
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(10), "never closed: {s:?}");
        };
        feeder.abort();
        eprintln!("closed {closed_after:?} after the controller stopped reading");
        assert!(closed_after >= WRITE_TIMEOUT, "closed only after a write waited {WRITE_TIMEOUT:?}: {closed_after:?}");
        assert!(closed_after < std::time::Duration::from_secs(5), "closed within ~2-3 s: {closed_after:?}");
        assert_eq!(ncp.session_stats(), crate::device::SessionStats { opened: 1, lag_closes: 0, write_timeouts: 1 });
        // what was in flight, then the end of the stream
        let drained = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match ws.next().await {
                    Some(Ok(T::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => continue,
                }
            }
        })
        .await;
        assert!(drained.is_ok(), "the server ended the session");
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
