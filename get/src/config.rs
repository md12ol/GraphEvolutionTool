//! Deserializable mirror of `config.toml`.
//!
//! The engine's own context types cannot be deserialized into directly — they
//! are generic over the genome and carry a non-deserializable
//! `Genome::Context` — so parsing lands in these plain structs and `dispatch`
//! maps them onto the engine's types.

use std::num::NonZeroUsize;

use serde::Deserialize;
use serde::de::{self, MapAccess, Unexpected, Visitor};

use crate::evolver::steady_state::{
    MIN_SCOPE_SIZE, PARENTS_PER_EVENT, REPLACED_PER_EVENT, budget_ends_at_sweep, sweep_cost,
};
use crate::genomes::EdgeEditOperationWeights;

/// Everything the genetic algorithm needs for a run.
#[derive(Debug, Deserialize)]
pub struct Config {
    pub evolution: EvolutionConfig,
    pub population_size: usize,
    /// Nodes in every expressed graph, whatever the representation.
    pub network_size: usize,
    /// Edge-weight cap; defaults to 1 (unweighted).
    #[serde(default = "default_max_edge_multiplicity")]
    pub max_edge_multiplicity: u32,
    /// Probability that a selected pair is recombined.
    pub crossover_rate: f64,
    /// Probability that a child is mutated at all.
    pub mutation_rate: f64,
    /// How many mutations a mutating child takes, drawn uniformly from
    /// `1..=max_mutations`. Defaults to 1.
    #[serde(default = "default_max_mutations")]
    pub max_mutations: usize,
    /// Which slice of the population one breeding event draws from.
    pub scope: ScopeConfig,
    /// Parent-selection strategy, applied within that scope.
    pub selection: SelectionConfig,
    /// Recombination operator; omitted, two-point.
    #[serde(default)]
    pub crossover: CrossoverConfig,
    pub genome: GenomeConfig,
    pub fitness: FitnessConfig,
}

/// Evolution strategy and its strategy-specific settings.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EvolutionConfig {
    Generational {
        /// Exactly one of this and `max_evaluations` is set.
        num_generations: Option<usize>,
        max_evaluations: Option<usize>,
        /// Best individuals carried forward each generation; defaults to 1.
        #[serde(default = "default_elite_count")]
        elite_count: usize,
    },
    SteadyState {
        /// Exactly one of this and `max_evaluations` is set.
        num_mating_events: Option<usize>,
        max_evaluations: Option<usize>,
        /// Which members of the scope a mating event's children overwrite.
        #[serde(default)]
        replacement: ReplacementConfig,
        /// Mating events between log rows; unset, `population_size`. Counts
        /// events however the run is sized.
        #[serde(default)]
        log_interval: Option<usize>,
    },
    // ADD A STRATEGY STEP 2 — a variant here, carrying your stopping condition
    // and any axis that is yours rather than every strategy's. What every
    // strategy shares is already on `Config`. The variant name becomes
    // `type = "my_strategy"` under `[evolution]`, via the `rename_all` above.
    //
    //     MyStrategy {
    //         num_my_events: usize,
    //     },
}

/// The slice of the population one breeding event draws from. Maps onto
/// [`crate::evolver::scope::Scope`].
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScopeConfig {
    /// Every individual is a candidate.
    Global,
    /// `size` distinct individuals, drawn fresh for each breeding event.
    RandomSubset { size: usize },
    // ADD A SCOPE STEP 3 — the variant a user names under `[scope]`, mirroring
    // the one added to `Scope`. Give it parameters of its own rather than
    // reading another block's.
    //
    //     Neighbourhood { radius: usize },
}

/// Which members of a scope a mating event's children overwrite. Maps onto
/// [`crate::evolver::replacement::Replacement`].
#[derive(Debug, Default, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReplacementConfig {
    /// The least fit of the scope. What makes steady-state self-elitist: the
    /// scope's best is never among those overwritten.
    #[default]
    Worst,
    /// Distinct members of the scope, drawn uniformly. Not self-elitist.
    Random,
    // ADD A REPLACEMENT STEP 3 (for SteadyState) — the variant a user names
    // under `[evolution] replacement`, mirroring the one added to
    // `Replacement`. Say at the variant what the policy gives up.
    //
    //     Tournament { size: usize },
}

/// Parent-selection strategy. Maps onto [`crate::evolver::common::Selection`].
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SelectionConfig {
    /// The fittest of the scope.
    Best,
    /// A tournament of `tournament_size`, sampled with replacement from the
    /// scope. `tournament_size` sizes the tournament and nothing else — the
    /// scope has its own `size` under `[scope]`.
    Tournament { tournament_size: usize },
    // ADD A SELECTION STEP 3 — the variant a user names under `[selection]`,
    // mirroring the one added to `Selection`. Constrain its own parameters in
    // `validate_evolution_and_selection`; there is no scheme-by-strategy check
    // to extend, since every scheme works with every strategy.
    //
    //     Roulette { pressure: f64 },
}

/// Recombination operator. Maps onto [`crate::evolver::common::Crossover`].
///
/// `[crossover]` is a shared section, chosen independently of `[genome]`, so an
/// operator only some representations can honour is rejected by
/// [`Config::validate_crossover`] rather than by the type system.
#[derive(Debug, Default, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CrossoverConfig {
    /// Swap one contiguous band between the parents, never all of what they
    /// share.
    #[default]
    TwoPoint,
    // ADD A CROSSOVER STEP 3 — a variant here, matching the one added to
    // `Crossover`. Pair it with each representation in
    // `Config::validate_crossover`.
    //
    //     MyCrossover { some_param: f64 },
}

/// Genome representation and the dimensions used to build random individuals.
///
/// A variant carries only what a *random* individual is built from, plus
/// whatever the representation's own mutation needs — not run-level settings
/// like `network_size` or `max_edge_multiplicity`, which are top-level and
/// reach the genome through its context.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GenomeConfig {
    EdgeEdit(EdgeEditGenomeConfig),
    Sda(SdaGenomeConfig),
    // ADD A GENOME STEP 4 — a variant here, plus the struct it carries. The
    // variant name becomes `type = "my_genome"` under `[genome]`, via the
    // `rename_all` above.
    //
    //     MyGenome(MyGenomeConfig),
    //
    //     #[derive(Debug, Deserialize)]
    //     #[serde(deny_unknown_fields)]
    //     pub struct MyGenomeConfig {
    //         pub some_dimension: usize,
    //     }
}

/// Everything the edge-edit genome takes from `[genome]`.
///
/// `deny_unknown_fields`: every key here is required or defaulted, so an
/// unrecognized one is a typo, and ignoring it silently runs with parameters
/// its author never chose.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeEditGenomeConfig {
    pub gene_length: usize,
    /// The probability of each edit operation, summing to 1. An operation
    /// left out of the table is 0.0; with no table, all nine are equal.
    #[serde(default)]
    pub operation_weights: EdgeEditOperationWeights,
    /// Chance a new gene fills or clears: its `Add` takes the edge to the cap
    /// and its `Delete` removes every copy, rather than each changing one.
    /// No other operation reads it. Defaults to 0.0.
    #[serde(default)]
    pub fill_or_clear_probability: f64,
    /// Which mutation this representation applies.
    #[serde(default)]
    pub mutation: EdgeEditMutationConfig,
    /// A file the run starts from, instead of the empty graph.
    ///
    /// Resolved relative to the config file's own directory, so a folder
    /// holding a config and the graph it names runs from anywhere. The file
    /// needs a `# nodes = N` header stating the count, and that count must be
    /// `network_size`.
    ///
    /// Numbered however its own `# min_node_index = N` line says, and the run's
    /// results are written back out in that numbering, so a graph this route
    /// produced reloads unchanged. A result file's evaluation counts become
    /// the run's prior evaluations, and its patient zero is the node the run
    /// starts under when `patient_zero = "from_file"`; a pinned `patient_zero`
    /// is read in the file's numbering.
    ///
    /// Nested under `[genome]` because it is edge-edit's alone — SDA generates
    /// its graph rather than editing one, and naming this under an SDA
    /// `[genome]` is refused by `deny_unknown_fields` above rather than by any
    /// check of ours.
    #[serde(default)]
    pub base_graph: Option<String>,
    /// Whether a run given a base graph, by this config or by the caller,
    /// starts with one individual that leaves it unedited. With no base graph
    /// it has no effect.
    #[serde(default = "default_seed_base_graph")]
    pub seed_base_graph: bool,
}

/// Which mutation an edge-edit genome applies. Mirrors
/// [`crate::genomes::EdgeEditMutation`], mapped in `dispatch::edge_edit_mutation`.
#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EdgeEditMutationConfig {
    /// Reroll one gene from the operation mix.
    #[default]
    RerollGene,
    // ADD A MUTATION STEP 3 (for EdgeEdit) — a variant here, matching the one
    // added to `EdgeEditMutation`.
    //
    //     MyMutation { some_param: f64 },
}

/// Everything the sda genome takes from `[genome]`.
///
/// No `num_chars`: the alphabet is derived as `max_edge_multiplicity + 1`, so
/// every character is a legal edge weight.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SdaGenomeConfig {
    pub num_states: usize,
    pub max_resp_len: usize,
    /// State the automaton starts in; defaults to 0. Must be `< num_states`,
    /// or expression panics indexing the response table with it.
    #[serde(default)]
    pub init_state: usize,
    /// Chance a mutation redraws the initial character rather than touching
    /// the transition table.
    #[serde(default = "default_init_char_mutation_rate")]
    pub init_char_mutation_rate: f64,
    /// Applies only when the initial character was not redrawn: the chance of
    /// redrawing a transition's target state rather than its response.
    #[serde(default = "default_transition_vs_response_rate")]
    pub transition_vs_response_rate: f64,
    /// Chance each response character of a new random SDA starts as `0`,
    /// otherwise uniform over `1..=max_edge_multiplicity`. Unset, every
    /// character is uniform over the whole alphabet. Mutation is never biased.
    #[serde(default)]
    pub zero_probability: Option<f64>,
    /// A result file an SDA run wrote, whose genome takes one slot of the
    /// starting population; every other slot is a fresh random SDA. Left out
    /// or `""`, every slot is random.
    ///
    /// Resolved relative to the config file's own directory, like edge-edit's
    /// `base_graph`, so a config assembled in Python has no such key. The run
    /// is refused unless the genome, expressed under this config, gives back
    /// the file's own edge rows, and unless it is alive under the necrotic
    /// bounds below.
    ///
    /// The file's evaluation counts become the run's prior evaluations, and
    /// its patient zero is the node the run starts under when
    /// `patient_zero = "from_file"`; a pinned `patient_zero` is read in the
    /// file's numbering. Results are still written 0-indexed.
    #[serde(default)]
    pub seeded_sda: Option<String>,
    /// With any of these four set, an SDA whose network falls outside them is
    /// dead. Each undirected edge counts once.
    #[serde(default)]
    pub min_edges_per_node: Option<f64>,
    #[serde(default)]
    pub max_edges_per_node: Option<f64>,
    #[serde(default)]
    pub min_weight_per_node: Option<f64>,
    #[serde(default)]
    pub max_weight_per_node: Option<f64>,
    /// The run stops with an error once more than this fraction of its
    /// population is dead; `1.0` never stops one. Unset, it is
    /// [`crate::evolver::DEFAULT_MAX_DEAD_FRACTION`]. Refused without any of
    /// the four limits above, since nothing is then ever dead.
    #[serde(default)]
    pub max_dead_fraction: Option<f64>,
    /// Which mutation this representation applies. The rates above shape it;
    /// this selects it.
    #[serde(default)]
    pub mutation: SdaMutationConfig,
}

/// Which mutation an SDA genome applies. Mirrors
/// [`crate::genomes::SdaMutation`], mapped in `dispatch::sda_mutation`.
#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SdaMutationConfig {
    /// Redraw the initial character, a transition target or a response,
    /// chosen by the rates above.
    #[default]
    RedrawOne,
    // ADD A MUTATION STEP 3 (for SDA) — a variant here, matching the one added
    // to `SdaMutation`.
    //
    //     MyMutation { some_param: f64 },
}

