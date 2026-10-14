// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The matrices seen from the cluster (`docs/xy-model.md`, "Pods and the cluster"). The cluster
//! decides where pods run and what CPU they get; the matrices say which pods exchange audio and
//! which crosspoints depend on sharing an MXL domain. Two questions for the operator and the
//! router, both pure:
//!
//! - [`affinity`]: which media functions exchange how much audio (co-locating them keeps their
//!   crosspoints in shared memory instead of on the network);
//! - [`move_impact`]: what a repod to another domain breaks (post-RX maps whose source stays
//!   behind) and what it joins (maps that become local).

use std::collections::BTreeMap;

use crate::model::{ColumnKind, Matrix, PointRef};

/// Two media functions and the audio between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Affinity {
    /// The two functions, in name order.
    pub a: String,
    pub b: String,
    /// Points that are on between them.
    pub points: usize,
    /// Channels those points carry (a map point's pairs, else the row's channels, else 1).
    pub channels: u32,
}

/// Which functions exchange audio, most channels first. A point counts when its row's producing
/// function (`function` on the row) is not the matrix's own function.
pub fn affinity(matrices: &[Matrix]) -> Vec<Affinity> {
    let mut pairs: BTreeMap<(String, String), (usize, u32)> = BTreeMap::new();
    for m in matrices {
        let Some(consumer) = m.placement.as_ref().map(|p| p.function.as_str()) else { continue };
        for p in m.points.iter().filter(|p| p.on) {
            let Some(row) = m.row(&p.row) else { continue };
            let Some(producer) = row.common.function.as_deref() else { continue };
            if producer == consumer {
                continue;
            }
            let channels = p.channels.as_ref().map_or(row.common.channels.unwrap_or(1), |v| v.len().max(1) as u32);
            let key = if producer < consumer { (producer.to_string(), consumer.to_string()) } else { (consumer.to_string(), producer.to_string()) };
            let e = pairs.entry(key).or_default();
            e.0 += 1;
            e.1 += channels;
        }
    }
    let mut out: Vec<Affinity> = pairs.into_iter().map(|((a, b), (points, channels))| Affinity { a, b, points, channels }).collect();
    out.sort_by(|x, y| y.channels.cmp(&x.channels).then(y.points.cmp(&x.points)));
    out
}

/// What moving one function to another MXL domain does to the post-RX maps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MoveImpact {
    /// Maps that are local now and would cross domains: they need a network leg (2110, a bridge)
    /// or they stop. `(matrix, point)`.
    pub breaks: Vec<(String, PointRef)>,
    /// Maps that cross domains now and would become local.
    pub joins: Vec<(String, PointRef)>,
}

impl MoveImpact {
    /// Nothing breaks: the move keeps every map.
    pub fn is_safe(&self) -> bool {
        self.breaks.is_empty()
    }
}

