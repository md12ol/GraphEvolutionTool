//! What each edge-edit operation does to the graph.

use super::EdgeEditGene;
use crate::graph::Graph;

/// A two-hop walk's middle vertex needs a neighbour besides the start, or the
/// walk can only lead back.
const MIN_WALK_MIDDLE_NEIGHBOURS: usize = 2;

/// Swap leaves vertices with fewer neighbours alone. Not required by the
/// rewire, which keeps every degree: the value is kept because the runs this
/// representation was published with used it.
const MIN_SWAP_NEIGHBOURS: usize = 3;

/// The edit an edge-edit gene makes. `Null` makes none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeEditOperation {
    Toggle,
    Hop,
    Add,
    Delete,
    Swap,
    LocalToggle,
    LocalAdd,
    LocalDelete,
    Null,
}

impl EdgeEditOperation {
    /// The name a printed gene carries, and the one its parser reads back.
    pub fn name(self) -> &'static str {
        match self {
            Self::Toggle => "Toggle",
            Self::Hop => "Hop",
            Self::Add => "Add",
            Self::Delete => "Delete",
            Self::Swap => "Swap",
            Self::LocalToggle => "LocalToggle",
            Self::LocalAdd => "LocalAdd",
            Self::LocalDelete => "LocalDelete",
            Self::Null => "Null",
        }
    }
}

impl EdgeEditGene {
    /// Make this gene's edit to `graph`, or nothing when its preconditions fail.
    pub(super) fn apply(&self, graph: &mut Graph) {
        let i = self.i as usize;
        let j = self.j as usize;
        match self.op {
            EdgeEditOperation::Toggle => toggle(graph, self.a, self.b, self.increase),
            EdgeEditOperation::Hop => hop(graph, self.a, i, j),
            // Fill-or-clear is read here and never in `add` or `delete`, which
            // Local add and Local delete share and which change one copy.
            EdgeEditOperation::Add if self.fill_or_clear => fill(graph, self.a, self.b),
            EdgeEditOperation::Add => add(graph, self.a, self.b),
            EdgeEditOperation::Delete if self.fill_or_clear => clear(graph, self.a, self.b),
            EdgeEditOperation::Delete => delete(graph, self.a, self.b),
            EdgeEditOperation::Swap => swap(graph, self.a, self.b, i, j),
            EdgeEditOperation::LocalToggle => local_toggle(graph, self.a, i, j, self.increase),
            EdgeEditOperation::LocalAdd => local_add(graph, self.a, i, j),
            EdgeEditOperation::LocalDelete => local_delete(graph, self.a, i, j),
            EdgeEditOperation::Null => {}
        }
    }
}

fn valid_pair(graph: &Graph, u: usize, v: usize) -> bool {
    u < graph.num_nodes && v < graph.num_nodes && u != v
}

fn toggle(graph: &mut Graph, u: usize, v: usize, increase: bool) {
    if !valid_pair(graph, u, v) {
        return;
    }

    match graph.weight(u, v) {
        0 => _ = graph.add_edge(u, v),
        weight if weight == graph.max_edge_multiplicity => graph.remove_edge(u, v),
        _ if increase => _ = graph.add_edge(u, v),
        _ => graph.remove_edge(u, v),
    }
}

fn add(graph: &mut Graph, u: usize, v: usize) {
    if valid_pair(graph, u, v) {
        graph.add_edge(u, v);
    }
}

fn delete(graph: &mut Graph, u: usize, v: usize) {
    if valid_pair(graph, u, v) {
        graph.remove_edge(u, v);
    }
}

fn fill(graph: &mut Graph, u: usize, v: usize) {
    if valid_pair(graph, u, v) {
        graph.set_edge(u, v, graph.max_edge_multiplicity);
    }
}

fn clear(graph: &mut Graph, u: usize, v: usize) {
    if valid_pair(graph, u, v) {
        graph.set_edge(u, v, 0);
    }
}

