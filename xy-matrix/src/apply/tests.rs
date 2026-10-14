// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::model::{Budget, Common, Edge, Rules};
use crate::protocol::{ClientMsg, NodeMsg, Reply};

fn row(id: &str) -> Row {
    Row { id: id.into(), label: id.into(), ..Row::default() }
}

fn col(id: &str, kind: ColumnKind) -> Column {
    Column { id: id.into(), label: id.into(), detail: None, kind, resource: None, common: Common::default() }
}

fn matrix(scope: Scope, rows: &[&str], cols: &[(&str, ColumnKind)]) -> Matrix {
    let mut m = Matrix::new("m", scope, "node");
    m.rows = rows.iter().map(|r| row(r)).collect();
    m.columns = cols.iter().map(|(c, k)| col(c, *k)).collect();
    m
}

fn set(points: Vec<SetPoint>) -> Set {
    Set { id: "s".into(), matrix: "m".into(), points, if_version: None, confirm: None }
}

fn facility() -> Actor {
    Actor::new("facility:router", Scope::Facility)
}

fn pod() -> Actor {
    Actor::new("pod:thomas", Scope::Pod)
}

fn applied(o: Outcome) -> Delta {
    match o {
        Outcome::Applied(d) => d,
        other => panic!("not applied: {other:?}"),
    }
}

fn refused(o: Outcome) -> String {
    match o {
        Outcome::Refused(r) => r.reason,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn a_select_column_takes_one_row_and_a_new_one_replaces_it() {
    let mut m = matrix(Scope::Facility, &["a", "b"], &[("rx", ColumnKind::Select)]);
    applied(m.apply(&set(vec![SetPoint::on("a", "rx")]), &facility(), Context::default()));
    let d = applied(m.apply(&set(vec![SetPoint::on("b", "rx")]), &facility(), Context::default()));
    assert_eq!(rows_on(&m, "rx"), ["b"]);
    assert_eq!(d.removed, [PointRef { row: "a".into(), col: "rx".into() }]);
    assert_eq!((d.version, m.version), (2, 2));
}

#[test]
fn a_map_column_is_a_select_on_channels() {
    let mut m = matrix(Scope::Pod, &["in1.0", "in1.1"], &[("pool.0", ColumnKind::Map)]);
    m.rows[0].common.channels = Some(1);
    m.columns[0].common.channels = Some(1);
    applied(m.apply(&set(vec![SetPoint::on("in1.0", "pool.0"), SetPoint::on("in1.1", "pool.0")]), &pod(), Context::default()));
    assert_eq!(rows_on(&m, "pool.0"), ["in1.1"]);
    // a channel pair outside the row's or the column's channels
    let bad = SetPoint { channels: Some(vec![[1, 0]]), ..SetPoint::on("in1.0", "pool.0") };
    assert_eq!(refused(m.apply(&set(vec![bad]), &pod(), Context::default())), "channels");
}

#[test]
fn a_sum_column_adds_rows_each_with_its_gain() {
    let mut m = matrix(Scope::Pod, &["a", "b"], &[("mix", ColumnKind::Sum)]);
    let a = SetPoint { gain_db: Some(-6.0), ..SetPoint::on("a", "mix") };
    let b = SetPoint { gain_db: Some(f64::NEG_INFINITY), ..SetPoint::on("b", "mix") };
    applied(m.apply(&set(vec![a, b]), &pod(), Context::default()));
    assert_eq!(rows_on(&m, "mix"), ["a", "b"]);
    assert_eq!(m.point("b", "mix").unwrap().gain_db, Some(f64::NEG_INFINITY));
    // a gain change keeps the rest of the point
    applied(m.apply(&set(vec![SetPoint { gain_db: Some(-3.0), ..SetPoint::on("a", "mix") }]), &pod(), Context::default()));
    assert_eq!(m.point("a", "mix").unwrap().gain_db, Some(-3.0));
    // off removes it
    applied(m.apply(&set(vec![SetPoint::off("a", "mix")]), &pod(), Context::default()));
    assert_eq!(rows_on(&m, "mix"), ["b"]);
}

#[test]
fn exclusive_rows_exclude_the_others_in_a_column_both_ways() {
    let mut m = matrix(Scope::Endpoint, &["all-apps", "app:music", "app:web"], &[("send", ColumnKind::Sum)]);
    m.rules.exclusive_rows = vec!["all-apps".into()];
    let user = Actor::new("user:gba", Scope::Endpoint);
    applied(m.apply(&set(vec![SetPoint::on("app:music", "send"), SetPoint::on("app:web", "send")]), &user, Context::default()));
    applied(m.apply(&set(vec![SetPoint::on("all-apps", "send")]), &user, Context::default()));
    assert_eq!(rows_on(&m, "send"), ["all-apps"]);
    applied(m.apply(&set(vec![SetPoint::on("app:music", "send")]), &user, Context::default()));
    assert_eq!(rows_on(&m, "send"), ["app:music"]);
}

#[test]
fn exclusive_in_column_keeps_one_row_per_pattern() {
    let mut m = matrix(Scope::Endpoint, &["device:a", "device:b", "app:music"], &[("send", ColumnKind::Sum)]);
    m.rules.exclusive_in_column = vec!["device:*".into()];
    let user = Actor::new("user:gba", Scope::Endpoint);
    applied(m.apply(&set(vec![SetPoint::on("device:a", "send"), SetPoint::on("app:music", "send")]), &user, Context::default()));
    applied(m.apply(&set(vec![SetPoint::on("device:b", "send")]), &user, Context::default()));
    assert_eq!(rows_on(&m, "send"), ["app:music", "device:b"]);
}

#[test]
fn exclude_self_keeps_a_contributor_out_of_its_own_mix() {
    let mut m = matrix(Scope::Pod, &["talker:anna", "talker:ben"], &[("mix:anna", ColumnKind::Sum)]);
    m.rules.exclude_self = true;
    m.rows[0].common.owner = Some("panel:anna".into());
    m.rows[1].common.owner = Some("panel:ben".into());
    m.columns[0].common.owner = Some("panel:anna".into());
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("talker:anna", "mix:anna")]), &pod(), Context::default())), "rule:exclude_self");
    applied(m.apply(&set(vec![SetPoint::on("talker:ben", "mix:anna")]), &pod(), Context::default()));
    // switching off is always possible
    applied(m.apply(&set(vec![SetPoint::off("talker:anna", "mix:anna")]), &pod(), Context::default()));
}