/// Fitness objective and its parameters.
///
/// The epidemic objectives read the same simulation differently, so they share
/// one parameter block rather than triplicating it — see [`SirParams`].
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FitnessConfig {
    /// Total ever-infected. Maximized.
    EpiSpread {
        #[serde(flatten)]
        sir: SirParams,
    },
    /// Timesteps to burn out. Maximized.
    EpiLength {
        #[serde(flatten)]
        sir: SirParams,
    },
    /// RMSE against a target profile. Minimized.
    EpiProfMatch {
        #[serde(flatten)]
        sir: SirParams,
        /// The target profile, inline in the config and compared verbatim:
        /// no element is prepended and nothing is rescaled, so it must already
        /// be at the size of the network being built.
        target_profile: Vec<f64>,
    },
    /// How closely a graph's structure matches a set of reference graphs.
    ///
    /// Minimized: zero is a perfect match. Unweighted by construction, so it
    /// requires `max_edge_multiplicity = 1`.
    ///
    /// The degree axis has no top in the config, deliberately: it is taken from
    /// the reference set. A top set too low squashes every reference graph into
    /// the last bin, so their histograms come out identical and the degree
    /// family contributes nothing to any score, with nothing reporting it.
    StructMatch {
        /// Folder of reference graphs, one edge-list file per graph. Not
        /// opened until the objective is built, so an unreadable or empty
        /// folder is reported then rather than at parse.
        reference_folder: String,
        /// Bins per statistic family. More bins resolve finer differences and
        /// need more reference graphs to fill them.
        #[serde(default = "default_struct_bins")]
        degree_bins: usize,
        #[serde(default = "default_struct_bins")]
        clustering_bins: usize,
        #[serde(default = "default_struct_bins")]
        spectral_bins: usize,
        /// RBF bandwidths, one per family. **Too large is the dangerous
        /// direction**: `exp(-gamma * d^2)` collapses to zero for every
        /// candidate, so the population scores alike and evolution stalls while
        /// appearing to run normally.
        #[serde(default = "default_struct_gamma")]
        degree_gamma: f64,
        #[serde(default = "default_struct_gamma")]
        clustering_gamma: f64,
        #[serde(default = "default_struct_gamma")]
        spectral_gamma: f64,
        /// How much each family counts. Zero switches a family off; they
        /// cannot all be zero, which would score every candidate identically.
        /// A weight is also only as live as the reference set makes it — a set
        /// whose graphs all have clustering coefficient 0 leaves
        /// `clustering_weight` set and the family it weights inert.
        #[serde(default = "default_struct_weight")]
        degree_weight: f64,
        #[serde(default = "default_struct_weight")]
        clustering_weight: f64,
        #[serde(default = "default_struct_weight")]
        spectral_weight: f64,
        /// How much the distance from the reference set's mean density counts.
        /// Zero switches the penalty off.
        #[serde(default = "default_struct_weight")]
        density_weight: f64,
    },
    // ADD AN OBJECTIVE STEP 2 — a variant here, carrying whatever the
    // objective reads out of the file.
    //
    //     MyObjective { threshold: f64 },
    /// A Python callable registered before the run. Its direction is declared
    /// at registration, not here.
    Python,
}

impl FitnessConfig {
    /// The `type` string this variant is written as in `config.toml`, for
    /// error messages that name the objective back in the words the user typed.
    pub fn type_name(&self) -> &'static str {
        match self {
            FitnessConfig::EpiSpread { .. } => "epi_spread",
            FitnessConfig::EpiLength { .. } => "epi_length",
            FitnessConfig::EpiProfMatch { .. } => "epi_prof_match",
            FitnessConfig::StructMatch { .. } => "struct_match",
            // ADD AN OBJECTIVE STEP 2 — the name a user writes under
            // `[fitness] type`. Derived from nothing: this string is the whole
            // mapping, and it is what error messages print.
            //
            //     FitnessConfig::MyObjective { .. } => "my_objective",
            FitnessConfig::Python => "python",
        }
    }

    /// The epidemic parameters of an objective that runs epidemics, `None` for
    /// one that runs none.
    pub fn sir(&self) -> Option<&SirParams> {
        match self {
            FitnessConfig::EpiSpread { sir }
            | FitnessConfig::EpiLength { sir }
            | FitnessConfig::EpiProfMatch { sir, .. } => Some(sir),
            FitnessConfig::StructMatch { .. } | FitnessConfig::Python => None,
        }
    }
}

/// Epidemic sampling parameters, shared by the SIR objectives.
///
/// **Not the same type as [`crate::sir::SirParams`], despite the name**, and it
/// maps onto [`crate::sir::SirSampleParams`] rather than onto its namesake.
///
/// No seed appears here: one master seed is supplied to the `run` call and
/// everything derives from it.
#[derive(Debug, Deserialize)]
pub struct SirParams {
    /// Per-edge transmission probability per timestep.
    pub infection_rate: f64,
    /// Where each epidemic starts. Omitted draws a fresh node per epidemic,
    /// except beside an input file carrying `# patient_zero`, where it is
    /// refused rather than guessed.
    #[serde(default)]
    pub patient_zero: Option<PatientZero>,
    /// Outbreaks averaged per evaluation.
    pub num_epidemics: usize,
    /// Outbreaks shorter than this are re-rolled; 1 disables the re-roll.
    #[serde(default = "default_min_epidemic_length")]
    pub min_epidemic_length: usize,
    /// Re-runs of a short outbreak after the first attempt; 0 runs each once.
    #[serde(default = "default_max_epidemic_retries")]
    pub max_epidemic_retries: usize,
}

impl SirParams {
    /// How many times a steady-state run re-chooses patient zero over the
    /// population: the count `patient_zero = { sweeps = N }` names, 0 for
    /// every other form.
    pub fn sweeps(&self) -> usize {
        match self.patient_zero {
            Some(PatientZero::Sweeps(count)) => count.get(),
            Some(PatientZero::Node(_) | PatientZero::Random | PatientZero::FromFile) | None => 0,
        }
    }
}

/// The forms `patient_zero` is written in, as one parse error names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatientZero {
    /// `patient_zero = N`: every epidemic starts at node N. In the numbering
    /// of the base graph or saved SDA the run starts from when it has one,
    /// 0-based otherwise.
    Node(usize),
    /// `patient_zero = "random"`: a fresh node per epidemic, whatever an
    /// input file carries.
    Random,
    /// `patient_zero = "from_file"`: the input file's own `# patient_zero`.
    FromFile,
    /// `patient_zero = { sweeps = N }`: a steady-state run chooses the node
    /// over the population N times, evenly spaced from the start, so
    /// whatever node it began under is rescored away before the first logged
    /// row.
    Sweeps(NonZeroUsize),
}

const PATIENT_ZERO_FORMS: &str = "a node index such as `patient_zero = 4`, `patient_zero = \"random\"`, \
     `patient_zero = \"from_file\"` or `patient_zero = { sweeps = 2 }`";

const NON_SWEEPING_FORMS: &str = "a node index such as `patient_zero = 4`, \
     `patient_zero = \"random\"` or `patient_zero = \"from_file\"`";

// By hand rather than `#[serde(untagged)]`, whose one error names no form.
impl<'de> Deserialize<'de> for PatientZero {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PatientZeroVisitor)
    }
}

struct PatientZeroVisitor;

impl<'de> Visitor<'de> for PatientZeroVisitor {
    type Value = PatientZero;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str(PATIENT_ZERO_FORMS)
    }

    fn visit_i64<E: de::Error>(self, node: i64) -> Result<PatientZero, E> {
        match u64::try_from(node) {
            Ok(node) => self.visit_u64(node),
            Err(_) => Err(E::invalid_value(Unexpected::Signed(node), &self)),
        }
    }

    fn visit_u64<E: de::Error>(self, node: u64) -> Result<PatientZero, E> {
        match usize::try_from(node) {
            Ok(node) => Ok(PatientZero::Node(node)),
            Err(_) => Err(E::invalid_value(Unexpected::Unsigned(node), &self)),
        }
    }

    fn visit_str<E: de::Error>(self, form: &str) -> Result<PatientZero, E> {
        match form {
            "random" => Ok(PatientZero::Random),
            "from_file" => Ok(PatientZero::FromFile),
            _ => Err(E::invalid_value(Unexpected::Str(form), &self)),
        }
    }

    // An inline table names its form by its key, and `sweeps` is the only
    // one. Any other key is refused by name, even beside `sweeps`: a key the
    // visitor skipped would read as a setting the run honoured.
    fn visit_map<A: MapAccess<'de>>(self, mut table: A) -> Result<PatientZero, A::Error> {
        let mut sweeps = None;
        while let Some(key) = table.next_key::<String>()? {
            if key != "sweeps" {
                return Err(de::Error::custom(format!(
                    "patient_zero has no form written with the key `{key}`; write \
                     {PATIENT_ZERO_FORMS}"
                )));
            }
            // Read as any value, so a count that is not a whole number is
            // refused naming the forms rather than as a bare type error.
            match table.next_value::<toml::Value>()? {
                toml::Value::Integer(count) => sweeps = Some(count),
                other => {
                    return Err(de::Error::custom(format!(
                        "patient_zero = {{ sweeps = {other} }} must count whole sweeps; write \
                         {PATIENT_ZERO_FORMS}"
                    )));
                }
            }
        }

        let Some(count) = sweeps else {
            return Err(de::Error::custom(format!(
                "patient_zero has no form written as an empty table; write {PATIENT_ZERO_FORMS}"
            )));
        };
        match usize::try_from(count).ok().and_then(NonZeroUsize::new) {
            Some(count) => Ok(PatientZero::Sweeps(count)),
            None => Err(de::Error::custom(format!(
                "patient_zero = {{ sweeps = {count} }} must sweep at least once; for a run \
                 that never sweeps write {NON_SWEEPING_FORMS}"
            ))),
        }
    }
}

fn default_max_edge_multiplicity() -> u32 {
    1
}

fn default_struct_bins() -> usize {
    50
}

fn default_struct_gamma() -> f64 {
    1.0
}

fn default_struct_weight() -> f64 {
    1.0
}

fn default_init_char_mutation_rate() -> f64 {
    crate::genomes::sda::DEFAULT_INIT_CHAR_MUTATION_RATE
}

fn default_transition_vs_response_rate() -> f64 {
    crate::genomes::sda::DEFAULT_TRANSITION_VS_RESPONSE_RATE
}

fn default_seed_base_graph() -> bool {
    true
}

fn default_elite_count() -> usize {
    1
}

fn default_max_mutations() -> usize {
    1
}

// Both need an explicit function: `#[serde(default)]` yields 0 on a `usize`,
// a rejected minimum length and a retry count that quietly ends the re-roll.

fn default_min_epidemic_length() -> usize {
    3
}

fn default_max_epidemic_retries() -> usize {
    4
}

/// Failure while loading a [`Config`].
///
/// Not mirrored for Python: [`crate::py_config`]'s `config_error_to_py`
/// translates a value of this type into a `PyErr` instead, remapping
/// `Validation`'s `field` through `python_attribute_path`.
#[derive(Debug)]
pub enum ConfigError {
    /// The config file could not be read.
    Io(std::io::Error),
    /// The config text was not valid TOML for a [`Config`].
    Toml(toml::de::Error),
    /// The config parsed, but broke one of [`Config::validate`]'s constraints.
    ///
    /// The field and the constraint are kept apart rather than pre-formatted:
    /// the Python front end builds its own message from them.
    Validation {
        /// The offending field, spelled as it appears in the TOML.
        field: &'static str,
        /// What that field must satisfy, phrased for the user.
        constraint: String,
    },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Io(error) => write!(f, "could not read the config file: {error}"),
            ConfigError::Toml(error) => write!(f, "could not parse the config: {error}"),
            ConfigError::Validation { field, constraint } => {
                write!(f, "invalid config: `{field}` {constraint}")
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigError::Io(error) => Some(error),
            ConfigError::Toml(error) => Some(error),
            ConfigError::Validation { .. } => None,
        }
    }
}

/// Build a [`ConfigError::Validation`] for `field`.
fn invalid(field: &'static str, constraint: impl Into<String>) -> ConfigError {
    ConfigError::Validation {
        field,
        constraint: constraint.into(),
    }
}

