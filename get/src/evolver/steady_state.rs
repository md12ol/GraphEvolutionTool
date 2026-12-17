//! Steady-state evolution: each mating event breeds two children inside one
//! drawn scope and overwrites two members of that same scope, so most of the
//! population persists between events.

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

use super::common::{
    PopulationFitness, Randomness, best_index, breed_pair, express_and_score, generation_stats,
};
use super::scope::Scope;
use super::{
    EvolutionOutcome, Evolver, GenerationStats, PatientZeroSweep, SharedEvolutionContext,
    SteadyStateContext, TooManyDead,
};
use crate::fitness::{Direction, Fitness};
use crate::genomes::Genome;

/// How many parents one mating event breeds from.
///
/// `mating_event` reads exactly two, so raising this widens the selection call
/// and silently discards the extra parents.
pub const PARENTS_PER_EVENT: usize = 2;

/// How many individuals one mating event overwrites.
///
/// Raising this panics mid-event: a crossover yields two children and there is
/// no third to fill the extra slot.
pub const REPLACED_PER_EVENT: usize = 2;

/// Smallest scope steady-state accepts. Below it a scope cannot hold the
/// parents and the replaced side by side, so some parent is necessarily among
/// the individuals its own children overwrite.
pub const MIN_SCOPE_SIZE: usize = PARENTS_PER_EVENT + REPLACED_PER_EVENT;

/// Evaluations one patient zero sweep costs: the population under every node,
/// then once more under the node it keeps.
pub(crate) fn sweep_cost(network_size: usize, population_size: usize) -> usize {
    network_size
        .saturating_add(1)
        .saturating_mul(population_size)
}

/// How far along `span` sweep number `sweep` of `updates` falls due, rounded
/// down, so that every sweep falls due before the end of the span.
pub(crate) fn sweep_mark(sweep: usize, updates: usize, span: usize) -> usize {
    // The product of two counts can pass `usize::MAX`; the quotient cannot.
    (sweep as u128 * span as u128 / updates as u128) as usize
}

/// Where a budgeted run ends when its patient zero sweeps reach the budget.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SweepsReachBudget {
    /// Sweeps the run makes before it ends.
    pub(crate) sweeps_run: usize,
    /// Mating events it runs.
    pub(crate) mating_events: usize,
    /// Evaluations it spends.
    pub(crate) evaluations: usize,
}

/// Replay the schedule a run budgeted at `budget` follows, which is exact
/// because every mating event costs the same.
///
/// `Some` when the run ends at a sweep: one would take the count past the
/// budget, or the last leaves too little of it for a mating event.
pub(crate) fn budget_ends_at_sweep(
    population_size: usize,
    network_size: usize,
    updates: usize,
    budget: usize,
) -> Option<SweepsReachBudget> {
    if updates == 0 {
        return None;
    }
    let cost = sweep_cost(network_size, population_size);
    let mut evaluations = population_size;
    let mut mating_events = 0;

    for sweep in 0..updates {
        // Mating events fill the gap: a mark is below the budget, so every
        // one of them fits.
        let mark = sweep_mark(sweep, updates, budget);
        if evaluations < mark {
            let needed = (mark - evaluations).div_ceil(REPLACED_PER_EVENT);
            mating_events += needed;
            evaluations += needed * REPLACED_PER_EVENT;
        }
        if evaluations.saturating_add(cost) > budget {
            return Some(SweepsReachBudget {
                sweeps_run: sweep,
                mating_events,
                evaluations,
            });
        }
        evaluations += cost;
    }

    if evaluations + REPLACED_PER_EVENT > budget {
        return Some(SweepsReachBudget {
            sweeps_run: updates,
            mating_events,
            evaluations,
        });
    }
    None
}

/// Evolves a population one mate-and-replace event at a time, for a fixed
/// number of mating events.
pub struct SteadyStateEvolver<G: Genome> {
    shared: SharedEvolutionContext<G>,
    context: SteadyStateContext,
    population: Vec<G>,
    history: Vec<GenerationStats>,
    scope_buffer: Vec<usize>,
    evaluations: usize,
    patient_zero_sweeps: Vec<PatientZeroSweep>,
}

/// Express and score `batch`, every network under a draw of its own: a child is
/// ranked against survivors that earlier batches scored.
fn score<G: Genome, F: Fitness>(
    batch: &[G],
    context: &G::Context,
    fitness: &F,
) -> Vec<Option<f64>> {
    let (_, scores) = express_and_score(batch, context, fitness, Randomness::OwnPerNetwork);
    scores
}

impl<G: Genome> SteadyStateEvolver<G> {
    /// Whether the next patient zero sweep has fallen due, `events_run` events
    /// into the run.
    fn sweep_due(&self, events_run: usize) -> bool {
        let next = self.patient_zero_sweeps.len();
        let updates = self.context.patient_zero_updates;
        if next >= updates {
            return false;
        }
        let (progress, span) = match self.context.max_evaluations {
            Some(budget) => (self.evaluations, budget),
            None => (events_run, self.context.num_mating_events),
        };
        progress >= sweep_mark(next, updates, span)
    }

