//! The genetic-algorithm engine that drives genomes toward a fitness target.
//!
//! [`Evolver`] is the shared interface every strategy implements.

pub mod common;
pub mod generational;
pub mod replacement;
pub mod scope;
pub mod steady_state;

#[cfg(test)]
pub(crate) mod test_support;

pub use generational::GenerationalEvolver;
pub use steady_state::SteadyStateEvolver;

// ADD A STRATEGY STEP 1 — a new module, `evolver/<name>.rs`, plus a `pub mod`
// line and a re-export above:
//
//     pub mod my_strategy;
//
//     pub use my_strategy::MyStrategyEvolver;

use std::error::Error;
use std::fmt;

use crate::fitness::{Direction, Fitness};
use crate::genomes::Genome;
use crate::graph::Graph;

use common::{Crossover, Selection};
use replacement::Replacement;
use scope::Scope;

/// Run-level configuration shared by every evolution strategy.
///
/// Population size is not a field: it is the length of the population handed to
/// [`Evolver::new`].
pub struct SharedEvolutionContext<G: Genome> {
    /// Genome-specific expression configuration (e.g. `EdgeEditContext`,
    /// `SdaContext`), and the authority on graph size and edge-weight cap.
    pub genome_context: G::Context,
    /// Probability that a selected pair is recombined.
    pub crossover_rate: f64,
    /// Probability that a child is mutated at all.
    pub mutation_rate: f64,
    /// Upper bound on how many mutations a mutating child takes, drawn uniformly
    /// from `1..=max_mutations`.
    pub max_mutations: usize,
    /// Parent-selection strategy used by both evolution strategies.
    pub selection: Selection,
    /// The slice of the population one breeding event draws from.
    pub scope: Scope,
    /// Recombination operator, applied to every pair that passes the
    /// `crossover_rate` roll.
    pub crossover: Crossover,
    /// A run stops with [`TooManyDead`] once more than this fraction of the
    /// population is dead; `1.0` never stops one. It has no effect on a genome
    /// whose networks are always alive.
    pub max_dead_fraction: f64,
}

/// The `max_dead_fraction` a config that leaves it out runs with.
pub const DEFAULT_MAX_DEAD_FRACTION: f64 = 0.8;

/// Extra configuration specific to the generational strategy.
pub struct GenerationalContext {
    /// Number of generations to evolve.
    pub num_generations: usize,
    /// Evaluation budget: the run stops before the generation that would pass
    /// it, or at `num_generations`, whichever comes first.
    pub max_evaluations: Option<usize>,
    /// Number of best individuals copied unchanged into each next generation.
    pub elite_count: usize,
}

/// Extra configuration specific to the steady-state strategy.
pub struct SteadyStateContext {
    /// Number of mate-and-replace events to perform.
    pub num_mating_events: usize,
    /// Evaluation budget: the run stops before the mating event that would pass
    /// it, or at `num_mating_events`, whichever comes first.
    pub max_evaluations: Option<usize>,
    /// Which members of the scope a mating event's children overwrite.
    pub replacement: Replacement,
    /// Mating events between log rows, at least 1. Row 0 is the starting
    /// population, and a run ending between rows logs a closing one.
    pub log_interval: usize,
    /// How many times the run re-chooses patient zero over the population,
    /// evenly spaced from the start: `2` is the start and the halfway point.
    /// Spaced along `max_evaluations` when it is set, and along
    /// `num_mating_events` otherwise. `0` never sweeps, and an objective that
    /// runs no epidemic ignores the node a sweep chooses.
    pub patient_zero_updates: usize,
}

/// One patient zero sweep: where in the run it happened, and the node it
/// chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatientZeroSweep {
    /// Mating events run before the sweep.
    pub iteration: usize,
    /// Individuals scored before the sweep began.
    pub evaluations: usize,
    /// The node every later epidemic starts from, an engine node index.
    pub node: usize,
}

