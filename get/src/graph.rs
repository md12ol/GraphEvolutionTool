//! The undirected multigraph every genome expresses into and every objective
//! scores.

/// An undirected multigraph on a fixed node count. An edge carries a
/// multiplicity capped at `max_edge_multiplicity`; pass `1` for a simple graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    pub num_nodes: usize,
    pub max_edge_multiplicity: u32,
    /// Edge weights, zero meaning no edge. Kept symmetric: a write that sets
    /// `[u][v]` without `[v][u]` makes the graph directed, which nothing checks.
    adjacency: Vec<Vec<u32>>,
}

impl Graph {
    /// Create an empty graph with `num_nodes` nodes, no edges, and edge
    /// weights capped at `max_edge_multiplicity`.
    pub fn new(num_nodes: usize, max_edge_multiplicity: u32) -> Self {
        Self {
            num_nodes,
            max_edge_multiplicity,
            adjacency: vec![vec![0; num_nodes]; num_nodes],
        }
    }

    /// Return true if at least one edge exists between `u` and `v`.
    pub fn has_edge(&self, u: usize, v: usize) -> bool {
        self.weight(u, v) != 0
    }

    /// Return the edge multiplicity, or zero for invalid vertices.
    pub fn weight(&self, u: usize, v: usize) -> u32 {
        if u >= self.num_nodes || v >= self.num_nodes {
            return 0;
        }
        self.adjacency[u][v]
    }

    /// Set the multiplicity of an undirected edge directly.
    ///
    /// A zero weight clears the edge. Values above this graph's configured cap
    /// are clamped to it. Self-loops and invalid vertices are ignored.
    pub fn set_edge(&mut self, u: usize, v: usize, weight: u32) {
        if u >= self.num_nodes || v >= self.num_nodes || u == v {
            return;
        }

        let weight = weight.min(self.max_edge_multiplicity);
        self.adjacency[u][v] = weight;
        self.adjacency[v][u] = weight;
    }

    /// Add one parallel edge, saturating at the cap. Returns whether the
    /// multiplicity increased.
    pub fn add_edge(&mut self, u: usize, v: usize) -> bool {
        let current = self.weight(u, v);
        let next = current.saturating_add(1).min(self.max_edge_multiplicity);
        self.set_edge(u, v, next);
        self.weight(u, v) != current
    }

    /// Remove one parallel edge, if present.
    pub fn remove_edge(&mut self, u: usize, v: usize) {
        let current = self.weight(u, v);
        if current > 0 {
            self.set_edge(u, v, current - 1);
        }
    }

    /// Set every weighted edge in `edges`.
    pub fn set_edges(&mut self, edges: &[(usize, usize, u32)]) {
        for &(u, v, weight) in edges {
            self.set_edge(u, v, weight);
        }
    }

    /// Return each undirected edge once as `(u, v, weight)`, with `u < v`,
    /// sorted by `u` then `v`.
    pub fn get_edge_list(&self) -> Vec<(usize, usize, u32)> {
        let mut edges = Vec::new();
        for (u, row) in self.adjacency.iter().enumerate() {
            for (v, &weight) in row.iter().enumerate().skip(u + 1) {
                if weight != 0 {
                    edges.push((u, v, weight));
                }
            }
        }
        edges
    }

    /// Return the distinct nodes connected to `node`, ascending. Empty for an
    /// invalid node.
    pub fn neighbours(&self, node: usize) -> Vec<usize> {
        if node >= self.num_nodes {
            return Vec::new();
        }
        let mut found = Vec::new();
        for (neighbour, &weight) in self.adjacency[node].iter().enumerate() {
            if weight > 0 {
                found.push(neighbour);
            }
        }
        found
    }

    /// Return the number of distinct nodes connected to `node`.
    pub fn neighbour_count(&self, node: usize) -> usize {
        if node >= self.num_nodes {
            return 0;
        }
        self.adjacency[node]
            .iter()
            .filter(|&&weight| weight > 0)
            .count()
    }