fn two_hop_endpoint(
    graph: &Graph,
    start: usize,
    first_neighbour_index: usize,
    second_neighbour_index: usize,
) -> Option<(usize, usize)> {
    let first_neighbour = graph.get_neighbour_at_index(start, first_neighbour_index)?;
    if graph.neighbour_count(first_neighbour) < MIN_WALK_MIDDLE_NEIGHBOURS {
        return None;
    }
    let endpoint = graph.get_neighbour_at_index(first_neighbour, second_neighbour_index)?;
    if endpoint == start {
        return None;
    }
    Some((first_neighbour, endpoint))
}

fn local_toggle(
    graph: &mut Graph,
    start: usize,
    first_neighbour_index: usize,
    second_neighbour_index: usize,
    increase: bool,
) {
    let Some((_, endpoint)) =
        two_hop_endpoint(graph, start, first_neighbour_index, second_neighbour_index)
    else {
        return;
    };
    toggle(graph, start, endpoint, increase);
}

fn local_add(
    graph: &mut Graph,
    start: usize,
    first_neighbour_index: usize,
    second_neighbour_index: usize,
) {
    let Some((_, endpoint)) =
        two_hop_endpoint(graph, start, first_neighbour_index, second_neighbour_index)
    else {
        return;
    };
    add(graph, start, endpoint);
}

fn local_delete(
    graph: &mut Graph,
    start: usize,
    first_neighbour_index: usize,
    second_neighbour_index: usize,
) {
    let Some((_, endpoint)) =
        two_hop_endpoint(graph, start, first_neighbour_index, second_neighbour_index)
    else {
        return;
    };
    delete(graph, start, endpoint);
}

fn hop(
    graph: &mut Graph,
    start: usize,
    first_neighbour_index: usize,
    second_neighbour_index: usize,
) {
    let Some((first_neighbour, endpoint)) =
        two_hop_endpoint(graph, start, first_neighbour_index, second_neighbour_index)
    else {
        return;
    };

    // `add_edge` fails at the multiplicity cap; removing the old edge
    // anyway would lose an edge copy.
    if !graph.add_edge(start, endpoint) {
        return;
    }
    graph.remove_edge(start, first_neighbour);
}

fn swap(
    graph: &mut Graph,
    first_vertex: usize,
    second_vertex: usize,
    first_neighbour_index: usize,
    second_neighbour_index: usize,
) {
    if graph.num_nodes < 4
        || first_vertex >= graph.num_nodes
        || second_vertex >= graph.num_nodes
        || first_vertex == second_vertex
        || graph.neighbour_count(first_vertex) < MIN_SWAP_NEIGHBOURS
        || graph.neighbour_count(second_vertex) < MIN_SWAP_NEIGHBOURS
        || graph.has_edge(first_vertex, second_vertex)
    {
        return;
    }

    let Some(first_neighbour) = graph.get_neighbour_at_index(first_vertex, first_neighbour_index)
    else {
        return;
    };
    let Some(second_neighbour) =
        graph.get_neighbour_at_index(second_vertex, second_neighbour_index)
    else {
        return;
    };

    // `has_edge(first_neighbour, second_neighbour)` below is an anti-clustering
    // guard, not a would-be edge: the swap never creates that pair.
    let mut quartet = [
        first_vertex,
        first_neighbour,
        second_vertex,
        second_neighbour,
    ];
    quartet.sort_unstable();
    if quartet.windows(2).any(|pair| pair[0] == pair[1])
        || graph.has_edge(first_vertex, second_neighbour)
        || graph.has_edge(second_vertex, first_neighbour)
        || graph.has_edge(first_neighbour, second_neighbour)
    {
        return;
    }

    graph.remove_edge(first_vertex, first_neighbour);
    graph.remove_edge(second_vertex, second_neighbour);
    graph.add_edge(first_vertex, second_neighbour);
    graph.add_edge(second_vertex, first_neighbour);
}

#[cfg(test)]
mod tests {
    use super::super::NULL_GENE;
    use super::EdgeEditOperation::{
        Add, Delete, Hop, LocalAdd, LocalDelete, LocalToggle, Null, Swap, Toggle,
    };
    use super::*;