/// A single row of the evolution log.
///
/// `iteration` counts generations for the generational strategy and mating
/// events for the steady-state strategy.
///
/// `best_fitness` and `mean_fitness` are **lower-is-better**. The boundary
/// converts them back to as-measured when it writes the log, and leaves
/// `std_dev` and `ci_95` alone because a spread is identical under negation.
pub struct GenerationStats {
    pub iteration: usize,
    pub best_fitness: f64,
    pub mean_fitness: f64,
    pub std_dev: f64,
    /// Half-width of the 95% confidence interval on `mean_fitness`, using the
    /// *sample* deviation (divides by `n - 1`) rather than `std_dev`'s
    /// population deviation (divides by `n`). Zero when `n == 1`, never `NaN`.
    pub ci_95: f64,
    /// Individuals scored from the start of the run up to this row.
    pub evaluations: usize,
    /// Individuals the necrotic filter marks dead when the row is taken; 0
    /// without the filter.
    pub num_dead: usize,
}

/// The result of an evolution run.
///
/// Carries the best genome together with its expressed [`Graph`], so callers
/// can use the final network without re-expressing it.
pub struct EvolutionOutcome<G: Genome> {
    pub best_genome: G,
    pub best_graph: Graph,
    /// Best fitness, **lower-is-better**. `direction.orient(..)` converts it
    /// back to as-measured.
    pub best_fitness_engine: f64,
    /// The objective's direction, so the boundary can convert on the way out.
    pub direction: Direction,
    /// One row per logged iteration, lower-is-better like `best_fitness_engine`.
    pub history: Vec<GenerationStats>,
    /// Individuals scored over the whole run, the starting population included.
    pub evaluations: usize,
    /// Every patient zero sweep the run made, in order. The last one's node is
    /// the one the run ended under.
    pub patient_zero_sweeps: Vec<PatientZeroSweep>,
}

/// Why a run stopped without an outcome: more than
/// [`SharedEvolutionContext::max_dead_fraction`] of its population was dead.
///
/// A population mostly dead searches a handful of networks while reporting the
/// evaluations of all of them, so the run stops rather than look healthy.
#[derive(Clone, Debug, PartialEq)]
pub struct TooManyDead {
    /// What the strategy counts its progress in, such as `"mating event"`.
    pub unit: &'static str,
    /// The mating event or generation the count was taken after, numbered as
    /// [`GenerationStats::iteration`] is.
    pub iteration: usize,
    /// Dead individuals.
    pub num_dead: usize,
    pub population_size: usize,
    /// The limit that was passed.
    pub max_dead_fraction: f64,
}

impl fmt::Display for TooManyDead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "stopped at {} {}: {} of {} individuals are dead, more than \
             max_dead_fraction = {} allows",
            self.unit, self.iteration, self.num_dead, self.population_size, self.max_dead_fraction,
        )
    }
}

impl Error for TooManyDead {}

/// A genetic-algorithm evolution strategy over genome type `G`.
///
/// Implementors pair the [`SharedEvolutionContext`] with their own
/// [`Evolver::TypeContext`] (generations or mating events) and drive a
/// population against a [`Fitness`] objective.
///
/// A strategy reaches [`common`] for parent selection, the two mutation rolls,
/// expression and scoring, and the per-iteration log row. Calling a [`Fitness`]
/// objective, a [`Selection`] scheme or [`Genome::mutate`] directly instead
/// makes this strategy disagree with the others in a way nothing reports — a
/// reader only finds it by diffing implementations.
pub trait Evolver<G: Genome> {
    /// Strategy-specific configuration ([`GenerationalContext`] or
    /// [`SteadyStateContext`]).
    type TypeContext;

    /// Build an evolver from the shared and strategy-specific contexts and a
    /// ready-made starting population.
    fn new(
        shared: SharedEvolutionContext<G>,
        type_context: Self::TypeContext,
        population: Vec<G>,
    ) -> Self
    where
        Self: Sized;

    /// Evolve the population against `fitness` and return the best genome and
    /// its expressed graph.
    ///
    /// Errors once more than `max_dead_fraction` of the population is dead,
    /// checked after every scoring that can change who is alive.
    ///
    /// Every draw an implementation makes comes from an RNG seeded from `seed`
    /// and from nowhere else — not the clock, not an address, not thread
    /// scheduling, not iteration order over a hash map — or two runs at the same
    /// seed disagree. Seed a `ChaCha8Rng`, not a `StdRng`, whose algorithm may
    /// change between `rand` releases.
    fn run<F: Fitness>(
        &mut self,
        fitness: &F,
        seed: u64,
    ) -> Result<EvolutionOutcome<G>, TooManyDead>;
}
