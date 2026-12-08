//! The edge-edit representation: the genome, its gene, the operation mix it
//! draws from, and the null gene.

use std::fmt;
use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;

use rand::Rng;
use rand::distr::weighted::WeightedIndex;
use rand::distr::{Bernoulli, Distribution, Uniform};
use serde::Deserialize;

use super::genome::{EdgeEditContext, EdgeEditMutation, Genome};
use crate::graph::Graph;

mod operations;

pub use operations::EdgeEditOperation;

const OPERATION_COUNT: usize = 9;

/// The operation each entry of `EdgeEditOperationWeights::values` weights, in
/// the same order, so a sampled index names its operation.
const OPERATIONS: [EdgeEditOperation; OPERATION_COUNT] = [
    EdgeEditOperation::Toggle,
    EdgeEditOperation::Hop,
    EdgeEditOperation::Add,
    EdgeEditOperation::Delete,
    EdgeEditOperation::Swap,
    EdgeEditOperation::LocalToggle,
    EdgeEditOperation::LocalAdd,
    EdgeEditOperation::LocalDelete,
    EdgeEditOperation::Null,
];

/// One edit in an edge-edit script.
///
/// Every field is drawn for every gene, whatever its operation reads, so
/// changing `op` never leaves a field undrawn. A vertex outside the graph makes
/// the edit a no-op rather than an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeEditGene {
    pub op: EdgeEditOperation,
    /// Read by every operation but `Null`.
    pub a: usize,
    /// Read by `Toggle`, `Add`, `Delete` and `Swap`.
    pub b: usize,
    /// Neighbour indices, reduced modulo the neighbour count when the gene is
    /// applied, so any value names a real neighbour. Read by `Hop`, `Swap` and
    /// the three `Local` operations.
    pub i: u32,
    pub j: u32,
    /// Whether `Toggle` and `LocalToggle` add, when the edge is neither absent
    /// nor at the cap and so could go either way.
    pub increase: bool,
    /// Whether `Add` fills its edge to the cap and `Delete` removes every
    /// copy, rather than each changing one. No other operation reads it.
    pub fill_or_clear: bool,
}

/// A gene that edits nothing. When a run has a base graph and
/// `seed_base_graph` is on (the default), one individual is built entirely from
/// these: a soft floor keeping the caller's own graph in generation 0, not a
/// guarantee, since every other individual is still random and this one can
/// still be evicted on a bad draw.
pub const NULL_GENE: EdgeEditGene = EdgeEditGene {
    op: EdgeEditOperation::Null,
    a: 0,
    b: 0,
    i: 0,
    j: 0,
    increase: false,
    fill_or_clear: false,
};

/// One compact token, every field in declaration order:
/// `op:a,b,i,j,increase,fill_or_clear` with the two flags as `0` or `1`.
impl fmt::Display for EdgeEditGene {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{},{},{},{},{},{}",
            self.op.name(),
            self.a,
            self.b,
            self.i,
            self.j,
            u8::from(self.increase),
            u8::from(self.fill_or_clear),
        )
    }
}

/// Reads back one token as `Display` writes it.
impl FromStr for EdgeEditGene {
    type Err = String;

    fn from_str(token: &str) -> Result<Self, Self::Err> {
        let Some((name, fields)) = token.split_once(':') else {
            return Err(format!(
                "`{token}` is not `op:a,b,i,j,increase,fill_or_clear`"
            ));
        };
        let mut op = None;
        for candidate in OPERATIONS {
            if candidate.name() == name {
                op = Some(candidate);
            }
        }
        let Some(op) = op else {
            return Err(format!("`{token}` names no operation"));
        };

        let fields: Vec<&str> = fields.split(',').collect();
        let &[a, b, i, j, increase, fill_or_clear] = fields.as_slice() else {
            return Err(format!("`{token}` needs six fields after the operation"));
        };
        let number = |field: &str| format!("`{token}` has `{field}` where a number belongs");
        let flag = |field: &str| match field {
            "0" => Ok(false),
            "1" => Ok(true),
            _ => Err(format!("`{token}` has `{field}` where 0 or 1 belongs")),
        };
        Ok(Self {
            op,
            a: a.parse().map_err(|_| number(a))?,
            b: b.parse().map_err(|_| number(b))?,
            i: i.parse().map_err(|_| number(i))?,
            j: j.parse().map_err(|_| number(j))?,
            increase: flag(increase)?,
            fill_or_clear: flag(fill_or_clear)?,
        })
    }
}

