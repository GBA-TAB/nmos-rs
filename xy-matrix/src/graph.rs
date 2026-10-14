// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The audio graph and its cycles (`docs/xy-model.md`, "Loops and mix-minus"). Its edges are the
//! router's connections, each pod's points and each node's internal `edges`. A loop is a cycle.
//!
//! A node's matrix adds its own part ([`Graph::add_matrix`]); whoever sees more of the facility
//! (the router) joins the parts with [`Graph::link`] (a facility receiver to the pod row it
//! feeds, a pod column to the facility sender it becomes).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::model::Matrix;

#[derive(Debug, Clone, Default)]
pub struct Graph {
    next: BTreeMap<String, BTreeSet<String>>,
}

impl Graph {
    pub fn new() -> Graph {
        Graph::default()
    }

    pub fn link(&mut self, from: &str, to: &str) {
        self.next.entry(from.to_string()).or_default().insert(to.to_string());
    }

    pub fn unlink(&mut self, from: &str, to: &str) {
        if let Some(n) = self.next.get_mut(from) {
            n.remove(to);
        }
    }

    pub fn has(&self, from: &str, to: &str) -> bool {
        self.next.get(from).is_some_and(|n| n.contains(to))
    }

    /// A matrix's part: each point that is on (row -> column) and each internal edge it takes
    /// (`tapped: false` is a path that is not taken). `ns` qualifies the ids (`<ns>/<id>`) when
    /// several matrices share one graph.
    pub fn add_matrix(&mut self, m: &Matrix, ns: Option<&str>) {
        let q = |id: &str| qualify(ns, id);
        for p in m.points.iter().filter(|p| p.on) {
            self.link(&q(&p.row), &q(&p.col));
        }
        for e in m.edges.iter().flatten().filter(|e| e.tapped) {
            self.link(&q(&e.from), &q(&e.to));
        }
    }

    /// The path a new edge `from -> to` would close, starting and ending at `from`
    /// (`[from, to, ..., from]`); `None` when it closes none. The shortest such path.
    pub fn cycle_with(&self, from: &str, to: &str) -> Option<Vec<String>> {
        if from == to {
            return Some(vec![from.to_string(), to.to_string()]);
        }
        let mut back: BTreeMap<&str, &str> = BTreeMap::new();
        let mut queue = VecDeque::from([to]);
        while let Some(n) = queue.pop_front() {
            for m in self.next.get(n).into_iter().flatten() {
                if m == from {
                    // n back to `to`, then turned around: [from, to, ..., n, from]
                    let mut chain = vec![n];
                    while let Some(prev) = back.get(chain[chain.len() - 1]) {
                        chain.push(prev);
                    }
                    let mut path = vec![from.to_string()];
                    path.extend(chain.iter().rev().map(|s| s.to_string()));
                    path.push(from.to_string());
                    return Some(path);
                }
                if m != to && !back.contains_key(m.as_str()) {
                    back.insert(m.as_str(), n);
                    queue.push_back(m.as_str());
                }
            }
        }
        None
    }
}

pub fn qualify(ns: Option<&str>, id: &str) -> String {
    match ns {
        Some(ns) => format!("{ns}/{id}"),
        None => id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_edge_that_closes_a_cycle_gives_its_path() {
        let mut g = Graph::new();
        g.link("b", "c");
        g.link("c", "d");
        g.link("d", "a");
        assert_eq!(g.cycle_with("a", "b").unwrap(), ["a", "b", "c", "d", "a"]);
        assert_eq!(g.cycle_with("a", "x"), None);
        assert_eq!(g.cycle_with("d", "c").unwrap(), ["d", "c", "d"]);
        assert_eq!(g.cycle_with("a", "a").unwrap(), ["a", "a"]);
    }

    #[test]
    fn the_shortest_cycle_is_named() {
        let mut g = Graph::new();
        g.link("b", "c");
        g.link("c", "d");
        g.link("d", "a");
        g.link("b", "a");
        assert_eq!(g.cycle_with("a", "b").unwrap(), ["a", "b", "a"]);
    }
}
