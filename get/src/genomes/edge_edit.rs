//! The edge-edit representation: the genome, the operation mix it draws from,
//! and the identity gene.

use std::num::NonZeroUsize;
use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;

use rand::Rng;
use rand::distr::Distribution;
use rand::distr::weighted::WeightedIndex;
use serde::Deserialize;

use super::genome::{EdgeEditContext, EdgeEditMutation, Genome};
use crate::graph::Graph;

mod operations;

use operations::GraphOperation;

const OPERATION_COUNT: usize = 9;
const OPCODE_MASK: u64 = 0xF;

/// A gene that edits nothing: opcode 8 is `Null` and its payload is unread.
/// When a run has a base graph and `seed_base_graph` is on (the default), one
/// individual is built entirely from these: a soft floor keeping the caller's
/// own graph in generation 0, not a guarantee, since every other individual is
/// still random and this one can still be evicted on a bad draw.
pub const IDENTITY_GENE: u64 = 8;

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

/// A validated operation mix together with its prebuilt sampler.
#[derive(Debug, PartialEq)]
pub struct EdgeEditOperators {
    weights: EdgeEditOperationWeights,
    distribution: WeightedIndex<f64>,
}

impl EdgeEditOperators {
    /// Validate `weights` and compile them into a sampler for the whole
    /// population to share, so weight errors surface here rather than mid-run.
    pub fn new(weights: EdgeEditOperationWeights) -> Result<Arc<Self>, String> {
        weights.validate()?;
        let distribution =
            WeightedIndex::new(weights.values()).expect("weights are validated immediately above");
        Ok(Arc::new(Self {
            weights,
            distribution,
        }))
    }

    /// The mix that draws every operation with equal probability. A run's mix
    /// always comes from `[genome.operation_weights]`, never from here.
    #[cfg(test)]
    fn uniform() -> Arc<Self> {
        static UNIFORM: OnceLock<Arc<EdgeEditOperators>> = OnceLock::new();
        Arc::clone(UNIFORM.get_or_init(|| {
            Self::new(EdgeEditOperationWeights::default()).expect("equal weights are valid")
        }))
    }
}

/// A fixed-length script of graph edits, applied in order to a base graph.
///
/// A gene is an opcode in its low four bits and a 32-bit payload above them;
/// the payload decodes into four vertex indices in base `num_nodes` when the
/// genome is expressed.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeEditGenome {
    pub genes: Vec<u64>,
    operators: Arc<EdgeEditOperators>,
}

impl EdgeEditGenome {
    /// Construct a genome from chosen genes and a shared operation mix.
    ///
    /// Nothing here rejects a gene: one whose low four bits name no operation
    /// is skipped when the genome is expressed, so a mistyped opcode is a
    /// silently inert gene rather than an error.
    pub fn new_with_operators(genes: Vec<u64>, operators: Arc<EdgeEditOperators>) -> Self {
        Self { genes, operators }
    }

    /// Generate a random genome drawing opcodes from a shared operation mix.
    pub fn random_with_operators<R: Rng + ?Sized>(
        length: usize,
        operators: Arc<EdgeEditOperators>,
        rng: &mut R,
    ) -> Self {
        let genes = (0..length)
            .map(|_| Self::generate_gene(rng, &operators.distribution))
            .collect();
        Self { genes, operators }
    }

    fn generate_gene<R: Rng + ?Sized>(rng: &mut R, distribution: &WeightedIndex<f64>) -> u64 {
        let opcode = distribution.sample(rng) as u64;
        let payload = rng.random::<u32>() as u64;
        (payload << 4) | opcode
    }

    /// `num_nodes` must be nonzero: this divides by it.
    fn decode_vertices(gene: u64, num_nodes: usize) -> [usize; 4] {
        let mut vertices = [0; 4];
        let mut payload = gene >> 4;
        let radix = num_nodes as u64;

        for vertex in &mut vertices {
            *vertex = (payload % radix) as usize;
            payload /= radix;
        }

        vertices
    }
}

impl Genome for EdgeEditGenome {
    type Context = EdgeEditContext;