/// How far the nine probabilities may sum from 1 and still count as summing to
/// it. Loose enough for decimal rounding (`0.7 + 0.2 + 0.1` is
/// `0.9999999999999999`), tight enough that a mistyped weight is caught.
const SUM_TOLERANCE: f64 = 1e-9;

/// The probability of generating each edge-edit operation, set under
/// `[genome.operation_weights]` in `config.toml`.
///
/// Each number is that operation's own probability, so the nine must sum to 1.
/// An operation left out of the table has probability `0.0`. With no table at
/// all, every operation is equally likely.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(default = "EdgeEditOperationWeights::none", deny_unknown_fields)]
pub struct EdgeEditOperationWeights {
    pub toggle: f64,
    pub hop: f64,
    pub add: f64,
    pub delete: f64,
    pub swap: f64,
    pub local_toggle: f64,
    pub local_add: f64,
    pub local_delete: f64,
    pub null: f64,
}

impl EdgeEditOperationWeights {
    /// Check that the weights are a probability distribution: each finite and
    /// non-negative, summing to 1.
    pub fn validate(&self) -> Result<(), String> {
        let mut sum = 0.0;
        for weight in self.values() {
            if !weight.is_finite() || weight < 0.0 {
                return Err("operation weights must be finite and non-negative".to_string());
            }
            sum += weight;
        }
        // The message names the old reading because a block that sums to
        // anything else was most likely written when the numbers were relative
        // weights, and its author needs to know why it stopped loading.
        if (sum - 1.0).abs() > SUM_TOLERANCE {
            return Err(format!(
                "operation weights are probabilities and must sum to 1, these sum to {sum}; \
                 before v0.95 they were relative weights"
            ));
        }
        Ok(())
    }

    /// Every operation at probability 0: what each operation left out of a
    /// `[genome.operation_weights]` table is read as.
    fn none() -> Self {
        Self {
            toggle: 0.0,
            hop: 0.0,
            add: 0.0,
            delete: 0.0,
            swap: 0.0,
            local_toggle: 0.0,
            local_add: 0.0,
            local_delete: 0.0,
            null: 0.0,
        }
    }

    fn values(&self) -> [f64; OPERATION_COUNT] {
        [
            self.toggle,
            self.hop,
            self.add,
            self.delete,
            self.swap,
            self.local_toggle,
            self.local_add,
            self.local_delete,
            self.null,
        ]
    }
}

/// Every operation equally likely: the mix a config with no
/// `[genome.operation_weights]` table runs with.
impl Default for EdgeEditOperationWeights {
    fn default() -> Self {
        let equal = 1.0 / OPERATION_COUNT as f64;
        Self {
            toggle: equal,
            hop: equal,
            add: equal,
            delete: equal,
            swap: equal,
            local_toggle: equal,
            local_add: equal,
            local_delete: equal,
            null: equal,
        }
    }
}

/// A validated operation mix and fill-or-clear probability, together with
/// their prebuilt samplers.
#[derive(Debug, PartialEq)]
pub struct EdgeEditOperators {
    weights: EdgeEditOperationWeights,
    distribution: WeightedIndex<f64>,
    fill_or_clear: Bernoulli,
}

impl EdgeEditOperators {
    /// Validate `weights` and `fill_or_clear_probability`, the chance a new
    /// gene's `fill_or_clear` is true, and compile them into samplers for the
    /// whole population to share, so errors surface here rather than mid-run.
    pub fn new(
        weights: EdgeEditOperationWeights,
        fill_or_clear_probability: f64,
    ) -> Result<Arc<Self>, String> {
        weights.validate()?;
        let distribution =
            WeightedIndex::new(weights.values()).expect("weights are validated immediately above");
        let Ok(fill_or_clear) = Bernoulli::new(fill_or_clear_probability) else {
            return Err(format!(
                "fill_or_clear_probability must be between 0.0 and 1.0, got \
                 {fill_or_clear_probability}"
            ));
        };
        Ok(Arc::new(Self {
            weights,
            distribution,
            fill_or_clear,
        }))
    }

