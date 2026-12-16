//! Test doubles shared by the two evolvers' test modules.
//!
//! Both strategies need the same genomes, the same objectives and the same
//! summary helpers to test against, and keeping two copies meant the two files
//! could drift apart without either being wrong. This module is `cfg(test)`, so
//! nothing here reaches the lib target.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rand::Rng;

use crate::evolver::{EvolutionOutcome, Evolver};
use crate::fitness::{Direction, Fitness};
use crate::genomes::Genome;
use crate::graph::Graph;

/// A genome whose single value drives both its identity and its fitness, so
/// a test can say exactly which individual ended up in which slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Val(pub(crate) usize);

impl Genome for Val {
    type Context = ();

    fn express(&self, _context: &Self::Context) -> Graph {
        Graph::new(self.0 + 1, 1)
    }

    /// Swap, so a crossover that happened is visible in the result.
    fn crossover<R: Rng + ?Sized>(&mut self, other: &mut Self, _rng: &mut R) {
        std::mem::swap(&mut self.0, &mut other.0);
    }

    /// A large, unmistakable jump, and no test value is near it: one mutation
    /// adds 100, so a child's value carries both its parent (modulo 100) and
    /// its mutation count.
    fn mutate<R: Rng + ?Sized>(&mut self, _context: &Self::Context, _rng: &mut R) {
        self.0 += 100;
    }

    fn print(&self) -> String {
        format!("Val({})", self.0)
    }
}

/// Like `Val`, but mutation drifts up or down using the RNG, so evolution
/// can actually improve a population and a run test is not vacuous.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Walk(pub(crate) usize);

impl Genome for Walk {
    type Context = ();

    fn express(&self, _context: &Self::Context) -> Graph {
        Graph::new(self.0 + 1, 1)
    }

    fn crossover<R: Rng + ?Sized>(&mut self, other: &mut Self, _rng: &mut R) {
        std::mem::swap(&mut self.0, &mut other.0);
    }

    fn mutate<R: Rng + ?Sized>(&mut self, _context: &Self::Context, rng: &mut R) {
        if rng.random_bool(0.5) {
            self.0 = self.0.saturating_sub(1);
        } else {
            self.0 += 1;
        }
    }

    fn print(&self) -> String {
        format!("Walk({})", self.0)
    }
}

/// Like `Val`, but dead past [`Mortal::LIMIT`] nodes. One mutation adds 100, so
/// every mutated child is dead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mortal(pub(crate) usize);

impl Mortal {
    pub(crate) const LIMIT: usize = 50;
}

impl Genome for Mortal {
    type Context = ();

    fn express(&self, _context: &Self::Context) -> Graph {
        Graph::new(self.0 + 1, 1)
    }

    fn crossover<R: Rng + ?Sized>(&mut self, _other: &mut Self, _rng: &mut R) {}

    fn mutate<R: Rng + ?Sized>(&mut self, _context: &Self::Context, _rng: &mut R) {
        self.0 += 100;
    }

    fn print(&self) -> String {
        format!("Mortal({})", self.0)
    }

    fn is_alive(graph: &Graph, _context: &Self::Context) -> bool {
        graph.num_nodes <= Self::LIMIT
    }
}

/// Node count, refusing to be handed a dead `Mortal` or a batch of nobody.
pub(crate) struct LivingOnly(pub(crate) Direction);

impl Fitness for LivingOnly {
    fn evaluate(&self, graph: &Graph) -> f64 {
        assert!(graph.num_nodes <= Mortal::LIMIT, "scored a dead individual");
        graph.num_nodes as f64
    }

    fn direction(&self) -> Direction {
        self.0
    }

    fn evaluate_batch(&self, graphs: &[Graph]) -> Vec<f64> {
        assert!(!graphs.is_empty(), "scored an empty batch");
        let mut scores = Vec::with_capacity(graphs.len());
        for graph in graphs {
            scores.push(self.evaluate(graph));
        }
        scores
    }
}

/// Every score of a population in which nobody is dead.
pub(crate) fn all_living(scores: Vec<Option<f64>>) -> Vec<f64> {
    let mut living = Vec::with_capacity(scores.len());
    for score in scores {
        living.push(score.expect("nobody is dead"));
    }
    living
}