#[test]
fn a_locked_point_moves_only_for_its_owners_level_or_above() {
    let mut m = matrix(Scope::Pod, &["pgm", "aux"], &[("listener", ColumnKind::Select)]);
    let lock = SetPoint { locked: Some(true), ..SetPoint::on("pgm", "listener") };
    applied(m.apply(&set(vec![lock]), &facility(), Context::default()));
    // the pod operator can neither replace it nor switch it off
    let r = m.apply(&set(vec![SetPoint::on("aux", "listener")]), &pod(), Context::default());
    assert_eq!(refused(r), "locked");
    assert_eq!(refused(m.apply(&set(vec![SetPoint::off("pgm", "listener")]), &pod(), Context::default())), "locked");
    assert_eq!(m.version, 1, "a refusal changes nothing");
    // the facility can, and the lock stays where it re-sets the point
    applied(m.apply(&set(vec![SetPoint { gain_db: Some(-1.0), ..SetPoint::on("pgm", "listener") }]), &facility(), Context::default()));
    assert!(m.point("pgm", "listener").unwrap().locked);
}

#[test]
fn a_level_never_writes_into_a_level_above_it() {
    let mut m = matrix(Scope::Facility, &["a"], &[("rx", ColumnKind::Select)]);
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("a", "rx")]), &pod(), Context::default())), "level");
}