    /// The mix that draws every operation with equal probability and never
    /// fills or clears. A run's mix always comes from its config, never from
    /// here.
    #[cfg(test)]
    fn uniform() -> Arc<Self> {
        static UNIFORM: OnceLock<Arc<EdgeEditOperators>> = OnceLock::new();
        Arc::clone(UNIFORM.get_or_init(|| {
            Self::new(EdgeEditOperationWeights::default(), 0.0).expect("equal weights are valid")
        }))
    }
}

/// A fixed-length script of graph edits, applied in order to a base graph.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeEditGenome {
    pub genes: Vec<EdgeEditGene>,
    operators: Arc<EdgeEditOperators>,
}

impl EdgeEditGenome {
    /// Construct a genome from chosen genes and a shared operation mix.
    ///
    /// Nothing here rejects a gene: one naming a vertex outside the graph it
    /// is expressed against makes no edit, rather than an error.
    pub fn new_with_operators(genes: Vec<EdgeEditGene>, operators: Arc<EdgeEditOperators>) -> Self {
        Self { genes, operators }
    }

    /// Read back the genes of a genome as [`Genome::print`] wrote it, for
    /// [`new_with_operators`](Self::new_with_operators) to rebuild it. A result
    /// file carries that text on its `# genome = ` line.
    ///
    /// Fails, naming the problem, on text `print` could not have written,
    /// including a gene count that disagrees with the genes listed.
    pub fn parse_genes(printed: &str) -> Result<Vec<EdgeEditGene>, String> {
        let malformed = || {
            format!(
                "expected `EdgeEditGenome(<count> ops): [<gene> ...]`, got `{}`",
                printed.trim()
            )
        };
        let Some(rest) = printed.trim().strip_prefix("EdgeEditGenome(") else {
            return Err(malformed());
        };
        let Some((count, rest)) = rest.split_once(" ops): [") else {
            return Err(malformed());
        };
        let Some(tokens) = rest.strip_suffix(']') else {
            return Err(malformed());
        };
        let Ok(count) = count.parse::<usize>() else {
            return Err(malformed());
        };

        // Not preallocated from `count`: it comes from the input, and a huge
        // one must reach the mismatch error below rather than abort the process.
        let mut genes = Vec::new();
        for token in tokens.split_whitespace() {
            genes.push(token.parse()?);
        }
        if genes.len() != count {
            return Err(format!(
                "the genome says {count} genes but lists {}",
                genes.len()
            ));
        }
        Ok(genes)
    }

    /// Generate a random genome drawing operations from a shared operation
    /// mix, and vertices from the base graph `context` carries.
    pub fn random_with_operators<R: Rng + ?Sized>(
        length: usize,
        operators: Arc<EdgeEditOperators>,
        context: &EdgeEditContext,
        rng: &mut R,
    ) -> Self {
        let num_nodes = context.base_graph.num_nodes;
        let mut genes = Vec::with_capacity(length);
        for _ in 0..length {
            genes.push(Self::generate_gene(rng, &operators, num_nodes));
        }
        Self { genes, operators }
    }

    fn generate_gene<R: Rng + ?Sized>(
        rng: &mut R,
        operators: &EdgeEditOperators,
        num_nodes: usize,
    ) -> EdgeEditGene {
        let op = OPERATIONS[operators.distribution.sample(rng)];
        let a = random_vertex(rng, num_nodes);
        let b = random_vertex(rng, num_nodes);
        EdgeEditGene {
            op,
            a,
            b,
            i: rng.random(),
            j: rng.random(),
            increase: rng.random(),
            fill_or_clear: operators.fill_or_clear.sample(rng),
        }
    }
}

/// Uniform over `0..num_nodes`. Through `Uniform` rather than `random_range`,
/// whose single-draw method rand documents as slightly biased, because a
/// gene's vertex is meant to be exactly uniform. A graph with no nodes is legal
/// and has no vertex to name, so 0 stands in; no edit can apply there anyway.
fn random_vertex<R: Rng + ?Sized>(rng: &mut R, num_nodes: usize) -> usize {
    match Uniform::new(0, num_nodes) {
        Ok(vertices) => vertices.sample(rng),
        Err(_) => 0,
    }
}

