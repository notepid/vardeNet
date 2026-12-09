//! One net as a map: which nodes hear each other, and which node each program's
//! call sign sits behind.

use crate::host::{norm, valid_call};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Debug, Default)]
pub struct Topology {
    /// Node call signs, in order of first appearance.
    nodes: Vec<String>,
    /// `adj[i]`: the nodes that node `i` hears, in order of first appearance.
    adj: Vec<Vec<usize>>,
    /// Program call sign to node call sign.
    stations: BTreeMap<String, String>,
}

impl Topology {
    /// `links`: chains such as `"LA1AAA-7 - LA2T-7 - LA3DDD-7"`; neighbours in a
    /// chain hear each other. `stations`: program call sign to its node.
    pub fn new(links: &[String], stations: &BTreeMap<String, String>) -> Result<Self, String> {
        let mut t = Topology::default();
        for chain in links {
            let words: Vec<&str> = chain.split_whitespace().collect();
            if words.len() < 3 || words.len().is_multiple_of(2) || words.iter().skip(1).step_by(2).any(|w| *w != "-") {
                return Err(format!("link {chain:?}: write call signs with \" - \" between them, at least two"));
            }
            let mut previous = None;
            for call in words.iter().step_by(2) {
                if !valid_call(call) {
                    return Err(format!("link {chain:?}: {call:?} is not a valid call sign"));
                }
                let i = t.index_or_add(&norm(call));
                if let Some(p) = previous {
                    if p == i {
                        return Err(format!("link {chain:?}: {call} is linked to itself"));
                    }
                    t.join(p, i);
                }
                previous = Some(i);
            }
        }
        for (station, node) in stations {
            let (station, node) = (norm(station), norm(node));
            if !valid_call(&station) {
                return Err(format!("station {station:?} is not a valid call sign"));
            }
            if t.index(&node).is_none() {
                return Err(format!("station {station}: its node {node} is not in any link"));
            }
            if t.index(&station).is_some() {
                return Err(format!("{station} is both a node and a station; give the node its own SSID"));
            }
            t.stations.insert(station, node);
        }
        Ok(t)
    }

