// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const NODE: &str = "1b5f3c4e-0000-5000-8000-000000000001";
const SND: &str = "1b5f3c4e-0000-5000-8000-000000000002";
const RCV: &str = "1b5f3c4e-0000-5000-8000-000000000003";

fn resources() -> Vec<(&'static str, Value)> {
    vec![
        ("node", json!({"id": NODE, "version": "100:5", "label": "mxl-r440-lab-meter", "description": "", "tags": {}})),
        (
            "sender",
            json!({"id": SND, "version": "100:7", "label": "mxl-r440-lab-meter-pgm", "description": "programme",
                   "tags": {"urn:x-nmos:tag:grouphint/v1.0": ["meter:pgm"], "urn:x-mxl:tag:name": ["mxl-r440-lab-meter-pgm"],
                            "urn:x-nmos:tag:user:site": ["default"]}}),
        ),
        ("receiver", json!({"id": RCV, "version": "100:9", "label": "In 3: Ident", "description": "", "tags": {}})),
    ]
}

fn tmpdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("nmos-annotation-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

async fn call(app: &axum::Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value, axum::http::HeaderMap) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(body.map(|b| Body::from(b.to_string())).unwrap_or(Body::empty()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
    (status, v, headers)
}

fn api(store: Arc<Store>) -> axum::Router {
    router(store, resources, None)
}

#[tokio::test]
async fn listings_follow_the_raml() {
    let app = api(Arc::new(Store::open(tmpdir("list")).unwrap()));
    assert_eq!(call(&app, "GET", "/x-nmos/annotation/", None).await.1, json!(["v1.0/"]));
    assert_eq!(call(&app, "GET", "/x-nmos/annotation/v1.0", None).await.1, json!(["node/"]));
    let (_, node, _) = call(&app, "GET", "/x-nmos/annotation/v1.0/node/", None).await;
    assert_eq!(node.as_array().unwrap().len(), 6);
    assert_eq!(call(&app, "GET", "/x-nmos/annotation/v1.0/node/senders/", None).await.1, json!([format!("{SND}/")]));
    assert_eq!(call(&app, "GET", "/x-nmos/annotation/v1.0/node/flows", None).await.1, json!([]));
    let (s, self_, h) = call(&app, "GET", "/x-nmos/annotation/v1.0/node/self/", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(self_["id"], NODE);
    assert_eq!(h["access-control-allow-origin"], "*");
    assert_eq!(call(&app, "GET", &format!("/x-nmos/annotation/v1.0/node/senders/{RCV}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&app, "OPTIONS", &format!("/x-nmos/annotation/v1.0/node/senders/{SND}"), None).await.0, StatusCode::OK);
    assert_eq!(call(&app, "PATCH", "/x-nmos/annotation/v1.0/node/senders/", Some(json!({}))).await.0, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn patch_sets_resets_and_bumps_the_version() {
    let store = Arc::new(Store::open(tmpdir("patch")).unwrap());
    let app = api(store.clone());
    let p = format!("/x-nmos/annotation/v1.0/node/senders/{SND}");
    let (s, r, _) = call(&app, "PATCH", &p, Some(json!({"label": "Studio A PGM", "description": "the main one"}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(r["label"], "Studio A PGM");
    assert_eq!(r["description"], "the main one");
    let v1 = parse_version(r["version"].as_str().unwrap()).unwrap();
    assert!(v1 > (100, 7), "the version moves past the app's");
    // the app's tags are untouched, the overlay shows in GET and through apply()
    assert_eq!(r["tags"]["urn:x-nmos:tag:grouphint/v1.0"], json!(["meter:pgm"]));
    assert_eq!(call(&app, "GET", &p, None).await.1["label"], "Studio A PGM");
    let mut reg = resources()[1].1.clone();
    apply(&store, &mut reg);
    assert_eq!(reg["label"], "Studio A PGM");
    assert_eq!(parse_version(reg["version"].as_str().unwrap()), Some(v1));
    // every successful PATCH increments, even one that changes nothing
    let v2 = parse_version(call(&app, "PATCH", &p, Some(json!({}))).await.1["version"].as_str().unwrap()).unwrap();
    assert!(v2 > v1);
    // null restores the app's default
    let (_, r, _) = call(&app, "PATCH", &p, Some(json!({"label": null, "description": null}))).await;
    assert_eq!(r["label"], "mxl-r440-lab-meter-pgm");
    assert_eq!(r["description"], "programme");
    assert!(parse_version(r["version"].as_str().unwrap()).unwrap() > v2);
}

#[tokio::test]
async fn user_tags_merge_per_key_and_reset() {
    let app = api(Arc::new(Store::open(tmpdir("tags")).unwrap()));
    let p = format!("/x-nmos/annotation/v1.0/node/senders/{SND}");
    let (s, r, _) = call(&app, "PATCH", &p, Some(json!({"tags": {"urn:x-nmos:tag:user:studio": ["HQ2"]}}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(r["tags"]["urn:x-nmos:tag:user:studio"], json!(["HQ2"]));
    assert_eq!(r["tags"]["urn:x-nmos:tag:user:site"], json!(["default"]), "other tags untouched");
    let (_, r, _) = call(&app, "PATCH", &p, Some(json!({"tags": {"urn:x-nmos:tag:user:site": ["Zurich"]}}))).await;
    assert_eq!(r["tags"]["urn:x-nmos:tag:user:site"], json!(["Zurich"]));
    assert_eq!(r["tags"]["urn:x-nmos:tag:user:studio"], json!(["HQ2"]));
    // one tag null: back to the app's default; a user-only tag disappears
    let (_, r, _) = call(&app, "PATCH", &p, Some(json!({"tags": {"urn:x-nmos:tag:user:site": null, "urn:x-nmos:tag:user:studio": null}}))).await;
    assert_eq!(r["tags"]["urn:x-nmos:tag:user:site"], json!(["default"]));
    assert!(r["tags"].get("urn:x-nmos:tag:user:studio").is_none());
    // tags null: every user change gone, the read-only tags stay
    call(&app, "PATCH", &p, Some(json!({"tags": {"urn:x-nmos:tag:user:a": ["1"]}}))).await;
    let (_, r, _) = call(&app, "PATCH", &p, Some(json!({"tags": null}))).await;
    assert!(r["tags"].get("urn:x-nmos:tag:user:a").is_none());
    assert_eq!(r["tags"]["urn:x-mxl:tag:name"], json!(["mxl-r440-lab-meter-pgm"]));
}

#[tokio::test]
async fn read_only_tags_are_refused_but_an_echo_is_not() {
    let app = api(Arc::new(Store::open(tmpdir("ro")).unwrap()));
    let p = format!("/x-nmos/annotation/v1.0/node/senders/{SND}");
    let (s, e, _) = call(&app, "PATCH", &p, Some(json!({"tags": {"urn:x-mxl:tag:name": ["renamed"]}}))).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(e["error"].as_str().unwrap().contains("read-only"), "{e}");
    assert_eq!(e["code"], 500);
    // nothing changed by the refused request
    assert_eq!(call(&app, "GET", &p, None).await.1["version"], "100:7");
    // a client sending back every tag it read, with one user tag changed: accepted
    let mut tags = call(&app, "GET", &p, None).await.1["tags"].clone();
    tags["urn:x-nmos:tag:user:site"] = json!(["Basel"]);
    let (s, r, _) = call(&app, "PATCH", &p, Some(json!({"tags": tags}))).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["tags"]["urn:x-nmos:tag:user:site"], json!(["Basel"]));
}

#[tokio::test]
async fn schema_errors_are_400_and_limits_500() {
    let app = api(Arc::new(Store::open(tmpdir("schema")).unwrap()));
    let p = format!("/x-nmos/annotation/v1.0/node/receivers/{RCV}");
    for bad in [json!({"id": "x"}), json!({"label": 3}), json!({"tags": {"urn:x-nmos:tag:user:a": "one"}}), json!({"tags": {"urn:x-nmos:tag:user:a": [1]}}), json!([])] {
        assert_eq!(call(&app, "PATCH", &p, Some(bad.clone())).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    // IS-13's minimum must fit: a 64-byte label in 2-byte characters, 5 user tags of one 64-byte value
    let label = "é".repeat(32);
    let tags: serde_json::Map<String, Value> =
        (0..5).map(|i| (format!("{USER_TAG_PREFIX}{i:0>40}"), json!(["x".repeat(64)]))).collect();
    let (s, r, _) = call(&app, "PATCH", &p, Some(json!({"label": label, "description": "d".repeat(64), "tags": tags}))).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    // ours are higher, but finite
    let (s, e, _) = call(&app, "PATCH", &p, Some(json!({"label": "x".repeat(MAX_LABEL + 1)}))).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(e["error"].as_str().unwrap().contains("at most"));
    let many: serde_json::Map<String, Value> = (0..MAX_USER_TAGS + 1).map(|i| (format!("{USER_TAG_PREFIX}t{i}"), json!(["v"]))).collect();
    assert_eq!(call(&app, "PATCH", &p, Some(json!({"tags": many}))).await.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(call(&app, "PATCH", &p, Some(json!({"tags": {format!("{USER_TAG_PREFIX}v"): vec!["v"; MAX_TAG_VALUES + 1]}}))).await.0, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn persists_across_a_restart_and_keeps_orphans() {
    let dir = tmpdir("persist");
    {
        let app = api(Arc::new(Store::open(&dir).unwrap()));
        call(&app, "PATCH", &format!("/x-nmos/annotation/v1.0/node/receivers/{RCV}"), Some(json!({"label": "Mac in"}))).await;
        call(&app, "PATCH", "/x-nmos/annotation/v1.0/node/self", Some(json!({"description": "rack 3"}))).await;
    }
    // "the app restarts": a new store from the same directory
    let store = Arc::new(Store::open(&dir).unwrap());
    let app = api(store.clone());
    assert_eq!(call(&app, "GET", &format!("/x-nmos/annotation/v1.0/node/receivers/{RCV}"), None).await.1["label"], "Mac in");
    assert_eq!(call(&app, "GET", "/x-nmos/annotation/v1.0/node/self", None).await.1["description"], "rack 3");
    // the receiver goes away: its entry is kept (it may return under the same id), listed, removable
    let only_node = |id: &str| id == NODE;
    assert_eq!(store.orphans(&only_node), vec![RCV.to_string()]);
    assert!(store.remove(RCV).unwrap());
    assert!(store.orphans(&only_node).is_empty());
}

#[test]
fn a_damaged_file_is_an_error_never_overwritten() {
    let dir = tmpdir("damaged");
    std::fs::write(dir.join(FILE), "{ not json").unwrap();
    assert!(Store::open(&dir).is_err());
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "{ not json");
}

#[test]
fn unknown_fields_from_a_later_version_are_kept() {
    let dir = tmpdir("future");
    std::fs::write(
        dir.join(FILE),
        r#"{"v": 2, "resources": {"a": {"label": "x", "colour": "red"}}, "objects": {}, "groups": [1]}"#,
    )
    .unwrap();
    let s = Store::open(&dir).unwrap();
    s.set_object_label("root.edge.p1", Some("Desk 1")).unwrap();
    let t: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(FILE)).unwrap()).unwrap();
    assert_eq!(t["resources"]["a"]["colour"], "red");
    assert_eq!(t["groups"], json!([1]));
    assert_eq!(t["v"], 2);
    assert_eq!(t["objects"]["root.edge.p1"], "Desk 1");
}

#[test]
fn a_failed_write_leaves_memory_as_the_file() {
    let dir = tmpdir("ro-dir");
    let s = Store::open(&dir).unwrap();
    s.set_object_label("a", Some("one")).unwrap();
    // the directory goes away under the store: the write fails, memory keeps the old value
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(s.set_object_label("a", Some("two")).is_err());
    assert_eq!(s.object_label("a").as_deref(), Some("one"));
}

#[test]
fn object_labels_set_and_clear_and_announce() {
    let s = Store::open(tmpdir("objects")).unwrap();
    let rx = s.changes();
    s.set_object_label("root.edge.p1", Some("Desk 1")).unwrap();
    assert_eq!(s.object_label("root.edge.p1").as_deref(), Some("Desk 1"));
    assert!(rx.has_changed().unwrap());
    s.set_object_label("root.edge.p1", None).unwrap();
    assert_eq!(s.object_label("root.edge.p1"), None);
}

#[tokio::test]
async fn an_in_memory_store_refuses_writes() {
    let app = api(Arc::new(Store::in_memory()));
    let (s, e, _) = call(&app, "PATCH", "/x-nmos/annotation/v1.0/node/self", Some(json!({"label": "x"}))).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(e["error"].as_str().unwrap().contains("persist"));
}

struct Engine {
    renamed: Mutex<Vec<String>>,
    up: bool,
}

impl LabelOwner for Engine {
    fn owns(&self, kind: &str, _id: &str) -> bool {
        kind == "receiver"
    }
    fn rename(&self, _kind: &str, _id: &str, label: String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
        let r = if self.up { Ok(()) } else { Err("config core unreachable".to_string()) };
        if self.up {
            self.renamed.lock().unwrap().push(label);
        }
        Box::pin(async move { r })
    }
}

#[tokio::test]
async fn an_owned_label_goes_to_its_owner_and_never_into_the_store() {
    let store = Arc::new(Store::open(tmpdir("owner")).unwrap());
    let engine = Arc::new(Engine { renamed: Mutex::new(vec![]), up: true });
    let app = router(store.clone(), resources, Some(engine.clone()));
    let p = format!("/x-nmos/annotation/v1.0/node/receivers/{RCV}");
    let (s, r, _) = call(&app, "PATCH", &p, Some(json!({"label": "In 3: Mac", "description": "desk mic"}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(r["label"], "In 3: Mac");
    assert_eq!(*engine.renamed.lock().unwrap(), vec!["In 3: Mac".to_string()]);
    let e = store.get(RCV).unwrap();
    assert_eq!(e.label, None, "the label lives in the owner's config");
    assert_eq!(e.description.as_deref(), Some("desk mic"), "the description is the overlay's");
    // label null on an owned label: no change, and the owner is not called
    let (s, _, _) = call(&app, "PATCH", &p, Some(json!({"label": null}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(engine.renamed.lock().unwrap().len(), 1);
    // the owner down: 500 with its reason, nothing stored
    let down = router(store.clone(), resources, Some(Arc::new(Engine { renamed: Mutex::new(vec![]), up: false })));
    let (s, e, _) = call(&down, "PATCH", &p, Some(json!({"label": "x", "description": "y"}))).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(e["error"], "config core unreachable");
    assert_eq!(store.get(RCV).unwrap().description.as_deref(), Some("desk mic"));
}

#[tokio::test]
async fn a_stale_stored_label_never_hides_an_owned_one() {
    let store = Arc::new(Store::open(tmpdir("stale")).unwrap());
    // a label stored before the owner claimed the receiver (an earlier build, a config move)
    store.edit(RCV, |e| e.label = Some("old overlay".into())).unwrap();
    let engine = Arc::new(Engine { renamed: Mutex::new(vec![]), up: true });
    let app = router(store.clone(), resources, Some(engine.clone()));
    let p = format!("/x-nmos/annotation/v1.0/node/receivers/{RCV}");
    // GET and the registered resource show the owner's (the app's) label, not the stale one
    assert_eq!(call(&app, "GET", &p, None).await.1["label"], "In 3: Ident");
    let mut reg = resources()[2].1.clone();
    apply_owned(&store, "receiver", &mut reg, engine.as_ref());
    assert_eq!(reg["label"], "In 3: Ident");
    // an owned PATCH renames through the owner and drops the stale label from the store
    let (s, r, _) = call(&app, "PATCH", &p, Some(json!({"label": "In 3: Mac"}))).await;
    assert_eq!((s, r["label"].as_str()), (StatusCode::OK, Some("In 3: Mac")));
    assert_eq!(store.get(RCV).unwrap().label, None);
    // without an owner, apply() still lays a stored label
    store.edit(SND, |e| e.label = Some("PGM".into())).unwrap();
    let mut snd = resources()[1].1.clone();
    apply(&store, &mut snd);
    assert_eq!(snd["label"], "PGM");
}

#[test]
fn versions_bump_strictly() {
    assert_eq!(bump(Some((5, 1)), (1, 0)), "5:2");
    assert_eq!(bump(Some((5, 999_999_999)), (1, 0)), "6:0");
    assert_eq!(bump(None, (7, 3)), "7:3");
    assert_eq!(bump(Some((5, 1)), (9, 0)), "9:0");
    assert_eq!(parse_version("12:34"), Some((12, 34)));
    assert_eq!(parse_version("x"), None);
}

#[test]
fn the_service_entry() {
    assert_eq!(
        service_entry("http://172.30.3.132:9101/"),
        json!({"type": "urn:x-nmos:service:annotation/v1.0", "href": "http://172.30.3.132:9101/x-nmos/annotation/v1.0/"})
    );
}

#[test]
fn set_label_from_is12_persists_bumps_the_version_and_clears() {
    let store = Store::in_memory();
    let e = set_label(&store, "rx-1", Some("Studio A in")).unwrap();
    assert_eq!(e.label.as_deref(), Some("Studio A in"));
    let v1 = parse_version(e.version.as_deref().unwrap()).unwrap();
    // the same label again: nothing changes, not even the version
    assert_eq!(set_label(&store, "rx-1", Some("Studio A in")).unwrap().version, e.version);
    let mut r = json!({"id": "rx-1", "label": "app", "version": "1:0"});
    apply(&store, &mut r);
    assert_eq!(r["label"], "Studio A in");
    // clearing: the app's label shows again; the version still moves on so the registrar re-registers
    let e2 = set_label(&store, "rx-1", None).unwrap();
    assert!(e2.label.is_none() && parse_version(e2.version.as_deref().unwrap()).unwrap() > v1);
    assert!(set_label(&store, "rx-1", Some(&"x".repeat(MAX_LABEL + 1))).is_err());
}