impl Genome for EdgeEditGenome {
    type Context = EdgeEditContext;

    fn express(&self, context: &Self::Context) -> Graph {
        let mut graph = context.base_graph.clone();
        for gene in &self.genes {
            gene.apply(&mut graph);
        }
        graph
    }

    /// Two-point crossover: swap the half-open gene segment `[start, end)`,
    /// leaving the genes outside it untouched on both sides.
    ///
    /// Declines to cross below two shared genes: with one there is a single
    /// possible pair of cut points, so nothing is being chosen.
    fn crossover<R: Rng + ?Sized>(&mut self, other: &mut Self, rng: &mut R) {
        let Some(shared_length) = NonZeroUsize::new(self.genes.len().min(other.genes.len())) else {
            return;
        };
        if shared_length.get() < 2 {
            return;
        }

        let (start, end) = super::two_distinct_cut_points(shared_length, rng);
        for index in start..end {
            std::mem::swap(&mut self.genes[index], &mut other.genes[index]);
        }
    }

    /// Reroll one whole gene, its operation drawn from the operation mix and
    /// every other field redrawn with it.
    ///
    /// *One mutation* is one whole gene, whatever it does: replacing a
    /// `null` with a `swap` counts the same as replacing one `toggle` with
    /// another.
    fn mutate<R: Rng + ?Sized>(&mut self, context: &Self::Context, rng: &mut R) {
        match context.mutation {
            EdgeEditMutation::RerollGene => {
                // An empty genome is left unchanged; the draw below would
                // panic on an empty range.
                if self.genes.is_empty() {
                    return;
                }

                let gene_index = rng.random_range(0..self.genes.len());
                self.genes[gene_index] =
                    Self::generate_gene(rng, &self.operators, context.base_graph.num_nodes);
            } // ADD A MUTATION STEP 2 (for EdgeEdit) — the arm performing your variant,
              // changing exactly one gene:
              //
              //     EdgeEditMutation::MyMutation { some_param } => self.my_mutation(some_param, rng),
        }
    }

    /// Every gene as its token, space-separated on one line, so the printed
    /// genome carries every field of every gene and
    /// [`parse_genes`](EdgeEditGenome::parse_genes) reads it back unchanged.
    fn print(&self) -> String {
        let mut out = format!("EdgeEditGenome({} ops): [", self.genes.len());
        for (index, gene) in self.genes.iter().enumerate() {
            if index > 0 {
                out.push(' ');
            }
            out.push_str(&gene.to_string());
        }
        out.push(']');
        out
    }
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    use super::*;

    fn context_on(base_graph: Graph) -> EdgeEditContext {
        EdgeEditContext {
            base_graph,
            mutation: Default::default(),
        }
    }

    /// `mutate` reads only the base graph's node count from its context;
    /// edge-edit keeps its operation mix on the genome.
    fn mutation_context() -> EdgeEditContext {
        context_on(Graph::new(4, 1))
    }

    fn on_pair(op: EdgeEditOperation, a: usize, b: usize) -> EdgeEditGene {
        EdgeEditGene {
            op,
            a,
            b,
            ..NULL_GENE
        }
    }

    /// A `Null` gene told apart from others by its `a`, for tests that track
    /// where genes move rather than what they do.
    fn marked(mark: usize) -> EdgeEditGene {
        EdgeEditGene {
            a: mark,
            ..NULL_GENE
        }
    }

    fn weights_for_add() -> EdgeEditOperationWeights {
        EdgeEditOperationWeights {
            toggle: 0.0,
            hop: 0.0,
            add: 1.0,
            delete: 0.0,
            swap: 0.0,
            local_toggle: 0.0,
            local_add: 0.0,
            local_delete: 0.0,
            null: 0.0,
        }
    }

    fn weights_for_delete() -> EdgeEditOperationWeights {
        EdgeEditOperationWeights {
            add: 0.0,
            delete: 1.0,
            ..weights_for_add()
        }
    }