    fn index(&self, node: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n == node)
    }

    fn index_or_add(&mut self, node: &str) -> usize {
        self.index(node).unwrap_or_else(|| {
            self.nodes.push(node.to_string());
            self.adj.push(Vec::new());
            self.nodes.len() - 1
        })
    }

    fn join(&mut self, a: usize, b: usize) {
        if !self.adj[a].contains(&b) {
            self.adj[a].push(b);
            self.adj[b].push(a);
        }
    }

    pub fn nodes(&self) -> &[String] {
        &self.nodes
    }

    pub fn has_node(&self, node: &str) -> bool {
        self.index(node).is_some()
    }

    pub fn neighbours(&self, node: &str) -> Vec<&str> {
        self.index(node).map_or_else(Vec::new, |i| self.adj[i].iter().map(|&j| self.nodes[j].as_str()).collect())
    }

    pub fn stations(&self) -> impl Iterator<Item = (&str, &str)> {
        self.stations.iter().map(|(s, n)| (s.as_str(), n.as_str()))
    }

    /// The node a program's call sign sits behind.
    pub fn station_node(&self, station: &str) -> Option<&str> {
        self.stations.get(station).map(String::as_str)
    }

    /// The neighbour of `from` that starts the shortest path to `to` without
    /// passing `from` or any node in `avoid`. Equal paths: the neighbour named
    /// first in the links wins.
    pub fn next_hop(&self, from: &str, to: &str, avoid: &[String]) -> Option<&str> {
        self.next_hop_where(from, to, avoid, |_| true)
    }

    /// As [`Self::next_hop`], among the neighbours of `from` that `usable`
    /// accepts. A neighbour it turns down is still a node other paths may
    /// pass, and may be `to` itself.
    pub fn next_hop_where(
        &self,
        from: &str,
        to: &str,
        avoid: &[String],
        usable: impl Fn(&str) -> bool,
    ) -> Option<&str> {
        let (from, to) = (self.index(from)?, self.index(to)?);
        let closed = |i: usize| i == from || avoid.contains(&self.nodes[i]);
        if from == to || closed(to) {
            return None;
        }
        // Distance to `to` from every node that may be used.
        let mut dist = vec![usize::MAX; self.nodes.len()];
        dist[to] = 0;
        let mut queue = VecDeque::from([to]);
        while let Some(i) = queue.pop_front() {
            for &j in &self.adj[i] {
                if dist[j] == usize::MAX && !closed(j) {
                    dist[j] = dist[i] + 1;
                    queue.push_back(j);
                }
            }
        }
        // `min_by_key` returns the first of equal elements.
        let open = |j: &usize| dist[*j] != usize::MAX && usable(&self.nodes[*j]);
        let best = self.adj[from].iter().copied().filter(open).min_by_key(|&j| dist[j])?;
        Some(&self.nodes[best])
    }

    /// The whole path the nodes would choose, `from` and `to` included.
    pub fn path(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let mut path = vec![from.to_string()];
        self.index(from)?;
        while path.last().map(String::as_str) != Some(to) {
            let here = path.last().unwrap().clone();
            let next = self.next_hop(&here, to, &path)?.to_string();
            path.push(next);
        }
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topo(links: &[&str], stations: &[(&str, &str)]) -> Topology {
        let links: Vec<String> = links.iter().map(|s| s.to_string()).collect();
        let stations = stations.iter().map(|(s, n)| (s.to_string(), n.to_string())).collect();
        Topology::new(&links, &stations).unwrap()
    }

    fn err(links: &[&str], stations: &[(&str, &str)]) -> String {
        let links: Vec<String> = links.iter().map(|s| s.to_string()).collect();
        let stations = stations.iter().map(|(s, n)| (s.to_string(), n.to_string())).collect();
        Topology::new(&links, &stations).unwrap_err()
    }

    #[test]
    fn chain() {
        let t = topo(&["LA1AAA-7 - LA2T-7 - LA3DDD-7", "LA2T-7 - LA5XYZ-7"], &[("LA2T-10", "LA3DDD-7")]);
        assert_eq!(t.nodes(), ["LA1AAA-7", "LA2T-7", "LA3DDD-7", "LA5XYZ-7"]);
        assert_eq!(t.neighbours("LA2T-7"), ["LA1AAA-7", "LA3DDD-7", "LA5XYZ-7"]);
        assert_eq!(t.station_node("LA2T-10"), Some("LA3DDD-7"));
        assert_eq!(t.station_node("LA9ZZZ"), None);
        assert_eq!(t.next_hop("LA1AAA-7", "LA3DDD-7", &[]), Some("LA2T-7"));
        assert_eq!(t.next_hop("LA2T-7", "LA3DDD-7", &[]), Some("LA3DDD-7"));
        assert_eq!(t.next_hop("LA3DDD-7", "LA3DDD-7", &[]), None);
        assert_eq!(t.next_hop("LA1AAA-7", "LA9ZZZ-7", &[]), None);
        assert_eq!(t.path("LA5XYZ-7", "LA1AAA-7").unwrap(), ["LA5XYZ-7", "LA2T-7", "LA1AAA-7"]);
    }

    #[test]
    fn lower_case_and_spacing() {
        let t = topo(&["  la1aaa-7   -  la2t-7 "], &[("la1aaa", "la1aaa-7")]);
        assert_eq!(t.nodes(), ["LA1AAA-7", "LA2T-7"]);
        assert_eq!(t.station_node("LA1AAA"), Some("LA1AAA-7"));
    }

    #[test]
    fn shortest_path_and_ties() {
        // A - B - D and A - C - D are equally long; B is named first.
        // A - E - F - D is longer.
        let t = topo(&["A1A - B1B - D1D", "A1A - C1C - D1D", "A1A - E1E - F1F - D1D"], &[]);
        assert_eq!(t.next_hop("A1A", "D1D", &[]), Some("B1B"));
        assert_eq!(t.next_hop("A1A", "D1D", &["B1B".into()]), Some("C1C"));
        assert_eq!(t.next_hop("A1A", "D1D", &["B1B".into(), "C1C".into()]), Some("E1E"));
        assert_eq!(t.next_hop("A1A", "D1D", &["B1B".into(), "C1C".into(), "F1F".into()]), None);
        assert_eq!(t.next_hop("A1A", "D1D", &["D1D".into()]), None);
    }

    #[test]
    fn a_first_hop_that_cannot_be_used_is_still_a_node() {
        // A hears B and C, and they hear each other.
        let t = topo(&["A1A - B1B", "A1A - C1C - B1B"], &[]);
        assert_eq!(t.next_hop("A1A", "B1B", &[]), Some("B1B"));
        // Not straight to B: through C, to B all the same.
        assert_eq!(t.next_hop_where("A1A", "B1B", &[], |n| n != "B1B"), Some("C1C"));
        assert_eq!(t.next_hop("A1A", "B1B", &["B1B".into()]), None);
        assert_eq!(t.next_hop_where("A1A", "B1B", &[], |_| false), None);
    }

    #[test]
    fn a_path_never_comes_back_through_the_caller() {
        // From B the only way to D that does not pass A is through C.
        let t = topo(&["A1A - B1B - C1C - D1D", "A1A - D1D"], &[]);
        assert_eq!(t.next_hop("A1A", "D1D", &[]), Some("D1D"));
        assert_eq!(t.next_hop("B1B", "D1D", &["A1A".into()]), Some("C1C"));
        // B's shortest path to D is through A; without `avoid` it takes it.
        assert_eq!(t.next_hop("B1B", "D1D", &[]), Some("A1A"));
    }

    #[test]
    fn errors() {
        assert!(err(&["LA1AAA-7"], &[]).contains("at least two"));
        assert!(err(&["LA1AAA-7 LA2T-7"], &[]).contains("\" - \""));
        assert!(err(&["LA1AAA-7 - LA2T-7 -"], &[]).contains("\" - \""));
        assert!(err(&["LA1AAA-7 - LA2T_7"], &[]).contains("not a valid call sign"));
        assert!(err(&["LA1AAA-7 - LA1AAA-7"], &[]).contains("linked to itself"));
        assert!(err(&["LA1AAA-7 - LA2T-7"], &[("LA2T-10", "LA3DDD-7")]).contains("not in any link"));
        assert!(err(&["LA1AAA-7 - LA2T-7"], &[("LA2T-7", "LA1AAA-7")]).contains("both a node and a station"));
        assert!(err(&["LA1AAA-7 - LA2T-7"], &[("X", "LA1AAA-7")]).contains("not a valid call sign"));
    }
}