    /// Score the population under every node as patient zero, keep the node
    /// with the best total over the living, and rescore the population under
    /// it.
    ///
    /// The total is over independent draws, one per member, so clones of one
    /// network do not count a single lucky outbreak many times over.
    ///
    /// Returns `false`, having scored nothing, when the sweep would take the
    /// count past `max_evaluations`: the run ends there, as it does before a
    /// mating event that would pass it.
    fn sweep<F: Fitness>(
        &mut self,
        events_run: usize,
        fitness: &F,
        fitnesses: &mut PopulationFitness,
    ) -> bool {
        let context = &self.shared.genome_context;
        let network_size = self.population[0].express(context).num_nodes;
        let cost = sweep_cost(network_size, self.population.len());
        if let Some(budget) = self.context.max_evaluations
            && self.evaluations.saturating_add(cost) > budget
        {
            return false;
        }

        // The dead score `None` under every node, so they cannot sway the
        // choice; ties go to the lowest node.
        let mut chosen = 0;
        let mut best_total = f64::INFINITY;
        for node in 0..network_size {
            fitness.set_patient_zero(node);
            let scores = score(&self.population, context, fitness);
            let mut total = 0.0;
            for score in scores.iter().flatten() {
                total += score;
            }
            if total < best_total {
                best_total = total;
                chosen = node;
            }
        }

        fitness.set_patient_zero(chosen);
        fitnesses.replace_all(score(&self.population, context, fitness));

        self.patient_zero_sweeps.push(PatientZeroSweep {
            iteration: events_run,
            evaluations: self.evaluations,
            node: chosen,
        });
        self.evaluations += cost;
        true
    }

    /// Run one mating event.
    ///
    /// A child takes its slot even if it scores worse than what it displaces,
    /// and steady-state adds no elitism of its own: whether the best survives is
    /// [`Replacement`](super::replacement::Replacement)'s to decide.
    ///
    /// Only the children are scored, so until a patient zero sweep rescores
    /// the population every other living individual keeps the score it was
    /// born with: a lucky one is both likelier to breed and harder to replace.
    fn mating_event<F, R>(&mut self, fitness: &F, fitnesses: &mut PopulationFitness, rng: &mut R)
    where
        F: Fitness,
        R: Rng + ?Sized,
    {
        self.shared
            .scope
            .draw_into(self.population.len(), &mut self.scope_buffer, rng);

        let parents =
            self.shared
                .selection
                .pick(&self.scope_buffer, fitnesses.all(), PARENTS_PER_EVENT, rng);

        let mut first = self.population[parents[0]].clone();
        let mut second = self.population[parents[1]].clone();

        breed_pair(&mut first, &mut second, &self.shared, rng);

        let children = [first, second];
        let scores = score(&children, &self.shared.genome_context, fitness);
        self.evaluations += children.len();

        let worst = self.context.replacement.pick(
            &self.scope_buffer,
            fitnesses.all(),
            REPLACED_PER_EVENT,
            rng,
        );

        let mut children = children.into_iter();
        for &slot in &worst {
            self.population[slot] = children.next().expect("exactly two children");
        }
        fitnesses.replace(&worst, &scores);
    }

    /// Run every mating event and every patient zero sweep that falls due
    /// between them, logging one row every `log_interval` events, row 0
    /// included, and a closing row for a run that ends between them.
    ///
    /// A sweep due at a logged event runs before that row, so the row carries
    /// its evaluations. A run of `n` events ends with
    /// `n.div_ceil(log_interval) + 1` rows, the last carrying the final
    /// evaluation count.
    ///
    /// Errors at the first mating event that leaves too many dead, or at event
    /// 0 for a starting population that has them already.
    fn evolve<F, R>(
        &mut self,
        fitness: &F,
        fitnesses: &mut PopulationFitness,
        rng: &mut R,
    ) -> Result<(), TooManyDead>
    where
        F: Fitness,
        R: Rng + ?Sized,
    {
        let log_interval = self.context.log_interval;
        let mut events_run = 0;

        loop {
            fitnesses.check_dead(self.shared.max_dead_fraction, "mating event", events_run)?;

            let mut sweeps_fit = true;
            while self.sweep_due(events_run) {
                if !self.sweep(events_run, fitness, fitnesses) {
                    sweeps_fit = false;
                    break;
                }
            }

            if events_run % log_interval == 0 {
                self.history
                    .push(generation_stats(events_run, self.evaluations, fitnesses));
            }

            if !sweeps_fit || events_run == self.context.num_mating_events {
                break;
            }
            if let Some(budget) = self.context.max_evaluations
                && self.evaluations + REPLACED_PER_EVENT > budget
            {
                break;
            }
            self.mating_event(fitness, fitnesses, rng);
            events_run += 1;
        }

        if events_run % log_interval != 0 {
            self.history
                .push(generation_stats(events_run, self.evaluations, fitnesses));
        }
        Ok(())
    }

