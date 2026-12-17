//! Driving the SDA genome under the steady-state strategy, and building the
//! two objectives that need more than a parameter block.
//!
//! Run it with:
//!
//! ```text
//! cargo run -p graph-evolution-tool --example sda_steady_state
//! ```
//!
//! The last of four programs covering every genome × evolver combination from
//! outside the crate — see `library_route.rs` for the grid, and
//! `edge_edit_generational.rs` for the audit of which `config.toml` settings
//! have a route-3 equivalent.
//!
//! This one closes the fourth cell (SDA under steady-state; `library_route.rs`
//! covers SDA under generational).
//!
//! It also builds a **chosen** SDA individual, not only random ones, through
//! [`SdaGenome::from_parts`] — the counterpart to `EdgeEditGenome`'s
//! `new_with_operators`. Writing this program is what found that SDA had no
//! such route: every public constructor drew at random, and the automaton was
//! unreadable besides `print`, so a previous run's winner could not be fed back
//! in. The constructor and the accessors it pairs with were added with this
//! example.
//!
//! And it is the only one of the four programs that drives a run with
//! `EpiProfMatch`, and the only one that scores its winner a second time:
//!
//! - **`EpiProfMatch`** drives the run. It takes a target profile — how many
//!   nodes are newly infected at each timestep — supplied inline here, where a
//!   config file would name it under `[fitness]`. It is *minimized*: the score
//!   is an error against the target, so lower is better and the engine needs no
//!   conversion. Reading the result still goes through `direction.orient`:
//!   calling it unconditionally keeps a program correct when its objective
//!   changes.
//! - **`EpiSpread`** is built at the end and used to score the winner once,
//!   rather than to drive a second run. It is *maximized* — how many nodes an
//!   average outbreak reaches — so its scores come back through
//!   `direction.orient` negated in engine terms and positive in yours, which is
//!   the case the unconditional `orient` above exists for.
//!
//! Scoring one graph under a second objective is the point of this section, not
//! which second objective it is: an `EvolutionOutcome` hands you the graph, and
//! any `Fitness` you can construct will take it. **No shipped example uses
//! `struct_match`**, deliberately — it is the one objective that cannot be
//! demonstrated by running the program, because it needs reference data the
//! reader does not have.

use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;

use get::evolver::common::{Crossover, Selection};
use get::evolver::replacement::Replacement;
use get::evolver::scope::Scope;
use get::evolver::{Evolver, SharedEvolutionContext, SteadyStateContext, SteadyStateEvolver};
use get::fitness::{EpiProfMatch, EpiSpread, Fitness};
use get::genomes::{Genome, NecroticBounds, SdaContext, SdaGenome, SdaMutation};
use get::sir::{SirParams, SirSampleParams};

const NUM_NODES: usize = 24;
// StructMatch compares simple graphs, so the alphabet is 0..=1 and every
// character the automaton emits is a legal edge weight.
const MAX_EDGE_MULTIPLICITY: u32 = 1;
const POPULATION_SIZE: usize = 40;
const NUM_STATES: usize = 8;
const MAX_RESP_LEN: usize = 3;
const SCOPE_SIZE: usize = 6;
const SEED: u64 = 20260820;