    /// Return the neighbour at `index`, wrapping modulo the total weight of
    /// `node`'s edges.
    ///
    /// Ascending, each neighbour takes as many positions as its edge has
    /// copies, so a uniform index picks in proportion to edge weight: weights 3
    /// and 1 are picked 75% and 25% of the time. `None` for a node with no
    /// neighbours.
    pub(crate) fn get_neighbour_at_index(&self, node: usize, index: usize) -> Option<usize> {
        if node >= self.num_nodes {
            return None;
        }
        let mut total: u64 = 0;
        for &weight in &self.adjacency[node] {
            total += u64::from(weight);
        }
        if total == 0 {
            return None;
        }

        let mut copies_left = index as u64 % total;
        for (neighbour, &weight) in self.adjacency[node].iter().enumerate() {
            let weight = u64::from(weight);
            if copies_left < weight {
                return Some(neighbour);
            }
            copies_left -= weight;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::Graph;

    #[test]
    fn add_and_remove_change_one_copy() {
        let mut graph = Graph::new(3, 5);

        graph.add_edge(0, 1);
        graph.add_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 2);
        assert_eq!(graph.weight(1, 0), 2);

        graph.remove_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 1);

        graph.remove_edge(0, 1);
        graph.remove_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 0);
    }

    #[test]
    fn add_edge_reports_whether_the_multiplicity_changed() {
        let mut graph = Graph::new(3, 2);

        assert!(graph.add_edge(0, 1));
        assert!(graph.add_edge(0, 1));
        // At the cap the call is a no-op, and the caller is told so: the
        // toggle operation branches on this to fall back to removing an edge.
        assert!(!graph.add_edge(0, 1));
        assert_eq!(graph.weight(0, 1), 2);

        // A pair set_edge ignores cannot have changed anything either.
        assert!(!graph.add_edge(0, 0));
        assert!(!graph.add_edge(0, 7));
    }

    #[test]
    fn multiplicity_is_capped_at_five() {
        let mut graph = Graph::new(2, 5);

        graph.set_edge(0, 1, 12);

        assert_eq!(graph.weight(0, 1), 5);
        assert_eq!(graph.weight(1, 0), 5);

        graph.add_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 5);

        graph.remove_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 4);
        graph.add_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 5);
    }

    #[test]
    fn unweighted_graph_keeps_multiplicity_in_zero_or_one() {
        let mut graph = Graph::new(2, 1);

        graph.set_edge(0, 1, 5);
        assert_eq!(graph.weight(0, 1), 1);
        assert_eq!(graph.max_edge_multiplicity, 1);

        graph.add_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 1);

        graph.remove_edge(0, 1);
        assert_eq!(graph.weight(0, 1), 0);

        // A third cap, neither the multigraph test's 5 nor this test's 1, so
        // the clamp is pinned away from both boundaries.
        let mut capped_at_three = Graph::new(2, 3);
        capped_at_three.set_edge(0, 1, 5);
        assert_eq!(capped_at_three.max_edge_multiplicity, 3);
        assert_eq!(capped_at_three.weight(0, 1), 3);
    }

    #[test]
    fn set_edge_ignores_self_loops_and_out_of_range_vertices() {
        let mut graph = Graph::new(3, 5);

        // A hand-built or read-back edge-edit gene can name any vertex, and
        // expression never validates one before use, so each of these has to be a
        // silent no-op rather than a panic or a stored edge.
        graph.set_edge(1, 1, 4);
        graph.set_edge(0, 3, 4);
        graph.set_edge(9, 0, 4);

        assert_eq!(graph.get_edge_list(), vec![]);
        assert_eq!(graph.weight(1, 1), 0);
        assert_eq!(graph.neighbour_count(1), 0);
        // weight() answers for an out-of-range pair too, rather than indexing.
        assert_eq!(graph.weight(0, 3), 0);
        assert_eq!(graph.weight(9, 0), 0);
    }

    #[test]
    fn has_edge_is_true_exactly_when_the_multiplicity_is_nonzero() {
        let mut graph = Graph::new(3, 5);
        graph.set_edge(0, 1, 3);

        assert!(graph.has_edge(0, 1));
        assert!(graph.has_edge(1, 0));
        assert!(!graph.has_edge(0, 2));
        // The rewire operations ask about pairs they have not validated.
        assert!(!graph.has_edge(0, 0));
        assert!(!graph.has_edge(0, 9));

        // Still an edge with copies left, gone only once the weight reaches 0.
        graph.remove_edge(0, 1);
        assert!(graph.has_edge(0, 1));
        graph.set_edge(0, 1, 0);
        assert!(!graph.has_edge(0, 1));
    }

    #[test]
    fn the_count_is_of_distinct_neighbours_and_the_pick_is_by_edge_weight() {
        // Edge weights to nodes 1 to 3, and the neighbour at each index from 0
        // on, the last one wrapping.
        for (weights, picks) in [
            ([3, 0, 1], vec![1, 1, 1, 3, 1]),
            ([1, 0, 3], vec![1, 3, 3, 3, 1]),
            // Simple edges: an index names the neighbours one by one.
            ([1, 1, 1], vec![1, 2, 3, 1]),
        ] {
            let mut graph = Graph::new(4, 5);
            let mut distinct = 0;
            for (neighbour, weight) in (1..).zip(weights) {
                graph.set_edge(0, neighbour, weight);
                if weight > 0 {
                    distinct += 1;
                }
            }

            assert_eq!(graph.neighbour_count(0), distinct, "{weights:?}");
            for (index, neighbour) in picks.into_iter().enumerate() {
                assert_eq!(
                    graph.get_neighbour_at_index(0, index),
                    Some(neighbour),
                    "index {index} over weights {weights:?}"
                );
            }
        }

        // Their total passes `u32::MAX`, so a 32-bit sum would wrap to 1.
        let mut heavy = Graph::new(3, u32::MAX);
        heavy.set_edge(0, 1, u32::MAX);
        heavy.set_edge(0, 2, 2);
        assert_eq!(heavy.get_neighbour_at_index(0, 1), Some(1));
        assert_eq!(
            heavy.get_neighbour_at_index(0, u32::MAX as usize),
            Some(2),
            "the first copy past node 1's"
        );
    }

    #[test]
    fn get_neighbour_at_index_is_none_only_for_isolated_or_invalid_nodes() {
        let mut graph = Graph::new(3, 5);
        graph.set_edge(0, 1, 2);

        assert_eq!(graph.get_neighbour_at_index(2, 0), None);
        assert_eq!(graph.get_neighbour_at_index(7, 0), None);

        // A node with any neighbour at all answers for every index, however
        // large, which is what lets a gene's full-range 32-bit neighbour index
        // name a real neighbour.
        assert_eq!(graph.get_neighbour_at_index(0, 0), Some(1));
        assert_eq!(graph.get_neighbour_at_index(0, usize::MAX), Some(1));
    }

    #[test]
    fn set_edges_sets_multiplicity_and_preserves_symmetry() {
        let mut graph = Graph::new(4, 5);
        graph.set_edges(&[(1, 2, 2), (0, 3, 4)]);

        // Row-major, so (0, 3) comes first: it is ordered by its lower
        // endpoint, not by insertion order and not by its higher endpoint.
        assert_eq!(graph.get_edge_list(), vec![(0, 3, 4), (1, 2, 2)]);
        assert_eq!(graph.weight(3, 0), 4);
        assert_eq!(graph.weight(2, 1), 2);
    }
}