    /// Package the best individual and the accumulated history into an outcome.
    ///
    /// `direction` is stored, not applied: the fitnesses leave here
    /// lower-is-better, and the boundary converts them once.
    fn outcome(&mut self, fitnesses: &[f64], direction: Direction) -> EvolutionOutcome<G> {
        let best = best_index(fitnesses);
        let best_genome = self.population[best].clone();

        EvolutionOutcome {
            best_graph: best_genome.express(&self.shared.genome_context),
            best_fitness_engine: fitnesses[best],
            direction,
            best_genome,
            history: std::mem::take(&mut self.history),
            evaluations: self.evaluations,
            patient_zero_sweeps: std::mem::take(&mut self.patient_zero_sweeps),
        }
    }
}

impl<G: Genome> Evolver<G> for SteadyStateEvolver<G> {
    type TypeContext = SteadyStateContext;

    fn new(
        shared: SharedEvolutionContext<G>,
        type_context: Self::TypeContext,
        population: Vec<G>,
    ) -> Self {
        // The config layer rejects these first, except an interval left to
        // default to a `population_size` of 0, which nothing bounds below.
        assert!(
            type_context.log_interval >= 1,
            "log_interval must be at least 1: it is the mating events between two log rows, \
             and population_size when the config leaves it unset",
        );
        // `Scope::Global` is unchecked here, so a population below
        // `MIN_SCOPE_SIZE` reaches the run and every parent is overwritten by
        // its own children.
        if let Scope::RandomSubset { size } = shared.scope {
            assert!(
                size >= MIN_SCOPE_SIZE,
                "steady-state needs a scope of at least {}, got {}: two parents \
                 and the two individuals they replace must be distinct",
                MIN_SCOPE_SIZE,
                size,
            );
            assert!(
                population.len() >= size,
                "population of {} is smaller than the scope of {}: a scope of \
                 distinct individuals cannot be drawn",
                population.len(),
                size,
            );
        }
        if let Some(budget) = type_context.max_evaluations {
            assert!(
                budget >= population.len(),
                "max_evaluations of {budget} cannot cover scoring the starting \
                 population of {}",
                population.len(),
            );
        }

        Self {
            shared,
            context: type_context,
            population,
            history: Vec::new(),
            scope_buffer: Vec::new(),
            evaluations: 0,
            patient_zero_sweeps: Vec::new(),
        }
    }

    fn run<F: Fitness>(
        &mut self,
        fitness: &F,
        seed: u64,
    ) -> Result<EvolutionOutcome<G>, TooManyDead> {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);

        let scores = score(&self.population, &self.shared.genome_context, fitness);
        let mut fitnesses = PopulationFitness::new(scores);
        self.evaluations = self.population.len();