#[test]
fn a_set_is_all_or_nothing() {
    let mut m = matrix(Scope::Pod, &["a", "b"], &[("x", ColumnKind::Sum)]);
    let r = m.apply(&set(vec![SetPoint::on("a", "x"), SetPoint::on("nope", "x")]), &pod(), Context::default());
    assert_eq!(refused(r), "unknown");
    assert!(m.points.is_empty() && m.version == 0);
}

#[test]
fn fixed_columns_and_points_are_the_definition() {
    let mut m = matrix(Scope::Pod, &["master"], &[("tx.0", ColumnKind::Map), ("bus", ColumnKind::Sum)]);
    m.rules.fixed_columns = vec!["tx.*".into()];
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("master", "tx.0")]), &facility(), Context::default())), "fixed");
    let f = SetPoint { mode: Some(Mode::Fixed), ..SetPoint::on("master", "bus") };
    assert_eq!(refused(m.apply(&set(vec![f]), &facility(), Context::default())), "fixed");
}

#[test]
fn gains_stay_in_the_owners_range_unless_an_admin_and_never_below_a_floor() {
    let mut m = matrix(Scope::Pod, &["a", "pgm"], &[("mix", ColumnKind::Sum)]);
    m.rules.gain_range = Some([-30.0, 6.0]);
    let g = |v: f64| set(vec![SetPoint { gain_db: Some(v), ..SetPoint::on("a", "mix") }]);
    assert_eq!(refused(m.apply(&g(10.0), &pod(), Context::default())), "rule:gain_range");
    let admin = Actor { admin: true, ..pod() };
    applied(m.apply(&g(10.0), &admin, Context::default()));
    // muting is not a gain outside the range
    applied(m.apply(&g(f64::NEG_INFINITY), &pod(), Context::default()));

    m.rules.min_gain_db = Some(-12.0);
    assert_eq!(refused(m.apply(&g(-20.0), &admin, Context::default())), "rule:min_gain_db");
}

#[test]
fn a_protected_row_is_never_muted_or_switched_off() {
    let mut m = matrix(Scope::Pod, &["pgm", "a"], &[("ifb", ColumnKind::Select)]);
    m.rules.no_mute = vec!["pgm".into()];
    applied(m.apply(&set(vec![SetPoint::on("pgm", "ifb")]), &pod(), Context::default()));
    assert_eq!(refused(m.apply(&set(vec![SetPoint::off("pgm", "ifb")]), &pod(), Context::default())), "rule:no_mute");
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("a", "ifb")]), &pod(), Context::default())), "rule:no_mute");
    let mute = SetPoint { gain_db: Some(f64::NEG_INFINITY), ..SetPoint::on("pgm", "ifb") };
    assert_eq!(refused(m.apply(&set(vec![mute]), &pod(), Context::default())), "rule:no_mute");
}

#[test]
fn max_points_limits_a_column() {
    let mut m = matrix(Scope::Pod, &["a", "b", "c"], &[("mix", ColumnKind::Sum)]);
    m.rules.max_points = Some(2);
    applied(m.apply(&set(vec![SetPoint::on("a", "mix"), SetPoint::on("b", "mix")]), &pod(), Context::default()));
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("c", "mix")]), &pod(), Context::default())), "rule:max_points");
}

/// The Mac case of the doc: music -> send -> (facility) -> return -> speakers -> tapped again.
fn mac(tapped: bool) -> (Matrix, Graph) {
    let mut m = matrix(Scope::Endpoint, &["app:music", "return:to-mac", "device:speakers"], &[("send:stereo", ColumnKind::Sum), ("out:speakers", ColumnKind::Select)]);
    // what plays on the speakers is what an "all apps" tap would take again
    m.edges = Some(vec![
        Edge { from: "out:speakers".into(), to: "device:speakers".into(), tapped: true },
        Edge { from: "device:speakers".into(), to: "app:music".into(), tapped },
    ]);
    let mut facility = Graph::new();
    // the facility: the send reaches the mixer, whose output comes back as the return
    facility.link("mac/send:stereo", "caspar/audiomixer-in-3");
    facility.link("caspar/audiomixer-in-3", "caspar/to-mac");
    facility.link("caspar/to-mac", "mac/return:to-mac");
    (m, facility)
}