/// Fitness is the node count, which both genomes' `express` sets from their
/// value, so a lower value is a fitter individual.
pub(crate) struct NodeCount;

impl Fitness for NodeCount {
    fn evaluate(&self, graph: &Graph) -> f64 {
        graph.num_nodes as f64
    }
}

/// The same score under `Maximize`, so a test can tell a lower-is-better
/// outcome from a converted one — under `NodeCount` the two are identical,
/// because converting a minimizing objective changes nothing.
pub(crate) struct MostNodes;

impl Fitness for MostNodes {
    fn evaluate(&self, graph: &Graph) -> f64 {
        graph.num_nodes as f64
    }

    fn direction(&self) -> Direction {
        Direction::Maximize
    }
}

/// Node count plus how far patient zero is from a favourite node, recording
/// the node each batch was scored under.
///
/// The favourite is `before` until batch `switch_at` and `after` from then on,
/// so a second sweep has a different node to find than the first. Patient zero
/// starts at `usize::MAX`, which no sweep chooses.
pub(crate) struct FavouriteNode {
    pub(crate) before: usize,
    pub(crate) after: usize,
    pub(crate) switch_at: usize,
    pub(crate) node: AtomicUsize,
    pub(crate) batches: Mutex<Vec<usize>>,
}

impl Fitness for FavouriteNode {
    fn evaluate(&self, graph: &Graph) -> f64 {
        graph.num_nodes as f64
    }

    fn evaluate_batch(&self, graphs: &[Graph]) -> Vec<f64> {
        let node = self.node.load(Ordering::Relaxed);
        let mut batches = self.batches.lock().expect("no test panicked holding it");
        let favourite = if batches.len() < self.switch_at {
            self.before
        } else {
            self.after
        };
        batches.push(node);

        let mut scores = Vec::with_capacity(graphs.len());
        for graph in graphs {
            scores.push(graph.num_nodes as f64 + node.abs_diff(favourite) as f64);
        }
        scores
    }

    fn set_patient_zero(&self, node: usize) {
        self.node.store(node, Ordering::Relaxed);
    }
}

/// Node count, recording the seed number each graph of each batch was handed,
/// numbered from zero as an epidemic objective takes them: one for a whole
/// batch, or one per graph.
#[derive(Default)]
pub(crate) struct SeedLog {
    next: AtomicUsize,
    pub(crate) batches: Mutex<Vec<Vec<usize>>>,
}

impl SeedLog {
    fn record(&self, graphs: &[Graph], seeds: Vec<usize>) -> Vec<f64> {
        self.batches
            .lock()
            .expect("no test panicked holding it")
            .push(seeds);
        let mut scores = Vec::with_capacity(graphs.len());
        for graph in graphs {
            scores.push(self.evaluate(graph));
        }
        scores
    }
}

impl Fitness for SeedLog {
    fn evaluate(&self, graph: &Graph) -> f64 {
        graph.num_nodes as f64
    }

    fn evaluate_batch(&self, graphs: &[Graph]) -> Vec<f64> {
        let seed = self.next.fetch_add(1, Ordering::Relaxed);
        self.record(graphs, vec![seed; graphs.len()])
    }

    fn evaluate_each(&self, graphs: &[Graph]) -> Vec<f64> {
        let first = self.next.fetch_add(graphs.len(), Ordering::Relaxed);
        self.record(graphs, (first..first + graphs.len()).collect())
    }
}

/// Run an evolver that has no reason to stop early.
pub(crate) fn finish<G, E, F>(evolver: &mut E, fitness: &F, seed: u64) -> EvolutionOutcome<G>
where
    G: Genome,
    E: Evolver<G>,
    F: Fitness,
{
    evolver.run(fitness, seed).expect("the run finishes")
}

/// The best (lowest) fitness among a population's scores.
pub(crate) fn best_of(fitnesses: &[f64]) -> f64 {
    let mut best = fitnesses[0];
    for &f in &fitnesses[1..] {
        if f < best {
            best = f;
        }
    }
    best
}

/// The mean fitness across a population's scores.
pub(crate) fn mean_of(fitnesses: &[f64]) -> f64 {
    let mut sum = 0.0;
    for &f in fitnesses {
        sum += f;
    }
    sum / fitnesses.len() as f64
}