/// The impact of moving `function` to `to_domain`, over every matrix the caller knows (the
/// router's view). A side's domain is its row's or column's own `domain`, else that of the
/// function that produces it (from the matrices' placements), else its matrix's.
pub fn move_impact(matrices: &[Matrix], function: &str, to_domain: &str) -> MoveImpact {
    let domains: BTreeMap<&str, &str> = matrices
        .iter()
        .filter_map(|m| m.placement.as_ref())
        .filter_map(|p| p.domain.as_deref().map(|d| (p.function.as_str(), d)))
        .collect();
    let mut impact = MoveImpact::default();
    for m in matrices {
        let own = m.placement.as_ref().map(|p| p.function.as_str());
        let home = m.placement.as_ref().and_then(|p| p.domain.as_deref());
        for p in m.points.iter().filter(|p| p.on) {
            let (Some(row), Some(col)) = (m.row(&p.row), m.column(&p.col)) else { continue };
            if col.kind != ColumnKind::Map {
                continue;
            }
            let producer = row.common.function.as_deref().or(own);
            let consumer = col.common.function.as_deref().or(own);
            let side = |explicit: Option<&str>, f: Option<&str>| -> Option<String> {
                explicit.or_else(|| f.and_then(|f| domains.get(f).copied())).or(home).map(str::to_string)
            };
            // an explicit domain on a row or column is where that signal is; it moves only when it
            // belongs to the moving function
            let (src, dst) = (side(row.common.domain.as_deref(), producer), side(col.common.domain.as_deref(), consumer));
            let (Some(src), Some(dst)) = (src, dst) else { continue };
            let after = |d: &str, f: Option<&str>| if f == Some(function) { to_domain.to_string() } else { d.to_string() };
            let (src2, dst2) = (after(&src, producer), after(&dst, consumer));
            let at = (m.matrix.clone(), p.at());
            match (src == dst, src2 == dst2) {
                (true, false) => impact.breaks.push(at),
                (false, true) => impact.joins.push(at),
                _ => {}
            }
        }
    }
    impact
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column, Common, Phase, Placement, Point, Row, Scope};

    fn pod_matrix(id: &str, function: &str, domain: &str) -> Matrix {
        let mut m = Matrix::new(id, Scope::Pod, function);
        m.placement = Some(Placement { function: function.into(), domain: Some(domain.into()), phase: Phase::Running, ..Placement::default() });
        m
    }

    fn row_from(m: &mut Matrix, id: &str, producer: &str, channels: u32) {
        m.rows.push(Row { id: id.into(), label: id.into(), common: Common { function: Some(producer.into()), channels: Some(channels), ..Common::default() }, ..Row::default() });
    }

    fn column(m: &mut Matrix, id: &str, kind: ColumnKind) {
        m.columns.push(Column { id: id.into(), label: id.into(), detail: None, kind, resource: None, common: Common::default() });
    }

    fn on(m: &mut Matrix, row: &str, col: &str) {
        m.points.push(Point { row: row.into(), col: col.into(), on: true, gain_db: None, channels: None, mode: Default::default(), owner: "pod:x".into(), locked: false, provenance: String::new(), state: Default::default() });
    }

    /// caspar: the audiomixer reads the SRT codec (stereo, post-RX) and the bridge (8 channels,
    /// through a receiver); the codec's out link reads the mixer.
    fn caspar() -> Vec<Matrix> {
        let mut mixer = pod_matrix("mixer/input-grid", "lab/audiomixer", "caspar");
        row_from(&mut mixer, "codec:mac-music", "lab/srt-codec", 2);
        row_from(&mut mixer, "bridge:slot1", "lab/bridge", 8);
        column(&mut mixer, "pool.0", ColumnKind::Map);
        column(&mut mixer, "rx1", ColumnKind::Select);
        on(&mut mixer, "codec:mac-music", "pool.0");
        on(&mut mixer, "bridge:slot1", "rx1");
        let mut codec = pod_matrix("codec/out", "lab/srt-codec", "caspar");
        row_from(&mut codec, "mixer:master", "lab/audiomixer", 2);
        column(&mut codec, "to-mac", ColumnKind::Map);
        on(&mut codec, "mixer:master", "to-mac");
        vec![mixer, codec]
    }

    #[test]
    fn affinity_ranks_the_functions_by_the_audio_between_them() {
        let a = affinity(&caspar());
        assert_eq!(a[0], Affinity { a: "lab/audiomixer".into(), b: "lab/bridge".into(), points: 1, channels: 8 });
        // the mixer and the codec feed each other: both directions add up
        assert_eq!(a[1], Affinity { a: "lab/audiomixer".into(), b: "lab/srt-codec".into(), points: 2, channels: 4 });
    }

    #[test]
    fn moving_a_function_breaks_the_post_rx_maps_whose_other_side_stays_behind() {
        let ms = caspar();
        let i = move_impact(&ms, "lab/audiomixer", "r440");
        assert!(!i.is_safe());
        // the mixer's own map of the codec, and the codec's map of the mixer; the select (a
        // network-capable receiver) is not a map
        assert_eq!(i.breaks, [("mixer/input-grid".to_string(), PointRef { row: "codec:mac-music".into(), col: "pool.0".into() }), ("codec/out".to_string(), PointRef { row: "mixer:master".into(), col: "to-mac".into() })]);
        // moving within the same domain breaks nothing
        assert!(move_impact(&ms, "lab/audiomixer", "caspar").is_safe());
        // a function nobody maps from
        assert!(move_impact(&ms, "lab/bridge", "r440").is_safe());
    }

    #[test]
    fn moving_next_to_a_remote_source_joins_its_map() {
        let mut mixer = pod_matrix("mixer/input-grid", "lab/audiomixer", "caspar");
        row_from(&mut mixer, "rig:music", "rig/music", 2);
        mixer.rows[0].common.domain = Some("testrig".into());
        column(&mut mixer, "pool.0", ColumnKind::Map);
        on(&mut mixer, "rig:music", "pool.0");
        let i = move_impact(&[mixer], "lab/audiomixer", "testrig");
        assert!(i.is_safe());
        assert_eq!(i.joins.len(), 1);
    }
}