#[test]
fn a_patch_that_closes_a_loop_warns_with_its_path_and_applies_once_confirmed() {
    let (mut m, g) = mac(true);
    let ctx = Context { graph: Some(&g), ns: Some("mac") };
    let user = Actor::new("user:gba", Scope::Endpoint);
    applied(m.apply(&set(vec![SetPoint::on("app:music", "send:stereo")]), &user, ctx));
    let s = set(vec![SetPoint::on("return:to-mac", "out:speakers")]);
    let Outcome::Warn { path, confirm_token } = m.apply(&s, &user, ctx) else { panic!("no warning") };
    assert_eq!(
        path,
        [
            "mac/return:to-mac",
            "mac/out:speakers",
            "mac/device:speakers",
            "mac/app:music",
            "mac/send:stereo",
            "caspar/audiomixer-in-3",
            "caspar/to-mac",
            "mac/return:to-mac"
        ]
    );
    assert_eq!(m.version, 1, "a warning changes nothing");
    // a wrong token is a warning again; the right one applies it, marked as a loop
    assert!(matches!(m.apply(&Set { confirm: Some("0".into()), ..s.clone() }, &user, ctx), Outcome::Warn { .. }));
    applied(m.apply(&Set { confirm: Some(confirm_token), ..s }, &user, ctx));
    assert_eq!(m.point("return:to-mac", "out:speakers").unwrap().state, PointState::Loop);
}

#[test]
fn an_edge_that_is_not_tapped_closes_no_loop() {
    let (mut m, g) = mac(false);
    let ctx = Context { graph: Some(&g), ns: Some("mac") };
    let user = Actor::new("user:gba", Scope::Endpoint);
    applied(m.apply(&set(vec![SetPoint::on("app:music", "send:stereo")]), &user, ctx));
    let d = applied(m.apply(&set(vec![SetPoint::on("return:to-mac", "out:speakers")]), &user, ctx));
    assert_eq!(d.points[0].state, PointState::Ok);
}

#[test]
fn a_matrix_may_refuse_loops() {
    let (mut m, g) = mac(true);
    m.loop_policy = LoopPolicy::Refuse;
    let ctx = Context { graph: Some(&g), ns: Some("mac") };
    let user = Actor::new("user:gba", Scope::Endpoint);
    applied(m.apply(&set(vec![SetPoint::on("app:music", "send:stereo")]), &user, ctx));
    let Outcome::Refused(r) = m.apply(&set(vec![SetPoint::on("return:to-mac", "out:speakers")]), &user, ctx) else { panic!() };
    assert_eq!(r.reason, "loop");
    assert_eq!(r.path.unwrap().len(), 8);
}

#[test]
fn a_set_closing_a_loop_within_itself_is_seen_as_a_whole() {
    let (mut m, g) = mac(true);
    let ctx = Context { graph: Some(&g), ns: Some("mac") };
    let s = set(vec![SetPoint::on("app:music", "send:stereo"), SetPoint::on("return:to-mac", "out:speakers")]);
    assert!(matches!(m.apply(&s, &Actor::new("user:gba", Scope::Endpoint), ctx), Outcome::Warn { .. }));
}

#[test]
fn a_salvo_is_one_change_naming_itself() {
    let mut m = matrix(Scope::Facility, &["a", "b"], &[("rx1", ColumnKind::Select), ("rx2", ColumnKind::Select)]);
    let salvo = Salvo { name: "Show A".into(), points: vec![SetPoint::on("a", "rx1"), SetPoint { locked: Some(true), ..SetPoint::on("b", "rx2") }] };
    let d = applied(m.recall(&salvo, &facility(), Context::default(), None));
    assert_eq!((d.version, d.points.len()), (1, 2));
    assert_eq!(m.point("b", "rx2").unwrap().provenance, "salvo Show A");
}