    fn graph_with_edges(num_nodes: usize, edges: &[(usize, usize, u32)]) -> Graph {
        let mut graph = Graph::new(num_nodes, 5);
        graph.set_edges(edges);
        graph
    }

    fn unweighted_graph_with_edges(num_nodes: usize, edges: &[(usize, usize, u32)]) -> Graph {
        let mut graph = Graph::new(num_nodes, 1);
        graph.set_edges(edges);
        graph
    }

    fn total_edge_multiplicity(graph: &Graph) -> u32 {
        graph
            .get_edge_list()
            .iter()
            .map(|(_, _, weight)| *weight)
            .sum()
    }

    /// A gene naming the pair `a`, `b`, as the direct operations read it.
    fn on_pair(op: EdgeEditOperation, a: usize, b: usize) -> EdgeEditGene {
        EdgeEditGene {
            op,
            a,
            b,
            ..NULL_GENE
        }
    }

    /// A gene walking from `a` by neighbour indices `i` then `j`, as the
    /// two-hop operations read it.
    fn walk(op: EdgeEditOperation, a: usize, i: u32, j: u32) -> EdgeEditGene {
        EdgeEditGene {
            op,
            a,
            i,
            j,
            ..NULL_GENE
        }
    }

    fn increasing(gene: EdgeEditGene) -> EdgeEditGene {
        EdgeEditGene {
            increase: true,
            ..gene
        }
    }

    fn fill_or_clear(gene: EdgeEditGene) -> EdgeEditGene {
        EdgeEditGene {
            fill_or_clear: true,
            ..gene
        }
    }

    fn swap_gene(a: usize, b: usize, i: u32, j: u32) -> EdgeEditGene {
        EdgeEditGene {
            op: Swap,
            a,
            b,
            i,
            j,
            ..NULL_GENE
        }
    }

    #[test]
    fn direct_operations_change_one_edge_copy_and_reject_self_loops() {
        let mut graph = graph_with_edges(3, &[(0, 1, 3)]);

        on_pair(Add, 0, 1).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 4);

