//! Generational evolution: the whole population is replaced each generation,
//! carrying a configurable number of elites forward unchanged.

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

use super::common::{
    PopulationFitness, Randomness, best_index, breed_pair, express_and_score, generation_stats,
    rank_by_index,
};
use super::{
    EvolutionOutcome, Evolver, GenerationStats, GenerationalContext, SharedEvolutionContext,
    TooManyDead,
};
use crate::fitness::{Direction, Fitness};
use crate::genomes::Genome;
use crate::graph::Graph;

/// Evolves a population one full generation at a time for a fixed number of
/// generations.
pub struct GenerationalEvolver<G: Genome> {
    shared: SharedEvolutionContext<G>,
    context: GenerationalContext,
    population: Vec<G>,
    history: Vec<GenerationStats>,
}

impl<G: Genome> GenerationalEvolver<G> {
    /// Produce the next generation: `context.elite_count` elites copied
    /// forward, the rest bred from selected parents.
    fn advance_generation<R>(&mut self, fitnesses: &[f64], rng: &mut R)
    where
        R: Rng + ?Sized,
    {
        let population_size = self.population.len();
        let mut next = Vec::with_capacity(population_size);

        if self.context.elite_count > 0 {
            let mut by_rank: Vec<usize> = (0..population_size).collect();
            by_rank.sort_by(|&a, &b| rank_by_index(fitnesses, a, b));
            for &slot in &by_rank[..self.context.elite_count] {
                next.push(self.population[slot].clone());
            }
        }

        let mut scope = Vec::with_capacity(population_size);
        while next.len() < population_size {
            self.shared
                .scope
                .draw_into(population_size, &mut scope, rng);
            let pair = self.shared.selection.pick(&scope, fitnesses, 2, rng);

            let mut first = self.population[pair[0]].clone();
            let mut second = self.population[pair[1]].clone();

            breed_pair(&mut first, &mut second, &self.shared, rng);

            // Both children are bred whether or not the second is kept, so an
            // odd fill count consumes the same randomness as an even one.
            next.push(first);
            if next.len() < population_size {
                next.push(second);
            }
        }

        self.population = next;
    }

    /// Express and score the whole population under one draw: a generation is
    /// ranked only against itself.
    fn score<F: Fitness>(&self, fitness: &F) -> (Vec<Graph>, Vec<Option<f64>>) {
        express_and_score(
            &self.population,
            &self.shared.genome_context,
            fitness,
            Randomness::SharedByBatch,
        )
    }

    /// Package the best of the final population, and the accumulated history,
    /// into an outcome. Drains `self.history`.
    ///
    /// `graphs` and `fitnesses` must be one scoring pass of the same
    /// population: the winner's graph is taken from `graphs` by index, so a
    /// stale pair reports someone else's graph. `direction` is stored, not
    /// applied — the outcome leaves lower-is-better.
    fn outcome(
        &mut self,
        mut graphs: Vec<Graph>,
        fitnesses: &[f64],
        direction: Direction,
        evaluations: usize,
    ) -> EvolutionOutcome<G> {
        let best = best_index(fitnesses);

        EvolutionOutcome {
            best_genome: self.population[best].clone(),
            best_graph: graphs.swap_remove(best),
            best_fitness_engine: fitnesses[best],
            direction,
            history: std::mem::take(&mut self.history),
            evaluations,
            patient_zero_sweeps: Vec::new(),
        }
    }
}

impl<G: Genome> Evolver<G> for GenerationalEvolver<G> {
    type TypeContext = GenerationalContext;