#[test]
fn a_subscriber_follows_the_deltas_and_sees_a_gap() {
    let mut node = matrix(Scope::Pod, &["a", "b"], &[("x", ColumnKind::Sum)]);
    let mut copy = node.clone();
    let d1 = applied(node.apply(&set(vec![SetPoint::on("a", "x")]), &pod(), Context::default()));
    let d2 = node.upsert_row(row("c"));
    let d3 = applied(node.apply(&set(vec![SetPoint::on("c", "x"), SetPoint::off("a", "x")]), &pod(), Context::default()));
    let d4 = node.remove_row("c");
    copy.apply_delta(&d1).unwrap();
    assert_eq!(copy.apply_delta(&d3), Err(Gap { have: 1, got: 3 }));
    for d in [&d2, &d3, &d4] {
        copy.apply_delta(d).unwrap();
    }
    assert_eq!(copy, node);
    // nothing changed: no new version
    let same = applied(node.apply(&set(vec![SetPoint::off("a", "x")]), &pod(), Context::default()));
    assert!(same.is_empty() && same.version == node.version);
}

#[test]
fn if_version_fails_when_someone_else_was_first() {
    let mut m = matrix(Scope::Pod, &["a"], &[("x", ColumnKind::Sum)]);
    applied(m.apply(&set(vec![SetPoint::on("a", "x")]), &pod(), Context::default()));
    let late = Set { if_version: Some(0), ..set(vec![SetPoint::off("a", "x")]) };
    assert_eq!(refused(m.apply(&late, &pod(), Context::default())), "version");
}

#[test]
fn a_window_and_its_deltas_carry_only_what_it_shows() {
    let mut m = matrix(Scope::Pod, &["a", "b", "c"], &[("x", ColumnKind::Sum), ("y", ColumnKind::Sum)]);
    let d = applied(m.apply(&set(vec![SetPoint::on("a", "x"), SetPoint::on("c", "y")]), &pod(), Context::default()));
    let w = m.window(&View { rows: Some([0, 2]), cols: Some([0, 1]) });
    assert_eq!((w.rows.len(), w.columns.len(), w.points.len()), (2, 1, 1));
    assert_eq!(m.delta_for(&d, &w).points.len(), 1);
    // a range past the end is cut, never a panic
    assert_eq!(m.window(&View { rows: Some([2, 99]), cols: Some([5, 9]) }).rows.len(), 1);
}

#[test]
fn the_docs_example_reads_and_writes_back_the_same() {
    let doc = serde_json::json!({
      "matrix": "mac-gba-macbook/sends", "scope": "endpoint", "owner_node": "mac-gba-macbook",
      "parent": { "matrix": "caspar/facility", "point": { "row": "sender:mac-music", "col": "*" } },
      "version": 42,
      "rows": [
        { "id": "all-apps", "label": "All apps", "detail": "except this one", "kind": "virtual" },
        { "id": "app:com.apple.Music", "label": "Music", "kind": "app", "channels": 2, "active": true },
        { "id": "app:com.apple.WebKit", "label": "Web content", "kind": "app", "channels": 2, "group": "web" },
        { "id": "device:BuiltInSpeakerDevice", "label": "-> Mac speakers", "kind": "device", "channels": 2 }
      ],
      "columns": [
        { "id": "send:stereo", "label": "Stereo", "detail": ":9000", "kind": "sum", "channels": 2 },
        { "id": "send:5.1", "label": "5.1", "detail": ":9001", "kind": "sum", "channels": 6 }
      ],
      "points": [
        { "row": "app:com.apple.Music", "col": "send:stereo", "on": true, "gain_db": 0.0,
          "mode": "latch", "owner": "user:gba", "provenance": "ticked in the Mac app" },
        { "row": "app:com.apple.WebKit", "col": "send:stereo", "on": true, "gain_db": "-inf",
          "mode": "latch", "owner": "user:gba", "locked": true, "state": "refused:rule:x" }
      ],
      "edges": [ { "from": "return:to-mac", "to": "device:BuiltInSpeakerDevice", "tapped": false } ],
      "rules": { "exclusive_rows": ["all-apps"], "exclusive_in_column": ["device:*"] }
    });
    let m: Matrix = serde_json::from_value(doc.clone()).unwrap();
    assert_eq!(m.points[1].gain_db, Some(f64::NEG_INFINITY));
    assert_eq!(m.points[1].state, PointState::Refused("rule:x".into()));
    assert_eq!(m.rules, Rules { exclusive_rows: vec!["all-apps".into()], exclusive_in_column: vec!["device:*".into()], ..Rules::default() });
    assert_eq!(serde_json::to_value(&m).unwrap(), doc);
}