/// Reject the three `[fitness]` keys serde discards in silence, reading the
/// raw text: a leftover `seed` or `patient_zero_updates`, and a
/// `target_profile` under the wrong objective.
///
/// **Serde cannot do any of them, so do not replace this with
/// `deny_unknown_fields`.** [`SirParams`] is `#[serde(flatten)]`ed into
/// [`FitnessConfig`], and a flattened field deserializes through a buffered
/// content map, so that attribute never fires and an unrecognized key is
/// dropped without a word. Each key is a silent wrong answer rather than an
/// error: a stale `seed` runs under a seeding model its author does not
/// expect, a stale `patient_zero_updates = 2` runs with no sweep at all, and a
/// `target_profile` left behind after switching objective looks like
/// curve-matching while the run maximizes spread.
///
/// **Three keys by name, deliberately, not a general unknown-key sweep**,
/// pinned by `an_unknown_fitness_key_outside_the_named_ones_is_still_ignored`.
///
/// TOML only: the Python front end has no text to inspect, and it cannot
/// express the contradiction in the first place.
fn reject_stray_fitness_keys(text: &str) -> Result<(), ConfigError> {
    // Parsed loosely, as plain TOML values, so this sees keys the `Config`
    // schema throws away. Text that isn't valid TOML at all is left for the
    // real parse to report properly.
    let document: toml::Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(_) => return Ok(()),
    };

    let Some(fitness) = document.get("fitness") else {
        return Ok(());
    };

    if fitness.get("seed").is_some() {
        return Err(invalid(
            "seed",
            "is not a config field. One master seed is supplied to the `run` call and \
             everything derives from it, so remove `seed` from `[fitness]`",
        ));
    }

    if let Some(updates) = fitness.get("patient_zero_updates") {
        return Err(invalid(
            "patient_zero_updates",
            format!(
                "is not a config field; patient zero sweeps are written \
                 `patient_zero = {{ sweeps = N }}`, so replace `patient_zero_updates = {updates}` \
                 with that, or remove it for a run that never sweeps"
            ),
        ));
    }

    // A missing, misspelled or non-string `type` falls through to the real
    // parse, which names that problem far better than a message about the
    // profile would.
    let profile_supplied = fitness.get("target_profile").is_some();

    if profile_supplied
        && let Some(objective) = fitness.get("type").and_then(|value| value.as_str())
        && objective != "epi_prof_match"
    {
        return Err(invalid(
            "target_profile",
            format!(
                "belongs to `epi_prof_match` alone, but the objective here is \
                 `{objective}`, which never reads a profile. Either set \
                 `type = \"epi_prof_match\"` or remove `target_profile`"
            ),
        ));
    }
    Ok(())
}

/// Refuse `log_interval` in a generational `[evolution]`, reading the raw text.
///
/// `Generational` has no such field and `[evolution]` accepts unknown keys, so
/// serde would drop it and the run would log every generation instead. TOML
/// only, like [`reject_stray_fitness_keys`]: a config built in Python or Rust
/// has nowhere to put the key.
fn reject_generational_log_interval(text: &str) -> Result<(), ConfigError> {
    let document: toml::Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(_) => return Ok(()),
    };
    let Some(evolution) = document.get("evolution") else {
        return Ok(());
    };
    let generational =
        evolution.get("type").and_then(|value| value.as_str()) == Some("generational");
    if generational && evolution.get("log_interval").is_some() {
        return Err(invalid(
            "log_interval",
            "belongs to the steady-state evolver alone; the generational evolver logs \
             one row per generation, so remove `log_interval` or set \
             `type = \"steady_state\"`",
        ));
    }
    Ok(())
}