        on_pair(Delete, 0, 1).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 3);

        on_pair(Toggle, 0, 1).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 2);
        on_pair(Toggle, 0, 2).apply(&mut graph);
        assert_eq!(graph.weight(0, 2), 1);

        fill_or_clear(on_pair(Add, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 5, "fill takes the edge to the cap");
        fill_or_clear(on_pair(Delete, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 0, "clear removes every copy");

        let before = graph.clone();
        on_pair(Add, 1, 1).apply(&mut graph);
        on_pair(Delete, 3, 0).apply(&mut graph);
        fill_or_clear(on_pair(Add, 1, 1)).apply(&mut graph);
        fill_or_clear(on_pair(Delete, 0, 3)).apply(&mut graph);
        assert_eq!(graph, before);
    }

    #[test]
    fn direct_operations_preserve_unweighted_graph_semantics() {
        let mut graph = unweighted_graph_with_edges(3, &[(0, 1, 1)]);

        on_pair(Add, 0, 1).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 1);

        increasing(on_pair(Toggle, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 0);

        on_pair(Toggle, 0, 2).apply(&mut graph);
        assert_eq!(graph.weight(0, 2), 1);
        assert!(
            graph
                .get_edge_list()
                .iter()
                .all(|(_, _, weight)| *weight == 1)
        );
    }

    #[test]
    fn toggle_uses_direction_between_forced_boundary_moves() {
        let mut graph = graph_with_edges(2, &[(0, 1, 2)]);

        increasing(on_pair(Toggle, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 3);

        on_pair(Toggle, 0, 1).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 2);

        graph.set_edge(0, 1, 5);
        increasing(on_pair(Toggle, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 4);

        graph.set_edge(0, 1, 0);
        on_pair(Toggle, 0, 1).apply(&mut graph);
        assert_eq!(graph.weight(0, 1), 1);
    }

    #[test]
    fn swap_declines_between_two_vertices_that_are_already_adjacent() {
        // Swapping across an existing edge is what the guard exists to stop:
        // 0 and 1 are joined, and rewiring their neighbours around them would
        // move edges without the pair of disjoint edges a swap is defined on.
        let graph = graph_with_edges(6, &[(0, 1, 1), (0, 2, 1), (0, 3, 1), (1, 4, 1), (1, 5, 1)]);
        let before = graph.get_edge_list();

        // Both have degree 3, so nothing else in the guard declines for them,
        // and indices 1 and 1 name neighbours 2 and 4 — a quartet that is
        // otherwise perfectly swappable.
        for second_index in 0..4 {
            let mut candidate = graph.clone();
            swap_gene(0, 1, 1, second_index).apply(&mut candidate);
            assert_eq!(candidate.get_edge_list(), before, "index {second_index}");
        }
    }

    #[test]
    fn local_operations_follow_a_two_hop_path() {
        let mut graph = graph_with_edges(4, &[(0, 1, 1), (1, 2, 1)]);

        // Every gene here carries `fill_or_clear`, which only Add and Delete
        // read: Local add and Local delete share their one-copy helpers, so
        // each step must still move the weight by one.
        fill_or_clear(walk(LocalAdd, 0, 0, 1)).apply(&mut graph);
        fill_or_clear(walk(LocalAdd, 0, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 2), 2);

        increasing(walk(LocalToggle, 0, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 2), 3);

        walk(LocalToggle, 0, 0, 1).apply(&mut graph);
        assert_eq!(graph.weight(0, 2), 2);

        fill_or_clear(walk(LocalDelete, 0, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 2), 1);
        fill_or_clear(walk(LocalDelete, 0, 0, 1)).apply(&mut graph);
        assert_eq!(graph.weight(0, 2), 0);
    }

    /// Over one full cycle of indices each neighbour comes up once per edge
    /// copy, in both steps of a walk and in Swap.
    #[test]
    fn operations_pick_a_neighbour_in_proportion_to_edge_weight() {
        let walked = graph_with_edges(5, &[(0, 1, 3), (0, 2, 1), (1, 3, 1), (2, 4, 1)]);
        for op in [Hop, LocalAdd, LocalToggle] {
            // Index 3 from node 1 passes its three copies back to node 0.
            for (i, endpoint) in [(0, 3), (1, 3), (2, 3), (3, 4)] {
                let mut graph = walked.clone();
                walk(op, 0, i, 3).apply(&mut graph);
                assert_eq!(graph.weight(0, endpoint), 1, "{op:?} at index {i}");
            }
        }

        let swapped = graph_with_edges(
            8,
            &[
                (0, 1, 3),
                (0, 3, 1),
                (0, 4, 1),
                (2, 5, 1),
                (2, 6, 1),
                (2, 7, 1),
            ],
        );
        for (i, neighbour) in [(0, 1), (1, 1), (2, 1), (3, 3), (4, 4)] {
            let mut graph = swapped.clone();
            swap_gene(0, 2, i, 0).apply(&mut graph);
            assert_eq!(graph.weight(2, neighbour), 1, "Swap at index {i}");
        }
    }

    #[test]
    fn local_operations_are_noops_without_a_two_hop_endpoint() {
        let mut graph = graph_with_edges(3, &[(0, 1, 1)]);
        let before = graph.clone();

        walk(LocalAdd, 0, 0, 0).apply(&mut graph);
        walk(LocalDelete, 2, 0, 0).apply(&mut graph);
        walk(LocalToggle, 0, 0, 0).apply(&mut graph);

        assert_eq!(graph, before);
    }

    #[test]
    fn hop_moves_one_copy_and_can_increase_target_multiplicity() {
        let mut graph = graph_with_edges(3, &[(0, 1, 2), (1, 2, 1), (0, 2, 2)]);

        // Node 1 holds two copies of its edge to 0, so index 2 is node 2.
        walk(Hop, 0, 0, 2).apply(&mut graph);

        assert_eq!(graph.weight(0, 1), 1);
        assert_eq!(graph.weight(0, 2), 3);
    }

    #[test]
    fn hop_respects_an_unweighted_graph_cap() {
        let mut graph = unweighted_graph_with_edges(3, &[(0, 1, 1), (1, 2, 1)]);

        walk(Hop, 0, 0, 1).apply(&mut graph);

        assert_eq!(graph.weight(0, 1), 0);
        assert_eq!(graph.weight(0, 2), 1);
        assert!(
            graph
                .get_edge_list()
                .iter()
                .all(|(_, _, weight)| *weight == 1)
        );

        let mut saturated = unweighted_graph_with_edges(3, &[(0, 1, 1), (1, 2, 1), (0, 2, 1)]);
        let before = saturated.clone();
        walk(Hop, 0, 0, 1).apply(&mut saturated);
        assert_eq!(saturated, before);
    }

    #[test]
    fn hop_is_a_noop_when_target_multiplicity_is_saturated() {
        let mut graph = graph_with_edges(3, &[(0, 1, 2), (1, 2, 1), (0, 2, 5)]);
        let before = graph.clone();

        walk(Hop, 0, 0, 2).apply(&mut graph);

        assert_eq!(graph, before);
    }

    #[test]
    fn swap_moves_one_copy_and_preserves_total_multiplicity() {
        let mut graph = graph_with_edges(
            6,
            &[
                (0, 1, 2),
                (0, 4, 1),
                (0, 5, 1),
                (2, 3, 1),
                (2, 4, 1),
                (2, 5, 1),
            ],
        );
        let before_total = total_edge_multiplicity(&graph);

        swap_gene(0, 2, 0, 0).apply(&mut graph);

        assert_eq!(graph.weight(0, 1), 1);
        assert_eq!(graph.weight(2, 3), 0);
        assert_eq!(graph.weight(0, 3), 1);
        assert_eq!(graph.weight(2, 1), 1);
        assert_eq!(total_edge_multiplicity(&graph), before_total);
    }

    #[test]
    fn swap_rejects_low_degree_and_conflicting_quartets() {
        let mut low_degree = graph_with_edges(5, &[(0, 1, 1), (0, 4, 1), (2, 3, 1), (2, 4, 1)]);
        let before = low_degree.clone();
        swap_gene(0, 2, 0, 0).apply(&mut low_degree);
        assert_eq!(low_degree, before);

        let mut conflict = graph_with_edges(
            6,
            &[
                (0, 1, 1),
                (0, 4, 1),
                (0, 5, 1),
                (2, 3, 1),
                (2, 4, 1),
                (2, 5, 1),
                (0, 3, 1),
            ],
        );
        let before = conflict.clone();
        swap_gene(0, 2, 0, 0).apply(&mut conflict);
        assert_eq!(conflict, before);
    }

    #[test]
    fn swap_rejects_when_the_two_neighbours_are_already_adjacent() {
        // Same quartet as the conflict case above (0 and 2 swap their
        // neighbours 1 and 3), except the edge that already exists is (1, 3),
        // the pair the swap never touches. Both would-be edges (0, 3) and
        // (2, 1) are absent, so only the anti-clustering guard can reject it.
        let mut clustered = graph_with_edges(
            6,
            &[
                (0, 1, 1),
                (0, 4, 1),
                (0, 5, 1),
                (2, 3, 1),
                (2, 4, 1),
                (2, 5, 1),
                (1, 3, 1),
            ],
        );
        assert_eq!(clustered.weight(0, 3), 0);
        assert_eq!(clustered.weight(2, 1), 0);

        let before = clustered.clone();
        swap_gene(0, 2, 0, 0).apply(&mut clustered);

        assert_eq!(clustered, before);
    }

    #[test]
    fn null_is_a_noop() {
        let mut graph = graph_with_edges(2, &[(0, 1, 1)]);
        let before = graph.clone();

        on_pair(Null, 0, 1).apply(&mut graph);

        assert_eq!(graph, before);
    }
}