    // A negative weight can still leave the nine summing to 1, so the sum
    // check alone would let it through and hand the sampler a negative
    // probability.
    #[test]
    fn a_negative_or_non_finite_operation_weight_is_rejected() {
        let negative = EdgeEditOperationWeights {
            toggle: -0.5,
            add: 1.5,
            ..weights_for_add()
        };
        assert_eq!(
            negative.validate(),
            Err("operation weights must be finite and non-negative".to_string())
        );

        let not_finite = EdgeEditOperationWeights {
            toggle: f64::NAN,
            ..EdgeEditOperationWeights::default()
        };
        assert_eq!(
            not_finite.validate(),
            Err("operation weights must be finite and non-negative".to_string())
        );
    }

    #[test]
    fn weighted_random_generation_can_force_an_operation() {
        let mut rng = StdRng::seed_from_u64(7);
        let operators = EdgeEditOperators::new(weights_for_add(), 0.0).unwrap();
        let genome =
            EdgeEditGenome::random_with_operators(32, operators, &mutation_context(), &mut rng);

        assert!(
            genome
                .genes
                .iter()
                .all(|gene| gene.op == EdgeEditOperation::Add)
        );
        assert_eq!(genome.operators.weights, weights_for_add());
    }

    // The default of 0.0 is what keeps a config that never names the key
    // running the one-copy Add and Delete; 0.5 is the paper's mix.
    #[test]
    fn fill_or_clear_is_drawn_with_its_probability() {
        let mut rng = StdRng::seed_from_u64(17);
        let context = mutation_context();

        let never = EdgeEditGenome::random_with_operators(
            256,
            EdgeEditOperators::uniform(),
            &context,
            &mut rng,
        );
        assert!(never.genes.iter().all(|gene| !gene.fill_or_clear));

        let half = EdgeEditOperators::new(weights_for_add(), 0.5).unwrap();
        let genome = EdgeEditGenome::random_with_operators(4000, half, &context, &mut rng);
        let mut filled = 0;
        for gene in &genome.genes {
            if gene.fill_or_clear {
                filled += 1;
            }
        }
        assert!(
            (1800..=2200).contains(&filled),
            "{filled} of 4000 genes fill or clear, expected about half"
        );
    }

    // Above 256 nodes four vertex-sized fields no longer fit in one 32-bit
    // draw, so this pins that each field is drawn on its own: the top vertices
    // must appear, and a neighbour index must land past 3 on a vertex with 16
    // neighbours, which is how far Swap's second neighbour has to reach.
    #[test]
    fn every_vertex_and_far_neighbours_are_reachable_above_256_nodes() {
        const NODES: usize = 1024;
        let mut rng = StdRng::seed_from_u64(13);
        let genome = EdgeEditGenome::random_with_operators(
            4096,
            EdgeEditOperators::uniform(),
            &context_on(Graph::new(NODES, 1)),
            &mut rng,
        );

        let mut highest_a = 0;
        let mut highest_b = 0;
        let mut far_second_neighbour = false;
        for gene in &genome.genes {
            assert!(gene.a < NODES && gene.b < NODES, "{gene} names no vertex");
            highest_a = highest_a.max(gene.a);
            highest_b = highest_b.max(gene.b);
            if gene.j % 16 > 3 {
                far_second_neighbour = true;
            }
        }
        assert!(
            highest_a >= NODES - 4,
            "a never reached the top: {highest_a}"
        );
        assert!(
            highest_b >= NODES - 4,
            "b never reached the top: {highest_b}"
        );
        assert!(far_second_neighbour);
    }

    #[test]
    fn express_applies_genes_in_order_without_changing_base() {
        let mut base_graph = Graph::new(4, 5);
        base_graph.set_edge(0, 1, 2);
        let original = base_graph.clone();
        let context = context_on(base_graph);
        let genome = EdgeEditGenome::new_with_operators(
            vec![
                on_pair(EdgeEditOperation::Delete, 0, 1),
                on_pair(EdgeEditOperation::Add, 1, 2),
                on_pair(EdgeEditOperation::Toggle, 0, 2),
                NULL_GENE,
            ],
            EdgeEditOperators::uniform(),
        );

        let expressed = genome.express(&context);

        assert_eq!(expressed.weight(0, 1), 1);
        assert_eq!(expressed.weight(1, 2), 1);
        assert_eq!(expressed.weight(0, 2), 1);
        assert_eq!(context.base_graph, original);
    }