impl Config {
    /// Parse a [`Config`] from TOML text, **without** running
    /// [`Config::validate`], which is kept separate so a test can build a
    /// config that deliberately breaks one constraint.
    ///
    /// Rejects a stray `[fitness] seed` or `patient_zero_updates`, a misplaced
    /// `target_profile` and a generational `log_interval` here rather than
    /// there, because none of those keys survives deserialization.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        reject_stray_fitness_keys(text)?;
        reject_generational_log_interval(text)?;
        toml::from_str(text).map_err(ConfigError::Toml)
    }

    /// Check every constraint on a parsed config.
    ///
    /// Runs before anything is built, so everything downstream may assume a
    /// valid config. It does not check the base graph, which belongs to
    /// `set_base_graph`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_top_level()?;
        self.validate_scope()?;
        self.validate_evolution_and_selection()?;
        self.validate_crossover()?;
        self.validate_genome()?;
        self.validate_fitness()?;
        Ok(())
    }

    /// What a valid config is warned about when it is loaded. A warning names
    /// the key it concerns and never stops the run.
    pub fn load_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();

        let updates = self.fitness.sir().map_or(0, SirParams::sweeps);
        if let EvolutionConfig::SteadyState {
            max_evaluations: Some(budget),
            ..
        } = self.evolution
            && let Some(end) =
                budget_ends_at_sweep(self.population_size, self.network_size, updates, budget)
        {
            let cost = sweep_cost(self.network_size, self.population_size);
            let reason = if end.sweeps_run < updates {
                format!(
                    "sweep {} of {updates} costs {cost} evaluations, (network_size + 1) times \
                     population_size, and would take the count past max_evaluations = \
                     {budget}, so every run ends before it",
                    end.sweeps_run + 1,
                )
            } else {
                format!(
                    "the sweeps, {cost} evaluations each, leave too little of max_evaluations \
                     = {budget} for a mating event after the last of them, so every run ends \
                     with it"
                )
            };
            warnings.push(format!(
                "patient_zero = {{ sweeps = {updates} }}: {reason}, after {} mating events and \
                 {} evaluations",
                end.mating_events, end.evaluations,
            ));
        }

        warnings
    }

    /// Constraints on the fields that apply to every run.
    fn validate_top_level(&self) -> Result<(), ConfigError> {
        // A cap of 0 clamps every edge to zero weight under any genome, and
        // the run then looks like a broken fitness function rather than a bad
        // config.
        if self.max_edge_multiplicity == 0 || self.max_edge_multiplicity > 255 {
            return Err(invalid(
                "max_edge_multiplicity",
                "must be between 1 and 255",
            ));
        }

        if self.max_mutations == 0 {
            return Err(invalid(
                "max_mutations",
                "must be at least 1, since a mutating child takes 1..=max_mutations mutations",
            ));
        }

        if !(0.0..=1.0).contains(&self.crossover_rate) {
            return Err(invalid("crossover_rate", "must be between 0.0 and 1.0"));
        }

        if !(0.0..=1.0).contains(&self.mutation_rate) {
            return Err(invalid("mutation_rate", "must be between 0.0 and 1.0"));
        }
        Ok(())
    }

    /// Constraints that read the evolution strategy and the selection scheme
    /// together.
    fn validate_evolution_and_selection(&self) -> Result<(), ConfigError> {
        // No scheme-by-strategy rejection to make: every scheme answers one
        // question over whatever slice it is handed.
        match self.selection {
            SelectionConfig::Best => {}
            SelectionConfig::Tournament { tournament_size } => {
                // No upper bound: a tournament samples the scope *with*
                // replacement, so one larger than the scope just draws some
                // individuals twice.
                if tournament_size == 0 {
                    return Err(invalid(
                        "tournament_size",
                        "must be at least 1: a tournament of nobody has no winner",
                    ));
                }
            }
        }

        match self.evolution {
            EvolutionConfig::Generational {
                num_generations,
                max_evaluations,
                ..
            } => self.validate_budget("num_generations", num_generations, max_evaluations)?,
            EvolutionConfig::SteadyState {
                num_mating_events,
                max_evaluations,
                ..
            } => self.validate_budget("num_mating_events", num_mating_events, max_evaluations)?,
        }

        match self.evolution {
            EvolutionConfig::Generational { elite_count, .. } => {
                if elite_count >= self.population_size {
                    return Err(invalid(
                        "elite_count",
                        format!(
                            "must be less than population_size ({}); equal means nothing \
                             breeds and the run is a fixed point",
                            self.population_size
                        ),
                    ));
                }
            }
            EvolutionConfig::SteadyState { log_interval, .. } => {
                if log_interval == Some(0) {
                    return Err(invalid(
                        "log_interval",
                        "must be at least 1: it is the mating events between two log rows",
                    ));
                }
                // Steady-state overwrites members of the scope it bred from,
                // so the scope must hold the parents and the replaced without
                // overlap. Generational displaces nobody, so this cannot be a
                // blanket check.
                let floor = MIN_SCOPE_SIZE;
                if let ScopeConfig::RandomSubset { size } = self.scope
                    && size < floor
                {
                    return Err(invalid(
                        "size",
                        format!(
                            "must be at least {floor} for the steady-state evolver: \
                             {} parents and the {} individuals they replace must be \
                             distinct",
                            PARENTS_PER_EVENT, REPLACED_PER_EVENT,
                        ),
                    ));
                }
            } // ADD A STRATEGY STEP 3 — the constraint arm for your variant.
              // Optional: a strategy with nothing to constrain adds no arm.
              //
              //     EvolutionConfig::MyStrategy { num_my_events, .. } => {
              //         if *num_my_events == 0 {
              //             return Err(invalid("num_my_events", "must be at least 1"));
              //         }
              //     }
        }
        Ok(())
    }

    /// Exactly one of the strategy's own count and `max_evaluations`, and a
    /// budget large enough to score the starting population.
    fn validate_budget(
        &self,
        count_key: &'static str,
        count: Option<usize>,
        max_evaluations: Option<usize>,
    ) -> Result<(), ConfigError> {
        match (count, max_evaluations) {
            (Some(_), Some(_)) => Err(invalid(
                "max_evaluations",
                format!("cannot be set together with {count_key}: set exactly one"),
            )),
            (None, None) => Err(invalid(
                "max_evaluations",
                format!("or {count_key} is required: set exactly one"),
            )),
            (None, Some(budget)) if budget < self.population_size => Err(invalid(
                "max_evaluations",
                format!(
                    "must be at least population_size ({}), since the starting \
                     population alone is scored that many times",
                    self.population_size
                ),
            )),
            _ => Ok(()),
        }
    }

    /// Constraints on the scope, which are its own and not any scheme's.
    fn validate_scope(&self) -> Result<(), ConfigError> {
        match self.scope {
            ScopeConfig::Global => {}
            ScopeConfig::RandomSubset { size } => {
                if size == 0 {
                    return Err(invalid(
                        "size",
                        "must be at least 1: a scope of nobody has no parents to draw",
                    ));
                }
                if size > self.population_size {
                    return Err(invalid(
                        "size",
                        format!(
                            "must be at most population_size ({}): a scope of distinct \
                             individuals cannot be drawn from fewer",
                            self.population_size
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Pair the recombination operator with the selected representation.
    ///
    /// **Nothing to reject today.** The `match` is written out in full anyway:
    /// a second operator stops it compiling, which forces whoever adds one to
    /// state which representations can honour it rather than finding out
    /// during a run.
    fn validate_crossover(&self) -> Result<(), ConfigError> {
        match (&self.crossover, &self.genome) {
            (CrossoverConfig::TwoPoint, GenomeConfig::EdgeEdit(_)) => Ok(()),
            (CrossoverConfig::TwoPoint, GenomeConfig::Sda(_)) => Ok(()),
            // ADD A CROSSOVER STEP 3 — a pair per representation your operator
            // can honour, `Err(invalid(..))` for any it cannot.
            //
            //     (CrossoverConfig::MyCrossover { .. }, GenomeConfig::Sda(_)) => Ok(()),
        }
    }

    /// Constraints on the genome and its dimensions.
    fn validate_genome(&self) -> Result<(), ConfigError> {
        match &self.genome {
            GenomeConfig::EdgeEdit(edge_edit) => {
                if let Err(constraint) = edge_edit.operation_weights.validate() {
                    return Err(invalid("operation_weights", constraint));
                }
                if !(0.0..=1.0).contains(&edge_edit.fill_or_clear_probability) {
                    return Err(invalid(
                        "fill_or_clear_probability",
                        "must be between 0.0 and 1.0",
                    ));
                }
            }
            GenomeConfig::Sda(sda) => {
                if sda.init_state >= sda.num_states {
                    return Err(invalid(
                        "init_state",
                        format!(
                            "must be less than num_states ({}); SdaGenome::run \
                             indexes its response table with it",
                            sda.num_states
                        ),
                    ));
                }

                // Handed straight to `random_bool`, which panics outside
                // 0..=1.
                for (field, rate) in [
                    ("init_char_mutation_rate", sda.init_char_mutation_rate),
                    (
                        "transition_vs_response_rate",
                        sda.transition_vs_response_rate,
                    ),
                ] {
                    if !(0.0..=1.0).contains(&rate) {
                        return Err(invalid(field, "must be between 0.0 and 1.0"));
                    }
                }
                if let Some(probability) = sda.zero_probability
                    && !(0.0..=1.0).contains(&probability)
                {
                    return Err(invalid("zero_probability", "must be between 0.0 and 1.0"));
                }
                self.validate_necrotic_bounds(sda)?;
            } // ADD A GENOME STEP 4 — the validation arm for your variant.
              // Check anything that would otherwise panic during expression,
              // and report it with `invalid` rather than asserting: a panic
              // here crosses the FFI as an opaque `PanicException`. A field
              // named in an `invalid` call also needs an attribute path in
              // `py_config`'s `python_attribute_path`.
              //
              //     GenomeConfig::MyGenome(mine) => {
              //         if mine.some_dimension == 0 {
              //             return Err(invalid("some_dimension", "must be at least 1"));
              //         }
              //     }
        }
        Ok(())
    }

    /// Refuse necrotic bounds that no graph of this size and edge cap can meet,
    /// and a `max_dead_fraction` that could never act.
    ///
    /// Bounds that pass can still admit nothing, such as a range narrower than
    /// one edge; drawing the starting population reports those.
    fn validate_necrotic_bounds(&self, sda: &SdaGenomeConfig) -> Result<(), ConfigError> {
        for (field, bound) in [
            ("min_edges_per_node", sda.min_edges_per_node),
            ("max_edges_per_node", sda.max_edges_per_node),
            ("min_weight_per_node", sda.min_weight_per_node),
            ("max_weight_per_node", sda.max_weight_per_node),
        ] {
            if let Some(bound) = bound
                && !(bound.is_finite() && bound >= 0.0)
            {
                return Err(invalid(field, "must be finite and not negative"));
            }
        }

        if let Some(fraction) = sda.max_dead_fraction {
            if !(0.0..=1.0).contains(&fraction) {
                return Err(invalid("max_dead_fraction", "must be between 0.0 and 1.0"));
            }
            if sda.min_edges_per_node.is_none()
                && sda.max_edges_per_node.is_none()
                && sda.min_weight_per_node.is_none()
                && sda.max_weight_per_node.is_none()
            {
                return Err(invalid(
                    "max_dead_fraction",
                    "has no effect without min_edges_per_node, max_edges_per_node, \
                     min_weight_per_node or max_weight_per_node: with none of them set no \
                     network is ever dead",
                ));
            }
        }

        // An unset bound is as loose as the graph itself.
        let cap = f64::from(self.max_edge_multiplicity);
        let most_edges = self.network_size.saturating_sub(1) as f64 / 2.0;
        let min_edges = sda.min_edges_per_node.unwrap_or(0.0);
        let max_edges = sda.max_edges_per_node.unwrap_or(most_edges);
        let min_weight = sda.min_weight_per_node.unwrap_or(0.0);
        let max_weight = sda.max_weight_per_node.unwrap_or(cap * most_edges);

        if min_edges > most_edges {
            return Err(invalid(
                "min_edges_per_node",
                format!(
                    "must be at most {most_edges}, the edges per node of a complete \
                     graph on {} nodes",
                    self.network_size
                ),
            ));
        }
        if min_edges > max_edges {
            return Err(invalid(
                "min_edges_per_node",
                format!("must be at most max_edges_per_node ({max_edges})"),
            ));
        }
        if min_weight > cap * most_edges {
            return Err(invalid(
                "min_weight_per_node",
                format!(
                    "must be at most {}, the weight per node of a complete graph on {} \
                     nodes with every edge at max_edge_multiplicity ({cap})",
                    cap * most_edges,
                    self.network_size
                ),
            ));
        }
        if min_weight > max_weight {
            return Err(invalid(
                "min_weight_per_node",
                format!("must be at most max_weight_per_node ({max_weight})"),
            ));
        }
        if min_weight > cap * max_edges {
            return Err(invalid(
                "min_weight_per_node",
                format!(
                    "must be at most {}, the weight max_edges_per_node ({max_edges}) allows \
                     with every edge at max_edge_multiplicity ({cap})",
                    cap * max_edges
                ),
            ));
        }
        if max_weight < min_edges {
            return Err(invalid(
                "max_weight_per_node",
                format!(
                    "must be at least min_edges_per_node ({min_edges}), since every edge \
                     weighs at least 1"
                ),
            ));
        }
        Ok(())
    }

    /// The `struct_match` half of [`Config::validate_fitness`].
    ///
    /// Touches no filesystem, so `reference_folder` is not opened here — an
    /// unreadable folder, an empty one, or files that do not parse are all
    /// reported when the objective is built.
    fn validate_struct_match(&self) -> Result<(), ConfigError> {
        let FitnessConfig::StructMatch {
            reference_folder,
            degree_bins,
            clustering_bins,
            spectral_bins,
            degree_gamma,
            clustering_gamma,
            spectral_gamma,
            degree_weight,
            clustering_weight,
            spectral_weight,
            density_weight,
        } = &self.fitness
        else {
            return Ok(());
        };

        // A top-level field, not one of this objective's own: the statistics
        // count neighbours rather than summing weights, so a multigraph would
        // be scored as though every parallel edge were one. Rejected rather
        // than silently flattened.
        if self.max_edge_multiplicity != 1 {
            return Err(invalid(
                "max_edge_multiplicity",
                format!(
                    "must be 1 for struct_match, which is unweighted by construction, \
                     but is {}",
                    self.max_edge_multiplicity
                ),
            ));
        }

        if reference_folder.trim().is_empty() {
            return Err(invalid(
                "reference_folder",
                "must name a folder of reference graphs",
            ));
        }

        // A zero-bin family divides by a zero bin width.
        for (field, bins) in [
            ("degree_bins", *degree_bins),
            ("clustering_bins", *clustering_bins),
            ("spectral_bins", *spectral_bins),
        ] {
            if bins == 0 {
                return Err(invalid(field, "must be at least 1"));
            }
        }

        // Every gamma and weight reaches `evaluate` as a multiplier, so a
        // non-finite one makes every score non-finite — and a NaN fitness
        // aborts the run rather than scoring a bad candidate.
        for (field, gamma) in [
            ("degree_gamma", *degree_gamma),
            ("clustering_gamma", *clustering_gamma),
            ("spectral_gamma", *spectral_gamma),
        ] {
            if !gamma.is_finite() || gamma <= 0.0 {
                return Err(invalid(
                    field,
                    "must be finite and greater than zero; the RBF kernel divides by it",
                ));
            }
        }

        let mut weight_total = 0.0;
        for (field, weight) in [
            ("degree_weight", *degree_weight),
            ("clustering_weight", *clustering_weight),
            ("spectral_weight", *spectral_weight),
        ] {
            if !weight.is_finite() || weight < 0.0 {
                return Err(invalid(field, "must be finite and non-negative"));
            }
            weight_total += weight;
        }

        // All zero scores every candidate identically: selection stops
        // discriminating and the run searches nothing while looking healthy.
        if weight_total == 0.0 {
            return Err(invalid(
                "degree_weight",
                "at least one of degree_weight, clustering_weight and spectral_weight \
                 must be greater than zero, or every graph scores the same",
            ));
        }

        if !density_weight.is_finite() || *density_weight < 0.0 {
            return Err(invalid(
                "density_weight",
                "must be finite and non-negative; 0 switches the penalty off",
            ));
        }

        Ok(())
    }

    /// Constraints on the epidemic sampling parameters.
    fn validate_fitness(&self) -> Result<(), ConfigError> {
        // `python` carries no SIR block: its parameters belong to the
        // callable, and are supplied when it is registered.
        let sir = match &self.fitness {
            FitnessConfig::EpiSpread { sir } => sir,
            FitnessConfig::EpiLength { sir } => sir,
            FitnessConfig::EpiProfMatch { sir, .. } => sir,
            FitnessConfig::StructMatch { .. } => return self.validate_struct_match(),
            // ADD AN OBJECTIVE STEP 2 — the validation arm, if any parameter
            // is worth constraining; return `Ok(())` if none is. Report a
            // failure with `invalid` rather than asserting: a panic here
            // crosses the FFI as an opaque `PanicException`. It may not touch
            // the filesystem, and it may constrain fields outside `[fitness]`,
            // the way `struct_match` requires a top-level
            // `max_edge_multiplicity` of 1.
            //
            //     FitnessConfig::MyObjective { threshold } => {
            //         if !threshold.is_finite() {
            //             return Err(invalid("threshold", "must be finite"));
            //         }
            //         return Ok(());
            //     }
            FitnessConfig::Python => return Ok(()),
        };

        if !(0.0..=1.0).contains(&sir.infection_rate) {
            return Err(invalid("infection_rate", "must be between 0.0 and 1.0"));
        }

        if sir.num_epidemics == 0 {
            return Err(invalid(
                "num_epidemics",
                "must be at least 1, since fitness is their average",
            ));
        }

        // 1 is legal and means "never re-roll": every epidemic has length >= 1,
        // so 1 is how a user opts out of the re-roll's deliberate bias.
        if sir.min_epidemic_length == 0 {
            return Err(invalid(
                "min_epidemic_length",
                "must be at least 1; 1 disables the re-roll",
            ));
        }

        // Sweeps fall between steady-state mating events, and a generational
        // run has no point to put them, so it would ignore the key in silence.
        if let Some(PatientZero::Sweeps(count)) = sir.patient_zero
            && let EvolutionConfig::Generational { .. } = self.evolution
        {
            return Err(invalid(
                "patient_zero",
                format!(
                    "is {{ sweeps = {count} }}, which applies to the steady-state evolver only, \
                     and this run is generational: set `[evolution] type = \"steady_state\"`, \
                     or write a node, \"random\" or \"from_file\""
                ),
            ));
        }

        // An edge-edit run may be given a base graph, by this config or later
        // by a setter, and an SDA run may name a saved SDA. A pinned node is
        // then read in that file's numbering, so its range is checked where
        // the file is loaded, as is whether the file carries a node to take.
        let may_have_an_input_file = match &self.genome {
            GenomeConfig::EdgeEdit(_) => true,
            GenomeConfig::Sda(sda) => sda
                .seeded_sda
                .as_deref()
                .is_some_and(|named| !named.is_empty()),
        };
        if let Some(PatientZero::Node(patient_zero)) = sir.patient_zero
            && !may_have_an_input_file
            && patient_zero >= self.network_size
        {
            return Err(invalid(
                "patient_zero",
                format!(
                    "must be less than network_size ({}), since it is a node index",
                    self.network_size
                ),
            ));
        }

        if sir.patient_zero == Some(PatientZero::FromFile) && !may_have_an_input_file {
            return Err(invalid(
                "patient_zero",
                "is \"from_file\", but this sda run names no seeded_sda to take a node from; \
                 name a saved SDA with seeded_sda in a config.toml, pin a node, or write \
                 \"random\" for a fresh node per epidemic",
            ));
        }

        // These checks are why the profile is an inline config value rather
        // than a path: a file could not be checked without opening it.
        if let FitnessConfig::EpiProfMatch { target_profile, .. } = &self.fitness {
            if target_profile.is_empty() {
                return Err(invalid(
                    "target_profile",
                    "must have at least one element; there is nothing to score against otherwise",
                ));
            }

            // RMSE against a NaN or an infinity is NaN or infinite for *every*
            // individual, so the whole population scores identically and
            // selection stops discriminating — a run that looks like it is
            // working and is searching nothing.
            for (index, value) in target_profile.iter().enumerate() {
                if !value.is_finite() {
                    return Err(invalid(
                        "target_profile",
                        format!("element {index} is {value}; every element must be finite"),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid config; `genome_extra` is appended to the `[genome]`
    /// table so each test can vary only the operation-weight block.
    fn config_text(genome_extra: &str) -> String {
        format!(
            r#"
population_size = 200
network_size    = 100
crossover_rate  = 0.9
mutation_rate   = 0.2

[evolution]
type            = "generational"
num_generations = 500

[scope]
type = "global"

[selection]
type            = "tournament"
tournament_size = 5

[genome]
type        = "edge_edit"
gene_length = 256
{genome_extra}

[fitness]
type           = "epi_spread"
infection_rate = 0.05
num_epidemics  = 30
"#
        )
    }

    fn edge_edit_weights(text: &str) -> EdgeEditOperationWeights {
        match Config::from_toml_str(text)
            .expect("config should parse")
            .genome
        {
            GenomeConfig::EdgeEdit(edge_edit) => edge_edit.operation_weights,
            other => panic!("expected an edge-edit genome, got {other:?}"),
        }
    }

    #[test]
    fn an_omitted_operation_weight_table_defaults_every_operation() {
        assert_eq!(
            edge_edit_weights(&config_text("")),
            EdgeEditOperationWeights::default()
        );
    }

    #[test]
    fn a_full_operation_weight_table_round_trips() {
        let weights = edge_edit_weights(&config_text(
            "\n[genome.operation_weights]\n\
             toggle = 0.01\nhop = 0.02\nadd = 0.03\ndelete = 0.04\nswap = 0.05\n\
             local_toggle = 0.06\nlocal_add = 0.07\nlocal_delete = 0.08\nnull = 0.64\n",
        ));

        assert_eq!(
            weights,
            EdgeEditOperationWeights {
                toggle: 0.01,
                hop: 0.02,
                add: 0.03,
                delete: 0.04,
                swap: 0.05,
                local_toggle: 0.06,
                local_add: 0.07,
                local_delete: 0.08,
                null: 0.64,
            }
        );
    }

    #[test]
    fn a_misspelled_genome_key_is_an_error_rather_than_a_silent_default() {
        // Same guarantee one level up from the operation-weight test below: a
        // key under `[genome]` that nothing reads means the run is not the one
        // the writer configured.
        let error = Config::from_toml_str(&config_text("gene_lenght = 128"))
            .expect_err("an unknown genome key should not parse");

        assert!(
            error.to_string().contains("gene_lenght"),
            "the error should name the offending key, got: {error}"
        );
    }

    #[test]
    fn a_misspelled_operation_name_is_an_error_rather_than_a_silent_default() {
        let error =
            Config::from_toml_str(&config_text("\n[genome.operation_weights]\ntogle = 2.0\n"))
                .expect_err("an unknown operation name should not parse");

        assert!(
            error.to_string().contains("togle"),
            "the error should name the offending key, got: {error}"
        );
    }

    /// Swap the whole `[genome]` table for an SDA one, varying only what the
    /// test cares about.
    fn sda_config_text(genome_extra: &str) -> String {
        config_text("").replace(
            "type        = \"edge_edit\"\ngene_length = 256",
            &format!("type = \"sda\"\nnum_states = 12\nmax_resp_len = 4{genome_extra}"),
        )
    }

    #[test]
    fn omitted_optional_sda_keys_take_their_defaults() {
        match Config::from_toml_str(&sda_config_text(""))
            .expect("sda config should parse")
            .genome
        {
            GenomeConfig::Sda(sda) => {
                assert_eq!(sda.init_state, 0);
                assert_eq!(sda.zero_probability, None);
            }
            other => panic!("expected an sda genome, got {other:?}"),
        }
    }

    #[test]
    fn explicit_optional_sda_keys_round_trip() {
        // The bounds are floats written as whole numbers, which is how the
        // published runs state them.
        let text = sda_config_text(
            "\ninit_state = 7\nzero_probability = 0.9\n\
             min_edges_per_node = 1\nmax_edges_per_node = 4\n\
             min_weight_per_node = 4\nmax_weight_per_node = 16\n\
             max_dead_fraction = 0.5",
        );
        match Config::from_toml_str(&text)
            .expect("sda config should parse")
            .genome
        {
            GenomeConfig::Sda(sda) => {
                assert_eq!(sda.min_edges_per_node, Some(1.0));
                assert_eq!(sda.max_edges_per_node, Some(4.0));
                assert_eq!(sda.min_weight_per_node, Some(4.0));
                assert_eq!(sda.max_weight_per_node, Some(16.0));
                assert_eq!(sda.max_dead_fraction, Some(0.5));
                assert_eq!(sda.init_state, 7);
                assert_eq!(sda.zero_probability, Some(0.9));
                assert_eq!(sda.num_states, 12);
            }
            other => panic!("expected an sda genome, got {other:?}"),
        }
    }

    #[test]
    fn an_omitted_max_mutations_defaults_to_one() {
        let config = Config::from_toml_str(&config_text("")).expect("config should parse");

        // The default has to be 1, not 0: `mutate_child` asserts on a zero, and
        // an omitted field must give the pre-`max_mutations` behaviour of one
        // mutation per mutating child.
        assert_eq!(config.max_mutations, 1);
    }

    #[test]
    fn an_explicit_max_mutations_round_trips() {
        // Prepended, so it lands in the top-level table ahead of `[evolution]`.
        let config = Config::from_toml_str(&format!("max_mutations = 4\n{}", config_text("")))
            .expect("config should parse");

        assert_eq!(config.max_mutations, 4);
    }

    /// Swap the whole `[fitness]` table for another one.
    fn fitness_config_text(fitness_block: &str) -> String {
        let text = config_text("");
        let start = text
            .find("[fitness]")
            .expect("the fixture should have a fitness table");
        format!("{}{fitness_block}", &text[..start])
    }

    fn fitness_of(text: &str) -> FitnessConfig {
        Config::from_toml_str(text)
            .expect("config should parse")
            .fitness
    }

    #[test]
    fn each_epidemic_objective_parses_and_shares_one_parameter_block() {
        // The point of the flatten: the same flat TOML keys serve all three.
        let params = "infection_rate = 0.05\nnum_epidemics = 30\n";

        let spread = fitness_of(&fitness_config_text(&format!(
            "[fitness]\ntype = \"epi_spread\"\n{params}"
        )));
        let length = fitness_of(&fitness_config_text(&format!(
            "[fitness]\ntype = \"epi_length\"\n{params}"
        )));
        let matched = fitness_of(&fitness_config_text(&format!(
            "[fitness]\ntype = \"epi_prof_match\"\n{params}target_profile = [0.0, 2.5, 7.0, 1.5]\n"
        )));

        match (spread, length, matched) {
            (
                FitnessConfig::EpiSpread { sir: spread },
                FitnessConfig::EpiLength { sir: length },
                FitnessConfig::EpiProfMatch {
                    sir: matched,
                    target_profile,
                },
            ) => {
                assert_eq!(spread.infection_rate, 0.05);
                assert_eq!(length.num_epidemics, 30);
                assert_eq!(matched.infection_rate, 0.05);
                assert_eq!(target_profile, vec![0.0, 2.5, 7.0, 1.5]);
            }
            other => panic!("expected the three epidemic objectives, got {other:?}"),
        }
    }

    #[test]
    fn a_python_fitness_block_parses() {
        // `config.example.toml` documented this block long before the enum
        // could parse it.
        match fitness_of(&fitness_config_text("[fitness]\ntype = \"python\"\n")) {
            FitnessConfig::Python => {}
            other => panic!("expected a python objective, got {other:?}"),
        }
    }

    #[test]
    fn omitted_retry_settings_default_to_the_cpp_constants() {
        // Both need explicit default fns: `#[serde(default)]` on a `usize`
        // gives 0, and zero retries would quietly turn the re-roll off.
        match fitness_of(&config_text("")) {
            FitnessConfig::EpiSpread { sir } => {
                assert_eq!(sir.min_epidemic_length, 3);
                assert_eq!(sir.max_epidemic_retries, 4);
                assert_eq!(sir.patient_zero, None);
            }
            other => panic!("expected epi_spread, got {other:?}"),
        }
    }

    #[test]
    fn explicit_retry_settings_round_trip() {
        match fitness_of(&fitness_config_text(
            "[fitness]\ntype = \"epi_length\"\ninfection_rate = 0.1\nnum_epidemics = 2\n\
             min_epidemic_length = 1\nmax_epidemic_retries = 9\npatient_zero = 4\n",
        )) {
            FitnessConfig::EpiLength { sir } => {
                assert_eq!(sir.min_epidemic_length, 1);
                assert_eq!(sir.max_epidemic_retries, 9);
                assert_eq!(sir.patient_zero, Some(PatientZero::Node(4)));
            }
            other => panic!("expected epi_length, got {other:?}"),
        }
    }

    /// The deserializer is hand-written, so a form it drops or a stray key it
    /// lets through is ours to catch; and a refusal names every form, since a
    /// writer who got one wrong needs to see the others.
    #[test]
    fn each_patient_zero_form_parses_and_anything_else_is_refused_naming_them() {
        let parse = |value: &str| {
            Config::from_toml_str(&fitness_config_text(&format!(
                "{SIR_BASE}patient_zero = {value}\n"
            )))
        };

        let two = NonZeroUsize::new(2).expect("2 is not zero");
        for (value, form) in [
            ("\"random\"", PatientZero::Random),
            ("\"from_file\"", PatientZero::FromFile),
            ("{ sweeps = 2 }", PatientZero::Sweeps(two)),
        ] {
            match parse(value).expect(value).fitness {
                FitnessConfig::EpiSpread { sir } => assert_eq!(sir.patient_zero, Some(form)),
                other => panic!("expected epi_spread, got {other:?}"),
            }
        }

        // `{ sweeps = 2, node = 3 }` is the stray key a derived table parse
        // would have let through beside a valid one. A count of 0 asked for a
        // run that never sweeps, so its refusal offers no sweeping form.
        for (value, names, offers_sweeps) in [
            ("\"rand\"", "\"rand\"", true),
            ("-1", "-1", true),
            ("1.5", "1.5", true),
            ("{ node = 3 }", "`node`", true),
            ("{ sweeps = 2, node = 3 }", "`node`", true),
            ("{ sweeps = 0 }", "at least once", false),
            ("{ sweeps = 2.5 }", "sweeps = 2.5", true),
            ("{}", "empty table", true),
        ] {
            let message = parse(value).expect_err(value).to_string();
            assert!(message.contains(names), "{value}: {message}");
            assert!(message.contains("patient_zero = 4"), "{value}: {message}");
            assert!(message.contains("\"random\""), "{value}: {message}");
            assert!(message.contains("\"from_file\""), "{value}: {message}");
            assert_eq!(
                message.contains("{ sweeps = 2 }"),
                offers_sweeps,
                "{value}: {message}"
            );
        }
    }

    #[test]
    fn a_whole_number_in_the_target_profile_may_be_written_without_a_decimal_point() {
        // `toml` widens an integer element into the `f64` the field asks for,
        // so a hand-written `[0, 2, 7]` is accepted rather than rejected as a
        // type error. Worth a test because the opposite is the obvious
        // guess, and the natural way to write a profile by hand is without
        // decimal points.
        match fitness_of(&fitness_config_text(
            "[fitness]\ntype = \"epi_prof_match\"\ninfection_rate = 0.05\nnum_epidemics = 30\n\
             target_profile = [0, 2, 7]\n",
        )) {
            FitnessConfig::EpiProfMatch { target_profile, .. } => {
                assert_eq!(target_profile, vec![0.0, 2.0, 7.0]);
            }
            other => panic!("expected epi_prof_match, got {other:?}"),
        }
    }

    #[test]
    fn epi_prof_match_without_a_target_profile_is_an_error() {
        Config::from_toml_str(&fitness_config_text(
            "[fitness]\ntype = \"epi_prof_match\"\ninfection_rate = 0.05\nnum_epidemics = 30\n",
        ))
        .expect_err("epi_prof_match should require a target profile");
    }

    #[test]
    fn a_missing_num_epidemics_is_an_error_rather_than_a_silent_default() {
        // Deliberately required: silently averaging some default number of
        // epidemics would change what every fitness value means.
        Config::from_toml_str(&fitness_config_text(
            "[fitness]\ntype = \"epi_spread\"\ninfection_rate = 0.05\n",
        ))
        .expect_err("num_epidemics should be required");
    }

    #[test]
    fn a_stray_fitness_seed_or_patient_zero_updates_is_rejected_by_name() {
        // Serde cannot catch these: `#[serde(flatten)]` buffers the field's
        // content, so `deny_unknown_fields` on `SirParams` never fires. The
        // keys are caught by reading the raw text instead, because the
        // migration hazard is silent: an old config keeping `seed = 42`
        // would otherwise get a different seeding model, and one keeping
        // `patient_zero_updates = 2` no sweep, with no error.
        for (line, field, points_to) in [
            ("seed = 42", "seed", "master seed"),
            (
                "patient_zero_updates = 2",
                "patient_zero_updates",
                "patient_zero = { sweeps = N }",
            ),
        ] {
            let error = Config::from_toml_str(&fitness_config_text(&format!("{SIR_BASE}{line}\n")))
                .expect_err(line);

            match error {
                ConfigError::Validation {
                    field: named,
                    constraint,
                } => {
                    assert_eq!(named, field);
                    assert!(constraint.contains(points_to), "{constraint}");
                }
                other => panic!("expected a validation error naming `{field}`, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_target_profile_under_any_other_objective_is_rejected_as_a_contradiction() {
        // The profile is required by `epi_prof_match` and rejected as a
        // contradiction if supplied for any other objective. Caught in the
        // same raw-text pass as `seed`, and for the same reason — the flatten
        // swallows it, so the realistic mistake of switching objective and
        // leaving the profile behind would otherwise run as a spread
        // maximization while its author believes a curve is being matched.
        //
        // One loop rather than three near-identical tests: the three objectives
        // differ only in the string, and keeping them together is what stops a
        // fourth non-matching objective being added to the enum and to two of
        // these cases.
        let others = ["epi_spread", "epi_length", "python"];

        for objective in others {
            // The epidemic parameters are valid, so a rejection cannot be a
            // missing-field error wearing this test's name. `python` ignores
            // them.
            let text = fitness_config_text(&format!(
                "[fitness]\ntype = \"{objective}\"\ninfection_rate = 0.05\n\
                 num_epidemics = 30\ntarget_profile = [1.0, 3.0, 8.0]\n"
            ));

            match Config::from_toml_str(&text) {
                Err(ConfigError::Validation { field, .. }) => {
                    assert_eq!(field, "target_profile", "wrong field for {objective}");
                }
                other => panic!("expected `{objective}` to reject a profile, got {other:?}"),
            }
        }
    }

    #[test]
    fn epi_prof_match_with_a_target_profile_is_untouched_by_the_contradiction_check() {
        // The other side of the same clause: the objective that owns the
        // profile still parses AND validates. Both halves matter — the check
        // reads `type` out of loosely-parsed TOML, so getting that comparison
        // backwards would break the one configuration it must leave alone.
        let text = fitness_config_text(
            "[fitness]\ntype = \"epi_prof_match\"\ninfection_rate = 0.05\n\
             num_epidemics = 30\ntarget_profile = [1.0, 3.0, 8.0]\n",
        );

        let config = Config::from_toml_str(&text).expect("epi_prof_match should keep its profile");
        config.validate().expect("the fixture should be valid");

        match config.fitness {
            FitnessConfig::EpiProfMatch { target_profile, .. } => {
                assert_eq!(target_profile, vec![1.0, 3.0, 8.0]);
            }
            other => panic!("expected epi_prof_match, got {other:?}"),
        }
    }

    #[test]
    fn an_unknown_fitness_key_outside_the_named_ones_is_still_ignored() {
        // The raw-text check is deliberately narrow: `seed`,
        // `patient_zero_updates` and `target_profile` by name, not a general
        // unknown-key sweep, which would hand-roll what serde does everywhere
        // else and reject keys as the schema grows. Pinned so the narrowness
        // is a recorded choice rather than an oversight.
        match fitness_of(&fitness_config_text(
            "[fitness]\ntype = \"epi_spread\"\ninfection_rate = 0.05\n\
             num_epidemics = 30\nnot_a_real_key = 42\n",
        )) {
            FitnessConfig::EpiSpread { sir } => assert_eq!(sir.num_epidemics, 30),
            other => panic!("expected epi_spread, got {other:?}"),
        }
    }

    /// Parse without validating, so a test can break exactly one field of an
    /// otherwise-valid fixture and check that `validate` catches that field.
    fn valid_config() -> Config {
        Config::from_toml_str(&config_text("")).expect("the fixture should parse")
    }

    /// The field named by a validation failure — or a panic saying what
    /// happened instead. Tests assert on this rather than on message prose.
    fn validation_field(config: &Config) -> &'static str {
        match config.validate() {
            Err(ConfigError::Validation { field, .. }) => field,
            Err(other) => panic!("expected a validation error, got {other:?}"),
            Ok(()) => panic!("expected the config to be rejected, but it validated"),
        }
    }

    /// The behaviour-preservation guarantee `[crossover]` was added under: a
    /// config written before the operator was selectable names none, and has
    /// to keep running exactly as it did.
    ///
    /// Asserted by parsing rather than by reading the `#[serde(default)]`
    /// attribute, because the attribute is only half of it — a `Default` impl
    /// pointing at a different variant would satisfy the attribute and break
    /// every existing config.
    #[test]
    fn a_config_naming_no_operator_gets_two_point() {
        // The fixture has no `[crossover]` table at all, which is exactly the
        // shape of every config written before this section existed.
        assert!(!config_text("").contains("[crossover]"));

        let config = valid_config();
        match config.crossover {
            CrossoverConfig::TwoPoint => {}
        }
        config
            .validate()
            .expect("a config naming no operator should still validate");
    }

    /// Naming the default explicitly parses to the same thing as leaving it
    /// out — so a user who writes the block to document their intent is not
    /// quietly selecting something else.
    #[test]
    fn naming_two_point_explicitly_matches_leaving_the_block_out() {
        let text = format!("{}\n[crossover]\ntype = \"two_point\"\n", config_text(""));
        let config = Config::from_toml_str(&text).expect("an explicit operator should parse");

        match config.crossover {
            CrossoverConfig::TwoPoint => {}
        }
        config.validate().expect("and should validate");
    }

    /// The same behaviour-preservation guarantee as `[crossover]`'s, but for
    /// the per-genome mutation operator: a config naming neither representation's
    /// mutation keeps running the one it always ran.
    #[test]
    fn a_config_naming_no_mutation_operator_gets_the_representations_default() {
        let edge_edit = valid_config();
        match &edge_edit.genome {
            GenomeConfig::EdgeEdit(cfg) => {
                assert_eq!(cfg.mutation, EdgeEditMutationConfig::RerollGene);
            }
            other => panic!("expected the fixture's edge_edit genome, got {other:?}"),
        }

        let sda =
            Config::from_toml_str(&sda_config_text("")).expect("the sda fixture should parse");
        match &sda.genome {
            GenomeConfig::Sda(cfg) => {
                assert_eq!(cfg.mutation, SdaMutationConfig::RedrawOne);
            }
            other => panic!("expected the fixture's sda genome, got {other:?}"),
        }
    }

    /// An operator GET does not ship is refused by name rather than ignored.
    ///
    /// The section is a tagged enum, so this is serde's rejection, not a check
    /// of ours — pinned because the alternative failure is silent: an unknown
    /// `type` that parsed would run the default operator while the file says
    /// otherwise.
    #[test]
    fn an_unknown_operator_is_rejected() {
        let text = format!("{}\n[crossover]\ntype = \"uniform\"\n", config_text(""));
        assert!(
            Config::from_toml_str(&text).is_err(),
            "an operator GET does not ship should not parse",
        );
    }

    #[test]
    fn the_fixture_config_validates() {
        // Guards every test below: they all assume the fixture is valid before
        // they break one field.
        valid_config()
            .validate()
            .expect("the test fixture should be a valid config");
    }

    #[test]
    fn a_zero_edge_multiplicity_is_rejected() {
        let mut config = valid_config();
        config.max_edge_multiplicity = 0;

        assert_eq!(validation_field(&config), "max_edge_multiplicity");
    }

    #[test]
    fn an_edge_multiplicity_above_the_byte_range_is_rejected() {
        let mut config = valid_config();
        config.max_edge_multiplicity = 256;

        assert_eq!(validation_field(&config), "max_edge_multiplicity");
    }

    #[test]
    fn a_zero_max_mutations_is_rejected() {
        let mut config = valid_config();
        config.max_mutations = 0;

        assert_eq!(validation_field(&config), "max_mutations");
    }

    #[test]
    fn a_negative_crossover_rate_is_rejected() {
        let mut config = valid_config();
        config.crossover_rate = -0.1;

        assert_eq!(validation_field(&config), "crossover_rate");
    }

    #[test]
    fn a_crossover_rate_above_one_is_rejected() {
        let mut config = valid_config();
        config.crossover_rate = 1.1;

        assert_eq!(validation_field(&config), "crossover_rate");
    }

    #[test]
    fn a_negative_mutation_rate_is_rejected() {
        let mut config = valid_config();
        config.mutation_rate = -0.1;

        assert_eq!(validation_field(&config), "mutation_rate");
    }

    #[test]
    fn a_mutation_rate_above_one_is_rejected() {
        let mut config = valid_config();
        config.mutation_rate = 1.1;

        assert_eq!(validation_field(&config), "mutation_rate");
    }

    #[test]
    fn a_negative_infection_rate_is_rejected() {
        let mut config = valid_config();
        let FitnessConfig::EpiSpread { sir } = &mut config.fitness else {
            panic!("the fixture's fitness type should be epi_spread");
        };
        sir.infection_rate = -0.1;

        assert_eq!(validation_field(&config), "infection_rate");
    }

    #[test]
    fn an_infection_rate_above_one_is_rejected() {
        let mut config = valid_config();
        let FitnessConfig::EpiSpread { sir } = &mut config.fitness else {
            panic!("the fixture's fitness type should be epi_spread");
        };
        sir.infection_rate = 1.1;

        assert_eq!(validation_field(&config), "infection_rate");
    }

    #[test]
    fn a_population_smaller_than_the_scope_is_rejected() {
        // The scope draws *distinct* individuals, so it cannot exceed the
        // population. It is the scope's `size` that is at fault here, not the
        // population, and the error says so.
        let mut config = valid_config();
        config.scope = ScopeConfig::RandomSubset { size: 8 };
        config.population_size = 3;

        assert_eq!(validation_field(&config), "size");
    }

    #[test]
    fn a_tournament_larger_than_the_population_is_fine() {
        // It samples the scope *with* replacement, so an oversized tournament
        // just draws some individuals twice. This used to be rejected, because
        // one number was doing both jobs.
        let mut config = valid_config();
        config.selection = SelectionConfig::Tournament {
            tournament_size: 500,
        };
        config.population_size = 10;

        config
            .validate()
            .expect("a tournament may exceed the population it samples");
    }

    #[test]
    fn a_steady_state_run_naming_no_replacement_gets_worst() {
        // Absent means self-elitist, which is the guarantee a run that never
        // thought about it should keep.
        let text = config_text("").replace(
            "type            = \"generational\"\nnum_generations = 500",
            "type              = \"steady_state\"\nnum_mating_events = 1000",
        );
        let config = Config::from_toml_str(&text).expect("steady-state config should parse");

        match config.evolution {
            EvolutionConfig::SteadyState { replacement, .. } => match replacement {
                ReplacementConfig::Worst => {}
                other => panic!("expected the worst default, got {other:?}"),
            },
            other => panic!("expected steady_state, got {other:?}"),
        }
    }

    #[test]
    fn log_interval_is_steady_state_only_and_at_least_one() {
        // Generational would otherwise drop the key in silence and log every
        // generation, which reads as the interval having been honoured.
        let generational = config_text("").replace(
            "num_generations = 500",
            "num_generations = 500\nlog_interval    = 5",
        );
        let error = Config::from_toml_str(&generational).expect_err("generational has no interval");
        match &error {
            ConfigError::Validation { field, constraint } => {
                assert_eq!(*field, "log_interval");
                assert!(constraint.contains("generational"), "{constraint}");
            }
            other => panic!("expected a validation error, got {other:?}"),
        }

        for (interval, accepted) in [(0, false), (1, true)] {
            let text = config_text("").replace(
                "type            = \"generational\"\nnum_generations = 500",
                &format!(
                    "type              = \"steady_state\"\nnum_mating_events = 1000\n\
                     log_interval      = {interval}"
                ),
            );
            let config = Config::from_toml_str(&text).expect("steady-state config should parse");
            if accepted {
                config
                    .validate()
                    .expect("an interval of one logs every event");
            } else {
                assert_eq!(validation_field(&config), "log_interval");
            }
        }
    }

    #[test]
    fn the_scope_size_and_the_tournament_size_are_independent() {
        // The regression this whole split exists to prevent: one number sizing
        // both the scope and the tournament. Steady-state needs a scope of at
        // least four, and must not inherit that floor from a tournament it does
        // not draw.
        let mut config = valid_config();
        config.evolution = EvolutionConfig::SteadyState {
            num_mating_events: Some(1000),
            max_evaluations: None,
            replacement: ReplacementConfig::Worst,
            log_interval: None,
        };
        config.scope = ScopeConfig::RandomSubset { size: 6 };
        config.selection = SelectionConfig::Best;

        config
            .validate()
            .expect("a scope of six with no tournament at all is valid");
    }

    #[test]
    fn a_scope_of_nobody_is_rejected() {
        // The `size > population_size` half of this rule has its own test; the
        // zero end had none. Steady-state's floor of four hides it there, so
        // the case that actually reaches this branch is a subset scope under
        // generational, which has no floor of its own.
        let mut config = valid_config();
        config.evolution = EvolutionConfig::Generational {
            num_generations: Some(500),
            max_evaluations: None,
            elite_count: 1,
        };
        config.scope = ScopeConfig::RandomSubset { size: 0 };

        assert_eq!(validation_field(&config), "size");
    }

    #[test]
    fn a_tournament_of_nobody_is_rejected() {
        // The other settings that retire the search each have their own test;
        // this one had none. Left to run, `Selection::pick` asserts on it deep
        // inside the first breeding event, so the user gets a panic partway
        // through a run instead of a named field before it starts.
        let mut config = valid_config();
        config.selection = SelectionConfig::Tournament { tournament_size: 0 };

        assert_eq!(validation_field(&config), "tournament_size");
    }

    /// A run sized by both keys, by neither, or by a budget too small to score
    /// the starting population would otherwise reach the engine, which either
    /// picks a limit the user did not choose or goes over the budget.
    #[test]
    fn a_run_needs_exactly_one_stopping_key_and_a_budget_that_covers_the_population() {
        let population = valid_config().population_size;
        for (count, budget) in [
            (Some(500), Some(10_000)),
            (None, None),
            (None, Some(population - 1)),
        ] {
            let mut config = valid_config();
            config.evolution = EvolutionConfig::Generational {
                num_generations: count,
                max_evaluations: budget,
                elite_count: 1,
            };
            match config.validate() {
                Err(ConfigError::Validation { field, constraint }) => {
                    assert_eq!(field, "max_evaluations", "{count:?}, {budget:?}");
                    if budget != Some(population - 1) {
                        assert!(constraint.contains("num_generations"), "{constraint}");
                    }
                }
                other => panic!("{count:?}, {budget:?}: expected a rejection, got {other:?}"),
            }
        }

        let mut config = valid_config();
        config.evolution = EvolutionConfig::SteadyState {
            num_mating_events: None,
            max_evaluations: Some(population),
            replacement: ReplacementConfig::Worst,
            log_interval: None,
        };
        config
            .validate()
            .expect("a budget of exactly the population is enough to start");
    }

    #[test]
    fn an_elite_count_equal_to_the_population_is_rejected() {
        // Equal, not merely greater: equal already means nothing breeds and the
        // run is a fixed point.
        let mut config = valid_config();
        config.evolution = EvolutionConfig::Generational {
            num_generations: Some(500),
            max_evaluations: None,
            elite_count: config.population_size,
        };

        assert_eq!(validation_field(&config), "elite_count");
    }

    #[test]
    fn the_scope_floor_of_four_applies_to_steady_state_only() {
        // Four is two parents plus the two they replace, all distinct. It binds
        // the scope, not any scheme, so a scheme's own size is irrelevant here.
        let mut config = valid_config();
        config.scope = ScopeConfig::RandomSubset { size: 3 };

        // Generational displaces nobody, so it has no such floor.
        config
            .validate()
            .expect("generational imposes no scope floor");

        config.evolution = EvolutionConfig::SteadyState {
            num_mating_events: Some(1000),
            max_evaluations: None,
            replacement: ReplacementConfig::Worst,
            log_interval: None,
        };
        assert_eq!(validation_field(&config), "size");
    }

    #[test]
    fn an_init_state_outside_the_state_count_is_rejected() {
        let mut config = valid_config();
        config.genome = sda_genome(12, 12);

        assert_eq!(validation_field(&config), "init_state");
    }

    /// An sda genome block with valid mutation rates, so a test about some
    /// other field does not have to spell them out.
    fn sda_genome(num_states: usize, init_state: usize) -> GenomeConfig {
        GenomeConfig::Sda(SdaGenomeConfig {
            num_states,
            max_resp_len: 4,
            init_state,
            init_char_mutation_rate: default_init_char_mutation_rate(),
            transition_vs_response_rate: default_transition_vs_response_rate(),
            zero_probability: None,
            seeded_sda: None,
            min_edges_per_node: None,
            max_edges_per_node: None,
            min_weight_per_node: None,
            max_weight_per_node: None,
            max_dead_fraction: None,
            mutation: SdaMutationConfig::default(),
        })
    }

    #[test]
    fn an_sda_probability_outside_zero_to_one_is_rejected() {
        for field in [
            "init_char_mutation_rate",
            "transition_vs_response_rate",
            "zero_probability",
        ] {
            for value in ["-0.1", "1.5", "nan"] {
                let mut config = valid_config();
                config.genome = sda_genome(12, 0);
                if let GenomeConfig::Sda(sda) = &mut config.genome {
                    let parsed: f64 = value.parse().expect("test literal parses");
                    match field {
                        "init_char_mutation_rate" => sda.init_char_mutation_rate = parsed,
                        "transition_vs_response_rate" => sda.transition_vs_response_rate = parsed,
                        _ => sda.zero_probability = Some(parsed),
                    }
                }

                assert_eq!(
                    validation_field(&config),
                    field,
                    "{field} = {value} should be rejected"
                );
            }
        }
    }

    /// Validate the fixture's 100 nodes as an SDA with these necrotic bounds.
    fn with_bounds(cap: u32, bounds: [Option<f64>; 4]) -> Config {
        let mut config = valid_config();
        config.max_edge_multiplicity = cap;
        config.genome = sda_genome(12, 0);
        if let GenomeConfig::Sda(sda) = &mut config.genome {
            [
                sda.min_edges_per_node,
                sda.max_edges_per_node,
                sda.min_weight_per_node,
                sda.max_weight_per_node,
            ] = bounds;
        }
        config
    }

    #[test]
    fn a_necrotic_bound_must_be_finite_and_not_negative() {
        let fields = [
            "min_edges_per_node",
            "max_edges_per_node",
            "min_weight_per_node",
            "max_weight_per_node",
        ];
        for (index, field) in fields.iter().enumerate() {
            for value in [-0.1, f64::NAN, f64::INFINITY] {
                let mut bounds = [None; 4];
                bounds[index] = Some(value);
                assert_eq!(
                    validation_field(&with_bounds(5, bounds)),
                    *field,
                    "{field} = {value}"
                );
            }

            // Each stands alone.
            let mut bounds = [None; 4];
            bounds[index] = Some(1.0);
            with_bounds(5, bounds)
                .validate()
                .expect("one bound is enough");
        }
    }

    #[test]
    fn necrotic_bounds_that_no_graph_can_meet_are_rejected() {
        // A complete graph on 100 nodes has 49.5 edges per node, which a maximum
        // above that does not change.
        for (cap, bounds, field) in [
            (5, [Some(49.6), None, None, None], "min_edges_per_node"),
            (
                5,
                [Some(60.0), Some(70.0), None, None],
                "min_edges_per_node",
            ),
            (5, [Some(2.0), Some(1.0), None, None], "min_edges_per_node"),
            (2, [None, None, Some(99.1), None], "min_weight_per_node"),
            (
                2,
                [None, Some(70.0), Some(110.0), Some(120.0)],
                "min_weight_per_node",
            ),
            (5, [None, None, Some(2.0), Some(1.0)], "min_weight_per_node"),
            // Two edges of weight 2 cannot weigh 5, nor three weigh under 3.
            (2, [None, Some(2.0), Some(5.0), None], "min_weight_per_node"),
            (2, [Some(3.0), None, None, Some(2.0)], "max_weight_per_node"),
        ] {
            assert_eq!(
                validation_field(&with_bounds(cap, bounds)),
                field,
                "{bounds:?}"
            );
        }

        // Every limit exactly met, and the published bounds.
        for (cap, bounds) in [
            (2, [Some(49.5), Some(49.5), Some(99.0), Some(99.0)]),
            (2, [Some(2.0), Some(2.0), Some(4.0), Some(4.0)]),
            (2, [Some(3.0), None, None, Some(3.0)]),
            (5, [Some(1.0), Some(4.0), Some(4.0), Some(16.0)]),
        ] {
            if let Err(error) = with_bounds(cap, bounds).validate() {
                panic!("{bounds:?} should validate, got {error}");
            }
        }
    }

    #[test]
    fn a_dead_limit_is_a_fraction_and_needs_a_necrotic_bound() {
        let bounds = [None, Some(4.0), None, None];
        for (bounds, fraction, accepted) in [
            (bounds, 0.0, true),
            (bounds, 1.0, true),
            (bounds, -0.1, false),
            (bounds, 1.1, false),
            (bounds, f64::NAN, false),
            (bounds, f64::INFINITY, false),
            // Any one of the four bounds is enough.
            ([Some(1.0), None, None, None], 0.5, true),
            ([None, None, Some(1.0), None], 0.5, true),
            ([None, None, None, Some(1.0)], 0.5, true),
            // In range, but nothing is ever dead for it to count.
            ([None; 4], 0.5, false),
        ] {
            let mut config = with_bounds(5, bounds);
            if let GenomeConfig::Sda(sda) = &mut config.genome {
                sda.max_dead_fraction = Some(fraction);
            }
            if accepted {
                config.validate().expect("a fraction beside a bound");
            } else {
                assert_eq!(
                    validation_field(&config),
                    "max_dead_fraction",
                    "{fraction} with {bounds:?}"
                );
            }
        }
    }

    #[test]
    fn an_edge_edit_genome_refuses_the_necrotic_keys() {
        for key in ["min_edges_per_node", "max_dead_fraction"] {
            let error = Config::from_toml_str(&config_text(&format!("{key} = 1.0")))
                .expect_err("only an sda genome is filtered");
            assert!(
                error.to_string().contains(key),
                "the error should name the key, got: {error}"
            );
        }
    }

    #[test]
    fn omitted_mutation_rates_fall_back_to_sda_s_own_defaults() {
        let config = Config::from_toml_str(&sda_config_text("")).expect("sda config parses");

        match config.genome {
            GenomeConfig::Sda(sda) => {
                assert_eq!(
                    sda.init_char_mutation_rate,
                    crate::genomes::sda::DEFAULT_INIT_CHAR_MUTATION_RATE
                );
                assert_eq!(
                    sda.transition_vs_response_rate,
                    crate::genomes::sda::DEFAULT_TRANSITION_VS_RESPONSE_RATE
                );
            }
            other => panic!("expected sda, got {other:?}"),
        }
    }

    // An omitted operation is a probability of 0, not a share equal to the
    // others: if it still defaulted to 1.0, a block naming only the operations
    // its author wanted would be rejected, or worse, sum to 1 by accident.
    // And a block written for the relative reading must fail at load, under
    // the field's name, rather than reach a run.
    #[test]
    fn operation_weights_are_absolute_and_a_relative_block_fails_at_load() {
        let weights = edge_edit_weights(&config_text(
            "\n[genome.operation_weights]\nadd = 0.6\nnull = 0.4\n",
        ));
        assert_eq!(
            weights,
            EdgeEditOperationWeights {
                toggle: 0.0,
                hop: 0.0,
                add: 0.6,
                delete: 0.0,
                swap: 0.0,
                local_toggle: 0.0,
                local_add: 0.0,
                local_delete: 0.0,
                null: 0.4,
            }
        );

        let relative = Config::from_toml_str(&config_text(
            "\n[genome.operation_weights]\n\
             toggle = 1.0\nhop = 1.0\nadd = 2.0\ndelete = 1.0\nswap = 1.0\n\
             local_toggle = 1.0\nlocal_add = 1.0\nlocal_delete = 1.0\nnull = 0.5\n",
        ))
        .expect("a relative-era block still parses");
        assert_eq!(validation_field(&relative), "operation_weights");
        let message = relative.validate().unwrap_err().to_string();
        assert!(message.contains("before v0.95"), "got: {message}");
    }

    // Left out, the key must be 0.0 so an existing config keeps its one-copy
    // Add and Delete; out of range it must fail at load, not when a run builds
    // its sampler.
    #[test]
    fn fill_or_clear_probability_defaults_to_zero_and_is_checked_at_load() {
        let probability = |config: &Config| match &config.genome {
            GenomeConfig::EdgeEdit(edge_edit) => edge_edit.fill_or_clear_probability,
            other => panic!("expected an edge-edit genome, got {other:?}"),
        };
        let omitted = Config::from_toml_str(&config_text("")).expect("config should parse");
        assert_eq!(probability(&omitted), 0.0);
        let half = Config::from_toml_str(&config_text("fill_or_clear_probability = 0.5"))
            .expect("config should parse");
        assert_eq!(probability(&half), 0.5);
        assert!(half.validate().is_ok());

        for value in ["-0.1", "1.5", "nan"] {
            let config = Config::from_toml_str(&config_text(&format!(
                "fill_or_clear_probability = {value}"
            )))
            .expect("config should parse");
            assert_eq!(
                validation_field(&config),
                "fill_or_clear_probability",
                "{value} should be rejected"
            );
        }
    }

    /// Build a config whose only unusual part is its `[fitness]` table.
    fn config_with_fitness(fitness_block: &str) -> Config {
        Config::from_toml_str(&fitness_config_text(fitness_block))
            .expect("the fitness fixture should parse")
    }

    const SIR_BASE: &str =
        "[fitness]\ntype = \"epi_spread\"\ninfection_rate = 0.05\nnum_epidemics = 30\n";

    #[test]
    fn a_zero_num_epidemics_is_rejected() {
        let config = config_with_fitness(
            "[fitness]\ntype = \"epi_spread\"\ninfection_rate = 0.05\nnum_epidemics = 0\n",
        );

        assert_eq!(validation_field(&config), "num_epidemics");
    }

    #[test]
    fn a_min_epidemic_length_of_zero_is_rejected_but_one_is_legal() {
        let zero = config_with_fitness(&format!("{SIR_BASE}min_epidemic_length = 0\n"));
        assert_eq!(validation_field(&zero), "min_epidemic_length");

        // 1 means "never re-roll" — every epidemic already has length >= 1,
        // so 1 is the only way to opt out of the re-roll's deliberate bias.
        // Pinned so nobody "corrects" the floor to 2.
        config_with_fitness(&format!("{SIR_BASE}min_epidemic_length = 1\n"))
            .validate()
            .expect("min_epidemic_length = 1 disables the re-roll and is legal");

        // Retries count re-runs after the first attempt, so 0 still runs each
        // epidemic once.
        config_with_fitness(&format!("{SIR_BASE}max_epidemic_retries = 0\n"))
            .validate()
            .expect("max_epidemic_retries = 0 runs each epidemic once and is legal");
    }

    /// A generational run would ignore the sweeps without a word, and the
    /// warning is all that tells a budgeted run its sweeps take the budget.
    #[test]
    fn patient_zero_sweeps_are_refused_under_generational_and_warn_at_the_budget() {
        let swept = format!("{SIR_BASE}patient_zero = {{ sweeps = 2 }}\n");
        let config = config_with_fitness(&swept);
        assert_eq!(validation_field(&config), "patient_zero");
        assert!(
            config
                .validate()
                .expect_err("generational cannot sweep")
                .to_string()
                .contains("{ sweeps = 2 }")
        );

        // 200 individuals on 100 nodes: a sweep costs 20200 evaluations, and
        // the first ends at 20400, past the halfway point of 40000.
        for (budget, warned) in [(40_000, true), (100_000, false)] {
            let mut config = config_with_fitness(&swept);
            config.evolution = EvolutionConfig::SteadyState {
                num_mating_events: None,
                max_evaluations: Some(budget),
                replacement: ReplacementConfig::Worst,
                log_interval: None,
            };
            config.validate().expect("steady-state may sweep");

            let warnings = config.load_warnings();
            assert_eq!(
                warnings.len(),
                usize::from(warned),
                "{budget}: {warnings:?}"
            );
            if warned {
                assert!(warnings[0].starts_with("patient_zero = { sweeps = 2 }"));
                assert!(
                    warnings[0].ends_with("after 0 mating events and 20400 evaluations"),
                    "{}",
                    warnings[0]
                );
            }
        }
    }

    #[test]
    fn an_sda_patient_zero_outside_the_network_or_from_a_file_is_rejected() {
        // The fixture's network_size is 100, so 100 is one past the last node.
        // With no saved SDA, nodes are numbered from 0 and no file could
        // supply a node.
        let sda_with = |genome_extra: &str, value: &str| {
            Config::from_toml_str(&format!(
                "{}patient_zero = {value}\n",
                sda_config_text(genome_extra)
            ))
            .expect("the fixture parses")
        };
        let no_saved_sda = ["", "\nseeded_sda = \"\""];
        for genome_extra in no_saved_sda {
            for value in ["100", "\"from_file\""] {
                assert_eq!(
                    validation_field(&sda_with(genome_extra, value)),
                    "patient_zero",
                    "{genome_extra:?} with {value}"
                );
            }
        }
        sda_with("", "99")
            .validate()
            .expect("the last node is a legal patient zero");

        // A pin waits for the file that decides its numbering, and
        // `"from_file"` for the file that may carry a node: a saved SDA, or an
        // edge-edit base graph.
        for value in ["100", "\"from_file\""] {
            sda_with("\nseeded_sda = \"seed.txt\"", value)
                .validate()
                .expect("a 1-indexed saved SDA of 100 nodes has a node 100, and may carry one");
        }
        config_with_fitness(&format!("{SIR_BASE}patient_zero = 100\n"))
            .validate()
            .expect("a 1-indexed base graph of 100 nodes has a node 100");
    }

    /// An otherwise-valid `epi_prof_match` config carrying the given profile,
    /// written as TOML so the array goes through deserialization first.
    fn config_with_profile(profile: &str) -> Config {
        config_with_fitness(&format!(
            "[fitness]\ntype = \"epi_prof_match\"\ninfection_rate = 0.05\nnum_epidemics = 30\n\
             target_profile = {profile}\n"
        ))
    }

    #[test]
    fn an_empty_target_profile_is_rejected() {
        assert_eq!(
            validation_field(&config_with_profile("[]")),
            "target_profile"
        );
    }

    #[test]
    fn a_non_finite_target_profile_element_is_rejected() {
        // All three of TOML's non-finite floats, each in second position so the
        // check is seen to scan past the first element.
        for profile in ["[1.0, nan]", "[1.0, inf]", "[1.0, -inf]"] {
            assert_eq!(
                validation_field(&config_with_profile(profile)),
                "target_profile",
                "{profile} should be rejected"
            );
        }

        config_with_profile("[0.0, 2.5, 7.0]")
            .validate()
            .expect("a finite profile is legal");
    }

    #[test]
    fn a_python_objective_skips_the_epidemic_checks() {
        // `python` carries no SIR block at all, so none of the checks above
        // have anything to read.
        config_with_fitness("[fitness]\ntype = \"python\"\n")
            .validate()
            .expect("a python objective has no SIR parameters to check");
    }

    #[test]
    fn a_validation_error_names_both_the_field_and_its_constraint() {
        // What the Python front end turns into an exception message.
        let mut config = valid_config();
        config.max_mutations = 0;
        let message = config
            .validate()
            .expect_err("max_mutations = 0 should be rejected")
            .to_string();

        assert!(
            message.contains("max_mutations") && message.contains("at least 1"),
            "the message should name the field and its constraint, got: {message}"
        );
    }

    /// The sequence both front ends run: read the file, parse it, validate it.
    /// Spelled out here rather than behind a `Config::from_path` helper —
    /// there was one, and nothing could use it, because every real caller also
    /// needs the raw text as the run's provenance record and the helper
    /// discarded it.
    fn load_and_validate(path: &str) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(ConfigError::Io)?;
        let config = Config::from_toml_str(&text)?;
        config.validate()?;
        Ok(config)
    }

    #[test]
    fn the_example_config_loads_and_validates_from_disk() {
        load_and_validate(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../config.example.toml"
        ))
        .expect("the shipped example config should load and validate");
    }

    #[test]
    fn a_missing_config_file_is_an_io_error_rather_than_a_panic() {
        match load_and_validate("no/such/directory/config.toml") {
            Err(ConfigError::Io(_)) => {}
            other => panic!("expected an Io error, got {other:?}"),
        }
    }

    #[test]
    fn a_config_file_that_breaks_a_constraint_fails_to_load() {
        let dir = std::env::temp_dir().join("get_config_validate_test");
        std::fs::create_dir_all(&dir).expect("the temp dir should be creatable");
        let path = dir.join("bad_config.toml");
        std::fs::write(&path, format!("max_mutations = 0\n{}", config_text("")))
            .expect("the temp config should be writable");

        let error = load_and_validate(path.to_str().unwrap())
            .expect_err("an invalid config should not load");
        std::fs::remove_file(&path).ok();

        match error {
            ConfigError::Validation { field, .. } => assert_eq!(field, "max_mutations"),
            other => panic!("expected a validation error, got {other:?}"),
        }
    }

    #[test]
    fn the_example_config_parses() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../config.example.toml"
        ))
        .expect("config.example.toml should be readable");

        Config::from_toml_str(&text).expect("the shipped example config should parse");
    }

    /// The example's alternative `[genome]` blocks are commented out, so
    /// `the_example_config_parses` never reads them and a typo in one ships
    /// silently — a wrong key name, or explanatory prose left inside the region
    /// a user uncomments. This uncomments the sda block and parses it.
    #[test]
    fn the_examples_commented_sda_genome_block_parses() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../config.example.toml"
        ))
        .expect("config.example.toml should be readable");

        // The block is the run of comment lines starting at `# [genome]`; the
        // header itself is dropped so what is left is a bare `type = "sda"`
        // table that deserializes straight into `GenomeConfig`.
        let mut block = String::new();
        let mut inside = false;
        for line in text.lines() {
            let stripped = line.strip_prefix('#').map(|rest| rest.trim_start());
            match stripped {
                Some("[genome]") => inside = true,
                // A second table header ends the block. Setup B is commented
                // out as a whole, `#` and all, so its blank separator lines are
                // still comments and the run does not end at one -- without
                // this the collector swallows [fitness] too.
                Some(content) if inside && content.starts_with('[') => break,
                Some(content) if inside => {
                    block.push_str(content);
                    block.push('\n');
                }
                // Any non-comment line ends the block, including the blank one
                // that follows it.
                _ if inside => break,
                _ => {}
            }
        }
        assert!(
            block.contains("type"),
            "no commented [genome] block found in the example"
        );

        let genome: GenomeConfig =
            toml::from_str(&block).expect("the commented sda block should parse");
        match genome {
            GenomeConfig::Sda(sda) => {
                assert_eq!(sda.num_states, 12);
                assert_eq!(
                    sda.init_char_mutation_rate,
                    crate::genomes::sda::DEFAULT_INIT_CHAR_MUTATION_RATE
                );
                assert_eq!(
                    sda.transition_vs_response_rate,
                    crate::genomes::sda::DEFAULT_TRANSITION_VS_RESPONSE_RATE
                );
            }
            other => panic!("expected the sda genome, got {other:?}"),
        }
    }

    /// A `struct_match` config, with `overrides` folded into `[fitness]`.
    fn struct_match_config(overrides: &str) -> Config {
        let text = format!(
            r#"
population_size = 20
network_size    = 30
crossover_rate  = 0.9
mutation_rate   = 0.2
max_edge_multiplicity = 1

[evolution]
type            = "generational"
num_generations = 5

[scope]
type = "global"

[selection]
type            = "tournament"
tournament_size = 3

[genome]
type        = "edge_edit"
gene_length = 32

[fitness]
type = "struct_match"
reference_folder = "reference"
{overrides}
"#
        );
        Config::from_toml_str(&text).expect("the struct_match fixture should parse")
    }

    #[test]
    fn a_struct_match_config_validates_and_names_itself() {
        let config = struct_match_config("");

        config
            .validate()
            .expect("the struct_match fixture should be valid");
        assert_eq!(config.fitness.type_name(), "struct_match");
    }

    #[test]
    fn struct_match_defaults_every_field_but_the_folder() {
        // The example block a user copies is one line plus the type, so the
        // defaults are what most runs actually use.
        let config = struct_match_config("");

        match &config.fitness {
            FitnessConfig::StructMatch {
                reference_folder,
                degree_bins,
                spectral_gamma,
                density_weight,
                ..
            } => {
                assert_eq!(reference_folder, "reference");
                assert_eq!(*degree_bins, 50);
                assert_eq!(*spectral_gamma, 1.0);
                assert_eq!(*density_weight, 1.0);
            }
            other => panic!("expected struct_match, got {other:?}"),
        }
    }

    #[test]
    fn struct_match_requires_an_unweighted_graph() {
        // The three statistics count neighbours rather than summing weights,
        // so a multigraph would be scored as though parallel edges were one.
        let mut config = struct_match_config("");
        config.max_edge_multiplicity = 3;

        assert_eq!(validation_field(&config), "max_edge_multiplicity");
    }

    #[test]
    fn struct_match_rejects_the_settings_that_would_retire_the_search() {
        // Each of these leaves a run that produces numbers and searches
        // nothing, which is the failure this objective keeps having to guard.
        let cases = [
            ("degree_bins = 0", "degree_bins"),
            ("clustering_bins = 0", "clustering_bins"),
            ("spectral_bins = 0", "spectral_bins"),
            ("degree_gamma = 0.0", "degree_gamma"),
            ("clustering_gamma = -1.0", "clustering_gamma"),
            ("spectral_gamma = nan", "spectral_gamma"),
            ("degree_weight = -0.5", "degree_weight"),
            ("density_weight = -1.0", "density_weight"),
        ];

        for (override_text, expected_field) in cases {
            let config = struct_match_config(override_text);
            assert_eq!(
                validation_field(&config),
                expected_field,
                "`{override_text}` should be rejected against {expected_field}"
            );
        }
    }

    #[test]
    fn struct_match_rejects_an_all_zero_set_of_weights() {
        // Every candidate then scores identically: selection stops
        // discriminating while the run still logs generations.
        let config = struct_match_config(
            "degree_weight = 0.0\nclustering_weight = 0.0\nspectral_weight = 0.0",
        );

        assert_eq!(validation_field(&config), "degree_weight");
    }

    #[test]
    fn struct_match_accepts_switching_one_family_off() {
        // Zeroing a single weight is legitimate — it is how a user drops a
        // family whose reference set cannot support it.
        struct_match_config("clustering_weight = 0.0")
            .validate()
            .expect("one zero weight among three is a valid choice");
    }

    #[test]
    fn struct_match_rejects_an_empty_reference_folder_name() {
        // The *name* is checked here; the folder's contents are not, because
        // `validate` does no I/O. Anything needing the filesystem — a missing
        // folder, an empty one, files that do not parse — belongs to dispatch.
        let text = r#"
population_size = 20
network_size    = 30
crossover_rate  = 0.9
mutation_rate   = 0.2
max_edge_multiplicity = 1

[evolution]
type            = "generational"
num_generations = 5

[scope]
type = "global"

[selection]
type            = "tournament"
tournament_size = 3

[genome]
type        = "edge_edit"
gene_length = 32

[fitness]
type = "struct_match"
reference_folder = "   "
"#;
        let config = Config::from_toml_str(text).expect("a blank folder name still parses");

        assert_eq!(validation_field(&config), "reference_folder");
    }
}