        self.history.clear();
        self.patient_zero_sweeps.clear();
        self.evolve(fitness, &mut fitnesses, &mut rng)?;
        Ok(self.outcome(fitnesses.all(), fitness.direction()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use rand::SeedableRng;
    use rand::rngs::StdRng;

    use crate::evolver::common::{Crossover, Selection, rank};
    use crate::evolver::replacement::Replacement;
    use crate::evolver::test_support::{
        FavouriteNode, LivingOnly, Mortal, MostNodes, NodeCount, SeedLog, Val, Walk, all_living,
        best_of, finish, mean_of,
    };

    /// Steady-state's scope size. Larger than generational's tournament,
    /// because the two parents and the two individuals they replace must be
    /// distinct.
    const SCOPE_SIZE: usize = 5;

    fn scope() -> Scope {
        Scope::RandomSubset { size: SCOPE_SIZE }
    }

    /// Population of `size` individuals with distinct values, and their scores.
    fn val_evolver(
        size: usize,
        crossover_rate: f64,
        mutation_rate: f64,
    ) -> (SteadyStateEvolver<Val>, PopulationFitness) {
        let population: Vec<Val> = (0..size).map(Val).collect();
        let scores = score(&population, &(), &NodeCount);

        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate,
            mutation_rate,
            max_mutations: 1,
            selection: Selection::Best,
            scope: scope(),
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = SteadyStateContext {
            num_mating_events: 0,
            max_evaluations: None,
            replacement: Replacement::Worst,
            log_interval: size,
            patient_zero_updates: 0,
        };

        (
            SteadyStateEvolver::new(shared, context, population),
            PopulationFitness::new(scores),
        )
    }

    /// A `Walk` evolver whose population starts at `20..20 + size`.
    fn walk_evolver(size: usize, events: usize) -> SteadyStateEvolver<Walk> {
        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate: 0.7,
            mutation_rate: 0.7,
            max_mutations: 1,
            selection: Selection::Best,
            scope: scope(),
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = SteadyStateContext {
            num_mating_events: events,
            max_evaluations: None,
            replacement: Replacement::Worst,
            log_interval: size,
            patient_zero_updates: 0,
        };
        let population = (0..size).map(|i| Walk(i + 20)).collect();
        SteadyStateEvolver::new(shared, context, population)
    }

    /// A `Mortal` evolver in which every child is dead.
    fn mortal_evolver(size: usize, events: usize) -> SteadyStateEvolver<Mortal> {
        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate: 0.0,
            mutation_rate: 1.0,
            max_mutations: 1,
            selection: Selection::Best,
            scope: scope(),
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = SteadyStateContext {
            num_mating_events: events,
            max_evaluations: None,
            replacement: Replacement::Worst,
            log_interval: size,
            patient_zero_updates: 0,
        };
        SteadyStateEvolver::new(shared, context, (0..size).map(Mortal).collect())
    }

    /// The tournament `mating_event` will draw: it is the first thing to consume
    /// the RNG, so an identically seeded mirror reproduces it exactly.
    ///
    /// Steady-state-only, and deliberately: generational draws no tournament whose
    /// membership a test needs to know.
    fn tournament_for(fitnesses: &[f64], seed: u64) -> Vec<usize> {
        let mut mirror = StdRng::seed_from_u64(seed);
        let mut drawn = Vec::new();
        scope().draw_into(fitnesses.len(), &mut drawn, &mut mirror);
        drawn.sort_by(|&a, &b| rank(fitnesses, a, b));
        drawn
    }

    #[test]
    fn a_mating_event_replaces_the_tournaments_two_worst_and_nothing_else() {
        let seed = 12;
        let (mut evolver, mut fitnesses) = val_evolver(10, 0.0, 0.0);
        let before = evolver.population.clone();
        let tournament = tournament_for(fitnesses.all(), seed);

        let mut rng = StdRng::seed_from_u64(seed);
        evolver.mating_event(&NodeCount, &mut fitnesses, &mut rng);

        let replaced = [tournament[SCOPE_SIZE - 1], tournament[SCOPE_SIZE - 2]];
        for (slot, original) in before.iter().enumerate() {
            if !replaced.contains(&slot) {
                assert_eq!(
                    &evolver.population[slot], original,
                    "slot {slot} changed but was not one of the replaced {replaced:?}",
                );
            }
        }

        // With both rates at zero the children are exact copies of the parents.
        assert_eq!(evolver.population[replaced[0]], before[tournament[0]]);
        assert_eq!(evolver.population[replaced[1]], before[tournament[1]]);
    }

    #[test]
    fn the_tournaments_best_is_never_replaced() {
        // Both rates at 1.0 so every child differs from its parent. At lower
        // rates a child can be an exact clone, and writing it back into the
        // best slot would be invisible — the test would pass vacuously.
        let seed = 7;
        let (mut evolver, mut fitnesses) = val_evolver(12, 1.0, 1.0);
        let before = evolver.population.clone();
        let tournament = tournament_for(fitnesses.all(), seed);

        let mut rng = StdRng::seed_from_u64(seed);
        evolver.mating_event(&NodeCount, &mut fitnesses, &mut rng);

        assert_eq!(
            evolver.population[tournament[0]], before[tournament[0]],
            "the tournament's best individual was overwritten",
        );
    }

    #[test]
    fn fitnesses_still_describe_the_population_after_an_event() {
        let (mut evolver, mut fitnesses) = val_evolver(9, 0.7, 0.7);
        let mut rng = StdRng::seed_from_u64(99);

        for _ in 0..25 {
            evolver.mating_event(&NodeCount, &mut fitnesses, &mut rng);

            let recomputed = score(&evolver.population, &(), &NodeCount);
            assert_eq!(
                fitnesses.all(),
                all_living(recomputed),
                "the fitness array drifted out of step with the population",
            );
        }
    }

    #[test]
    fn the_best_individual_never_gets_worse() {
        let (mut evolver, mut fitnesses) = val_evolver(10, 0.9, 0.9);
        let mut rng = StdRng::seed_from_u64(4);
        let mut best = best_of(fitnesses.all());

        for event in 0..50 {
            evolver.mating_event(&NodeCount, &mut fitnesses, &mut rng);
            let now = best_of(fitnesses.all());
            assert!(
                now <= best,
                "best worsened from {best} to {now} at event {event}"
            );
            best = now;
        }
    }

    #[test]
    fn mutation_is_applied_to_the_children() {
        let seed = 3;
        let (mut evolver, mut fitnesses) = val_evolver(10, 0.0, 1.0);
        let before = evolver.population.clone();
        let tournament = tournament_for(fitnesses.all(), seed);

        let mut rng = StdRng::seed_from_u64(seed);
        evolver.mating_event(&NodeCount, &mut fitnesses, &mut rng);

        // No crossover, mutation always: each child is its parent plus 100.
        let replaced = [tournament[SCOPE_SIZE - 1], tournament[SCOPE_SIZE - 2]];
        assert_eq!(
            evolver.population[replaced[0]].0,
            before[tournament[0]].0 + 100
        );
        assert_eq!(
            evolver.population[replaced[1]].0,
            before[tournament[1]].0 + 100
        );
    }

    /// A child has over a hundred nodes, so under `Maximize` it would win
    /// outright if its size were measured.
    #[test]
    fn dead_children_stay_behind_the_worst_living_individual_as_it_changes() {
        for direction in [Direction::Minimize, Direction::Maximize] {
            let mut evolver = mortal_evolver(20, 0);
            let scores = score(&evolver.population, &(), &LivingOnly(direction));
            let mut fitnesses = PopulationFitness::new(scores);

            let mut rng = StdRng::seed_from_u64(6);
            let mut dead_scores = Vec::new();
            for _ in 0..30 {
                evolver.mating_event(&LivingOnly(direction), &mut fitnesses, &mut rng);

                let mut worst_living = f64::NEG_INFINITY;
                for individual in &evolver.population {
                    if individual.0 < Mortal::LIMIT {
                        let oriented = direction.orient((individual.0 + 1) as f64);
                        worst_living = worst_living.max(oriented);
                    }
                }
                let expected = worst_living + 0.1 * worst_living.abs();

                for (slot, individual) in evolver.population.iter().enumerate() {
                    if individual.0 >= Mortal::LIMIT {
                        assert_eq!(fitnesses.all()[slot], expected, "{direction:?}");
                    }
                }
                dead_scores.push(expected);
            }

            // Or a score fixed at birth would pass.
            assert_ne!(dead_scores.first(), dead_scores.last(), "{direction:?}");
            assert_eq!(evolver.evaluations, 60, "a dead child is an evaluation");
        }
    }

    /// The unlimited run says how many are dead after each event, and the
    /// limited one must stop at the first event past its limit and not before.
    #[test]
    fn the_first_mating_event_past_the_dead_limit_stops_the_run() {
        let objective = LivingOnly(Direction::Minimize);
        let mut unlimited = mortal_evolver(10, 40);
        unlimited.context.log_interval = 1;
        let outcome = finish(&mut unlimited, &objective, 8);
        let mut dead_after = Vec::new();
        for row in &outcome.history {
            dead_after.push(row.num_dead);
        }
        assert_eq!(dead_after.len(), 41, "1.0 never stops a run");

        let past_limit = dead_after
            .iter()
            .position(|&dead| dead > 4)
            .expect("the dead pile up");
        assert!(
            dead_after[..past_limit].contains(&4),
            "the run never sat exactly on the limit: {dead_after:?}"
        );

        let mut limited = mortal_evolver(10, 40);
        limited.shared.max_dead_fraction = 0.4;
        let stop = limited.run(&objective, 8).err().expect("over 4 are dead");
        assert_eq!(
            stop,
            TooManyDead {
                unit: "mating event",
                iteration: past_limit,
                num_dead: dead_after[past_limit],
                population_size: 10,
                max_dead_fraction: 0.4,
            }
        );

        let mut shorter = mortal_evolver(10, past_limit - 1);
        shorter.shared.max_dead_fraction = 0.4;
        finish(&mut shorter, &objective, 8);

        let mut born_dead = mortal_evolver(10, 40);
        born_dead.shared.max_dead_fraction = 0.4;
        born_dead.population[..5].fill(Mortal(100));
        let stop = born_dead.run(&objective, 8).err().expect("5 start dead");
        assert_eq!((stop.iteration, stop.num_dead), (0, 5));
    }

    #[test]
    fn the_logged_statistics_leave_the_dead_out() {
        // Ten events end on a logging interval; thirteen add a closing row.
        for events in [10, 13] {
            let mut evolver = mortal_evolver(10, events);
            let outcome = finish(&mut evolver, &LivingOnly(Direction::Minimize), 8);

            let mut living = Vec::new();
            for individual in &evolver.population {
                if individual.0 < Mortal::LIMIT {
                    living.push((individual.0 + 1) as f64);
                }
            }
            assert!(living.len() < 10, "nobody died");

            let last = outcome.history.last().expect("row 0 is always logged");
            assert_eq!(last.mean_fitness, mean_of(&living), "{events} events");
            assert_eq!(last.num_dead, 10 - living.len(), "{events} events");
        }
    }

    #[test]
    #[should_panic(expected = "scope of at least 4")]
    fn a_scope_too_small_to_separate_roles_is_rejected_at_construction() {
        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate: 0.5,
            mutation_rate: 0.5,
            max_mutations: 1,
            selection: Selection::Best,
            scope: Scope::RandomSubset { size: 3 },
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = SteadyStateContext {
            num_mating_events: 0,
            max_evaluations: None,
            replacement: Replacement::Worst,
            log_interval: 10,
            patient_zero_updates: 0,
        };
        SteadyStateEvolver::new(shared, context, (0..10).map(Val).collect());
    }

    #[test]
    #[should_panic(expected = "is smaller than the scope")]
    fn a_population_smaller_than_the_scope_is_rejected_at_construction() {
        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate: 0.5,
            mutation_rate: 0.5,
            max_mutations: 1,
            selection: Selection::Best,
            scope: scope(),
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = SteadyStateContext {
            num_mating_events: 0,
            max_evaluations: None,
            replacement: Replacement::Worst,
            log_interval: 3,
            patient_zero_updates: 0,
        };
        SteadyStateEvolver::new(shared, context, (0..3).map(Val).collect());
    }

    #[test]
    fn the_same_seed_reproduces_a_run_exactly() {
        let mut a = walk_evolver(12, 200);
        let mut b = walk_evolver(12, 200);

        let first = finish(&mut a, &NodeCount, 2026);
        let second = finish(&mut b, &NodeCount, 2026);

        assert_eq!(first.best_genome, second.best_genome);
        assert_eq!(first.best_fitness_engine, second.best_fitness_engine);
        assert_eq!(first.best_graph, second.best_graph);
        assert_eq!(first.history.len(), second.history.len());
        for (x, y) in first.history.iter().zip(&second.history) {
            assert_eq!(x.iteration, y.iteration);
            assert_eq!(x.best_fitness, y.best_fitness);
            assert_eq!(x.mean_fitness, y.mean_fitness);
            assert_eq!(x.std_dev, y.std_dev);
        }
    }

    #[test]
    fn different_seeds_produce_different_runs() {
        let mut a = walk_evolver(12, 200);
        let mut b = walk_evolver(12, 200);

        let first = finish(&mut a, &NodeCount, 1);
        let second = finish(&mut b, &NodeCount, 999);

        let mut histories_match = true;
        for (x, y) in first.history.iter().zip(&second.history) {
            if x.mean_fitness != y.mean_fitness {
                histories_match = false;
                break;
            }
        }
        assert!(!histories_match, "two seeds produced identical histories");
    }

    /// The run must finish at or under the budget, and close enough to it that
    /// two population sizes given one budget have spent the same effort.
    #[test]
    fn a_budget_stops_the_run_before_the_event_that_would_pass_it() {
        // An exact fit, which a stop one event early misses, and a budget one
        // over it, which a stop one event late passes.
        for (size, events, budget, expected) in [
            (250, usize::MAX, 5000, 5000),
            (1000, usize::MAX, 5001, 5000),
            // The count binds first when it is the smaller limit.
            (10, 5, 1000, 20),
        ] {
            let mut evolver = walk_evolver(size, events);
            evolver.context.max_evaluations = Some(budget);
            let outcome = finish(&mut evolver, &NodeCount, 9);

            assert_eq!(
                outcome.evaluations, expected,
                "population {size}, budget {budget}"
            );
            let last = outcome.history.last().expect("row 0 is always logged");
            assert_eq!(
                last.evaluations, expected,
                "population {size}, budget {budget}"
            );
        }
    }

    /// Every batch is checked for the node it ran under, so a sweep that left
    /// a candidate's node in place, or never set the winner, fails here.
    #[test]
    fn two_sweeps_choose_at_the_start_and_halfway_and_every_later_batch_uses_the_choice() {
        // Walk(20) is the first individual, so a sweep tries nodes 0..21 and
        // costs 22 batches of 8. A tie can replace it, so the seed is one
        // where the first slot holds a Walk(20) again by the halfway sweep.
        let network_size = 21;
        let sweep = |iteration, evaluations, node| PatientZeroSweep {
            iteration,
            evaluations,
            node,
        };
        // Each sweep's node, and the mating events run under it.
        for (events, budget, plan, expected_sweeps, expected_evaluations) in [
            (
                40,
                None,
                vec![(3, 20), (7, 20)],
                vec![sweep(0, 8, 3), sweep(20, 224, 7)],
                440,
            ),
            // Halfway is 224 evaluations, reached after 20 events.
            (
                usize::MAX,
                Some(448),
                vec![(3, 20), (7, 24)],
                vec![sweep(0, 8, 3), sweep(20, 224, 7)],
                448,
            ),
            // Halfway has passed when the first sweep ends at 184, and a second
            // would reach 360: the run ends before it, with no event run.
            (
                usize::MAX,
                Some(300),
                vec![(3, 0)],
                vec![sweep(0, 8, 3)],
                184,
            ),
        ] {
            let mut evolver = walk_evolver(8, events);
            evolver.context.max_evaluations = budget;
            evolver.context.patient_zero_updates = 2;
            let fitness = FavouriteNode {
                before: 3,
                after: 7,
                // An event batch between the two sweeps.
                switch_at: 28,
                node: AtomicUsize::new(usize::MAX),
                batches: Mutex::new(Vec::new()),
            };

            let outcome = finish(&mut evolver, &fitness, 4);

            let mut expected_batches = vec![usize::MAX];
            for (node, events_under_it) in plan {
                expected_batches.extend(0..network_size);
                expected_batches.extend(std::iter::repeat_n(node, events_under_it + 1));
            }
            assert_eq!(
                *fitness.batches.lock().unwrap(),
                expected_batches,
                "budget {budget:?}"
            );
            assert_eq!(
                outcome.patient_zero_sweeps, expected_sweeps,
                "budget {budget:?}"
            );
            assert_eq!(
                outcome.evaluations, expected_evaluations,
                "budget {budget:?}"
            );

            let events_run = outcome.history.last().unwrap().iteration;
            assert_eq!(outcome.history.len(), events_run.div_ceil(8) + 1);
            assert_eq!(
                outcome.history.last().unwrap().evaluations,
                expected_evaluations,
                "budget {budget:?}"
            );
        }
    }

    #[test]
    fn every_network_gets_a_seed_of_its_own_wherever_it_is_scored() {
        let mut evolver = walk_evolver(8, 4);
        evolver.context.patient_zero_updates = 1;
        let fitness = SeedLog::default();

        finish(&mut evolver, &fitness, 4);

        // The starting population, then a sweep over the 21 nodes of Walk(20),
        // the rescore under its choice, and two children an event.
        let batch_sizes = [vec![8; 1 + 21 + 1], vec![2; 4]].concat();
        let mut expected = Vec::new();
        let mut next_seed = 0;
        for size in batch_sizes {
            expected.push((next_seed..next_seed + size).collect::<Vec<usize>>());
            next_seed += size;
        }
        assert_eq!(*fitness.batches.lock().unwrap(), expected);
    }

    /// The load-time warning reports where a run ends from this replay, so a
    /// replay that drifts from the evolver tells the user the wrong place.
    #[test]
    fn the_budget_replay_ends_where_a_swept_run_ends() {
        // A sweep of the 21-node Walk population costs 176 evaluations.
        for (updates, budget, ends_at_a_sweep) in [
            (2, 300, true),
            (2, 448, false),
            (1, 184, true),
            (1, 186, false),
            (3, 500, true),
            (3, 1000, false),
        ] {
            let mut evolver = walk_evolver(8, usize::MAX);
            evolver.context.max_evaluations = Some(budget);
            evolver.context.patient_zero_updates = updates;
            let outcome = finish(&mut evolver, &NodeCount, 4);
            let events_run = outcome.history.last().unwrap().iteration;

            let replay = budget_ends_at_sweep(8, 21, updates, budget);
            assert_eq!(replay.is_some(), ends_at_a_sweep, "{updates}, {budget}");
            match replay {
                Some(end) => {
                    assert_eq!(end.sweeps_run, outcome.patient_zero_sweeps.len());
                    assert_eq!(end.mating_events, events_run, "{updates}, {budget}");
                    assert_eq!(end.evaluations, outcome.evaluations, "{updates}, {budget}");
                }
                None => {
                    let last = outcome.patient_zero_sweeps.last().unwrap();
                    assert_eq!(outcome.patient_zero_sweeps.len(), updates);
                    assert!(last.iteration < events_run, "{updates}, {budget}");
                }
            }
        }
    }

    #[test]
    fn the_starting_population_is_row_zero_then_one_per_log_interval_events() {
        let population_size = 10;
        // The population size is the default interval; 3 is not a divisor of it.
        for interval in [population_size, 3] {
            for events in [0, 9, 10, 25, 60] {
                let mut evolver = walk_evolver(population_size, events);
                evolver.context.log_interval = interval;
                let outcome = finish(&mut evolver, &NodeCount, 5);

                assert_eq!(
                    outcome.history.len(),
                    events.div_ceil(interval) + 1,
                    "{events} events, one row every {interval}",
                );
                // Rows are stamped with the event number they summarize,
                // starting at 0 for the population before any breeding; a
                // closing row carries the last event when it falls between
                // intervals.
                for (row, i) in outcome.history.iter().zip(0..) {
                    assert_eq!(row.iteration, (i * interval).min(events));
                    // The starting population, then two children per event.
                    assert_eq!(row.evaluations, population_size + 2 * row.iteration);
                }
                assert_eq!(outcome.evaluations, population_size + 2 * events);
            }
        }
    }

    #[test]
    fn the_logged_best_never_worsens_across_a_run() {
        let mut evolver = walk_evolver(10, 500);
        let outcome = finish(&mut evolver, &NodeCount, 77);

        assert!(outcome.history.len() > 1, "need rows to compare");
        for pair in outcome.history.windows(2) {
            assert!(
                pair[1].best_fitness <= pair[0].best_fitness,
                "best worsened from {} to {}",
                pair[0].best_fitness,
                pair[1].best_fitness,
            );
        }
    }

    #[test]
    fn the_outcome_reports_the_actual_best_and_its_graph() {
        let mut evolver = walk_evolver(10, 300);
        let outcome = finish(&mut evolver, &NodeCount, 31);

        // Nothing in the final population may beat the reported best.
        let finals = score(&evolver.population, &(), &NodeCount);
        let best = best_of(&all_living(finals));
        assert_eq!(outcome.best_fitness_engine, best);

        // The graph must be the winner's expression, not a stale or default one.
        assert_eq!(outcome.best_graph, outcome.best_genome.express(&()));
        assert_eq!(outcome.best_graph.num_nodes, outcome.best_genome.0 + 1);
    }

    #[test]
    fn a_run_actually_improves_the_population() {
        // The point of the whole thing. Without this, an `evolve` that never
        // breeds still satisfies almost every other test here.
        let mut evolver = walk_evolver(10, 500);
        let before = score(&evolver.population, &(), &NodeCount);
        let before = all_living(before);
        let best_before = best_of(&before);
        let mean_before = mean_of(&before);

        let outcome = finish(&mut evolver, &NodeCount, 2024);

        let after = score(&evolver.population, &(), &NodeCount);
        let mean_after = mean_of(&all_living(after));

        assert!(
            outcome.best_fitness_engine < best_before,
            "best did not improve: {best_before} -> {}",
            outcome.best_fitness_engine,
        );
        assert!(
            mean_after < mean_before,
            "population mean did not improve: {mean_before} -> {mean_after}",
        );
    }

    #[test]
    fn a_run_of_zero_events_returns_the_starting_population() {
        let mut evolver = walk_evolver(8, 0);
        let before = evolver.population.clone();
        let outcome = finish(&mut evolver, &NodeCount, 3);

        assert_eq!(evolver.population, before);
        // Walk(20) is the fittest starting individual; its graph has 21 nodes.
        assert_eq!(outcome.best_fitness_engine, 21.0);

        // Even with no events the starting state is logged, so a log is never
        // empty and always says where the run began.
        assert_eq!(outcome.history.len(), 1);
        assert_eq!(outcome.history[0].iteration, 0);
        assert_eq!(outcome.history[0].best_fitness, 21.0);
    }

    /// The outcome leaves the engine unconverted, and carries the direction the
    /// boundary needs to convert it. Every other test here uses a minimizing
    /// objective, where orientation is the identity and this is invisible.
    ///
    /// `Walk(20..=27)` is the starting population, so the best under `Maximize`
    /// is 28 nodes — converted to lower-is-better, -28.0. Reinstating a
    /// conversion in `outcome` makes this 28.0 and fails.
    #[test]
    fn the_outcome_stays_engine_oriented_and_carries_the_direction() {
        let mut evolver = walk_evolver(8, 0);
        let outcome = finish(&mut evolver, &MostNodes, 3);

        assert_eq!(outcome.best_fitness_engine, -28.0);
        assert_eq!(outcome.history[0].best_fitness, -28.0);

        // The direction is what makes the value recoverable at the boundary.
        assert_eq!(outcome.direction, Direction::Maximize);
        assert_eq!(outcome.direction.orient(outcome.best_fitness_engine), 28.0);
    }

    /// Pins a whole seeded run, slot by slot.
    ///
    /// This is a regression oracle, not a behaviour test: it exists so that a
    /// refactor which reorders what the RNG is asked for — or how many times —
    /// fails loudly instead of quietly producing a different search. Nothing
    /// here asserts the numbers are *good*, only that they are what a run at
    /// this seed has always produced.
    #[test]
    fn a_seeded_run_reproduces_slot_for_slot() {
        let mut evolver = walk_evolver(8, 40);
        let outcome = finish(&mut evolver, &NodeCount, 20_260_820);

        let mut values = Vec::with_capacity(evolver.population.len());
        for individual in &evolver.population {
            values.push(individual.0);
        }
        assert_eq!(
            values,
            vec![11, 11, 10, 11, 11, 10, 10, 11],
            "final population"
        );

        let mut log = Vec::with_capacity(outcome.history.len());
        for row in &outcome.history {
            log.push((row.iteration, row.best_fitness, row.mean_fitness));
        }
        assert_eq!(
            log,
            vec![
                (0, 21.0, 24.5),
                (8, 20.0, 21.25),
                (16, 18.0, 19.25),
                (24, 16.0, 17.0),
                (32, 12.0, 13.375),
                (40, 11.0, 11.625)
            ],
            "history"
        );

        assert_eq!(outcome.best_fitness_engine, 11.0, "best fitness");
    }
}