    #[test]
    fn express_preserves_an_unweighted_base_graph_cap() {
        let context = context_on(Graph::new(3, 1));
        let genome = EdgeEditGenome::new_with_operators(
            vec![
                on_pair(EdgeEditOperation::Add, 0, 1),
                on_pair(EdgeEditOperation::Add, 0, 1),
            ],
            EdgeEditOperators::uniform(),
        );

        let expressed = genome.express(&context);

        assert_eq!(expressed.max_edge_multiplicity, 1);
        assert_eq!(expressed.get_edge_list(), vec![(0, 1, 1)]);
        assert!(context.base_graph.get_edge_list().is_empty());
    }

    // A zero-node graph is a legal config, and there is no vertex to draw for
    // it: building, mutating or expressing a genome there must not panic.
    #[test]
    fn zero_and_one_node_graphs_build_mutate_and_express_without_edits() {
        let empty_context = context_on(Graph::new(0, 5));
        let mut rng = StdRng::seed_from_u64(3);
        let mut on_nothing = EdgeEditGenome::random_with_operators(
            8,
            EdgeEditOperators::uniform(),
            &empty_context,
            &mut rng,
        );
        on_nothing.mutate(&empty_context, &mut rng);
        assert_eq!(on_nothing.express(&empty_context), Graph::new(0, 5));

        let one_node_context = context_on(Graph::new(1, 5));
        let add_self = EdgeEditGenome::new_with_operators(
            vec![on_pair(EdgeEditOperation::Add, 0, 0)],
            EdgeEditOperators::uniform(),
        );
        assert_eq!(add_self.express(&one_node_context), Graph::new(1, 5));
    }

    #[test]
    fn crossover_swaps_only_a_nonempty_shared_segment() {
        let mut left = EdgeEditGenome::new_with_operators(
            (0..5).map(marked).collect(),
            EdgeEditOperators::uniform(),
        );
        let mut right = EdgeEditGenome::new_with_operators(
            (10..13).map(marked).collect(),
            EdgeEditOperators::new(weights_for_add(), 0.0).unwrap(),
        );
        let left_tail = left.genes[3..].to_vec();
        let left_weights = left.operators.weights;
        let right_weights = right.operators.weights;
        let mut rng = StdRng::seed_from_u64(11);

        left.crossover(&mut right, &mut rng);

        assert_eq!(left.genes.len(), 5);
        assert_eq!(right.genes.len(), 3);
        assert_eq!(&left.genes[3..], left_tail.as_slice());
        assert!(
            (0..3).any(|index| left.genes[index].a >= 10),
            "a nonempty segment should be exchanged"
        );
        for index in 0..3 {
            assert!(
                (left.genes[index] == marked(index) && right.genes[index] == marked(index + 10))
                    || (left.genes[index] == marked(index + 10)
                        && right.genes[index] == marked(index))
            );
        }
        assert_eq!(left.operators.weights, left_weights);
        assert_eq!(right.operators.weights, right_weights);
    }

    #[test]
    fn mutation_replaces_exactly_one_gene_using_the_shared_mix() {
        // Swept over seeds rather than run once: a single seed cannot tell
        // "always one" from "one this time". The genes are all `NULL_GENE` and
        // `weights_for_delete` forces every generated gene to `Delete`, so a
        // reroll can never coincidentally reproduce a null gene and read as
        // unchanged.
        for seed in 0..64 {
            let mut genome = EdgeEditGenome::new_with_operators(
                vec![NULL_GENE; 10],
                EdgeEditOperators::new(weights_for_delete(), 0.0).unwrap(),
            );
            let mut rng = StdRng::seed_from_u64(seed);

            genome.mutate(&mutation_context(), &mut rng);

            let mut changed = Vec::new();
            for gene in &genome.genes {
                if *gene != NULL_GENE {
                    changed.push(*gene);
                }
            }
            assert_eq!(
                changed.len(),
                1,
                "one call to mutate must change exactly one gene, seed {seed}",
            );
            assert_eq!(changed[0].op, EdgeEditOperation::Delete);
        }
    }