    /// Panics unless `elite_count` is smaller than the population: otherwise
    /// every slot is an elite and nothing breeds.
    fn new(
        shared: SharedEvolutionContext<G>,
        type_context: Self::TypeContext,
        population: Vec<G>,
    ) -> Self {
        assert!(
            type_context.elite_count < population.len(),
            "elite_count {} must be smaller than the population of {}: every \
             slot would be filled by an elite and nothing would breed",
            type_context.elite_count,
            population.len(),
        );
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
        }
    }

    /// Score, log, advance — `num_generations` times, then report the best.
    ///
    /// The starting population is scored and logged as generation 0, so
    /// `history.len() == num_generations + 1`.
    ///
    /// Every individual is rescored every generation, elites included: under a
    /// stochastic objective an elite's recorded fitness moves while its genome
    /// does not.
    ///
    /// Errors at the first generation that leaves too many dead, the starting
    /// population included.
    fn run<F: Fitness>(
        &mut self,
        fitness: &F,
        seed: u64,
    ) -> Result<EvolutionOutcome<G>, TooManyDead> {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);

        let (mut graphs, scores) = self.score(fitness);
        let mut fitnesses = PopulationFitness::new(scores);
        fitnesses.check_dead(self.shared.max_dead_fraction, "generation", 0)?;
        let mut evaluations = self.population.len();

        self.history.clear();
        self.history
            .push(generation_stats(0, evaluations, &fitnesses));

        for generation in 1..=self.context.num_generations {
            if let Some(budget) = self.context.max_evaluations
                && evaluations + self.population.len() > budget
            {
                break;
            }
            self.advance_generation(fitnesses.all(), &mut rng);

            let scored = self.score(fitness);
            graphs = scored.0;
            fitnesses.replace_all(scored.1);
            fitnesses.check_dead(self.shared.max_dead_fraction, "generation", generation)?;
            evaluations += self.population.len();

            self.history
                .push(generation_stats(generation, evaluations, &fitnesses));
        }

        Ok(self.outcome(graphs, fitnesses.all(), fitness.direction(), evaluations))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use crate::evolver::common::{Crossover, Selection};
    use crate::evolver::scope::Scope;
    use crate::evolver::test_support::{
        LivingOnly, Mortal, MostNodes, NodeCount, SeedLog, Val, Walk, all_living, best_of, finish,
        mean_of,
    };
    use crate::graph::Graph;

    /// A stochastic objective, in the only way a test can check deterministically:
    /// the same graph scores one higher on every second scoring pass. That is what
    /// makes "elites are rescored" observable — an unchanged genome whose recorded
    /// fitness still moves.
    ///
    /// Generational-only, and deliberately: steady-state carries no elites, so it
    /// has no unchanged genome to watch a fitness move under.
    struct Alternating {
        passes: AtomicUsize,
    }

    impl Fitness for Alternating {
        fn evaluate(&self, graph: &Graph) -> f64 {
            graph.num_nodes as f64
        }

        // Overridden rather than left to the default rayon fan-out: the counter
        // has to advance once per generation, not once per individual.
        fn evaluate_batch(&self, graphs: &[Graph]) -> Vec<f64> {
            let pass = self.passes.fetch_add(1, AtomicOrdering::SeqCst);
            let bump = (pass % 2) as f64;

            let mut scores = Vec::with_capacity(graphs.len());
            for graph in graphs {
                scores.push(graph.num_nodes as f64 + bump);
            }
            scores
        }
    }

    /// Generational's tournament size. Steady-state uses a larger one because it
    /// needs the two parents and the two individuals they replace to be distinct;
    /// generational samples with replacement and has no such floor.
    const TOURNAMENT_SIZE: usize = 3;

    fn selection() -> Selection {
        Selection::Tournament {
            tournament_size: TOURNAMENT_SIZE,
        }
    }

    /// A `Val` evolver over the given starting values.
    fn val_evolver(
        values: &[usize],
        elite_count: usize,
        num_generations: usize,
        crossover_rate: f64,
        mutation_rate: f64,
        max_mutations: usize,
    ) -> GenerationalEvolver<Val> {
        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate,
            mutation_rate,
            max_mutations,
            selection: selection(),
            scope: Scope::Global,
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = GenerationalContext {
            num_generations,
            max_evaluations: None,
            elite_count,
        };
        let population = values.iter().map(|&v| Val(v)).collect();
        GenerationalEvolver::new(shared, context, population)
    }

    /// A `Walk` evolver whose population starts at `20..20 + size`.
    fn walk_evolver(size: usize, num_generations: usize) -> GenerationalEvolver<Walk> {
        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate: 0.7,
            mutation_rate: 0.7,
            max_mutations: 1,
            selection: selection(),
            scope: Scope::Global,
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = GenerationalContext {
            num_generations,
            max_evaluations: None,
            elite_count: 1,
        };
        let population = (0..size).map(|i| Walk(i + 20)).collect();
        GenerationalEvolver::new(shared, context, population)
    }

    /// A `Mortal` evolver in which every bred child is dead.
    fn mortal_evolver(elite_count: usize, num_generations: usize) -> GenerationalEvolver<Mortal> {
        let shared = SharedEvolutionContext {
            genome_context: (),
            crossover_rate: 0.0,
            mutation_rate: 1.0,
            max_mutations: 1,
            selection: selection(),
            scope: Scope::Global,
            crossover: Crossover::TwoPoint,
            max_dead_fraction: 1.0,
        };
        let context = GenerationalContext {
            num_generations,
            max_evaluations: None,
            elite_count,
        };
        let population = (0..8).map(Mortal).collect();
        GenerationalEvolver::new(shared, context, population)
    }

    /// A child has over a hundred nodes, so under `Maximize` it would win
    /// outright if its size were measured.
    #[test]
    fn dead_children_lose_to_the_elites_and_stay_out_of_the_statistics() {
        // The two elites: nodes 1 and 2 minimizing, 8 and 7 maximizing.
        for (direction, best, mean) in [
            (Direction::Minimize, 1.0, 1.5),
            (Direction::Maximize, -8.0, -7.5),
        ] {
            let mut evolver = mortal_evolver(2, 3);
            let outcome = finish(&mut evolver, &LivingOnly(direction), 5);

            assert_eq!(outcome.history[0].num_dead, 0);
            for row in &outcome.history[1..] {
                assert_eq!(row.best_fitness, best, "{direction:?}");
                assert_eq!(row.mean_fitness, mean, "{direction:?}");
                assert_eq!(row.std_dev, 0.5, "{direction:?}");
                assert_eq!(row.num_dead, 6, "{direction:?}");
            }
            assert_eq!(outcome.best_fitness_engine, best);
            // A dead child is still an evaluation.
            assert_eq!(outcome.evaluations, 8 * 4);
        }
    }

    /// Every child is dead, so the elites are the whole living population.
    #[test]
    fn a_generation_with_one_more_dead_than_the_limit_stops_the_run() {
        // Six of eight dead is exactly the limit, and seven is past it.
        let mut on_the_limit = mortal_evolver(2, 3);
        on_the_limit.shared.max_dead_fraction = 0.75;
        let outcome = finish(&mut on_the_limit, &LivingOnly(Direction::Minimize), 5);
        assert_eq!(outcome.history[3].num_dead, 6);

        let mut past_it = mortal_evolver(1, 3);
        past_it.shared.max_dead_fraction = 0.75;
        let stop = past_it
            .run(&LivingOnly(Direction::Minimize), 5)
            .err()
            .expect("seven of eight are dead");
        assert_eq!(
            stop.to_string(),
            "stopped at generation 1: 7 of 8 individuals are dead, more than \
             max_dead_fraction = 0.75 allows"
        );

        let mut born_dead = mortal_evolver(2, 3);
        born_dead.shared.max_dead_fraction = 0.75;
        born_dead.population[..7].fill(Mortal(100));
        let stop = born_dead
            .run(&LivingOnly(Direction::Minimize), 5)
            .err()
            .expect("seven start dead");
        assert_eq!((stop.iteration, stop.num_dead), (0, 7));
    }

    #[test]
    fn a_max_dead_fraction_of_one_goes_on_when_a_whole_generation_is_dead() {
        let mut evolver = mortal_evolver(0, 3);
        let outcome = finish(&mut evolver, &LivingOnly(Direction::Minimize), 5);

        // The starting population's worst is 8 nodes, and nobody after it lives.
        let dead = 8.0 + 0.1 * 8.0;
        assert_eq!(outcome.history.len(), 4);
        for row in &outcome.history[1..] {
            assert_eq!(row.best_fitness, dead);
            assert_eq!(row.num_dead, 8);
        }
        assert_eq!(outcome.best_fitness_engine, dead);
    }

    #[test]
    #[should_panic(expected = "elite_count 8 must be smaller than the population of 8")]
    fn an_elite_count_that_fills_the_population_is_rejected_at_construction() {
        // Every slot an elite means nothing ever breeds: the run would be a
        // fixed point that reads as a broken fitness function.
        val_evolver(&[0, 1, 2, 3, 4, 5, 6, 7], 8, 10, 0.5, 0.5, 1);
    }

    #[test]
    fn the_elites_carried_forward_are_the_best_of_the_previous_generation() {
        // Deliberately unsorted, so carrying "the first two" rather than "the
        // best two" fails. Mutation is certain and adds 100, so every bred child
        // is unmistakably not an elite.
        let mut evolver = val_evolver(&[5, 3, 9, 1, 7, 2], 2, 1, 0.0, 1.0, 1);
        finish(&mut evolver, &NodeCount, 4);

        assert_eq!(evolver.population[0], Val(1), "best elite");
        assert_eq!(evolver.population[1], Val(2), "second-best elite");
        for (slot, individual) in evolver.population.iter().enumerate().skip(2) {
            assert!(
                individual.0 >= 100,
                "slot {slot} holds {individual:?}, which was never bred",
            );
        }
    }

    #[test]
    fn every_slot_is_filled_whether_the_fill_count_is_odd_or_even() {
        // Crossover yields two children, so an odd number of slots to fill means
        // the last pair contributes one child and the other is discarded.
        // elite_count 2 over 9 leaves 7 to fill; over 10 it leaves 8.
        for size in [9, 10] {
            let values: Vec<usize> = (0..size).collect();
            let mut evolver = val_evolver(&values, 2, 3, 0.5, 1.0, 1);
            finish(&mut evolver, &NodeCount, 11);

            assert_eq!(
                evolver.population.len(),
                size,
                "a population of {size} did not come back whole",
            );
        }
    }

    #[test]
    fn children_take_one_to_max_mutations_through_the_shared_helper() {
        // Val adds 100 per mutation and the starting values are below 100, so a
        // child's value splits cleanly: hundreds are the mutation count, units
        // are the parent it came from. Certain mutation, no crossover.
        let mut evolver = val_evolver(&[0, 1, 2, 3, 4], 1, 1, 0.0, 1.0, 3);
        finish(&mut evolver, &NodeCount, 8);

        for individual in evolver.population.iter().skip(1) {
            let mutations = individual.0 / 100;
            let parent = individual.0 % 100;

            assert!(
                (1..=3).contains(&mutations),
                "{individual:?} took {mutations} mutations, max_mutations was 3",
            );
            assert!(
                parent < 5,
                "{individual:?} came from no starting individual"
            );
        }
    }

    #[test]
    fn elites_survive_as_genomes_while_their_recorded_fitness_moves() {
        // The elite genomes are copied forward untouched, but they are rescored
        // with everyone else — so under a stochastic objective their numbers move
        // while they themselves do not.
        let objective = Alternating {
            passes: AtomicUsize::new(0),
        };
        let mut evolver = val_evolver(&[0, 1, 2, 3, 4, 5, 6, 7], 2, 1, 0.0, 1.0, 1);
        let outcome = finish(&mut evolver, &objective, 6);

        // Unchanged as genomes.
        assert_eq!(evolver.population[0], Val(0));
        assert_eq!(evolver.population[1], Val(1));

        // Val(0) is the best individual in both generations, and it is the same
        // genome throughout — but the second scoring pass adds one, so an
        // implementation that carried the old score forward would report 1.0.
        assert_eq!(outcome.history[0].best_fitness, 1.0);
        assert_eq!(outcome.history[1].best_fitness, 2.0);
        assert_eq!(outcome.best_genome, Val(0));
        assert_eq!(outcome.best_fitness_engine, 2.0);
    }

    #[test]
    fn every_generation_shares_one_seed_and_the_next_gets_another() {
        let mut evolver = walk_evolver(6, 3);
        let fitness = SeedLog::default();

        finish(&mut evolver, &fitness, 4);

        let expected = vec![vec![0; 6], vec![1; 6], vec![2; 6], vec![3; 6]];
        assert_eq!(*fitness.batches.lock().unwrap(), expected);
    }

    #[test]
    fn a_budget_stops_the_run_before_the_generation_that_would_pass_it() {
        // 50 fits the starting population and four generations of ten exactly,
        // and 55 leaves the fifth, which would reach 60, unaffordable.
        for (generations, budget, expected) in
            [(usize::MAX, 50, 50), (usize::MAX, 55, 50), (2, 1000, 30)]
        {
            let mut evolver = walk_evolver(10, generations);
            evolver.context.max_evaluations = Some(budget);
            let outcome = finish(&mut evolver, &NodeCount, 9);

            assert_eq!(outcome.evaluations, expected, "budget {budget}");
            assert_eq!(outcome.history.len(), expected / 10);
        }
    }

    #[test]
    fn the_starting_population_is_generation_zero_and_every_generation_is_logged() {
        for generations in [0, 1, 5, 20] {
            let mut evolver = walk_evolver(10, generations);
            let outcome = finish(&mut evolver, &NodeCount, 5);

            assert_eq!(
                outcome.history.len(),
                generations + 1,
                "{generations} generations",
            );
            for (row, i) in outcome.history.iter().zip(0..) {
                assert_eq!(row.iteration, i);
                // Every generation rescores the whole population, elites included.
                assert_eq!(row.evaluations, 10 * (i + 1));
            }
            assert_eq!(outcome.evaluations, 10 * (generations + 1));
            // Row 0 is the population before any breeding: Walk(20..30), so the
            // best expresses 21 nodes.
            assert_eq!(outcome.history[0].best_fitness, 21.0);
        }
    }

    #[test]
    fn a_run_of_zero_generations_returns_the_starting_population() {
        let mut evolver = walk_evolver(8, 0);
        let before = evolver.population.clone();
        let outcome = finish(&mut evolver, &NodeCount, 3);

        assert_eq!(evolver.population, before);
        assert_eq!(outcome.best_fitness_engine, 21.0);
        assert_eq!(outcome.history.len(), 1);
    }

    #[test]
    fn the_same_seed_reproduces_a_run_exactly() {
        let mut a = walk_evolver(12, 40);
        let mut b = walk_evolver(12, 40);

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
        let mut a = walk_evolver(12, 40);
        let mut b = walk_evolver(12, 40);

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

    #[test]
    fn a_run_actually_improves_the_population() {
        // The point of the whole thing. Without this, an `advance_generation`
        // that never breeds still satisfies most of the tests above.
        let mut evolver = walk_evolver(10, 60);
        let (_, before) = evolver.score(&NodeCount);
        let before = all_living(before);
        let best_before = best_of(&before);
        let mean_before = mean_of(&before);

        let outcome = finish(&mut evolver, &NodeCount, 2024);

        let (_, after) = evolver.score(&NodeCount);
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
    fn the_logged_best_never_worsens_while_an_elite_is_carried() {
        // elite_count is 1 here and the objective is deterministic, so the best
        // individual is copied forward every generation and cannot be lost.
        let mut evolver = walk_evolver(10, 60);
        let outcome = finish(&mut evolver, &NodeCount, 77);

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
        let mut evolver = walk_evolver(10, 30);
        let outcome = finish(&mut evolver, &NodeCount, 31);

        // Nothing in the final population may beat the reported best.
        let (_, finals) = evolver.score(&NodeCount);
        assert_eq!(outcome.best_fitness_engine, best_of(&all_living(finals)));

        // The graph must be the winner's expression, not a stale one from an
        // earlier generation — `outcome` moves it out of the final scoring pass.
        assert_eq!(outcome.best_graph, outcome.best_genome.express(&()));
        assert_eq!(outcome.best_graph.num_nodes, outcome.best_genome.0 + 1);
    }

    /// The outcome leaves the engine unconverted and carries the direction the
    /// boundary needs. Every other test here minimizes, where orientation is the
    /// identity and this is invisible.
    ///
    /// `Walk(20..=27)` is the starting population, so the best under `Maximize`
    /// is 28 nodes — converted to lower-is-better, -28.0.
    #[test]
    fn the_outcome_stays_engine_oriented_and_carries_the_direction() {
        let mut evolver = walk_evolver(8, 0);
        let outcome = finish(&mut evolver, &MostNodes, 3);

        assert_eq!(outcome.best_fitness_engine, -28.0);
        assert_eq!(outcome.history[0].best_fitness, -28.0);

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
        let mut evolver = walk_evolver(8, 20);
        let outcome = finish(&mut evolver, &NodeCount, 20_260_820);

        let mut values = Vec::with_capacity(evolver.population.len());
        for individual in &evolver.population {
            values.push(individual.0);
        }
        assert_eq!(values, vec![2, 3, 1, 2, 2, 3, 3, 1], "final population");

        let mut log = Vec::with_capacity(outcome.history.len());
        for row in &outcome.history {
            log.push((row.iteration, row.best_fitness, row.mean_fitness));
        }
        assert_eq!(
            log,
            vec![
                (0, 21.0, 24.5),
                (1, 20.0, 21.625),
                (2, 19.0, 20.5),
                (3, 18.0, 19.125),
                (4, 17.0, 18.125),
                (5, 16.0, 17.125),
                (6, 15.0, 16.5),
                (7, 14.0, 15.25),
                (8, 14.0, 14.5),
                (9, 13.0, 14.0),
                (10, 12.0, 12.75),
                (11, 11.0, 12.25),
                (12, 10.0, 12.0),
                (13, 9.0, 10.5),
                (14, 8.0, 9.5),
                (15, 7.0, 9.25),
                (16, 6.0, 8.125),
                (17, 5.0, 6.375),
                (18, 4.0, 5.25),
                (19, 3.0, 4.125),
                (20, 2.0, 3.125)
            ],
            "history"
        );

        assert_eq!(outcome.best_fitness_engine, 2.0, "best fitness");
    }
}