fn main() {
    let mut rng = ChaCha8Rng::seed_from_u64(SEED);

    // 1. A starting population of random automata. The alphabet is derived as
    //    the multiplicity cap plus one, never chosen, so every character is a
    //    legal edge weight and none is clamped away at expression.
    let mut population = Vec::with_capacity(POPULATION_SIZE);
    for _ in 0..POPULATION_SIZE {
        let genome = SdaGenome::random_with_edge_multiplicity_cap(
            NUM_STATES,
            MAX_EDGE_MULTIPLICITY,
            MAX_RESP_LEN,
            &mut rng,
        )
        .expect("SDA dimensions are within the genome's storage limits");
        population.push(genome);
    }

    // A *chosen* individual alongside the random ones, built from an automaton
    // written out here rather than drawn. This one emits nothing but 1s — the
    // initial character and every response — so it expresses to the complete
    // graph, whatever state it is in. A known extreme to start from, and the
    // same shape a previous run's winner would take: `from_parts` is what the
    // accessors on `SdaGenome` feed back into.
    let mut transitions = Vec::with_capacity(NUM_STATES);
    let mut responses = Vec::with_capacity(NUM_STATES);
    for _ in 0..NUM_STATES {
        // The alphabet is 0..=MAX_EDGE_MULTIPLICITY, so two characters here.
        transitions.push(vec![0u16; 2]);
        responses.push(vec![vec![1u8], vec![1u8]]);
    }
    population[0] = SdaGenome::from_parts(1, transitions, responses, MAX_RESP_LEN)
        .expect("every transition targets state 0 and no response is empty");

    // 2. How an automaton becomes a graph, and which mutation the run applies.
    //    The two rates shape that mutation; `mutation` selects it.
    let genome_context = SdaContext {
        num_nodes: NUM_NODES,
        init_state: 0,
        max_edge_multiplicity: MAX_EDGE_MULTIPLICITY,
        init_char_mutation_rate: 0.1,
        transition_vs_response_rate: 0.5,
        mutation: SdaMutation::RedrawOne,
        // No network is too sparse or too dense to compete.
        necrotic_bounds: NecroticBounds::default(),
    };

    let shared = SharedEvolutionContext {
        genome_context,
        crossover_rate: 0.8,
        mutation_rate: 0.5,
        max_mutations: 2,
        // The slice each mating event draws from. At least 4, and no larger
        // than the population — `SteadyStateEvolver` asserts both, at
        // construction rather than at the first mating event.
        scope: Scope::RandomSubset { size: SCOPE_SIZE },
        // The two fittest of that slice breed. Steady-state's pressure comes
        // from the scope being small, not from a draw within it.
        selection: Selection::Best,
        crossover: Crossover::TwoPoint,
        // With `necrotic_bounds` set, the share of dead networks past which
        // the run stops with an error. Nothing here can die.
        max_dead_fraction: 1.0,
    };

    // 3. The driving objective. The target is the shape of epidemic being
    //    asked for: a slow start, a peak around the third timestep, a long
    //    tail. A config file would carry this as `target_profile`.
    let target_profile = vec![1.0, 3.0, 8.0, 6.0, 4.0, 2.0, 1.0];
    let fitness = EpiProfMatch::new(
        SirSampleParams {
            epidemic: SirParams {
                infection_rate: 0.3,
                patient_zero: None,
            },
            num_epidemics: 12,
            min_epidemic_length: 1,
            max_epidemic_retries: 0,
        },
        SEED,
        target_profile.clone(),
    )
    .expect("the target profile is non-empty and finite");

    let strategy = SteadyStateContext {
        num_mating_events: POPULATION_SIZE * 30,
        max_evaluations: None,
        // The two least fit of the same scope are overwritten. Because the
        // scope's best is never among them, the population's best individual
        // is never discarded and no explicit elitism is needed.
        replacement: Replacement::Worst,
        log_interval: POPULATION_SIZE,
        // Patient zero stays wherever the objective was built to start it.
        // `2` would re-choose it over the population at the start and halfway.
        patient_zero_updates: 0,
    };

    let mut evolver = SteadyStateEvolver::new(shared, strategy, population);
    let outcome = evolver
        .run(&fitness, SEED)
        .expect("a max_dead_fraction of 1.0 never stops a run");

    let best = outcome.direction.orient(outcome.best_fitness_engine);
    println!("sda + steady-state, objective epi_prof_match");
    println!(
        "  best RMSE against a {}-step target: {best:.3} (lower is better)",
        target_profile.len(),
    );
    println!(
        "  best graph has {} edges over {NUM_NODES} nodes",
        outcome.best_graph.get_edge_list().len(),
    );

    let first = outcome.direction.orient(outcome.history[0].best_fitness);
    let last_row = &outcome.history[outcome.history.len() - 1];
    println!(
        "  best-of-population went {first:.3} -> {:.3} over {} mating events",
        outcome.direction.orient(last_row.best_fitness),
        last_row.iteration,
    );

    // 4. A second objective, scoring the winner once rather than driving a
    //    run. Any `Fitness` will take the graph an outcome hands back — the
    //    objective that drove the run has no special claim on it.
    let spread = EpiSpread::new(
        SirSampleParams {
            epidemic: SirParams {
                infection_rate: 0.3,
                // None draws a fresh patient zero per epidemic.
                patient_zero: None,
            },
            num_epidemics: 12,
            // 1 disables the short-outbreak re-roll; every epidemic has
            // length >= 1, so nothing is ever re-rolled.
            min_epidemic_length: 1,
            max_epidemic_retries: 0,
        },
        SEED,
    );

    // `evaluate` returns one graph's as-measured score. EpiSpread is
    // maximized, so this is a count of nodes reached and higher is better.
    let reached = spread.evaluate(&outcome.best_graph);
    println!("  the same graph, scored under a second objective:");
    println!("    epi_spread reaches {reached:.2} of {NUM_NODES} nodes (higher is better)");

    let repr = outcome.best_genome.print();
    let head = repr.lines().next().unwrap_or_default();
    println!("  best genome starts: {head}");
}