    fn express(&self, context: &Self::Context) -> Graph {
        let mut graph = context.base_graph.clone();
        if graph.num_nodes == 0 {
            return graph;
        }

        for &gene in &self.genes {
            // Opcodes 9-15 fit the four-bit field but name no operation.
            let Some(operation) = GraphOperation::from_opcode((gene & OPCODE_MASK) as u8) else {
                continue;
            };
            let [v1, v2, v3, v4] = Self::decode_vertices(gene, graph.num_nodes);
            operation.apply(&mut graph, v1, v2, v3, v4);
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

    /// Reroll one gene, its opcode drawn from the operation mix.
    ///
    /// *One mutation* is one whole gene, whatever it decodes to — replacing a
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
                self.genes[gene_index] = Self::generate_gene(rng, &self.operators.distribution);
            } // ADD A MUTATION STEP 2 (for EdgeEdit) — the arm performing your variant,
              // changing exactly one gene:
              //
              //     EdgeEditMutation::MyMutation { some_param } => self.my_mutation(some_param, rng),
        }
    }

    fn print(&self) -> String {
        format!("EdgeEditGenome({} ops): {:?}", self.genes.len(), self.genes)
    }
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    use super::*;

    /// `mutate` ignores its context — edge-edit keeps its operation mix on the
    /// genome — so the mutation tests just need something of the right type.
    fn mutation_context() -> EdgeEditContext {
        EdgeEditContext {
            base_graph: Graph::new(1, 1),
            mutation: Default::default(),
        }
    }

    fn encode_gene(opcode: u8, vertices: [usize; 4], num_nodes: usize) -> u64 {
        let radix = num_nodes as u64;
        let mut payload = 0;
        for vertex in vertices.into_iter().rev() {
            payload = payload * radix + vertex as u64;
        }
        (payload << 4) | opcode as u64
    }

    fn decode_vertices_like_graph_refiner(gene: u64, num_nodes: usize) -> [usize; 4] {
        let payload = gene >> 4;
        let radix = num_nodes as u64;
        [
            (payload % radix) as usize,
            ((payload / radix) % radix) as usize,
            ((payload / radix.pow(2)) % radix) as usize,
            ((payload / radix.pow(3)) % radix) as usize,
        ]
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
    fn weighted_random_generation_can_force_an_opcode() {
        let mut rng = StdRng::seed_from_u64(7);
        let operators = EdgeEditOperators::new(weights_for_add()).unwrap();
        let genome = EdgeEditGenome::random_with_operators(32, operators, &mut rng);

        assert!(genome.genes.iter().all(|gene| gene & OPCODE_MASK == 2));
        assert_eq!(genome.operators.weights, weights_for_add());
    }

    #[test]
    fn random_gene_packing_matches_graph_refiner_exactly() {
        let operators = EdgeEditOperators::uniform();
        let distribution = &operators.distribution;
        let mut actual_rng = StdRng::seed_from_u64(29);
        let mut reference_rng = StdRng::seed_from_u64(29);

        for _ in 0..64 {
            let actual = EdgeEditGenome::generate_gene(&mut actual_rng, distribution);
            let opcode = distribution.sample(&mut reference_rng) as u64;
            let payload = reference_rng.random::<u32>() as u64;
            let expected = (payload << 4) | opcode;

            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn express_decodes_and_applies_genes_in_order_without_changing_base() {
        let mut base_graph = Graph::new(4, 5);
        base_graph.set_edge(0, 1, 2);
        let original = base_graph.clone();
        let context = EdgeEditContext {
            base_graph,
            mutation: Default::default(),
        };
        let genome = EdgeEditGenome::new_with_operators(
            vec![
                encode_gene(3, [0, 1, 0, 0], 4),
                encode_gene(2, [1, 2, 0, 0], 4),
                encode_gene(0, [0, 2, 0, 0], 4),
                encode_gene(8, [0, 0, 0, 0], 4),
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
        let base_graph = Graph::new(3, 1);
        let context = EdgeEditContext {
            base_graph,
            mutation: Default::default(),
        };
        let genome = EdgeEditGenome::new_with_operators(
            vec![
                encode_gene(2, [0, 1, 0, 0], 3),
                encode_gene(2, [0, 1, 0, 0], 3),
            ],
            EdgeEditOperators::uniform(),
        );

        let expressed = genome.express(&context);

        assert_eq!(expressed.max_edge_multiplicity, 1);
        assert_eq!(expressed.get_edge_list(), vec![(0, 1, 1)]);
        assert!(context.base_graph.get_edge_list().is_empty());
    }

    #[test]
    fn mixed_radix_decode_uses_all_four_vertices() {
        let gene = encode_gene(4, [4, 3, 2, 1], 5);
        assert_eq!(EdgeEditGenome::decode_vertices(gene, 5), [4, 3, 2, 1]);
    }

    #[test]
    fn mixed_radix_decode_matches_graph_refiner_exactly() {
        for num_nodes in [2, 3, 5, 17, 257] {
            for gene in [0, 8, 0x1234_5678, 0x000f_ffff_ffff_fff4] {
                assert_eq!(
                    EdgeEditGenome::decode_vertices(gene, num_nodes),
                    decode_vertices_like_graph_refiner(gene, num_nodes)
                );
            }
        }
    }

    #[test]
    fn empty_one_node_and_invalid_opcode_expressions_are_noops() {
        let empty_context = EdgeEditContext {
            base_graph: Graph::new(0, 5),
            mutation: Default::default(),
        };
        let invalid = EdgeEditGenome::new_with_operators(vec![15], EdgeEditOperators::uniform());
        assert_eq!(invalid.express(&empty_context), Graph::new(0, 5));

        let one_node_context = EdgeEditContext {
            base_graph: Graph::new(1, 5),
            mutation: Default::default(),
        };
        let add_self = EdgeEditGenome::new_with_operators(
            vec![encode_gene(2, [0, 0, 0, 0], 1)],
            EdgeEditOperators::uniform(),
        );
        assert_eq!(add_self.express(&one_node_context), Graph::new(1, 5));

        let mut base_graph = Graph::new(2, 5);
        base_graph.add_edge(0, 1);
        let context = EdgeEditContext {
            base_graph: base_graph.clone(),
            mutation: Default::default(),
        };
        let invalid = EdgeEditGenome::new_with_operators(
            vec![encode_gene(15, [0, 1, 0, 0], 2)],
            EdgeEditOperators::uniform(),
        );
        assert_eq!(invalid.express(&context), base_graph);
    }

    #[test]
    fn an_unrecognized_opcode_skips_its_own_gene_and_leaves_the_rest_to_apply() {
        // The opcode field is 4 bits, spanning 0..=15, and only 0..=8 name an
        // operation — so a genome arriving from outside can carry one. The
        // invalid-opcode case above uses it as the only gene, where skipping it
        // and abandoning the whole genome look exactly alike. Here it sits
        // between two genes that must both still apply.
        let context = EdgeEditContext {
            base_graph: Graph::new(4, 5),
            mutation: Default::default(),
        };
        let genome = EdgeEditGenome::new_with_operators(
            vec![
                encode_gene(2, [0, 1, 0, 0], 4),
                encode_gene(11, [0, 0, 0, 0], 4),
                encode_gene(2, [0, 2, 0, 0], 4),
            ],
            EdgeEditOperators::uniform(),
        );

        let graph = genome.express(&context);

        assert_eq!(
            graph.get_edge_list(),
            vec![(0, 1, 1), (0, 2, 1)],
            "the gene after the unrecognized one must still have applied"
        );
    }

    #[test]
    fn crossover_swaps_only_a_nonempty_shared_segment() {
        let mut left =
            EdgeEditGenome::new_with_operators(vec![0, 1, 2, 3, 4], EdgeEditOperators::uniform());
        let mut right = EdgeEditGenome::new_with_operators(
            vec![10, 11, 12],
            EdgeEditOperators::new(weights_for_add()).unwrap(),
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
            (0..3).any(|index| left.genes[index] >= 10),
            "a nonempty segment should be exchanged"
        );
        for index in 0..3 {
            assert!(
                (left.genes[index] == index as u64 && right.genes[index] == index as u64 + 10)
                    || (left.genes[index] == index as u64 + 10
                        && right.genes[index] == index as u64)
            );
        }
        assert_eq!(left.operators.weights, left_weights);
        assert_eq!(right.operators.weights, right_weights);
    }

    #[test]
    fn mutation_replaces_exactly_one_gene_using_the_shared_mix() {
        // Swept over seeds rather than run once: a single seed cannot tell
        // "always one" from "one this time". The genes are sentinel value 8
        // (opcode 8) and `weights_for_delete` forces every generated gene to
        // opcode 3, so a reroll can never coincidentally reproduce the sentinel
        // and read as unchanged.
        for seed in 0..64 {
            let mut genome = EdgeEditGenome::new_with_operators(
                vec![8; 10],
                EdgeEditOperators::new(weights_for_delete()).unwrap(),
            );
            let mut rng = StdRng::seed_from_u64(seed);

            genome.mutate(&mutation_context(), &mut rng);

            let changed: Vec<_> = genome.genes.iter().filter(|gene| **gene != 8).collect();
            assert_eq!(
                changed.len(),
                1,
                "one call to mutate must change exactly one gene, seed {seed}",
            );
            assert!(changed.iter().all(|gene| **gene & OPCODE_MASK == 3));
        }
    }

    #[test]
    fn crossover_declines_at_a_single_shared_gene() {
        // With one shared gene there is only one possible pair of cut points,
        // so the segment is forced rather than chosen and the exchange carries
        // nothing a plain gene swap would not. SdaGenome deliberately does
        // cross at this length, because its state 0 takes init_char with it.
        let mut left = EdgeEditGenome::new_with_operators(vec![1], EdgeEditOperators::uniform());
        let mut right =
            EdgeEditGenome::new_with_operators(vec![91, 92, 93], EdgeEditOperators::uniform());
        let mut rng = StdRng::seed_from_u64(5);

        // Checked after every call, not just at the end: declining is a claim
        // about each draw, and an even number of swaps would land back on the
        // starting genes and read as though nothing had happened.
        for attempt in 0..50 {
            left.crossover(&mut right, &mut rng);

            assert_eq!(left.genes, vec![1], "attempt {attempt}");
            assert_eq!(right.genes, vec![91, 92, 93], "attempt {attempt}");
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
    fn operators_reject_weights_that_do_not_sum_to_one() {
        // The sampler alone would accept these and normalize them, which is
        // the relative reading; only the validation in `new` refuses them.
        let relative = EdgeEditOperationWeights {
            add: 2.0,
            null: 1.0,
            ..weights_for_add()
        };
        let error = EdgeEditOperators::new(relative).unwrap_err();
        assert!(error.contains("must sum to 1"), "got: {error}");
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
        let first =
            EdgeEditGenome::random_with_operators(4, EdgeEditOperators::uniform(), &mut rng);
        let second =
            EdgeEditGenome::random_with_operators(4, EdgeEditOperators::uniform(), &mut rng);
        assert!(Arc::ptr_eq(&first.operators, &second.operators));
    }

    #[test]
    fn a_zero_weighted_operation_is_never_generated_or_mutated_in() {
        // `weights_for_delete` leaves only opcode 3 with a positive weight.
        let operators = EdgeEditOperators::new(weights_for_delete()).unwrap();
        let mut rng = StdRng::seed_from_u64(37);

        let mut genome = EdgeEditGenome::random_with_operators(64, operators, &mut rng);
        assert!(genome.genes.iter().all(|gene| gene & OPCODE_MASK == 3));

        for _ in 0..200 {
            genome.mutate(&mutation_context(), &mut rng);
        }
        assert!(genome.genes.iter().all(|gene| gene & OPCODE_MASK == 3));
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
        let genome =
            EdgeEditGenome::new_with_operators(vec![1, 2, 3], EdgeEditOperators::uniform());
        assert_eq!(genome.print(), "EdgeEditGenome(3 ops): [1, 2, 3]");
    }
}
