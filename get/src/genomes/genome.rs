//! The [`Genome`] trait every representation implements, and the run-level
//! context and mutation-kind types each representation pairs with it.

use rand::Rng;

use crate::graph::Graph;

// ADD A GENOME STEP 1 — implement this trait for your own type, in your own
// module: `genomes/my_genome.rs`.
//
//     impl Genome for MyGenome {
//         type Context = MyContext;
//
//         fn express(&self, context: &Self::Context) -> Graph { ... }
//         fn crossover<R: Rng + ?Sized>(&mut self, other: &mut Self, rng: &mut R) { ... }
//         fn mutate<R: Rng + ?Sized>(&mut self, context: &Self::Context, rng: &mut R) {
//             match context.mutation {
//                 MyMutation::SomeVariant => { /* exactly one change to self */ }
//             }
//         }
//         fn print(&self) -> String { ... }
//     }

/// The variation-operator interface implemented by every genome representation.
pub trait Genome: Clone + Send + Sync {
    /// Run-level configuration required to express this genome: the same for
    /// every individual, for the whole run.
    type Context: Send + Sync;

    /// Express this genome as a graph using shared run-level configuration.
    fn express(&self, context: &Self::Context) -> Graph;

    /// Recombine two parents in place, leaving the resulting children in
    /// `self` and `other`.
    ///
    /// **Both parents must still be valid for the representation when this
    /// returns** — nothing checks it.
    ///
    /// All randomness must come from `rng`. A draw taken from anywhere else
    /// makes two replicate runs at the same seed disagree.
    fn crossover<R: Rng + ?Sized>(&mut self, other: &mut Self, rng: &mut R);

    /// Apply **exactly one** mutation to this genome, in place. Rolling your own
    /// count makes the run's `max_mutations` meaningless, and nothing reports it.
    ///
    /// A genome with nothing to mutate leaves itself unchanged rather than
    /// panicking.
    fn mutate<R: Rng + ?Sized>(&mut self, context: &Self::Context, rng: &mut R);

    /// Return a human-readable description of the genome.
    fn print(&self) -> String;

    /// Whether `graph`, expressed under `context`, may be scored. A dead one
    /// never reaches the objective. Only SDA overrides this.
    fn is_alive(_graph: &Graph, _context: &Self::Context) -> bool {
        true
    }
}

// ADD A GENOME STEP 2 — declare the context your genome named, beside the other
// two: the run-level configuration `express` reads, one value shared by every
// individual for the whole run. Struct and fields `pub`, and if variation can
// change it, it belongs on the genome instead.
//
//     #[derive(Clone, Debug)]
//     pub struct MyContext {
//         pub num_nodes: usize,
//         pub some_setting: f64,
//         pub mutation: MyMutation,
//     }

/// Configuration used when an edge-edit genome modifies an initial graph.
#[derive(Clone, Debug)]
pub struct EdgeEditContext {
    pub base_graph: Graph,
    pub mutation: EdgeEditMutation,
}

/// Configuration used when an SDA genome generates a graph from scratch, and
/// the probabilities that shape how one mutates.
#[derive(Clone, Debug, PartialEq)]
pub struct SdaContext {
    pub num_nodes: usize,
    /// Must be below the genome's state count, or expression panics.
    pub init_state: usize,
    /// Pass `1` for unweighted graphs.
    pub max_edge_multiplicity: u32,
    /// Chance a mutation redraws the initial character.
    pub init_char_mutation_rate: f64,
    /// Given the initial character was *not* chosen, the chance of redrawing a
    /// transition's target state; the remainder redraws its response.
    pub transition_vs_response_rate: f64,
    pub mutation: SdaMutation,
    pub necrotic_bounds: NecroticBounds,
}

/// How sparse or dense an SDA's network may be before it is dead. A graph
/// exactly on a bound is alive, and `None` leaves that side open.
///
/// Edges and weights count each undirected edge once, so a graph's mean degree
/// is twice its edges per node.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NecroticBounds {
    pub min_edges_per_node: Option<f64>,
    pub max_edges_per_node: Option<f64>,
    pub min_weight_per_node: Option<f64>,
    pub max_weight_per_node: Option<f64>,
}