    #[test]
    fn crossover_declines_at_a_single_shared_gene() {
        // With one shared gene there is only one possible pair of cut points,
        // so the segment is forced rather than chosen and the exchange carries
        // nothing a plain gene swap would not. SdaGenome deliberately does
        // cross at this length, because its state 0 takes init_char with it.
        let mut left =
            EdgeEditGenome::new_with_operators(vec![marked(1)], EdgeEditOperators::uniform());
        let right_genes = vec![marked(91), marked(92), marked(93)];
        let mut right =
            EdgeEditGenome::new_with_operators(right_genes.clone(), EdgeEditOperators::uniform());
        let mut rng = StdRng::seed_from_u64(5);

        // Checked after every call, not just at the end: declining is a claim
        // about each draw, and an even number of swaps would land back on the
        // starting genes and read as though nothing had happened.
        for attempt in 0..50 {
            left.crossover(&mut right, &mut rng);

            assert_eq!(left.genes, vec![marked(1)], "attempt {attempt}");
            assert_eq!(right.genes, right_genes, "attempt {attempt}");
        }
    }

    #[test]
    fn crossover_of_empty_genomes_is_a_noop() {
        let mut left = EdgeEditGenome::new_with_operators(Vec::new(), EdgeEditOperators::uniform());
        let mut right =
            EdgeEditGenome::new_with_operators(Vec::new(), EdgeEditOperators::uniform());
        let mut rng = StdRng::seed_from_u64(1);

        left.crossover(&mut right, &mut rng);

        assert!(left.genes.is_empty());
        assert!(right.genes.is_empty());
    }

    // Each weight is its own probability, so a block is coherent only when the
    // nine sum to 1. The guarded failure is the relative reading surviving:
    // an all-ones block, or a typo such as `0.02` for `0.2`, would otherwise be
    // renormalized and run as a mix its author never wrote.
    #[test]
    fn operation_weights_must_be_probabilities_summing_to_one() {
        // `0.7 + 0.2 + 0.1` is `0.9999999999999999` in f64, so an exact
        // comparison would reject a block written correctly.
        let rounded = EdgeEditOperationWeights {
            toggle: 0.7,
            add: 0.2,
            null: 0.1,
            ..weights_for_add()
        };
        assert!(rounded.validate().is_ok());

        let relative = EdgeEditOperationWeights {
            toggle: 1.0,
            hop: 1.0,
            add: 1.0,
            delete: 1.0,
            swap: 1.0,
            local_toggle: 1.0,
            local_add: 1.0,
            local_delete: 1.0,
            null: 1.0,
        };
        let error = relative
            .validate()
            .expect_err("a relative-era block should be rejected");
        assert!(error.contains("must sum to 1"), "got: {error}");
        assert!(error.contains("sum to 9"), "got: {error}");
        assert!(error.contains("relative"), "got: {error}");

        let short = EdgeEditOperationWeights {
            add: 0.02,
            null: 0.8,
            ..weights_for_add()
        };
        assert!(short.validate().is_err());

        assert!(EdgeEditOperationWeights::default().validate().is_ok());
    }

    #[test]
    fn mutation_of_an_empty_genome_is_a_noop() {
        let mut genome =
            EdgeEditGenome::new_with_operators(Vec::new(), EdgeEditOperators::uniform());
        let mut rng = StdRng::seed_from_u64(23);

        genome.mutate(&mutation_context(), &mut rng);

        assert!(genome.genes.is_empty());
    }

    #[test]
    fn operators_reject_unusable_weights_and_fill_or_clear_probabilities() {
        // The sampler alone would accept these and normalize them, which is
        // the relative reading; only the validation in `new` refuses them.
        let relative = EdgeEditOperationWeights {
            add: 2.0,
            null: 1.0,
            ..weights_for_add()
        };
        let error = EdgeEditOperators::new(relative, 0.0).unwrap_err();
        assert!(error.contains("must sum to 1"), "got: {error}");

        // A config built in Rust skips `Config::validate`, so this is the
        // only check between a bad probability and every run built from it.
        for probability in [-0.1, 1.5, f64::NAN] {
            let error = EdgeEditOperators::new(weights_for_add(), probability).unwrap_err();
            assert!(error.contains("fill_or_clear_probability"), "got: {error}");
        }
    }