#[test]
fn the_messages_are_tagged_by_type() {
    let msg: ClientMsg = serde_json::from_str(r#"{"type": "set", "id": "7", "matrix": "m", "points": [{"row": "a", "col": "x", "on": true, "gain_db": -6}], "if_version": 3}"#).unwrap();
    let ClientMsg::Set(s) = &msg else { panic!() };
    assert_eq!((s.points[0].gain_db, s.if_version), (Some(-6.0), Some(3)));
    let sub: ClientMsg = serde_json::from_str(r#"{"type": "subscribe", "matrix": "m", "view": {"rows": [0, 64]}}"#).unwrap();
    assert!(matches!(sub, ClientMsg::Subscribe { view: Some(View { rows: Some([0, 64]), cols: None }), meters: false, .. }));

    let mut m = matrix(Scope::Pod, &["a"], &[("x", ColumnKind::Sum)]);
    let s = &Set { if_version: None, ..s.clone() };
    let out = m.apply(s, &pod(), Context::default());
    let reply = serde_json::to_value(NodeMsg::Reply(Reply::new("7", &out))).unwrap();
    assert_eq!(reply["type"], "reply");
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["version"], 1);
    assert_eq!(reply["points"][0]["owner"], "pod:thomas");
    let refused = Reply::new("8", &m.apply(s, &Actor::new("user:x", Scope::Endpoint), Context::default()));
    assert_eq!(serde_json::to_value(&refused).unwrap(), serde_json::json!({"id": "8", "ok": false, "refused": "level"}));
    let snap = serde_json::to_value(NodeMsg::Snapshot(Box::new(m))).unwrap();
    assert_eq!((snap["type"].as_str(), snap["matrix"].as_str()), (Some("snapshot"), Some("m")));
}

// ---- pods and the cluster

fn placed(m: &mut Matrix, function: &str, domain: &str, phase: Phase) {
    m.placement = Some(Placement { function: function.into(), domain: Some(domain.into()), phase, ..Placement::default() });
}

#[test]
fn a_pod_that_is_away_takes_only_the_facilitys_staged_changes() {
    let mut m = matrix(Scope::Pod, &["in1"], &[("bus", ColumnKind::Sum)]);
    placed(&mut m, "lab/caspar-audiomixer", "caspar", Phase::Moving);
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("in1", "bus")]), &pod(), Context::default())), "unavailable");
    let d = applied(m.apply(&set(vec![SetPoint::on("in1", "bus")]), &facility(), Context::default()));
    assert_eq!(d.points[0].state, PointState::Pending);

    // back on another host: the staged point turns ok, and the placement travels in the delta
    let mut copy = m.clone();
    let back = Placement { node: Some("r440".into()), ..m.placement.clone().unwrap() };
    let d = m.set_placement(Placement { phase: Phase::Running, ..back });
    assert_eq!(d.points[0].state, PointState::Ok);
    assert_eq!(m.points[0].state, PointState::Ok);
    copy.apply_delta(&d).unwrap();
    assert_eq!(copy.placement, m.placement);
    assert_eq!(copy.points, m.points);
    // the same placement again changes nothing
    assert!(m.set_placement(m.placement.clone().unwrap()).is_empty());

    m.set_placement(Placement { phase: Phase::Gone, ..m.placement.clone().unwrap() });
    assert_eq!(refused(m.apply(&set(vec![SetPoint::off("in1", "bus")]), &facility(), Context::default())), "gone");
}