impl NecroticBounds {
    pub(super) fn admits(&self, graph: &Graph) -> bool {
        // An unfiltered run should not pay to list every graph's edges.
        if *self == Self::default() {
            return true;
        }

        let edges = graph.get_edge_list();
        let mut total_weight = 0.0;
        for &(_, _, weight) in &edges {
            total_weight += f64::from(weight);
        }

        // Divided, because `bound * num_nodes` rounds: 0.07 * 100 is above 7,
        // which would kill a graph exactly on its bound.
        let num_nodes = graph.num_nodes as f64;
        let edges_per_node = edges.len() as f64 / num_nodes;
        let weight_per_node = total_weight / num_nodes;

        within(
            edges_per_node,
            self.min_edges_per_node,
            self.max_edges_per_node,
        ) && within(
            weight_per_node,
            self.min_weight_per_node,
            self.max_weight_per_node,
        )
    }
}

fn within(value: f64, min: Option<f64>, max: Option<f64>) -> bool {
    if let Some(min) = min
        && value < min
    {
        return false;
    }
    if let Some(max) = max
        && value > max
    {
        return false;
    }
    true
}

// ADD A GENOME STEP 2 — declare the mutation kind your context carries, beside
// the other two. This is what makes the operator selectable from a config:
// `mutate` matches on `context.mutation`, one arm per variant, and steps 4 to 6
// mirror the enum into `config.rs` and map it back in `dispatch.rs`. A genome
// that always varies itself the same way needs no enum at all.
//
//     #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
//     pub enum MyMutation {
//         #[default]
//         SomeVariant,
//     }

/// Which mutation an edge-edit genome performs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EdgeEditMutation {
    /// Reroll one gene, every field redrawn: its operation from the operation
    /// mix, its vertices and selectors at random, and its fill-or-clear flag.
    #[default]
    RerollGene,
    // ADD A MUTATION STEP 1 (for EdgeEdit) — a variant here, plus any parameters it reads:
    //
    //     MyMutation { some_param: f64 },
}

/// Which mutation an SDA genome performs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SdaMutation {
    /// Redraw exactly one of: the initial character, one transition's target
    /// state, or that transition's response — chosen by the two rates on
    /// [`SdaContext`].
    #[default]
    RedrawOne,
    // ADD A MUTATION STEP 1 (for SDA) — a variant here, plus any parameters it reads:
    //
    //     MyMutation { some_param: f64 },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `num_nodes` nodes with `edges` edges of weight `weight` each.
    fn graph(num_nodes: usize, edges: usize, weight: u32) -> Graph {
        let mut graph = Graph::new(num_nodes, weight);
        let mut left = edges;
        for offset in 1..num_nodes {
            for u in 0..(num_nodes - offset) {
                if left > 0 {
                    graph.set_edge(u, u + offset, weight);
                    left -= 1;
                }
            }
        }
        graph
    }

    /// Ten edges of weight 3 over 10 nodes sit exactly on all four bounds, so
    /// one step past any of them must be what kills.
    #[test]
    fn each_bound_kills_past_itself_and_admits_a_graph_exactly_on_it() {
        let edges = NecroticBounds {
            min_edges_per_node: Some(1.0),
            max_edges_per_node: Some(1.0),
            ..Default::default()
        };
        assert!(edges.admits(&graph(10, 10, 3)));
        assert!(!edges.admits(&graph(10, 9, 3)), "too few edges");
        assert!(!edges.admits(&graph(10, 11, 3)), "too many edges");

        let weight = NecroticBounds {
            min_weight_per_node: Some(3.0),
            max_weight_per_node: Some(3.0),
            ..Default::default()
        };
        assert!(weight.admits(&graph(10, 10, 3)));
        assert!(!weight.admits(&graph(10, 10, 2)), "too little weight");
        assert!(!weight.admits(&graph(10, 10, 4)), "too much weight");
    }

    /// `0.07 * 100.0` is above 7 and `0.29 * 100.0` is below 29.
    #[test]
    fn a_bound_that_rounds_when_multiplied_still_admits_a_graph_on_it() {
        let sparse = NecroticBounds {
            min_edges_per_node: Some(0.07),
            ..Default::default()
        };
        assert!(sparse.admits(&graph(100, 7, 1)));

        let dense = NecroticBounds {
            max_edges_per_node: Some(0.29),
            ..Default::default()
        };
        assert!(dense.admits(&graph(100, 29, 1)));
    }
}