    #[test]
    fn the_uniform_mix_is_shared_rather_than_rebuilt_per_call() {
        // `EdgeEditGenome::new`/`random` route through `uniform()`, so a
        // per-call rebuild would hand every individual its own WeightedIndex.
        assert!(Arc::ptr_eq(
            &EdgeEditOperators::uniform(),
            &EdgeEditOperators::uniform()
        ));

        let mut rng = StdRng::seed_from_u64(31);
        let context = mutation_context();
        let first = EdgeEditGenome::random_with_operators(
            4,
            EdgeEditOperators::uniform(),
            &context,
            &mut rng,
        );
        let second = EdgeEditGenome::random_with_operators(
            4,
            EdgeEditOperators::uniform(),
            &context,
            &mut rng,
        );
        assert!(Arc::ptr_eq(&first.operators, &second.operators));
    }

    #[test]
    fn a_zero_weighted_operation_is_never_generated_or_mutated_in() {
        // `weights_for_delete` leaves only `Delete` with a positive weight.
        let operators = EdgeEditOperators::new(weights_for_delete(), 0.0).unwrap();
        let mut rng = StdRng::seed_from_u64(37);
        let context = mutation_context();
        let only_delete = |genome: &EdgeEditGenome| {
            genome
                .genes
                .iter()
                .all(|gene| gene.op == EdgeEditOperation::Delete)
        };

        let mut genome = EdgeEditGenome::random_with_operators(64, operators, &context, &mut rng);
        assert!(only_delete(&genome));

        for _ in 0..200 {
            genome.mutate(&context, &mut rng);
        }
        assert!(only_delete(&genome));
    }

    #[test]
    fn the_genome_stays_shareable_across_evaluation_threads() {
        // `Genome: Clone + Send + Sync` is what lets rayon score a population;
        // the `Arc<EdgeEditOperators>` field must not break it.
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<EdgeEditGenome>();
    }

    #[test]
    fn print_includes_the_complete_genome() {
        let swap = EdgeEditGene {
            op: EdgeEditOperation::Swap,
            a: 1023,
            b: 7,
            i: u32::MAX,
            j: 5,
            increase: true,
            fill_or_clear: false,
        };
        let clear = EdgeEditGene {
            fill_or_clear: true,
            ..on_pair(EdgeEditOperation::Delete, 2, 3)
        };
        let genome = EdgeEditGenome::new_with_operators(
            vec![swap, NULL_GENE, clear],
            EdgeEditOperators::uniform(),
        );
        assert_eq!(
            genome.print(),
            "EdgeEditGenome(3 ops): \
             [Swap:1023,7,4294967295,5,1,0 Null:0,0,0,0,0,0 Delete:2,3,0,0,0,1]"
        );
    }

    // A printed winner is what a later run is seeded from, so every field of
    // every gene has to come back, at a size where vertices pass 256 and with
    // both flags drawn.
    #[test]
    fn a_printed_genome_parses_back_to_the_same_genes() {
        let mut rng = StdRng::seed_from_u64(19);
        let operators = EdgeEditOperators::new(EdgeEditOperationWeights::default(), 0.5).unwrap();
        let genome = EdgeEditGenome::random_with_operators(
            512,
            operators,
            &context_on(Graph::new(1024, 3)),
            &mut rng,
        );
        assert_eq!(
            EdgeEditGenome::parse_genes(&genome.print()),
            Ok(genome.genes.clone())
        );
        assert_eq!(
            EdgeEditGenome::parse_genes("EdgeEditGenome(0 ops): []"),
            Ok(Vec::new())
        );

        for (printed, complaint) in [
            ("[Add:0,1,0,0,0,0]", "expected `EdgeEditGenome"),
            (
                "EdgeEditGenome(2 ops): [Add:0,1,0,0,0,0]",
                "says 2 genes but lists 1",
            ),
            (
                "EdgeEditGenome(18446744073709551615 ops): []",
                "but lists 0",
            ),
            (
                "EdgeEditGenome(1 ops): [Grow:0,1,0,0,0,0]",
                "names no operation",
            ),
            ("EdgeEditGenome(1 ops): [Add:0,1,0,0,0]", "six fields"),
            ("EdgeEditGenome(1 ops): [Add:0,1,0,0,2,0]", "0 or 1"),
            ("EdgeEditGenome(1 ops): [Add:0,-1,0,0,0,0]", "a number"),
        ] {
            let error = EdgeEditGenome::parse_genes(printed).unwrap_err();
            assert!(error.contains(complaint), "{printed}: got {error}");
        }
    }
}