#[test]
fn a_post_rx_map_stays_within_one_mxl_domain() {
    let mut m = matrix(Scope::Pod, &["local", "remote"], &[("pool.0", ColumnKind::Map), ("rx", ColumnKind::Select)]);
    placed(&mut m, "lab/caspar-audiomixer", "caspar", Phase::Running);
    m.rows[1].common.domain = Some("r440".into());
    applied(m.apply(&set(vec![SetPoint::on("local", "pool.0")]), &pod(), Context::default()));
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("remote", "pool.0")]), &pod(), Context::default())), "domain");
    // a select (an IS-05 receiver) may take a source of another domain: the network leg
    applied(m.apply(&set(vec![SetPoint::on("remote", "rx")]), &pod(), Context::default()));
}

#[test]
fn points_stay_within_the_pods_budget() {
    let mut m = matrix(Scope::Pod, &["a", "b", "c"], &[("bus", ColumnKind::Sum)]);
    m.rules.budget = Some(Budget { capacity: 10.0, sum: 4.0, row: 1.0, unit: Some("us/period".into()), ..Budget::default() });
    applied(m.apply(&set(vec![SetPoint::on("a", "bus"), SetPoint::on("b", "bus")]), &pod(), Context::default()));
    assert_eq!(m.load(), Some((10.0, 10.0)));
    assert_eq!(refused(m.apply(&set(vec![SetPoint::on("c", "bus")]), &facility(), Context::default())), "rule:budget");
    // the cluster gave the pod less: it can still be brought back under its budget
    m.rules.budget.as_mut().unwrap().capacity = 5.0;
    applied(m.apply(&set(vec![SetPoint::off("a", "bus")]), &pod(), Context::default()));
    assert_eq!(m.load(), Some((5.0, 5.0)));
}

#[test]
fn a_pods_matrix_is_qualified_by_its_media_function_not_its_pod_or_host() {
    let mut m = matrix(Scope::Pod, &[], &[]);
    assert_eq!(m.ns(), "node");
    m.placement = Some(Placement { function: "lab/caspar-audiomixer".into(), pod: Some("caspar-audiomixer-0".into()), node: Some("caspar".into()), ..Placement::default() });
    assert_eq!(m.ns(), "lab/caspar-audiomixer");
    let json = serde_json::to_value(&m).unwrap();
    assert_eq!(json["placement"], serde_json::json!({"function": "lab/caspar-audiomixer", "pod": "caspar-audiomixer-0", "node": "caspar"}));
}

#[test]
fn a_node_follows_its_engine_state_with_one_delta_per_change() {
    let mut published = matrix(Scope::Pod, &["a", "b"], &[("x", ColumnKind::Sum), ("y", ColumnKind::Select)]);
    let mut copy = published.clone();
    let mut now = published.clone();
    let p = |row: &str, col: &str| Point {
        row: row.into(), col: col.into(), on: true, gain_db: None, channels: None, mode: Mode::Latch,
        owner: "pod".into(), locked: false, provenance: String::new(), state: PointState::Ok,
    };
    assert_eq!(published.follow(&now), Follow::Same);
    // the engine patched a -> x, gained a row c, lost column y
    now.points.push(p("a", "x"));
    now.rows.push(row("c"));
    now.columns.retain(|c| c.id != "y");
    let Follow::Delta(d) = published.follow(&now) else { panic!() };
    assert_eq!((d.version, d.points.len(), d.rows.len(), d.removed_columns.clone()), (1, 1, 1, vec!["y".to_string()]));
    copy.apply_delta(&d).unwrap();
    assert_eq!(copy, published);
    // unpatched
    now.points.clear();
    let Follow::Delta(d) = published.follow(&now) else { panic!() };
    assert_eq!((d.version, d.removed.len()), (2, 1));
    copy.apply_delta(&d).unwrap();
    assert_eq!(copy, published);
    // the rules changed: no delta can carry that
    now.rules.exclude_self = true;
    assert_eq!(published.follow(&now), Follow::Snapshot);
    assert_eq!((published.version, published.rules.exclude_self), (3, true));
}

