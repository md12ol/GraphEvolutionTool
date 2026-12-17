//! Evolve graphs with a genetic algorithm, from Rust or from Python.
//!
//! A run is described entirely by a `config.toml` — population and network
//! size, the evolution strategy, the genome representation, and the objective
//! to optimize — and three entry points read that same document, so a run
//! means the same thing whichever one drives it:
//!
//! - [`run_from_toml`] and [`run_many_from_toml`], for a Rust caller, with no
//!   Python interpreter involved.
//! - The `get-run` binary, which is those two behind a command line.
//! - [`GraphEvolver`], which is also the `get` Python extension module: built
//!   from a config file, or from config objects assembled in Python.
//!
//! A fourth route bypasses config entirely: the engine types in [`evolver`],
//! [`genomes`], [`fitness`] and [`graph`], for a caller driving their own loop
//! with a native objective and no `Config`, no TOML, and no Python involved —
//! see `examples/library_route.rs`.
//!
//! Fitness reaches a caller **as-measured** — the units and sign the objective
//! returned. The lower-is-better form the engine compares on is internal and
//! never leaves it.

// Denied here rather than in CI, so a doc link into a private item fails on the
// machine that wrote it.
#![deny(rustdoc::private_intra_doc_links, rustdoc::redundant_explicit_links)]

mod config;
mod dispatch;
pub mod evolver;
pub mod fitness;
pub mod genomes;
pub mod graph;
pub mod graph_io;
mod py_config;
pub mod py_result;
pub mod sir;
pub mod stats;

use crate::config::{
    Config, ConfigError, FitnessConfig, GenomeConfig, PatientZero, SdaGenomeConfig,
};
use crate::dispatch::StartingPoint;
use crate::evolver::{GenerationStats, PatientZeroSweep};
use crate::fitness::{Direction, PyFitness};
use crate::genomes::{Genome, SdaGenome};
use crate::graph::Graph;
use crate::graph_io::{LoadWarning, SourcedEdge, canonicalize};
use crate::py_config::{
    PyConfig, PyCrossoverConfig, PyEdgeEditMutationConfig, PyEvolutionConfig, PyFitnessConfig,
    PyGenomeConfig, PyOperationWeights, PyReplacementConfig, PyScopeConfig, PySdaMutationConfig,
    PySelectionConfig, PySirParams, PySweeps, config_error_to_py,
};
use crate::py_result::{PyGenerationStats, PyRunResult};
use crate::stats::ReferenceStatistics;
use pyo3::exceptions::{PyUserWarning, PyValueError};
use pyo3::prelude::*;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// One graph as a folder load hands it back: the file it was read from, its
/// node count, and its edges as `(u, v, multiplicity)`.
type NamedGraph = (String, usize, Vec<(usize, usize, u32)>);

/// Raise every warning a load produced through Python's `warnings` machinery.
///
/// `stacklevel` is 2, so a message points at the line that called the setter
/// rather than at this function.
fn emit_load_warnings(
    py: Python<'_>,
    source: &str,
    warnings: &[impl std::fmt::Display],
) -> PyResult<()> {
    let category = py.get_type::<PyUserWarning>();

    for warning in warnings {
        let text = format!("{source}: {warning}");
        let message = CString::new(text).map_err(|_| {
            PyValueError::new_err("a load warning could not be converted for Python")
        })?;

        PyErr::warn(py, &category, &message, 2)?;
    }

    Ok(())
}

/// Raise every warning a load produced, on either route.
///
/// `Some(py)` raises a `UserWarning`; `None` — the Rust route, which never
/// acquires the GIL — prints the same text to stderr, the only sink it has.
pub(crate) fn emit_load_warnings_maybe(
    py: Option<Python<'_>>,
    source: &str,
    warnings: &[impl std::fmt::Display],
) -> PyResult<()> {
    match py {
        Some(py) => emit_load_warnings(py, source, warnings),
        None => {
            for warning in warnings {
                eprintln!("{source}: {warning}");
            }
            Ok(())
        }
    }
}

/// Load the base graph a config names, resolved against the config file itself.
///
/// `Ok(None)` when the genome is not edge-edit, or names no base graph. The
/// path is relative to the config file's directory rather than the working
/// directory, so a folder holding a config and the graph it names runs from
/// wherever it is unpacked; an absolute path is taken as given.
///
/// The two routes that reach this both load a `Config` *from a path*, which is
/// what makes the key resolvable at all. A config assembled in Python has no
/// directory to resolve against, so it has no such key and uses
/// [`GraphEvolver::set_base_graph_from_file`].
///
/// The graph comes back with the file's own `# min_node_index`, which is the
/// numbering the run's results are written back out in.
fn config_base_graph(
    py: Option<Python<'_>>,
    config: &Config,
    config_path: &Path,
) -> PyResult<Option<BaseGraph>> {
    let GenomeConfig::EdgeEdit(edge_edit) = &config.genome else {
        return Ok(None);
    };
    let Some(named) = &edge_edit.base_graph else {
        return Ok(None);
    };

    let path = beside_config(config_path, named);
    let loaded = graph_io::load_edge_file(&path, config.network_size, config.max_edge_multiplicity)
        .map_err(|err| PyValueError::new_err(err.to_string()))?;

    emit_load_warnings_maybe(py, &loaded.source, &loaded.warnings)?;

    Ok(Some(base_graph_from_file(py, &loaded, config)?))
}

/// A path a config names, read from the config file's own directory unless it
/// is absolute.
fn beside_config(config_path: &Path, named: &str) -> PathBuf {
    let named = Path::new(named);
    match config_path.parent() {
        Some(directory) if named.is_relative() => directory.join(named),
        _ => named.to_path_buf(),
    }
}

/// Load the saved SDA a config's `seeded_sda` names, resolved against the
/// config file the way `base_graph` is.
///
/// `Ok(None)` when the genome is not SDA, or the key is left out or `""`.
/// Loaded with the config rather than at `run`, so a bad file is an error
/// where the config was named.
fn config_seeded_sda(
    py: Option<Python<'_>>,
    config: &Config,
    config_path: &Path,
) -> PyResult<Option<SeededSda>> {
    let GenomeConfig::Sda(sda) = &config.genome else {
        return Ok(None);
    };
    let named = match &sda.seeded_sda {
        Some(named) if !named.is_empty() => named,
        _ => return Ok(None),
    };

    let path = beside_config(config_path, named);
    if !path.is_file() {
        return Err(PyValueError::new_err(format!(
            "seeded_sda names `{}`, which is not an existing file; a relative path is read \
             from the config file's own directory",
            path.display(),
        )));
    }

    let loaded = graph_io::load_edge_file(&path, config.network_size, config.max_edge_multiplicity)
        .map_err(|err| PyValueError::new_err(format!("seeded_sda: {err}")))?;

    emit_load_warnings_maybe(py, &loaded.source, &loaded.warnings)?;

    seeded_sda_from_file(py, &loaded, config, sda).map(Some)
}

/// A saved SDA ready to seed a run, with what its file hands on from the run
/// that wrote it.
#[derive(Debug)]
struct SeededSda {
    genome: SdaGenome,
    hand_off: HandOff,
}

/// Read the genome out of a loaded result file and prove it is the SDA that
/// file's graph came from, under this config.
///
/// The printed genome does not record `init_state`, and its alphabet and state
/// count alone cannot show that, so the proof is to express it under this
/// config and compare with the file's own edge rows. A seed is also refused if
/// it is dead under this run's necrotic bounds, because every starting
/// individual must be alive and a seed cannot be redrawn.
fn seeded_sda_from_file(
    py: Option<Python<'_>>,
    loaded: &graph_io::EdgeFile,
    config: &Config,
    sda: &SdaGenomeConfig,
) -> PyResult<SeededSda> {
    let refuse = |problem: String| {
        PyValueError::new_err(format!("seeded_sda: `{}` {problem}", loaded.source))
    };

    if loaded.num_nodes != config.network_size {
        return Err(refuse(format!(
            "states `# nodes = {}` but network_size is {}; a saved SDA seeds a run of the \
             size it was evolved at",
            loaded.num_nodes, config.network_size,
        )));
    }

    let (hand_off, overridden) = hand_off_from_file(loaded, config)
        .map_err(|problem| PyValueError::new_err(format!("seeded_sda: {problem}")))?;
    emit_load_warnings_maybe(py, &loaded.source, overridden.as_slice())?;

    let Some(text) = loaded.genome_text() else {
        return Err(refuse(
            "has no `# genome` block; name a result file an SDA run wrote".to_string(),
        ));
    };
    let genome = SdaGenome::from_printed(&text, sda.max_resp_len)
        .map_err(|problem| refuse(format!("does not hold an SDA genome: {problem}")))?;

    let num_states = genome.transitions().len();
    if num_states != sda.num_states {
        return Err(refuse(format!(
            "holds an SDA of {num_states} states but num_states is {}; crossover swaps states \
             by index, so every individual must have the same number",
            sda.num_states,
        )));
    }

    // `from_printed` refuses an automaton with no states, so row 0 exists.
    let num_chars = genome.transitions()[0].len();
    let expected_chars = config.max_edge_multiplicity as usize + 1;
    if num_chars != expected_chars {
        return Err(refuse(format!(
            "holds an SDA over {num_chars} characters, which is max_edge_multiplicity = {}, \
             but this run's max_edge_multiplicity is {}",
            num_chars - 1,
            config.max_edge_multiplicity,
        )));
    }

    let mut longest = 0;
    for state_responses in genome.responses() {
        for response in state_responses {
            longest = longest.max(response.len());
        }
    }
    if longest > sda.max_resp_len {
        return Err(refuse(format!(
            "holds a response of {longest} characters but max_resp_len is {}; the run that \
             wrote it allowed longer responses than this one does",
            sda.max_resp_len,
        )));
    }

    let context = dispatch::sda_context(config, sda)?;
    let expressed = genome.express(&context);
    if expressed != loaded.to_graph(config.max_edge_multiplicity) {
        return Err(refuse(
            "holds a genome that, expressed under this config, does not give back the file's \
             own edge rows; init_state must be the one the run that wrote it used"
                .to_string(),
        ));
    }

    if let Some((key, bound, measured)) = context.necrotic_bounds.violation(&expressed) {
        return Err(refuse(format!(
            "holds an SDA whose network is dead under this run's {key} = {bound}, at \
             {measured} per node; every starting individual must be alive, and a saved SDA \
             cannot be redrawn"
        )));
    }

    Ok(SeededSda { genome, hand_off })
}

/// What the base graph or saved SDA a run starts from hands on to it.
#[derive(Debug)]
struct HandOff {
    /// The numbering the file or list arrived in, which a pinned
    /// `patient_zero` is read in. A base graph's results are written back in
    /// it too; an SDA run's are always 0-indexed.
    min_node_index: i64,
    /// What the runs before this one spent: the file's own `# evaluations`
    /// plus its `# prior_evaluations`.
    prior_evaluations: usize,
    /// The file's `# patient_zero`, in the engine's numbering.
    patient_zero: Option<usize>,
}

/// Read the evaluation count and the patient zero a loaded result file hands
/// on.
///
/// Refuses what [`starting_patient_zero`] refuses for this file. Also gives
/// the warning to raise when a pinned `patient_zero` overrides the file's own
/// node.
fn hand_off_from_file(
    loaded: &graph_io::EdgeFile,
    config: &Config,
) -> Result<(HandOff, Option<LoadWarning>), String> {
    let Some(prior_evaluations) = loaded.evaluations.checked_add(loaded.prior_evaluations) else {
        return Err(format!(
            "`{}`: `# evaluations` plus `# prior_evaluations` passes the largest count GET \
             can hold",
            loaded.source,
        ));
    };

    let input = InputGraph::File {
        source: &loaded.source,
        patient_zero: loaded.patient_zero,
    };
    let starting = starting_patient_zero(config, Some(loaded.min_node_index), input)?;

    let mut overridden = None;
    if let (Some(start), Some(file_node)) = (starting, loaded.patient_zero)
        && start != file_node
    {
        overridden = Some(LoadWarning::PatientZeroOverridden {
            pinned: node_out(start, Some(loaded.min_node_index)),
            file: node_out(file_node, Some(loaded.min_node_index)),
        });
    }

    let hand_off = HandOff {
        min_node_index: loaded.min_node_index,
        prior_evaluations,
        patient_zero: loaded.patient_zero,
    };
    Ok((hand_off, overridden))
}

/// A base graph ready to install, with what its file hands on from the run
/// that wrote it.
#[derive(Debug)]
struct BaseGraph {
    graph: Graph,
    hand_off: HandOff,
}

/// Build a loaded base-graph file into the graph a run edits, carrying the
/// evaluation count and the patient zero the file hands on.
fn base_graph_from_file(
    py: Option<Python<'_>>,
    loaded: &graph_io::EdgeFile,
    config: &Config,
) -> PyResult<BaseGraph> {
    // The loader refuses a header above `network_size`, so below it is what
    // lands here, and a file the writer believes is 200 nodes but which says
    // 180 would otherwise load as 200 padded with isolated nodes nobody asked
    // for.
    if loaded.num_nodes != config.network_size {
        return Err(PyValueError::new_err(format!(
            "`{}` states `# nodes = {}` but network_size is {}; the graph an \
             edit script is applied to must be the size the run evolves",
            loaded.source, loaded.num_nodes, config.network_size,
        )));
    }

    let (hand_off, overridden) =
        hand_off_from_file(loaded, config).map_err(PyValueError::new_err)?;
    emit_load_warnings_maybe(py, &loaded.source, overridden.as_slice())?;

    let mut graph = Graph::new(config.network_size, config.max_edge_multiplicity);
    graph.set_edges(&loaded.edges);
    Ok(BaseGraph { graph, hand_off })
}

/// The graph a run starts from, as far as its patient zero is concerned.
#[derive(Debug, Clone, Copy)]
enum InputGraph<'a> {
    /// No base graph or saved SDA: the run starts from the empty graph, or
    /// from random SDAs.
    Absent,
    /// A list handed to `set_base_graph`, which carries no node.
    List,
    /// A base-graph or saved-SDA file, with its name for a message and its
    /// `# patient_zero` in the engine's numbering.
    File {
        source: &'a str,
        patient_zero: Option<usize>,
    },
}

/// The node a run's epidemics start from, in the engine's numbering. `None`
/// when each epidemic draws its own, or when the objective runs none.
///
/// `min_node_index` is the numbering of the base graph or saved SDA the run
/// starts from, which a pin is read in; `None` reads it 0-based. The input
/// file's node is used only when the config says `"from_file"`, and an
/// omitted `patient_zero` beside a file that carries one is refused rather
/// than resolved either way.
fn starting_patient_zero(
    config: &Config,
    min_node_index: Option<i64>,
    input: InputGraph<'_>,
) -> Result<Option<usize>, String> {
    let Some(sir) = config.fitness.sir() else {
        return Ok(None);
    };

    match sir.patient_zero {
        Some(PatientZero::Node(pinned)) => pinned_patient_zero(config, min_node_index, pinned),
        Some(PatientZero::Random | PatientZero::Sweeps(_)) => Ok(None),
        Some(PatientZero::FromFile) => file_patient_zero(input).map(Some),
        None => {
            if let InputGraph::File {
                source,
                patient_zero: Some(node),
            } = input
            {
                return Err(format!(
                    "`{source}` carries `# patient_zero = {}`, but patient_zero is not set; \
                     write patient_zero = \"from_file\" to keep that node, \
                     patient_zero = {{ sweeps = N }} to re-choose it over the population, or \
                     patient_zero = \"random\" for a fresh node per epidemic",
                    node_out(node, min_node_index),
                ));
            }
            Ok(None)
        }
    }
}

/// The input file's own node, for `patient_zero = "from_file"`, refused when
/// there is none to take.
fn file_patient_zero(input: InputGraph<'_>) -> Result<usize, String> {
    match input {
        InputGraph::File {
            patient_zero: Some(node),
            ..
        } => Ok(node),
        InputGraph::File {
            source,
            patient_zero: None,
        } => Err(format!(
            "patient_zero is \"from_file\", but `{source}` carries no `# patient_zero` line; \
             pin a node, or write patient_zero = \"random\" for a fresh node per epidemic"
        )),
        InputGraph::List => Err(
            "patient_zero is \"from_file\", but a base graph given as a list carries no node; \
             load a result file with set_base_graph_from_file, pin a node, or write \
             patient_zero = \"random\""
                .to_string(),
        ),
        InputGraph::Absent => Err(
            "patient_zero is \"from_file\", but the run has no input file to take a node from; \
             name one with base_graph, or from Python load one with set_base_graph_from_file \
             before run"
                .to_string(),
        ),
    }
}

/// A pinned `patient_zero` in the engine's numbering, refused outside the
/// base graph's numbering, or outside `0..network_size` with none.
fn pinned_patient_zero(
    config: &Config,
    min_node_index: Option<i64>,
    pinned: usize,
) -> Result<Option<usize>, String> {
    let lowest = min_node_index.unwrap_or(0);
    let highest = lowest + config.network_size as i64 - 1;
    let in_range = match i64::try_from(pinned) {
        Ok(given) => given >= lowest && given <= highest,
        Err(_) => false,
    };
    if !in_range {
        return Err(match min_node_index {
            Some(_) => format!(
                "patient_zero is {pinned}, outside {lowest}..={highest}; with a base graph or \
                 a saved SDA it is read in that file's own numbering"
            ),
            None => format!(
                "patient_zero is {pinned}, outside 0..={highest}; with no base graph or saved \
                 SDA nodes are numbered from 0, so it must be less than network_size ({})",
                config.network_size
            ),
        });
    }

    // The range check above keeps this non-negative.
    Ok(Some((pinned as i64 - lowest) as usize))
}

/// Python-facing entry point to the graph-evolution engine.
///
/// Constructed from a `config.toml` path; `run` dispatches on the configured
/// evolution strategy, genome representation and fitness objective.
///
/// **It holds no results.** A run's state lives in the `RunResult` that `run`
/// returns, so one evolver drives repeated runs with nothing stale from the
/// previous one hanging off it.
#[pyclass(module = "get")]
pub struct GraphEvolver {
    config: Config,
    /// The objective registered by `set_fitness_function`, set only when
    /// `[fitness] type = "python"`.
    fitness_function: Option<PyFitness>,
    /// The graph an edge-edit script is applied to. `None` means every run
    /// starts from an empty graph, which is the default.
    base_graph: Option<Graph>,
    /// The numbering the base graph arrived in: its file's `# min_node_index`,
    /// or the setter's argument. Results are shifted back into it, so they
    /// return numbered the way the graph they grew from was. `None` with no
    /// base graph, and results are then 0-indexed. Reference graphs play no
    /// part: each file states its own numbering and is only ever read.
    min_node_index: Option<i64>,
    /// The saved SDA the config's `seeded_sda` names, already proved against
    /// its file. `None` for an unseeded or edge-edit run.
    seeded_sda: Option<SdaGenome>,
    /// What the base graph or saved SDA every run starts from hands on. `None`
    /// with neither. Only one can be set, since a base graph is edge-edit's
    /// and a saved SDA is SDA's.
    hand_off: Option<HandOff>,
    /// The TOML document `config` was parsed from — the run's provenance
    /// record, written alongside its results.
    config_toml: String,
    /// `struct_match`'s reduced reference set, built at most once per evolver.
    ///
    /// Shared across replicates where the objective itself is not: these are
    /// immutable, and rebuilding them per replicate would re-read the folder and
    /// re-run an eigendecomposition of every reference graph.
    struct_match_reference: OnceLock<Arc<ReferenceStatistics>>,
}

#[pymethods]
impl GraphEvolver {
    /// Load configuration from a `config.toml` file.
    #[new]
    pub fn new(py: Python<'_>, config_path: String) -> PyResult<Self> {
        // Read here rather than through `Config::from_path`, which does not hand
        // back the raw text the provenance record needs.
        let text = std::fs::read_to_string(&config_path).map_err(|err| {
            PyValueError::new_err(format!("failed to load config: {}", ConfigError::Io(err)))
        })?;
        let config = Config::from_toml_str(&text)
            .map_err(|err| PyValueError::new_err(format!("failed to load config: {err}")))?;
        config
            .validate()
            .map_err(|err| PyValueError::new_err(format!("failed to load config: {err}")))?;
        emit_load_warnings(py, "config", &config.load_warnings())?;
        // Loaded here rather than at `run`, so a bad path is an error where the
        // config was named. A later `set_base_graph` call overwrites it: the
        // setter is the more specific instruction and it arrives second.
        let base = config_base_graph(Some(py), &config, Path::new(&config_path))?;
        let seeded = config_seeded_sda(Some(py), &config, Path::new(&config_path))?;
        Ok(Self::starting_from(config, text, base, seeded))
    }

    /// Build from configuration assembled in Python, rather than from a file.
    ///
    /// Accepts exactly what a `config.toml` would, and reports a rejection in
    /// the same words. Every block is its own object — `EvolutionConfig`,
    /// `ScopeConfig`, `SelectionConfig`, `GenomeConfig`, `FitnessConfig` — and
    /// all of them are required.
    ///
    /// A field too large for a TOML integer is rejected here, which a
    /// `config.toml` writer never meets.
    #[staticmethod]
    fn from_config(py: Python<'_>, config: &PyConfig) -> PyResult<Self> {
        let text = config.to_toml()?;

        let parsed = Config::from_toml_str(&text).map_err(|err| {
            PyValueError::new_err(format!(
                "the generated config did not parse: {err}. This is a bug in GET, not in \
                 your configuration — please report it with the document below.\n---\n{text}"
            ))
        })?;

        // Rewritten into the Python attribute path that produced the field, for
        // a caller who never saw a TOML document.
        parsed.validate().map_err(|err| config_error_to_py(&err))?;
        emit_load_warnings(py, "config", &parsed.load_warnings())?;

        Ok(Self::starting_from(parsed, text, None, None))
    }

    /// Register a Python callable as the objective, with the direction it is
    /// meant to be optimized in.
    ///
    /// `config.toml` only *selects* Python — `[fitness] type = "python"`. The
    /// callable itself arrives here, and so does its direction: nothing can
    /// infer whether a user's function wants its value large or small.
    ///
    /// The callable takes the **whole batch** and returns one float per graph,
    /// in the same order:
    ///
    /// A batch element is `(num_nodes, edges)`, and `direction` is
    /// `"minimize"` or `"maximize"`.
    ///
    /// Registering a callable when the config did not select Python is a
    /// `ValueError`, not a silent no-op.
    fn set_fitness_function(
        &mut self,
        callable: &Bound<'_, PyAny>,
        direction: &str,
    ) -> PyResult<()> {
        if !matches!(self.config.fitness, FitnessConfig::Python) {
            return Err(PyValueError::new_err(format!(
                "[fitness] type is \"{}\", so a registered callable would never be used; \
                 set type = \"python\" in the config to use a Python objective",
                self.config.fitness.type_name(),
            )));
        }

        if !callable.is_callable() {
            return Err(PyValueError::new_err(format!(
                "fitness function: must be callable, got {}",
                callable.get_type().name()?,
            )));
        }

        let direction = if direction.eq_ignore_ascii_case("minimize") {
            Direction::Minimize
        } else if direction.eq_ignore_ascii_case("maximize") {
            Direction::Maximize
        } else {
            return Err(PyValueError::new_err(format!(
                "direction: must be \"minimize\" or \"maximize\", got \"{direction}\"",
            )));
        };

        self.fitness_function = Some(PyFitness::new(callable.clone().unbind(), direction));
        Ok(())
    }

    /// Seed an edge-edit run from a graph the caller already has.
    ///
    /// `edges` is `(u, v, multiplicity)` — the same shape `run` hands back as
    /// `best_edges`, so one run's output feeds the next without reshaping.
    ///
    /// `min_node_index` is where the caller's own numbering starts: pass `1`
    /// for 1-indexed edges. Results are shifted back into it, so they return
    /// in the numbering the data arrived in, which is why it must be 0 or more.
    /// A list has no file to state its numbering, which is why this setter
    /// takes it as an argument and `set_base_graph_from_file` does not.
    ///
    /// **Left unset, every run starts from an empty graph.** Several edit
    /// operations need existing structure to walk, so early generations do little
    /// until `Add` and `Toggle` have built some. That is self-correcting.
    ///
    /// A rejected edge raises `ValueError` naming the index as the caller wrote
    /// it, not as it would be after shifting. A pair given more than once is a
    /// `UserWarning` and the **last** occurrence wins, compared canonically, so
    /// `(2, 5)` and `(5, 2)` are one undirected edge.
    ///
    /// A list records no earlier run, so it replaces the evaluation count and
    /// the patient zero a base-graph file handed on, and a config saying
    /// `patient_zero = "from_file"` refuses it. A pinned `patient_zero` is read
    /// in this list's numbering, and one outside it is refused.
    #[pyo3(signature = (num_nodes, edges, min_node_index = 0))]
    fn set_base_graph(
        &mut self,
        py: Python<'_>,
        num_nodes: usize,
        edges: Vec<(usize, usize, u32)>,
        min_node_index: i64,
    ) -> PyResult<()> {
        if min_node_index < 0 {
            return Err(PyValueError::new_err(format!(
                "min_node_index is {min_node_index}, and it must be 0 or more: results are \
                 shifted back into this numbering, and an output node index cannot be negative",
            )));
        }

        if !graph_io::numbering_fits(min_node_index, num_nodes) {
            return Err(PyValueError::new_err(format!(
                "min_node_index is {min_node_index}, and numbering {num_nodes} nodes from there \
                 passes the largest node index GET can hold; pass 0 or 1",
            )));
        }

        if num_nodes != self.config.network_size {
            return Err(PyValueError::new_err(format!(
                "base graph has {} nodes but [evolution] network_size is {}; \
                 the graph an edit script is applied to must be the size the run evolves",
                num_nodes, self.config.network_size,
            )));
        }

        if !matches!(self.config.genome, GenomeConfig::EdgeEdit(_)) {
            return Err(PyValueError::new_err(
                "[genome] type is \"sda\", which generates its graph rather than editing one, \
                 so a base graph would never be read; set type = \"edge_edit\" to seed a run",
            ));
        }

        // Checked before anything is built: `Graph::set_edge` absorbs all three
        // failures rather than reporting them, so a graph built first would
        // already have lost the offending edge. Bounds are in the caller's own
        // numbering, so a message quotes the indices they wrote.
        let lowest = min_node_index;
        let highest = min_node_index + num_nodes as i64 - 1;

        for &(u, v, multiplicity) in &edges {
            let (u_given, v_given) = (u as i64, v as i64);
            if u_given < lowest || u_given > highest || v_given < lowest || v_given > highest {
                return Err(PyValueError::new_err(format!(
                    "edge ({u}, {v}) names a node outside {lowest}..={highest}; the node count \
                     matching network_size does not make the edges in range, and an \
                     out-of-range edge would be dropped without a word",
                )));
            }

            if u == v {
                return Err(PyValueError::new_err(format!(
                    "edge ({u}, {v}) is a self-loop, which this graph has no representation \
                     for; a self-loop in caller data usually means the indices are wrong, so \
                     it is reported rather than dropped",
                )));
            }

            if multiplicity > self.config.max_edge_multiplicity {
                return Err(PyValueError::new_err(format!(
                    "edge ({u}, {v}) has multiplicity {multiplicity}, above this config's \
                     max_edge_multiplicity of {}; lower it and resubmit rather than having \
                     it silently clamped",
                    self.config.max_edge_multiplicity,
                )));
            }
        }

        starting_patient_zero(&self.config, Some(min_node_index), InputGraph::List)
            .map_err(PyValueError::new_err)?;

        // Repeats are collapsed before building: `set_edge` writes each edge in
        // turn, so a list holding a pair twice silently kept whichever came last.
        let mut sourced = Vec::with_capacity(edges.len());
        for &(u, v, multiplicity) in &edges {
            sourced.push(SourcedEdge {
                // The range check above is what keeps these casts non-negative:
                // every index is at least `lowest`.
                u: (u as i64 - min_node_index) as usize,
                v: (v as i64 - min_node_index) as usize,
                weight: multiplicity,
                line: None,
            });
        }

        let (deduplicated, warnings) = canonicalize(&sourced, 0);
        emit_load_warnings(py, "base graph", &warnings)?;

        let mut graph = Graph::new(self.config.network_size, self.config.max_edge_multiplicity);
        graph.set_edges(&deduplicated);
        self.install_base_graph(BaseGraph {
            graph,
            hand_off: HandOff {
                min_node_index,
                prior_evaluations: 0,
                patient_zero: None,
            },
        });
        Ok(())
    }

    /// Seed an edge-edit run from an edge-list file, rather than from a list
    /// built in Python.
    ///
    /// One edge per line, `start,end,weight`, comma-delimited, any line ending.
    /// A `# min_node_index = N` line states where the file's own numbering
    /// starts, `1` for the common 1-indexed graph file, and results are shifted
    /// back into it: 1-indexed in is 1-indexed out.
    ///
    /// A `# nodes = N` header is mandatory and must agree with `network_size`;
    /// a file without it, or without the `# min_node_index` line, is rejected
    /// rather than assumed.
    ///
    /// **Nothing is stored unless the whole file survives**, and a rejection
    /// names the line it came from. A repeated edge, a zero-weight edge and an
    /// empty file are each a `UserWarning` rather than an error.
    ///
    /// **A result file hands on its evaluations and its patient zero.** Its
    /// `# evaluations` and `# prior_evaluations` lines add up to every later
    /// run's `prior_evaluations`, while `evaluations` stays each run's own
    /// count; a file without them hands on 0. Its `# patient_zero` is used
    /// only under `patient_zero = "from_file"`, which refuses a file without
    /// one; left unset beside a file carrying one, `patient_zero` is refused.
    /// A pinned `patient_zero` is read in the file's numbering, and one naming
    /// a different node from the file's is used with a `UserWarning`.
    fn set_base_graph_from_file(&mut self, py: Python<'_>, path: String) -> PyResult<()> {
        if !matches!(self.config.genome, GenomeConfig::EdgeEdit(_)) {
            return Err(PyValueError::new_err(
                "[genome] type is \"sda\", which generates its graph rather than editing one, \
                 so a base graph would never be read; set type = \"edge_edit\" to seed a run",
            ));
        }

        let loaded = graph_io::load_edge_file(
            std::path::Path::new(&path),
            self.config.network_size,
            self.config.max_edge_multiplicity,
        )
        .map_err(|err| PyValueError::new_err(err.to_string()))?;

        emit_load_warnings(py, &loaded.source, &loaded.warnings)?;

        let base = base_graph_from_file(Some(py), &loaded, &self.config)?;
        self.install_base_graph(base);
        Ok(())
    }

    /// Read a folder of graphs, one file per graph, and hand them back.
    ///
    /// The bulk counterpart to `set_base_graph_from_file`, for reference data an
    /// objective matches against. Each file is one edge per line,
    /// `start,end,weight`, and states its own numbering in a
    /// `# min_node_index = N` line, so files in one folder may differ.
    ///
    /// **A reference graph may be larger than the network being evolved**, and
    /// usually is — the only ceiling is a sanity bound against a file indexed
    /// the wrong way.
    ///
    /// Each graph comes back as `(name, num_nodes, edges)`, **sorted by file
    /// name**, because a reference set is consumed positionally and filesystem
    /// order would let a run's numbers depend on how its data was written to
    /// disk. The node count is stated rather than derived: an isolated node
    /// appears in no edge, so each file declares its own in a `# nodes = N`
    /// header. Sub-directories are skipped; every other file is read.
    ///
    /// **Edges come back 0-indexed**, each file shifted by its own line, since
    /// files numbered differently share no other numbering. Loading them
    /// changes nothing about how a run's results are numbered.
    ///
    /// A rejection names the file and the line; the warnings are the base-graph
    /// loader's, each naming the file it came from.
    fn load_reference_graphs(&self, py: Python<'_>, folder: String) -> PyResult<Vec<NamedGraph>> {
        // An upper bound rather than the network size, since reference graphs
        // may be larger; the objective applies the same one.
        let index_cap = dispatch::MAX_REFERENCE_NODES;

        let loaded = graph_io::load_edge_folder(
            std::path::Path::new(&folder),
            index_cap,
            self.config.max_edge_multiplicity,
        )
        .map_err(|err| PyValueError::new_err(err.to_string()))?;

        let mut graphs = Vec::with_capacity(loaded.len());
        for file in loaded {
            emit_load_warnings(py, &file.source, &file.warnings)?;
            graphs.push((file.source, file.num_nodes, file.edges));
        }

        Ok(graphs)
    }

    /// Evolve a population `n_runs` times and return what every run produced.
    ///
    /// **Always a list, one `RunResult` per replicate, in run order** — even at
    /// the default `n_runs = 1`, so the return type does not change shape with
    /// an argument.
    ///
    /// **One master seed, not `n` of them**, so a run's seed does not depend on
    /// how many were requested: asking for 50 reproduces the first 30 of a
    /// 30-run request exactly.
    ///
    /// **Whether replicates run concurrently is the engine's call, not yours.**
    /// A native Rust objective runs them in parallel; `fitness = "python"` runs
    /// them one at a time, since concurrent runs would contend for a single GIL.
    /// `max_cores` caps the concurrency; unset means all available.
    ///
    /// A replicate that fails abandons the remaining runs rather than returning
    /// half-complete, and the error names the lowest `run_index` that failed. An
    /// SDA run with necrotic limits raises `RuntimeError` once more than
    /// `max_dead_fraction` of its population is dead.
    ///
    /// # Memory: the sizes multiply, they do not add
    ///
    /// The whole population is materialized before scoring, and a graph is a
    /// **dense** matrix however sparse it actually is, so peak memory is roughly
    /// `network_size² × 4 bytes × population_size × min(max_cores, replicates)`.
    /// Raising any one of them scales the whole product.
    #[pyo3(signature = (seed, n_runs = 1, max_cores = None))]
    pub fn run(
        &mut self,
        py: Python<'_>,
        seed: u64,
        n_runs: usize,
        max_cores: Option<usize>,
    ) -> PyResult<Vec<PyRunResult>> {
        if n_runs == 0 {
            return Err(PyValueError::new_err(
                "n_runs must be at least 1; asking for zero runs returns nothing and is \
                 more likely a mistake than an intent",
            ));
        }

        if max_cores == Some(0) {
            return Err(PyValueError::new_err(
                "max_cores must be at least 1 if given; leave it unset for all available \
                 cores, or pass 1 to run replicates one at a time",
            ));
        }

        let seeds = dispatch::replicate_seeds(seed, n_runs);

        // One objective per run, never one shared: every SIR objective owns an
        // epidemic counter, and sharing it across concurrent replicates would
        // let thread scheduling decide which run saw which epidemic seed.
        // Built before the GIL is released, because the Python arm reads the
        // registered callable and that must not happen on a rayon worker.
        let mut objectives = Vec::with_capacity(n_runs);
        for &run_seed in &seeds {
            objectives.push(self.objective(run_seed, Some(py))?);
        }

        // The GIL is released for the run: everything between scoring calls is
        // pure Rust, and `PyFitness` re-acquires it per batch. Holding it would
        // deadlock — a rayon worker calling back into Python needs the GIL, and
        // cannot get it while this thread holds it and waits on that worker.
        let outcomes = Python::attach(|py| {
            py.detach(|| {
                dispatch::run_replicates(
                    &self.config,
                    &objectives,
                    self.starting_point(),
                    &seeds,
                    max_cores,
                )
            })
        })?;

        // `seed` is the master, not the per-run draw: the pair that reproduces a
        // replicate is `(master, run_index)`. Handing back the derived seed
        // would make the stream draw from *it*, producing a different run.
        let mut patient_zero = None;
        if let Some(node) = self.starting_patient_zero()? {
            patient_zero = Some(node_out(node, self.min_node_index));
        }

        let mut results = Vec::with_capacity(outcomes.len());
        for (run_index, mut outcome) in outcomes.into_iter().enumerate() {
            // The one place a node index goes back to the caller's numbering.
            shift_out(&mut outcome.best_edges, self.min_node_index);
            shift_sweeps_out(&mut outcome.patient_zero_sweeps, self.min_node_index);

            results.push(PyRunResult::from_erased(
                outcome,
                patient_zero,
                self.prior_evaluations(),
                seed,
                run_index,
                self.config_toml.clone(),
                self.min_node_index.unwrap_or(0),
            ));
        }
        Ok(results)
    }
}

impl GraphEvolver {
    /// An evolver for `config`, starting from the base graph or saved SDA it
    /// names, if either.
    fn starting_from(
        config: Config,
        config_toml: String,
        base: Option<BaseGraph>,
        seeded: Option<SeededSda>,
    ) -> Self {
        let mut evolver = Self {
            config,
            fitness_function: None,
            base_graph: None,
            min_node_index: None,
            seeded_sda: None,
            hand_off: None,
            struct_match_reference: OnceLock::new(),
            config_toml,
        };
        if let Some(base) = base {
            evolver.install_base_graph(base);
        }
        if let Some(seeded) = seeded {
            evolver.seeded_sda = Some(seeded.genome);
            evolver.hand_off = Some(seeded.hand_off);
        }
        evolver
    }

    /// Make `base` the graph every later run starts from, replacing whatever
    /// a previous base graph handed on.
    fn install_base_graph(&mut self, base: BaseGraph) {
        self.base_graph = Some(base.graph);
        self.min_node_index = Some(base.hand_off.min_node_index);
        self.hand_off = Some(base.hand_off);
    }

    /// What the runs before this one spent, as the file every run starts from
    /// recorded it.
    fn prior_evaluations(&self) -> usize {
        match &self.hand_off {
            Some(hand_off) => hand_off.prior_evaluations,
            None => 0,
        }
    }

    /// What every run starts from besides random genomes: the base graph or
    /// the seeded SDA, whichever this evolver's representation has.
    fn starting_point(&self) -> Option<StartingPoint<'_>> {
        if let Some(graph) = &self.base_graph {
            return Some(StartingPoint::BaseGraph(graph));
        }
        if let Some(genome) = &self.seeded_sda {
            return Some(StartingPoint::SeededSda(genome));
        }
        None
    }

    /// [`starting_patient_zero`] for the base graph or saved SDA this evolver
    /// holds.
    ///
    /// A list is refused or accepted where it is set, so a held base graph is
    /// read as a file here; `"from_file"` with none at all is refused here,
    /// the first point at which no file can still arrive.
    pub(crate) fn starting_patient_zero(&self) -> PyResult<Option<usize>> {
        let mut numbering = None;
        let mut input = InputGraph::Absent;
        if let Some(hand_off) = &self.hand_off {
            numbering = Some(hand_off.min_node_index);
            input = InputGraph::File {
                source: "the file this run starts from",
                patient_zero: hand_off.patient_zero,
            };
        }
        starting_patient_zero(&self.config, numbering, input).map_err(PyValueError::new_err)
    }
}

/// Put an evolved edge list back into the caller's own numbering.
fn shift_out(edges: &mut [(usize, usize, u32)], min_node_index: Option<i64>) {
    for edge in edges.iter_mut() {
        edge.0 = node_out(edge.0, min_node_index);
        edge.1 = node_out(edge.1, min_node_index);
    }
}

/// Put the node each patient zero sweep chose back into the caller's own
/// numbering.
fn shift_sweeps_out(sweeps: &mut [PatientZeroSweep], min_node_index: Option<i64>) {
    for sweep in sweeps.iter_mut() {
        sweep.node = node_out(sweep.node, min_node_index);
    }
}

/// Put one engine node index back into the caller's own numbering.
fn node_out(node: usize, min_node_index: Option<i64>) -> usize {
    // Every index here came from the engine, so it is within
    // `0..network_size` and shifting it back lands where it came from. Cannot
    // overflow: both the file loader and `set_base_graph` refuse a numbering
    // whose top index does not fit `i64` and `usize`.
    match min_node_index {
        Some(shift) => (node as i64 + shift) as usize,
        None => node,
    }
}

/// What a Rust-native run hands back — the [`PyRunResult`] fields, without the
/// pyo3 wrapper. See [`run_from_toml`].
pub struct RunSummary {
    /// Best fitness found, **as-measured**: the units and sign the objective
    /// returned, not the lower-is-better form the engine compares.
    pub best_fitness: f64,
    /// The best individual's expressed network, as `(u, v, multiplicity)`,
    /// numbered the way the config's base graph was.
    pub best_edges: Vec<(usize, usize, u32)>,
    /// How many nodes that network has, isolated ones included. Stated rather
    /// than counted from `best_edges`, which cannot see an isolated node.
    pub num_nodes: usize,
    /// The node this run's epidemics started from when it ended, in the same
    /// numbering as `best_edges`: the last sweep's choice when the run swept.
    /// `None` when each epidemic drew its own, or when the objective runs no
    /// epidemic.
    pub patient_zero: Option<usize>,
    /// Every patient zero sweep, in order, as `(iteration, evaluations, node)`:
    /// the mating events and the evaluations before it, and the node it chose,
    /// numbered like `patient_zero`. Empty when the run made none.
    pub patient_zero_sweeps: Vec<(usize, usize, usize)>,
    /// The best individual's genome, via `Genome::print`.
    pub best_genome_repr: String,
    /// The convergence log, one row per logged iteration.
    pub history: Vec<GenerationStats>,
    /// Individuals scored over the whole run, the starting population included.
    pub evaluations: usize,
    /// Individuals scored by the runs before this one, as its base-graph or
    /// saved-SDA file recorded them. 0 without one, or one that recorded no
    /// run.
    pub prior_evaluations: usize,
    /// The master seed the run was made with. Private: `save_logs` stamps it
    /// onto every row, which is the only way it is meant to be read.
    seed: u64,
    /// Which replicate this is, `0`-based. Private for the same reason as
    /// `seed`.
    run_index: usize,
    /// The TOML document this run's config was parsed from. Private:
    /// `save_config` writes it into the invocation's folder as `config.toml`.
    config_toml: String,
    /// The lowest node index `best_edges` and `patient_zero` are numbered
    /// from: the config's base graph's own `# min_node_index`, or 0 without
    /// one. Private: `save_results` writes it as the file's numbering line.
    min_node_index: i64,
}

impl RunSummary {
    /// Write the convergence log to `filename` as CSV.
    ///
    /// The same columns as the Python route's `save_logs`, `seed` and
    /// `run_index` included, so logs from either front end concatenate into one
    /// file and stay separable.
    pub fn save_logs(&self, filename: &str) -> std::io::Result<()> {
        use std::io::Write;

        let mut file = std::fs::File::create(filename)?;
        writeln!(
            file,
            "iteration,best_fitness,mean_fitness,std_dev,ci_95,seed,run_index,evaluations,num_dead"
        )?;
        for row in &self.history {
            writeln!(
                file,
                "{},{},{},{},{},{},{},{},{}",
                row.iteration,
                row.best_fitness,
                row.mean_fitness,
                row.std_dev,
                row.ci_95,
                self.seed,
                self.run_index,
                row.evaluations,
                row.num_dead,
            )?;
        }
        Ok(())
    }

    /// Write the best individual to `filename`.
    ///
    /// The config that produced it is not written here — it belongs to the
    /// invocation rather than to one replicate, so `save_config` writes it once
    /// into the folder the replicates share.
    pub fn save_results(&self, filename: &str) -> std::io::Result<()> {
        use std::io::Write;

        let mut file = std::fs::File::create(filename)?;
        let header = py_result::result_header(
            self.best_fitness,
            &self.best_genome_repr,
            self.num_nodes,
            self.min_node_index,
            self.evaluations,
            self.prior_evaluations,
        );
        write!(file, "{header}")?;
        if let Some(node) = self.patient_zero {
            writeln!(file, "# patient_zero = {node}")?;
        }
        for &(u, v, weight) in &self.best_edges {
            writeln!(file, "{u},{v},{weight}")?;
        }

        Ok(())
    }

    /// Write the run's config TOML into `directory` as `config.toml`.
    ///
    /// Called once per invocation, on the folder from
    /// [`experiment_output_dir`], rather than once per replicate: every
    /// replicate of one invocation was produced by the same document, and
    /// writing a copy beside each would be the same bytes N times.
    pub fn save_config(&self, directory: &Path) -> std::io::Result<()> {
        std::fs::write(directory.join("config.toml"), &self.config_toml)
    }
}

/// One seed per replicate, derived from a master seed.
///
/// A replicate's seed depends on the master and on its own index, never on how
/// many replicates were asked for. A library caller driving its own loop wants
/// these rather than seeds of its own invention, or its replicates will not line
/// up with the same master seed run through `get-run`.
pub fn replicate_seeds(master: u64, n_runs: usize) -> Vec<u64> {
    dispatch::replicate_seeds(master, n_runs)
}

/// `YYYYmmdd-HHMMSS` in UTC, for naming a run's output directory.
///
/// UTC rather than local time, so directories from two machines sort into the
/// order the runs actually happened.
pub fn utc_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);

    let days = (secs / 86_400) as i64;
    let time_of_day = secs % 86_400;

    // Shift the epoch to 0000-03-01, which puts the leap day at the end of the
    // year and makes the month arithmetic below a single linear formula.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;

    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);

    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        time_of_day / 3_600,
        (time_of_day % 3_600) / 60,
        time_of_day % 60,
    )
}

/// Where one replicate's files belong. Returns a path and creates nothing —
/// every caller runs `create_dir_all` on the result itself.
///
/// `None` for `out_dir` puts the timestamped folder in the working directory
/// rather than writing into it; `Some` chooses a different root and changes
/// nothing else. Either way `run_index` is honoured, so replicates never
/// collide.
///
/// `stamp` is passed in rather than read here: every replicate of one invocation
/// belongs in the same timestamped directory, and reading the clock per
/// replicate would scatter them the moment a run crossed a second boundary.
///
/// Run folders count from one and are zero-padded to the width of `n_runs`, so
/// ten replicates sort as `run_01` through `run_10` rather than `run_1`,
/// `run_10`, `run_2` — in a shell, a file browser, or a glob. `run_index`
/// itself stays zero-based: it is half of the `(seed, run_index)` pair that
/// reproduces a replicate, and renumbering it would invite asking for the
/// wrong one.
pub fn run_output_dir(
    out_dir: Option<&str>,
    stamp: &str,
    seed: u64,
    run_index: usize,
    n_runs: usize,
) -> PathBuf {
    let mut path = experiment_output_dir(out_dir, stamp, seed);
    if n_runs > 1 {
        let width = n_runs.to_string().len();
        path = path.join(format!("run_{:0width$}", run_index + 1, width = width));
    }
    path
}

/// The folder one invocation's replicates all land inside.
///
/// `run_output_dir`'s parent when there is more than one replicate, and the
/// same directory when there is one. This is where anything belonging to the
/// invocation rather than to a single replicate goes — `config.toml`, which
/// every replicate shares because they were all produced by it.
///
/// **Always timestamped, `--out` or not.** Without one the stamp folder is made
/// in the working directory rather than the working directory being used
/// directly, so two invocations never overwrite each other and a run cannot
/// write over the config it was given. `--out` chooses the root and nothing
/// else.
pub fn experiment_output_dir(out_dir: Option<&str>, stamp: &str, seed: u64) -> PathBuf {
    Path::new(out_dir.unwrap_or(".")).join(format!("{stamp}-{seed}"))
}

/// Rust-native entry point: run a `config.toml` with no Python interpreter.
///
/// Follows the same steps a Python caller's [`GraphEvolver`] does — parse,
/// validate, erase the objective, dispatch — so the two differ only in front
/// end.
///
/// # Errors
///
/// The config's own parse or validate error, `[fitness] type = "python"`, which
/// has no callable to call on this route, or a run stopped part-way because more
/// than `max_dead_fraction` of its SDA population is dead.
pub fn run_from_toml(config_path: &str, seed: u64) -> Result<RunSummary, String> {
    let mut summaries = run_many_from_toml(config_path, seed, 1)?;
    Ok(summaries.remove(0))
}

/// The same run, `n_runs` times from one master seed.
///
/// Mirrors [`GraphEvolver::run`]'s replicate handling, so the Rust and Python
/// front ends produce the same numbers for the same `(seed, run_index)` pair —
/// the master seed and the replicate's index, which is what reproduces it.
///
/// Runs sequentially, unlike the Python path.
///
/// # Errors
///
/// The config's own parse or validate error, `n_runs` of zero,
/// `[fitness] type = "python"` with nothing to call it, or a replicate stopped
/// part-way because more than `max_dead_fraction` of its SDA population is dead.
/// One such replicate fails the whole call, and the error names its `run_index`.
pub fn run_many_from_toml(
    config_path: &str,
    seed: u64,
    n_runs: usize,
) -> Result<Vec<RunSummary>, String> {
    if n_runs == 0 {
        return Err(
            "n_runs must be at least 1; asking for zero runs returns nothing and is \
                    more likely a mistake than an intent"
                .to_string(),
        );
    }

    let text = std::fs::read_to_string(config_path)
        .map_err(|err| format!("failed to load config: {}", ConfigError::Io(err)))?;
    let config =
        Config::from_toml_str(&text).map_err(|err| format!("failed to load config: {err}"))?;
    config
        .validate()
        .map_err(|err| format!("failed to load config: {err}"))?;
    emit_load_warnings_maybe(None, "config", &config.load_warnings())
        .map_err(|err| err.to_string())?;

    // `None` for the GIL: this route never acquires one, so a load warning is
    // printed to stderr rather than raised as a `UserWarning`.
    let base =
        config_base_graph(None, &config, Path::new(config_path)).map_err(|err| err.to_string())?;
    let seeded =
        config_seeded_sda(None, &config, Path::new(config_path)).map_err(|err| err.to_string())?;

    let evolver = GraphEvolver::starting_from(config, text.clone(), base, seeded);

    let seeds = dispatch::replicate_seeds(seed, n_runs);

    let mut patient_zero = None;
    let starting = evolver
        .starting_patient_zero()
        .map_err(|err| err.to_string())?;
    if let Some(node) = starting {
        patient_zero = Some(node_out(node, evolver.min_node_index));
    }

    let mut summaries = Vec::with_capacity(n_runs);
    for (run_index, &run_seed) in seeds.iter().enumerate() {
        let fitness = evolver
            .objective(run_seed, None)
            .map_err(|err| err.to_string())?;
        let outcome = dispatch::evolve(
            &evolver.config,
            &fitness,
            evolver.starting_point(),
            run_seed,
        )
        .map_err(|err| dispatch::name_replicate(err, run_index, n_runs).to_string())?;

        let mut best_edges = outcome.best_edges;
        shift_out(&mut best_edges, evolver.min_node_index);
        let mut sweeps = outcome.patient_zero_sweeps;
        shift_sweeps_out(&mut sweeps, evolver.min_node_index);
        let (patient_zero, patient_zero_sweeps) = py_result::ended_under(patient_zero, &sweeps);

        summaries.push(RunSummary {
            best_fitness: outcome.best_fitness,
            best_edges,
            num_nodes: outcome.num_nodes,
            patient_zero,
            patient_zero_sweeps,
            best_genome_repr: outcome.best_genome_repr,
            history: outcome.history,
            evaluations: outcome.evaluations,
            prior_evaluations: evolver.prior_evaluations(),
            seed,
            run_index,
            config_toml: text.clone(),
            min_node_index: evolver.min_node_index.unwrap_or(0),
        });
    }

    Ok(summaries)
}

/// Evolve networks against an objective you choose.
///
/// Describe a run either way, and both go through the same validation:
///
/// - **Config objects.** Build `Config` from the typed pieces — `EvolutionConfig`,
///   `SelectionConfig`, `GenomeConfig`, `FitnessConfig` and the rest — then
///   `GraphEvolver.from_config(config)`.
/// - **A TOML file.** `GraphEvolver(path)`, the constructor. `config.to_toml()`
///   returns the document that was actually parsed, so a run reproduces verbatim.
///
/// `run()` returns a `RunResult`: the best graph found, its fitness **as the
/// objective measured it**, and a `GenerationStats` row per logged generation.
///
/// Full documentation, including every configuration key:
/// https://md12ol.github.io/GraphEvolutionTool/
#[pymodule]
fn get(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<GraphEvolver>()?;
    // The `Py` prefix is a Rust-side disambiguator: each class carries a `name`
    // attribute, and that unprefixed name is what Python sees.
    m.add_class::<PyConfig>()?;
    m.add_class::<PyEvolutionConfig>()?;
    m.add_class::<PyReplacementConfig>()?;
    m.add_class::<PyScopeConfig>()?;
    m.add_class::<PySelectionConfig>()?;
    m.add_class::<PyCrossoverConfig>()?;
    m.add_class::<PyEdgeEditMutationConfig>()?;
    m.add_class::<PySdaMutationConfig>()?;
    m.add_class::<PyGenomeConfig>()?;
    m.add_class::<PyFitnessConfig>()?;
    m.add_class::<PySirParams>()?;
    m.add_class::<PySweeps>()?;
    m.add_class::<PyOperationWeights>()?;
    m.add_class::<PyRunResult>()?;
    m.add_class::<PyGenerationStats>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use rand::SeedableRng;

    use crate::fitness::Fitness;
    use crate::graph::Graph;

    #[test]
    fn a_single_replicate_gets_no_run_folder() {
        let path = run_output_dir(Some("out"), "20260828-071233", 7, 0, 1);
        assert_eq!(path, PathBuf::from("out/20260828-071233-7"));
    }

    #[test]
    fn run_folders_count_from_one_while_run_index_stays_zero_based() {
        let first = run_output_dir(Some("out"), "20260828-071233", 7, 0, 2);
        assert_eq!(first, PathBuf::from("out/20260828-071233-7/run_1"));
    }

    #[test]
    fn run_folders_are_padded_to_the_width_of_n_runs_so_ten_replicates_sort() {
        let mut names = Vec::new();
        for run_index in 0..10 {
            let path = run_output_dir(Some("out"), "20260828-071233", 7, run_index, 10);
            names.push(path.file_name().unwrap().to_str().unwrap().to_string());
        }
        assert_eq!(names[0], "run_01");
        assert_eq!(names[9], "run_10");

        // The property the padding exists for: lexical order is run order.
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(sorted, names);
    }

    #[test]
    fn without_an_output_directory_the_stamp_folder_is_made_in_the_working_one() {
        // `--out` chooses the root and nothing else: the timestamped folder is
        // made either way, so replicates are distinguished without it and two
        // invocations cannot overwrite each other.
        let first = run_output_dir(None, "20260828-071233", 7, 0, 5);
        let second = run_output_dir(None, "20260828-071233", 7, 1, 5);
        // The `./` is kept rather than trimmed: it is what `get-run` already
        // prints in its `wrote ...` lines, so the path a reader is told about
        // and the path on disk are spelled the same way.
        assert_eq!(first, PathBuf::from("./20260828-071233-7/run_1"));
        assert_eq!(second, PathBuf::from("./20260828-071233-7/run_2"));

        // One replicate still lands directly in the stamp folder.
        let alone = run_output_dir(None, "20260828-071233", 7, 0, 1);
        assert_eq!(alone, PathBuf::from("./20260828-071233-7"));
    }

    #[test]
    fn every_replicate_of_one_invocation_shares_one_experiment_folder() {
        // What makes a single `config.toml` correct: the replicates differ
        // below this directory, never in it.
        let experiment = experiment_output_dir(Some("out"), "20260829-071233", 7);
        for run_index in 0..4 {
            let run = run_output_dir(Some("out"), "20260829-071233", 7, run_index, 4);
            assert_eq!(run.parent().expect("a run folder has a parent"), experiment);
        }
    }

    #[test]
    fn one_replicate_writes_its_config_beside_its_results() {
        // With nothing to disambiguate, the run folder *is* the experiment
        // folder, so the config still lands next to `best_individual.txt`.
        let experiment = experiment_output_dir(Some("out"), "20260829-071233", 7);
        let run = run_output_dir(Some("out"), "20260829-071233", 7, 0, 1);
        assert_eq!(run, experiment);
    }

    #[test]
    fn a_summary_saves_its_config_and_a_result_declared_zero_indexed() {
        let directory =
            std::env::temp_dir().join(format!("get_save_config_test_{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("the fixture directory is made");

        let config_toml = "population_size = 10\n";
        let summary = RunSummary {
            best_fitness: 0.0,
            best_genome_repr: String::new(),
            best_edges: Vec::new(),
            num_nodes: 0,
            patient_zero: None,
            patient_zero_sweeps: Vec::new(),
            history: Vec::new(),
            evaluations: 0,
            prior_evaluations: 0,
            seed: 7,
            run_index: 0,
            config_toml: config_toml.to_string(),
            min_node_index: 0,
        };

        summary
            .save_config(&directory)
            .expect("save_config writes successfully");
        let written = std::fs::read_to_string(directory.join("config.toml"))
            .expect("the config was written under a fixed name");
        assert_eq!(written, config_toml);

        let result_path = directory.join("best_individual.txt");
        summary
            .save_results(result_path.to_str().expect("temp path is valid UTF-8"))
            .expect("save_results writes successfully");
        let result = std::fs::read_to_string(&result_path).expect("the result was written");
        assert!(
            result.contains("# nodes = 0\n# min_node_index = 0\n"),
            "{result}"
        );

        std::fs::remove_dir_all(&directory).expect("the fixture cleans up");
    }

    /// A config whose `[fitness]` block is exactly `fitness_block`, with the
    /// rest of the document held fixed.
    ///
    /// Written out rather than reaching for `config.rs`'s fixtures, which are
    /// private to its own test module.
    fn config_with(fitness_block: &str) -> Config {
        // Top-level keys first: in TOML anything after a `[table]` header
        // belongs to that table, so the shared settings cannot follow one.
        let text = format!(
            "population_size = 10\n\
             network_size = 8\n\
             max_edge_multiplicity = 1\n\
             crossover_rate = 0.8\n\
             mutation_rate = 0.2\n\
             \n\
             [evolution]\n\
             type = \"generational\"\n\
             num_generations = 5\n\
             elite_count = 1\n\
             \n\
             [scope]\n\
             type = \"global\"\n\
             \n\
             [selection]\n\
             type = \"tournament\"\n\
             tournament_size = 4\n\
             \n\
             [genome]\n\
             type = \"edge_edit\"\n\
             gene_length = 16\n\
             \n\
             {fitness_block}"
        );
        Config::from_toml_str(&text).expect("the test config parses")
    }

    fn evolver_with(fitness_block: &str) -> GraphEvolver {
        GraphEvolver {
            config: config_with(fitness_block),
            fitness_function: None,
            base_graph: None,
            min_node_index: None,
            seeded_sda: None,
            hand_off: None,
            struct_match_reference: OnceLock::new(),
            config_toml: String::new(),
        }
    }

    /// `evolver_with`, with a wider edge cap so a test can tell two
    /// multiplicities apart. The cap is set after parsing rather than in the
    /// document because every other test wants the simple-graph default.
    fn evolver_with_cap(fitness_block: &str, max_edge_multiplicity: u32) -> GraphEvolver {
        let mut evolver = evolver_with(fitness_block);
        evolver.config.max_edge_multiplicity = max_edge_multiplicity;
        evolver
    }

    const PYTHON_FITNESS: &str = "[fitness]\ntype = \"python\"\n";
    const SIR_FITNESS: &str =
        "[fitness]\ntype = \"epi_spread\"\ninfection_rate = 0.05\nnum_epidemics = 30\n";
    /// `lambda batch: [float(n) for (n, edges) in batch]`, as a bound object.
    fn scoring_lambda(py: Python<'_>) -> Bound<'_, PyAny> {
        py.eval(
            c"lambda batch: [float(n) for (n, edges) in batch]",
            None,
            None,
        )
        .expect("the lambda compiles")
    }

    /// Run `body` with Python's warnings collected, and hand back their text.
    ///
    /// `catch_warnings(record=True)` is entered and exited by hand because the
    /// call under test is Rust, not Python, so it cannot sit inside a `with`
    /// block. `simplefilter("always")` defeats the once-per-location de-duping
    /// that would otherwise hide a warning a previous test already raised.
    fn warnings_from(py: Python<'_>, body: impl FnOnce()) -> Vec<String> {
        let scope = pyo3::types::PyDict::new(py);

        py.run(
            c"import warnings\n\
              recorder = warnings.catch_warnings(record=True)\n\
              caught = recorder.__enter__()\n\
              warnings.simplefilter('always')",
            None,
            Some(&scope),
        )
        .expect("the recorder starts");

        body();

        py.run(
            c"recorder.__exit__(None, None, None)\n\
              messages = [str(entry.message) for entry in caught]",
            None,
            Some(&scope),
        )
        .expect("the recorder stops");

        scope
            .get_item("messages")
            .expect("reading the collected messages")
            .expect("the recorder left messages behind")
            .extract()
            .expect("they are strings")
    }

    #[test]
    fn a_repeated_base_graph_edge_warns_and_the_last_one_wins() {
        // The bug this covers: the edge list used to be applied in order, so a
        // pair given twice kept whichever came last with nothing said about it.
        Python::attach(|py| {
            let mut evolver = evolver_with_cap(PYTHON_FITNESS, 3);

            let messages = warnings_from(py, || {
                evolver
                    .set_base_graph(py, 8, vec![(2, 5, 1), (0, 1, 2), (5, 2, 3)], 0)
                    .expect("a valid base graph");
            });

            assert!(
                messages
                    .iter()
                    .any(|message| message.contains("appears more than once")),
                "{messages:?}"
            );

            let graph = evolver.base_graph.expect("the graph was stored");
            // Canonical comparison: (5, 2) is the same edge as (2, 5), so the
            // later weight replaces the earlier one rather than adding a second.
            assert_eq!(graph.weight(2, 5), 3);
            assert_eq!(graph.get_edge_list().len(), 2);
        });
    }

    #[test]
    fn a_base_graph_with_no_repeats_says_nothing() {
        Python::attach(|py| {
            let mut evolver = evolver_with_cap(PYTHON_FITNESS, 3);

            let messages = warnings_from(py, || {
                evolver
                    .set_base_graph(py, 8, vec![(0, 1, 1), (2, 3, 2)], 0)
                    .expect("a valid base graph");
            });

            assert!(messages.is_empty(), "{messages:?}");
        });
    }

    /// The keys of an SDA `[genome]` block, for a config written as text.
    const SDA_GENOME: &str = "type = \"sda\"\nnum_states = 5\nmax_resp_len = 3\n";

    /// An SDA genome block, parsed rather than built, so its defaulted fields
    /// come from the same place a user's config would get them.
    fn sda_genome() -> GenomeConfig {
        let text = "[genome]\ntype = \"sda\"\nnum_states = 5\nmax_resp_len = 3\n";
        let parsed: toml::Value = toml::from_str(text).expect("the genome block parses");
        parsed["genome"]
            .clone()
            .try_into()
            .expect("it is a genome config")
    }

    /// Write `text` to a uniquely named file under the temp directory,
    /// appending the `# nodes` header the loader requires. The fixture's own
    /// text carries its `# min_node_index` line, since tests here differ in it.
    ///
    /// Eight, because that is the `network_size` every fixture config here
    /// uses, and a base-graph file that disagrees with the run is rejected.
    /// Appended rather than prepended so a fixture's rows keep their line
    /// numbers. [`file_holding_stating`] is for tests about that check itself.
    fn file_holding(name: &str, text: &str) -> std::path::PathBuf {
        file_holding_stating(name, 8, text)
    }

    /// [`file_holding`], for a file that states some other node count.
    fn file_holding_stating(name: &str, nodes: usize, text: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("get_lib_{name}.csv"));
        std::fs::write(&path, format!("{text}# nodes = {nodes}\n"))
            .expect("the fixture is written");
        path
    }

    /// A directory holding a config that names `base_graph.csv`, and the file
    /// itself, the way a downloaded folder of examples is laid out.
    ///
    /// Under a uniquely named directory so the *relative* path in the config
    /// can only resolve one way. That is the property under test: the working
    /// directory during `cargo test` is the crate root, where no such file
    /// exists, so a test that passes has resolved against the config.
    fn folder_holding(name: &str, config_body: &str, graph: Option<&str>) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!("get_base_graph_{name}"));
        std::fs::create_dir_all(&directory).expect("the fixture directory is made");
        let config = directory.join("config.toml");
        std::fs::write(&config, config_body).expect("the config is written");
        if let Some(text) = graph {
            std::fs::write(directory.join("base_graph.csv"), text).expect("the graph is written");
        }
        config
    }

    /// [`config_with`], with extra lines appended to its `[genome]` block.
    ///
    /// The block is the last thing `config_with` writes before the fitness
    /// block, so a `[genome]` key has to be spliced in rather than appended.
    fn config_text_with_genome_keys(extra: &str) -> String {
        let text = format!(
            "population_size = 10\nnetwork_size = 8\nmax_edge_multiplicity = 1\n\
             crossover_rate = 0.8\nmutation_rate = 0.2\n\n\
             [evolution]\ntype = \"generational\"\nnum_generations = 5\nelite_count = 1\n\n\
             [scope]\ntype = \"global\"\n\n\
             [selection]\ntype = \"tournament\"\ntournament_size = 4\n\n\
             [genome]\ntype = \"edge_edit\"\ngene_length = 16\n{extra}\n\n{PYTHON_FITNESS}"
        );
        text
    }

    #[test]
    fn a_config_naming_a_base_graph_loads_it_from_beside_the_config() {
        let config_path = folder_holding(
            "beside",
            &config_text_with_genome_keys("base_graph = \"base_graph.csv\""),
            Some("0,1,1\n1,2,1\n# nodes = 8\n# min_node_index = 0\n"),
        );
        let config = Config::from_toml_str(
            &std::fs::read_to_string(&config_path).expect("the fixture reads"),
        )
        .expect("the fixture parses");

        let base = config_base_graph(None, &config, &config_path)
            .expect("the file is there and agrees with the run")
            .expect("a base graph was named, so one comes back");

        assert_eq!(base.graph.get_edge_list(), vec![(0, 1, 1), (1, 2, 1)]);
        assert_eq!(base.hand_off.min_node_index, 0);
    }

    #[test]
    fn a_config_naming_no_base_graph_starts_from_the_empty_graph() {
        let config = config_with(PYTHON_FITNESS);
        let resolved = config_base_graph(None, &config, std::path::Path::new("config.toml"))
            .expect("naming nothing is not an error");
        assert!(resolved.is_none());
    }

    #[test]
    fn an_sda_config_cannot_name_a_base_graph() {
        // SDA generates its graph rather than editing one, so the key is not on
        // its config at all. `deny_unknown_fields` is what refuses it — no
        // check of ours runs, and this pins that the free rejection is real.
        let text = "[genome]\ntype = \"sda\"\nnum_states = 5\nmax_resp_len = 3\n\
                    base_graph = \"base_graph.csv\"\n";
        let parsed: toml::Value = toml::from_str(text).expect("it is still valid TOML");
        let genome: Result<GenomeConfig, _> = parsed["genome"].clone().try_into();
        let message = genome
            .expect_err("an SDA genome has no base_graph")
            .to_string();
        assert!(message.contains("base_graph"), "{message}");
    }

    #[test]
    fn a_base_graph_whose_header_disagrees_with_network_size_is_rejected() {
        let config_path = folder_holding(
            "disagrees",
            &config_text_with_genome_keys("base_graph = \"base_graph.csv\""),
            // The run is 8 nodes; a file saying 6 would otherwise load as 8,
            // padded with two isolated nodes nobody asked for.
            Some("0,1,1\n# nodes = 6\n# min_node_index = 0\n"),
        );
        let config = Config::from_toml_str(
            &std::fs::read_to_string(&config_path).expect("the fixture reads"),
        )
        .expect("the fixture parses");

        Python::attach(|_| {
            let message = config_base_graph(None, &config, &config_path)
                .expect_err("6 is not 8")
                .to_string();
            assert!(message.contains("# nodes = 6"), "{message}");
            assert!(message.contains("network_size is 8"), "{message}");
        });
    }

    #[test]
    fn a_base_graph_the_config_names_but_the_folder_lacks_says_which_path() {
        let config_path = folder_holding(
            "missing",
            &config_text_with_genome_keys("base_graph = \"base_graph.csv\""),
            None,
        );
        let config = Config::from_toml_str(
            &std::fs::read_to_string(&config_path).expect("the fixture reads"),
        )
        .expect("the fixture parses");

        Python::attach(|_| {
            let message = config_base_graph(None, &config, &config_path)
                .expect_err("the file is not there")
                .to_string();
            // The resolved path, not the bare name the config wrote: a reader
            // needs to know where it was looked for.
            assert!(message.contains("get_base_graph_missing"), "{message}");
            assert!(message.contains("base_graph.csv"), "{message}");
        });
    }

    #[test]
    fn an_absolute_base_graph_path_is_taken_as_given() {
        // Written into one directory and named absolutely from a config in
        // another, so resolving against the config's folder would miss it.
        let elsewhere = folder_holding(
            "absolute_graph",
            "unused",
            Some("0,1,1\n# nodes = 8\n# min_node_index = 0\n"),
        );
        let graph_path = elsewhere
            .parent()
            .expect("the fixture has a directory")
            .join("base_graph.csv");
        let config_path = folder_holding(
            "absolute_config",
            &config_text_with_genome_keys(&format!("base_graph = '{}'", graph_path.display())),
            None,
        );
        let config = Config::from_toml_str(
            &std::fs::read_to_string(&config_path).expect("the fixture reads"),
        )
        .expect("the fixture parses");

        let base = config_base_graph(None, &config, &config_path)
            .expect("an absolute path needs no resolving")
            .expect("a base graph was named");
        assert_eq!(base.graph.get_edge_list(), vec![(0, 1, 1)]);
    }

    /// The config route has no argument to carry a numbering, so it is the one
    /// a lost line would hit hardest: a 1-indexed base graph named in TOML must
    /// come back out of `get-run` 1-indexed, in a file the loader accepts as
    /// written, and a pinned patient zero is read in that same numbering.
    #[test]
    fn a_one_indexed_config_base_graph_comes_back_one_indexed_from_the_cli_route() {
        let graph = "# nodes = 8\n# min_node_index = 1\n# evaluations = 7\n1,2,1\n2,3,1\n3,8,1\n";
        let pinned = |node: usize| {
            config_text_with_genome_keys("base_graph = \"base_graph.csv\"").replace(
                PYTHON_FITNESS,
                &format!("{SIR_FITNESS}patient_zero = {node}\n"),
            )
        };

        // Node 0 does not exist in a 1-indexed graph, though it is a valid
        // engine index; reading the pin as one would start the run elsewhere.
        let below = folder_holding("cli_one_indexed_below", &pinned(0), Some(graph));
        let message = match run_many_from_toml(below.to_str().expect("utf-8 path"), 3, 1) {
            Ok(_) => panic!("patient_zero = 0 is outside a 1-indexed graph"),
            Err(message) => message,
        };
        assert!(message.contains("outside 1..=8"), "{message}");

        let config_path = folder_holding("cli_one_indexed", &pinned(8), Some(graph));
        let [summary] = <[_; 1]>::try_from(
            run_many_from_toml(config_path.to_str().expect("utf-8 path"), 3, 1)
                .expect("the run completes"),
        )
        .unwrap_or_else(|_| panic!("one run returns one summary"));

        assert_eq!(summary.min_node_index, 1);
        assert_eq!(
            summary.patient_zero,
            Some(8),
            "the pin as the config wrote it"
        );

        let saved = config_path.with_file_name("best_individual.txt");
        summary
            .save_results(saved.to_str().expect("utf-8 path"))
            .expect("the result saves");
        let reloaded = graph_io::load_edge_file(&saved, 8, 1)
            .expect("the saved winner reloads under its own numbering line");
        assert_eq!(reloaded.min_node_index, 1);
        assert_eq!(
            reloaded.patient_zero,
            Some(7),
            "the file's node 8 is engine node 7"
        );
        // The run's own count is written as its own, and the file's count is
        // carried as the prior one, so the next stage can add them.
        assert_eq!(summary.prior_evaluations, 7);
        assert_eq!(reloaded.evaluations, summary.evaluations);
        assert_eq!(reloaded.prior_evaluations, 7);
    }

    /// A swept run hands on the node it ended under, in the base graph's
    /// numbering; one that recorded its starting node would start the next
    /// stage somewhere this run never evolved for. The base graph carries a
    /// node of its own, which sweeps set aside without a refusal or a warning.
    #[test]
    fn a_swept_run_reports_each_sweep_and_hands_on_its_last_node() {
        let graph = "# nodes = 8\n# min_node_index = 1\n# patient_zero = 5\n1,2,1\n2,3,1\n3,8,1\n";
        let swept = |stopping: &str| {
            config_text_with_genome_keys("base_graph = \"base_graph.csv\"")
                .replace(
                    "type = \"generational\"\nnum_generations = 5\nelite_count = 1",
                    &format!("type = \"steady_state\"\n{stopping}"),
                )
                .replace(
                    PYTHON_FITNESS,
                    &format!("{SIR_FITNESS}patient_zero = {{ sweeps = 2 }}\n"),
                )
        };
        let only = |config: &Path| {
            let [summary] = <[_; 1]>::try_from(
                run_many_from_toml(config.to_str().expect("utf-8 path"), 3, 1)
                    .expect("the run completes"),
            )
            .unwrap_or_else(|_| panic!("one run returns one summary"));
            summary
        };

        // Ten individuals on eight nodes: a sweep costs 90 evaluations.
        let counted = folder_holding("swept", &swept("num_mating_events = 20"), Some(graph));
        let summary = only(&counted);
        let sweeps = &summary.patient_zero_sweeps;
        assert_eq!(sweeps.len(), 2, "{sweeps:?}");
        assert_eq!((sweeps[0].0, sweeps[0].1), (0, 10));
        assert_eq!((sweeps[1].0, sweeps[1].1), (10, 120));
        assert_eq!(summary.evaluations, 10 + 2 * 90 + 2 * 20);
        assert_eq!(summary.patient_zero, Some(sweeps[1].2));

        let saved = counted.with_file_name("best_individual.txt");
        summary
            .save_results(saved.to_str().expect("utf-8 path"))
            .expect("the result saves");
        let reloaded = graph_io::load_edge_file(&saved, 8, 1)
            .expect("the saved node is one of the file's own");
        assert_eq!(reloaded.patient_zero, Some(sweeps[1].2 - 1));

        // The first sweep ends at 100, past the halfway point, and a second
        // would reach 190: the run ends before it, and loading says so.
        let budgeted = folder_holding("swept_budget", &swept("max_evaluations = 100"), Some(graph));
        let summary = only(&budgeted);
        assert_eq!(summary.patient_zero_sweeps.len(), 1);
        assert_eq!(summary.evaluations, 100);
        let messages = Python::attach(|py| {
            warnings_from(py, || {
                GraphEvolver::new(py, budgeted.to_string_lossy().into_owned())
                    .expect("a warned config still loads");
            })
        });
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(
            messages[0].ends_with("after 0 mating events and 100 evaluations"),
            "{}",
            messages[0]
        );
    }

    /// Two stages chained through a result file and nothing else: an SDA run
    /// with a pinned patient zero, then an edge-edit run naming its output as
    /// the base graph under each `patient_zero` form.
    #[test]
    fn an_sda_result_file_hands_its_patient_zero_and_count_to_an_edge_edit_run() {
        let stage_one = folder_holding(
            "handoff_stage_one",
            &config_text_with_genome_keys("")
                .replace("type = \"edge_edit\"\ngene_length = 16\n", SDA_GENOME)
                .replace(PYTHON_FITNESS, &format!("{SIR_FITNESS}patient_zero = 3\n")),
            None,
        );
        let [first] = <[_; 1]>::try_from(
            run_many_from_toml(stage_one.to_str().expect("utf-8 path"), 5, 1)
                .expect("stage one runs"),
        )
        .unwrap_or_else(|_| panic!("one run returns one summary"));
        let handed_on = stage_one.with_file_name("best_individual.txt");
        first
            .save_results(handed_on.to_str().expect("utf-8 path"))
            .expect("stage one's result saves");
        let file = std::fs::read_to_string(&handed_on).expect("the result reads back");

        let stage_two = |name: &str, pin: &str| {
            folder_holding(
                name,
                &config_text_with_genome_keys("base_graph = \"base_graph.csv\"")
                    .replace(PYTHON_FITNESS, &format!("{SIR_FITNESS}{pin}")),
                Some(&file),
            )
        };
        let run = |config: &Path| {
            let [summary] = <[_; 1]>::try_from(
                run_many_from_toml(config.to_str().expect("utf-8 path"), 9, 1)
                    .expect("stage two runs"),
            )
            .unwrap_or_else(|_| panic!("one run returns one summary"));
            summary
        };

        let from_file = run(&stage_two(
            "handoff_stage_two",
            "patient_zero = \"from_file\"\n",
        ));
        assert_eq!(from_file.patient_zero, Some(3), "the file's node, recorded");
        assert_eq!(from_file.prior_evaluations, first.evaluations);
        assert_eq!(
            from_file.evaluations,
            10 * (5 + 1),
            "ten individuals scored at the start and in each of five generations, none of the file's"
        );

        // Evolving under the file's node is indistinguishable from pinning it:
        // the same seed then replays every epidemic.
        let pinned = run(&stage_two("handoff_stage_two_pinned", "patient_zero = 3\n"));
        assert_eq!(pinned.best_fitness, from_file.best_fitness);
        assert_eq!(pinned.best_edges, from_file.best_edges);

        let random = run(&stage_two(
            "handoff_stage_two_random",
            "patient_zero = \"random\"\n",
        ));
        assert_eq!(random.patient_zero, None, "the file's node is dropped");

        // Omitted beside a node-bearing file is refused rather than guessed,
        // naming the forms that settle it.
        let omitted = stage_two("handoff_stage_two_omitted", "");
        let message = match run_many_from_toml(omitted.to_str().expect("utf-8 path"), 9, 1) {
            Ok(_) => panic!("an omitted patient_zero beside a file carrying one is refused"),
            Err(message) => message,
        };
        assert!(message.contains("# patient_zero = 3"), "{message}");
        assert!(message.contains("\"from_file\""), "{message}");
        assert!(message.contains("{ sweeps = N }"), "{message}");
        assert!(message.contains("\"random\""), "{message}");

        // A pin naming another node is honoured, and says so.
        let differing = stage_two("handoff_stage_two_differing", "patient_zero = 4\n");
        Python::attach(|py| {
            let messages = warnings_from(py, || {
                GraphEvolver::new(py, differing.display().to_string())
                    .expect("a pin naming another node than the file's is honoured");
            });
            assert!(
                messages
                    .iter()
                    .any(|message| message.contains("# patient_zero = 3")
                        && message.contains("patient_zero = 4")),
                "{messages:?}"
            );
        });
        assert_eq!(run(&differing).patient_zero, Some(4));
    }

    /// An SDA run's result file, named by a second SDA run's `seeded_sda`: the
    /// saved genome takes slot 0 and expresses to the file's own rows, every
    /// other slot is what the same seed draws unseeded, and the file's patient
    /// zero and evaluation count carry over as a base graph's do.
    #[test]
    fn a_saved_sda_takes_one_starting_slot_and_expresses_to_the_graph_it_was_saved_with() {
        let sda_config = |genome_keys: &str| {
            config_text_with_genome_keys(genome_keys)
                .replace("type = \"edge_edit\"\ngene_length = 16\n", SDA_GENOME)
                .replace(PYTHON_FITNESS, SIR_FITNESS)
        };
        let with_patient_zero = |text: String, value: &str| {
            text.replace(
                SIR_FITNESS,
                &format!("{SIR_FITNESS}patient_zero = {value}\n"),
            )
        };
        let seeded_config =
            |genome_keys: &str| with_patient_zero(sda_config(genome_keys), "\"from_file\"");
        let stage_one = folder_holding(
            "seeded_sda_stage_one",
            &with_patient_zero(sda_config(""), "3"),
            None,
        );
        let [first] = <[_; 1]>::try_from(
            run_many_from_toml(stage_one.to_str().expect("utf-8 path"), 5, 1)
                .expect("stage one runs"),
        )
        .unwrap_or_else(|_| panic!("one run returns one summary"));
        let saved = stage_one.with_file_name("best_individual.txt");
        first
            .save_results(saved.to_str().expect("utf-8 path"))
            .expect("stage one's result saves");
        let file = std::fs::read_to_string(&saved).expect("the result reads back");

        let seeded = folder_holding(
            "seeded_sda_stage_two",
            &seeded_config("seeded_sda = \"base_graph.csv\""),
            Some(&file),
        );
        Python::attach(|py| {
            let mut evolver =
                GraphEvolver::new(py, seeded.display().to_string()).expect("the seed is proved");
            let Some(StartingPoint::SeededSda(genome)) = evolver.starting_point() else {
                panic!("a seeded SDA config starts from its saved SDA");
            };
            let GenomeConfig::Sda(sda) = &evolver.config.genome else {
                panic!("the fixture is an SDA config");
            };

            let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(11);
            let (context, population) =
                dispatch::sda_start(&evolver.config, sda, Some(genome), &mut rng)
                    .expect("the seeded start builds");
            let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(11);
            let (_, unseeded) = dispatch::sda_start(&evolver.config, sda, None, &mut rng)
                .expect("the unseeded start builds");

            let on_file = graph_io::load_edge_file(&saved, 8, 1).expect("the result reloads");
            assert_eq!(population[0].express(&context), on_file.to_graph(1));
            assert_eq!(population[0].print(), first.best_genome_repr);
            assert_eq!(population[1..], unseeded[1..]);

            let [result] =
                <[_; 1]>::try_from(evolver.run(py, 3, 1, None).expect("a seeded run completes"))
                    .unwrap_or_else(|_| panic!("one run returns one result"));
            assert_eq!(result.patient_zero, Some(3), "the file's node, from_file");
            assert_eq!(result.prior_evaluations, first.evaluations);
            let handed_on = seeded.with_file_name("stage_two.txt");
            result
                .save_results(handed_on.to_str().expect("utf-8 path"))
                .expect("stage two's result saves");
            let reloaded = graph_io::load_edge_file(&handed_on, 8, 1).expect("it reloads");
            assert_eq!(reloaded.patient_zero, Some(3));
            assert_eq!(reloaded.prior_evaluations, first.evaluations);
        });

        // One saved file, and a config that disagrees with the run that wrote
        // it in each way the file can show.
        let named = "seeded_sda = \"base_graph.csv\"";
        let refusals = [
            (
                seeded_config(&named.replace("base_graph", "missing")),
                "not an existing file",
            ),
            (
                seeded_config(named).replace("num_states = 5", "num_states = 6"),
                "num_states is 6",
            ),
            (
                seeded_config(named)
                    .replace("max_edge_multiplicity = 1", "max_edge_multiplicity = 2"),
                "max_edge_multiplicity is 2",
            ),
            (
                seeded_config(named).replace("network_size = 8", "network_size = 9"),
                "network_size is 9",
            ),
            (
                seeded_config(named).replace("max_resp_len = 3", "max_resp_len = 1"),
                "max_resp_len is 1",
            ),
            (
                seeded_config(&format!("{named}\ninit_state = 1")),
                "does not give back the file's own edge rows",
            ),
            (
                seeded_config(&format!("{named}\nmax_edges_per_node = 0.1")),
                "dead under this run's max_edges_per_node = 0.1",
            ),
            (sda_config(named), "carries `# patient_zero = 3`"),
        ];
        for (index, (text, expected)) in refusals.into_iter().enumerate() {
            let config_path =
                folder_holding(&format!("seeded_sda_refused_{index}"), &text, Some(&file));
            let config = Config::from_toml_str(&text).expect("the fixture parses");

            Python::attach(|_| {
                let message = config_seeded_sda(None, &config, &config_path)
                    .expect_err(expected)
                    .to_string();
                assert!(message.contains("seeded_sda"), "{message}");
                assert!(message.contains(expected), "{message}");
            });
        }

        // Each loader raises the shared helper's warning itself, so the saved
        // SDA's is checked here as well as the base graph's.
        let differing = with_patient_zero(sda_config(named), "4");
        let config_path = folder_holding("seeded_sda_differing", &differing, Some(&file));
        let config = Config::from_toml_str(&differing).expect("the fixture parses");
        Python::attach(|py| {
            let messages = warnings_from(py, || {
                config_seeded_sda(Some(py), &config, &config_path)
                    .expect("a pin naming another node than the file's is honoured");
            });
            assert!(
                messages
                    .iter()
                    .any(|message| message.contains("# patient_zero = 3")
                        && message.contains("patient_zero = 4")),
                "{messages:?}"
            );
        });

        let unseeded = Config::from_toml_str(&sda_config("seeded_sda = \"\"")).expect("parses");
        let resolved = config_seeded_sda(None, &unseeded, Path::new("config.toml"))
            .expect("an empty seeded_sda names nothing");
        assert!(resolved.is_none());
    }

    #[test]
    fn a_base_graph_file_is_shifted_to_zero_on_the_way_in() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            let path = file_holding("shift_in", "1,2,1\n2,3,1\n# min_node_index = 1\n");

            evolver
                .set_base_graph_from_file(py, path.display().to_string())
                .expect("a 1-indexed file the config's size accepts");

            // The engine only ever sees 0-based indices, whatever the file said.
            let graph = evolver.base_graph.expect("the graph was stored");
            assert_eq!(graph.get_edge_list(), vec![(0, 1, 1), (1, 2, 1)]);

            std::fs::remove_file(&path).expect("cleanup");
        });
    }

    #[test]
    fn a_run_hands_results_back_in_the_callers_numbering() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            let path = file_holding("round_trip", "1,2,1\n2,3,1\n# min_node_index = 1\n");

            evolver
                .set_base_graph_from_file(py, path.display().to_string())
                .expect("a 1-indexed file");

            // Maximizing edge count, so the best individual has edges to look at.
            let objective = py
                .eval(
                    c"lambda batch: [float(len(edges)) for (n, edges) in batch]",
                    None,
                    None,
                )
                .expect("the lambda compiles");
            evolver
                .set_fitness_function(&objective, "maximize")
                .expect("registering a callable on a python config");

            let results = evolver.run(py, 1, 1, Some(1)).expect("the run completes");
            let edges = &results[0].best_edges;

            assert!(!edges.is_empty(), "an edge-maximizing run found no edges");
            for &(u, v, _) in edges {
                // 1-indexed in, 1-indexed out: node 0 does not exist for this
                // caller, and node 8 — the top of an 8-node network — does.
                assert!((1..=8).contains(&u) && (1..=8).contains(&v), "({u}, {v})");
            }

            std::fs::remove_file(&path).expect("cleanup");
        });
    }

    /// A negative numbering would shift output node 0 below zero, which
    /// `node_out` casts to a huge `usize`, so node 0 comes back as a node that
    /// does not exist. One too high overflows computing its top index. The file
    /// line refuses both, and the setter must too.
    #[test]
    fn a_min_node_index_that_cannot_be_written_back_out_is_refused_and_records_nothing() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);

            for min_node_index in [-1, i64::MAX - 5] {
                let err = evolver
                    .set_base_graph(py, 8, vec![(0, 1, 1)], min_node_index)
                    .expect_err("this numbering cannot be written back out");

                assert!(err.to_string().contains("min_node_index"), "{err}");
                assert!(evolver.base_graph.is_none());
                assert_eq!(evolver.min_node_index, None);
            }
        });
    }

    /// `"from_file"` with nothing to take a node from would otherwise run
    /// random and record no node, which reads as the file's node lost.
    #[test]
    fn from_file_is_refused_by_every_input_that_carries_no_node() {
        Python::attach(|py| {
            let mut evolver = evolver_with(&format!("{SIR_FITNESS}patient_zero = \"from_file\"\n"));

            let err = evolver
                .run(py, 1, 1, Some(1))
                .map(|_| ())
                .expect_err("no input file has been loaded");
            assert!(err.to_string().contains("no input file"), "{err}");

            let err = evolver
                .set_base_graph(py, 8, vec![(0, 1, 1)], 0)
                .expect_err("a list carries no node");
            assert!(err.to_string().contains("as a list"), "{err}");

            let path = file_holding("from_file_no_node", "0,1,1\n# min_node_index = 0\n");
            let err = evolver
                .set_base_graph_from_file(py, path.display().to_string())
                .expect_err("this file carries no node");
            assert!(err.to_string().contains("carries no"), "{err}");
            assert!(evolver.base_graph.is_none(), "a refusal stores nothing");

            std::fs::remove_file(&path).expect("cleanup");
        });
    }

    /// Output follows the base graph actually in use. A numbering left behind
    /// by the graph it replaced would shift every result onto the wrong nodes.
    #[test]
    fn a_second_base_graph_brings_its_own_numbering() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            let path = file_holding(
                "replaced",
                "1,2,1\n# min_node_index = 1\n# evaluations = 40\n# prior_evaluations = 2\n\
                 # patient_zero = 2\n",
            );

            evolver
                .set_base_graph_from_file(py, path.display().to_string())
                .expect("a 1-indexed file");
            assert_eq!(evolver.min_node_index, Some(1));
            assert_eq!(
                evolver.prior_evaluations(),
                42,
                "the file's run and its priors"
            );
            let handed_node = |evolver: &GraphEvolver| {
                evolver
                    .hand_off
                    .as_ref()
                    .expect("a base graph is installed")
                    .patient_zero
            };
            assert_eq!(handed_node(&evolver), Some(1), "the file's node 2");

            // A list records no run, so a count or node left behind would hand
            // this run what the file's run did.
            evolver
                .set_base_graph(py, 8, vec![(0, 1, 1)], 0)
                .expect("a 0-indexed list replaces it");
            assert_eq!(evolver.min_node_index, Some(0));
            assert_eq!(evolver.prior_evaluations(), 0);
            assert_eq!(handed_node(&evolver), None);

            std::fs::remove_file(&path).expect("cleanup");
        });
    }

    #[test]
    fn a_rejected_row_names_its_file_and_line_through_the_setter() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            let path = file_holding("bad_row", "0,1,1\n3,3,1\n# min_node_index = 0\n");

            let err = evolver
                .set_base_graph_from_file(py, path.display().to_string())
                .expect_err("a self-loop must be rejected");

            let message = err.to_string();
            assert!(message.contains("line 2"), "{message}");
            assert!(message.contains("self-loop"), "{message}");
            // Nothing is stored when the file is rejected.
            assert!(evolver.base_graph.is_none());

            std::fs::remove_file(&path).expect("cleanup");
        });
    }

    #[test]
    fn a_one_indexed_edge_list_is_shifted_the_same_way_a_file_would_be() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);

            // The use case: the caller's dataset numbers nodes from 1, and they
            // should not have to renumber it to hand it over.
            evolver
                .set_base_graph(py, 8, vec![(1, 2, 1), (3, 8, 1)], 1)
                .expect("1-indexed edges are accepted");

            // Stored 0-based, so the engine sees an ordinary graph.
            let graph = evolver.base_graph.as_ref().expect("a base graph is stored");
            assert_eq!(graph.weight(0, 1), 1);
            assert_eq!(graph.weight(2, 7), 1);
            assert_eq!(graph.weight(1, 2), 0, "indices were shifted, not reused");

            // And the run's numbering is now 1, so output goes back the way it came.
            assert_eq!(evolver.min_node_index, Some(1));
            let mut edges = vec![(0, 1, 1), (2, 7, 1)];
            shift_out(&mut edges, evolver.min_node_index);
            assert_eq!(edges, vec![(1, 2, 1), (3, 8, 1)]);
        });
    }

    #[test]
    fn an_edge_below_the_callers_first_index_is_named_as_the_caller_wrote_it() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);

            // 0 is out of range for 1-indexed data, and shifting it would
            // underflow, so the range check has to catch it first.
            let err = evolver
                .set_base_graph(py, 8, vec![(0, 1, 1)], 1)
                .expect_err("node 0 is outside 1..=8");

            let message = err.to_string();
            assert!(message.contains("(0, 1)"), "{message}");
            assert!(message.contains("1..=8"), "{message}");
            assert!(evolver.base_graph.is_none());
            assert_eq!(evolver.min_node_index, None, "a rejection records nothing");
        });
    }

    /// Reference files are read, never written back, so their numbering must
    /// not reach the output's: a reference folder numbered unlike the base
    /// graph neither fails to load nor renumbers the results.
    #[test]
    fn a_reference_folder_numbered_differently_leaves_the_output_numbering_alone() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            let folder = std::env::temp_dir().join("get_lib_mixed_numbering");
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).expect("temp folder");
            std::fs::write(
                folder.join("a.csv"),
                "# nodes = 3\n# min_node_index = 1\n1,2,1\n",
            )
            .expect("the fixture is written");

            evolver
                .set_base_graph(py, 8, vec![(0, 1, 1)], 0)
                .expect("a 0-indexed list");

            let graphs = evolver
                .load_reference_graphs(py, folder.display().to_string())
                .expect("a 1-indexed reference set loads beside a 0-indexed base graph");
            assert_eq!(graphs[0].2, vec![(0, 1, 1)]);
            assert_eq!(evolver.min_node_index, Some(0));

            std::fs::remove_dir_all(&folder).expect("cleanup");
        });
    }

    #[test]
    fn a_failed_load_leaves_the_numbering_untouched() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);

            // The numbering line is read and valid; a later row is not. A
            // numbering recorded before the rows passed would be left behind.
            let path = file_holding("failed_load", "# min_node_index = 1\n1,2,1\n5,5,1\n");
            evolver
                .set_base_graph_from_file(py, path.display().to_string())
                .expect_err("a self-loop must be rejected");

            // Nothing observable changed. The numbering is the one that bites:
            // `shift_out` reads it on every later run, so a value left behind
            // here renumbers output for a run with no base graph at all.
            assert_eq!(evolver.min_node_index, None);
            assert!(evolver.base_graph.is_none());

            let mut edges = vec![(0, 1, 1)];
            shift_out(&mut edges, evolver.min_node_index);
            assert_eq!(
                edges,
                vec![(0, 1, 1)],
                "a failed load must not shift output"
            );

            std::fs::remove_file(&path).expect("cleanup");
        });
    }

    #[test]
    fn an_sda_config_rejects_a_base_graph_file_as_it_does_a_base_graph() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            evolver.config.genome = sda_genome();

            let err = evolver
                .set_base_graph_from_file(py, "unread.csv".to_string())
                .expect_err("an SDA run has no base graph to seed");

            // Rejected before the file is opened: a missing file must not be
            // what this reports, or the real problem is hidden.
            assert!(err.to_string().contains("generates its graph"), "{err}");
        });
    }

    #[test]
    fn reference_graphs_come_back_named_and_in_sorted_order() {
        Python::attach(|py| {
            let folder = std::env::temp_dir().join("get_lib_references");
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).expect("temp folder");
            for (name, text) in [
                ("b.csv", "# nodes = 4\n# min_node_index = 1\n2,3,1\n"),
                ("a.csv", "# nodes = 3\n# min_node_index = 1\n1,2,1\n"),
            ] {
                std::fs::write(folder.join(name), text).expect("the fixture is written");
            }

            let evolver = evolver_with(PYTHON_FITNESS);
            let graphs = evolver
                .load_reference_graphs(py, folder.display().to_string())
                .expect("a folder of 1-indexed files");

            assert!(graphs[0].0.ends_with("a.csv"), "{}", graphs[0].0);
            assert!(graphs[1].0.ends_with("b.csv"), "{}", graphs[1].0);
            // Shifted on the way in like any other loaded graph, and nothing
            // shifts them back — a reference set is input only.
            assert_eq!(graphs[0].2, vec![(0, 1, 1)]);
            assert_eq!(graphs[1].2, vec![(1, 2, 1)]);
            // Each file's own header, not the run's `network_size`: a
            // reference set is real data and its graphs differ in size.
            assert_eq!((graphs[0].1, graphs[1].1), (3, 4));
            // Nothing is stored: the caller is the reader until an objective is.
            assert!(evolver.base_graph.is_none());

            std::fs::remove_dir_all(&folder).expect("cleanup");
        });
    }

    /// The objective reads a reference folder under a sanity bound, not
    /// under `network_size`, and this call has to agree with it or a set a
    /// run scores against cannot be inspected from Python.
    #[test]
    fn a_reference_graph_larger_than_network_size_is_read() {
        Python::attach(|py| {
            let evolver = evolver_with(PYTHON_FITNESS);
            let folder = std::env::temp_dir().join("get_lib_big_reference");
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).expect("temp folder");

            // 50 against the fixtures' network_size of 8 — the ordinary case,
            // since reference data is matched on normalized distributions.
            std::fs::write(
                folder.join("a.csv"),
                "# nodes = 50\n# min_node_index = 0\n0,49,1\n",
            )
            .expect("the fixture is written");

            let graphs = evolver
                .load_reference_graphs(py, folder.display().to_string())
                .expect("a reference graph may be larger than the evolved network");

            assert_eq!(graphs.len(), 1);
            assert_eq!(graphs[0].1, 50, "the file's own node count comes back");

            std::fs::remove_dir_all(&folder).expect("cleanup");
        });
    }

    /// The other half of the sanity bound: raising the cap is not removing
    /// it. A file indexed the wrong way — a global dataset index, say — still
    /// fails.
    #[test]
    fn a_reference_graph_above_the_sanity_bound_is_still_rejected() {
        Python::attach(|py| {
            let evolver = evolver_with(PYTHON_FITNESS);
            let folder = std::env::temp_dir().join("get_lib_absurd_reference");
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).expect("temp folder");

            let nodes = dispatch::MAX_REFERENCE_NODES + 1;
            std::fs::write(
                folder.join("a.csv"),
                format!("# nodes = {nodes}\n# min_node_index = 0\n0,1,1\n"),
            )
            .expect("the fixture is written");

            let err = evolver
                .load_reference_graphs(py, folder.display().to_string())
                .expect_err("above the sanity bound is still an error");
            assert!(
                err.to_string().contains(&nodes.to_string()),
                "the message names the count it rejected: {err}"
            );

            std::fs::remove_dir_all(&folder).expect("cleanup");
        });
    }

    #[test]
    fn shift_out_is_a_no_op_without_a_loader() {
        let mut edges = vec![(0, 1, 1), (2, 3, 2)];

        shift_out(&mut edges, None);
        assert_eq!(edges, vec![(0, 1, 1), (2, 3, 2)]);

        shift_out(&mut edges, Some(0));
        assert_eq!(edges, vec![(0, 1, 1), (2, 3, 2)]);

        shift_out(&mut edges, Some(1));
        assert_eq!(edges, vec![(1, 2, 1), (3, 4, 2)]);
    }

    #[test]
    fn a_registered_callable_becomes_the_objective() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);

            evolver
                .set_fitness_function(&scoring_lambda(py), "maximize")
                .expect("registering a callable on a python config");

            let objective = evolver
                .fitness_function
                .as_ref()
                .expect("the callable was stored");

            // Reached through the objective, not just stored: this is the same
            // path a run would take.
            assert_eq!(objective.direction(), Direction::Maximize);
            assert_eq!(objective.evaluate(&Graph::new(6, 1)), 6.0);
        });
    }

    #[test]
    fn the_direction_string_is_case_insensitive_but_closed() {
        Python::attach(|py| {
            for (spelling, expected) in [
                ("minimize", Direction::Minimize),
                ("MINIMIZE", Direction::Minimize),
                ("Maximize", Direction::Maximize),
            ] {
                let mut evolver = evolver_with(PYTHON_FITNESS);
                evolver
                    .set_fitness_function(&scoring_lambda(py), spelling)
                    .unwrap_or_else(|_| panic!("{spelling} should be accepted"));

                assert_eq!(
                    evolver.fitness_function.as_ref().unwrap().direction(),
                    expected,
                );
            }
        });
    }

    #[test]
    fn an_unrecognized_direction_is_rejected_and_says_what_is_allowed() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);

            // British spelling: the most likely near-miss, and silently
            // defaulting it to Minimize would run a maximizing search backwards.
            let err = evolver
                .set_fitness_function(&scoring_lambda(py), "maximise")
                .expect_err("an unknown direction must be rejected");

            let message = err.to_string();
            assert!(
                message.contains("maximise"),
                "names what was given: {message}"
            );
            assert!(
                message.contains("\"maximize\""),
                "names what is allowed: {message}"
            );
            assert!(evolver.fitness_function.is_none(), "nothing was stored");
        });
    }

    #[test]
    fn a_non_callable_is_rejected_naming_its_type() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            let not_a_function = py
                .eval(c"'not a function'", None, None)
                .expect("a string evaluates");

            let err = evolver
                .set_fitness_function(&not_a_function, "minimize")
                .expect_err("a non-callable must be rejected");

            let message = err.to_string();
            assert!(message.contains("callable"), "{message}");
            assert!(message.contains("str"), "names the type given: {message}");
            assert!(evolver.fitness_function.is_none(), "nothing was stored");
        });
    }

    #[test]
    fn a_python_config_with_no_registered_callable_is_an_error_not_a_panic() {
        // Without this the run would reach scoring with nothing to call and
        // panic somewhere inside the engine, where the message would name
        // none of this.
        let evolver = evolver_with(PYTHON_FITNESS);

        // `map(|_| ())` because `Box<dyn Fitness>` is not `Debug`, which
        // `expect_err` would require of the Ok type.
        let err = evolver
            .python_fitness()
            .map(|_| ())
            .expect_err("a python config with no callable cannot produce an objective");

        let message = err.to_string();
        assert!(
            message.contains("set_fitness_function"),
            "says what to do about it: {message}",
        );
    }

    #[test]
    fn the_resolved_objective_scores_through_the_registered_callable() {
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            evolver
                .set_fitness_function(&scoring_lambda(py), "maximize")
                .expect("registering a callable");

            let objective = evolver.python_fitness().expect("an objective is available");

            // Through the box, which is how the evolver will hold it: proves
            // the erasure keeps both the callable and its direction.
            assert_eq!(objective.direction(), Direction::Maximize);
            assert_eq!(
                objective.evaluate_batch(&[Graph::new(3, 1), Graph::new(7, 1)]),
                vec![3.0, 7.0],
            );
        });
    }

    #[test]
    fn each_call_hands_back_its_own_objective() {
        // Replicates need one instance each, so the seam is re-run per
        // replicate rather than handing the same box to several runs.
        Python::attach(|py| {
            let mut evolver = evolver_with(PYTHON_FITNESS);
            evolver
                .set_fitness_function(&scoring_lambda(py), "minimize")
                .expect("registering a callable");

            let first = evolver.python_fitness().expect("first instance");
            let second = evolver.python_fitness().expect("second instance");

            // Both live and usable at once, which a moved-out registration
            // could not manage.
            assert_eq!(first.evaluate(&Graph::new(4, 1)), 4.0);
            assert_eq!(second.evaluate(&Graph::new(9, 1)), 9.0);
            assert_eq!(first.evaluate(&Graph::new(2, 1)), 2.0);
        });
    }

    #[test]
    fn resolving_a_non_python_objective_reports_rather_than_panics() {
        let evolver = evolver_with(SIR_FITNESS);

        let err = evolver
            .python_fitness()
            .map(|_| ())
            .expect_err("a non-python config has no python objective to resolve");

        assert!(
            err.to_string().contains("epi_spread"),
            "names the configured type: {err}",
        );
    }

    #[test]
    fn registering_against_a_non_python_config_is_rejected() {
        // The failure this prevents is silent: the run would score with
        // epi_spread while the user watched for their own function's numbers.
        Python::attach(|py| {
            let mut evolver = evolver_with(SIR_FITNESS);

            let err = evolver
                .set_fitness_function(&scoring_lambda(py), "minimize")
                .expect_err("registering against a non-python config must be rejected");

            let message = err.to_string();
            assert!(
                message.contains("epi_spread"),
                "names the configured type: {message}"
            );
            assert!(
                message.contains("python"),
                "says what to change it to: {message}"
            );
            assert!(evolver.fitness_function.is_none(), "nothing was stored");
        });
    }

    /// An ordinary valid config, for tests that need one and do not care which.
    ///
    /// Built through the real constructors, so the argument order Python sees is
    /// exercised too. Nothing depends on these particular values — `to_toml()`
    /// and its round trip are covered in `py_config`, against a fixture that
    /// leaves nothing to a default.
    fn a_valid_config() -> PyConfig {
        PyConfig::new(
            PyEvolutionConfig::Generational {
                num_generations: Some(500),
                max_evaluations: None,
                elite_count: 1,
            },
            200,
            100,
            0.9,
            0.2,
            PyScopeConfig::Global {},
            PySelectionConfig::Tournament { tournament_size: 5 },
            PyGenomeConfig::EdgeEdit {
                gene_length: 256,
                operation_weights: None,
                mutation: None,
                seed_base_graph: None,
                fill_or_clear_probability: None,
            },
            PyFitnessConfig::EpiSpread {
                sir: PySirParams::new(0.5, 30, None, 3, 5),
            },
            1,
            1,
            None,
        )
    }

    #[test]
    fn from_config_builds_an_evolver_and_keeps_the_parsed_config() {
        let evolver = Python::attach(|py| GraphEvolver::from_config(py, &a_valid_config()))
            .expect("an ordinary valid config should build");

        assert_eq!(evolver.config.population_size, 200);
        assert!(evolver.fitness_function.is_none());
    }

    #[test]
    fn from_config_rejects_what_the_toml_front_end_would_reject() {
        // Zero clamps every edge weight to nothing under any genome, so the run
        // would look like a broken fitness function rather than a bad config.
        // The TOML path rejects it; so must this one.
        let mut config = a_valid_config();
        config.max_edge_multiplicity = 0;

        let message = match Python::attach(|py| GraphEvolver::from_config(py, &config)) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("a zero edge multiplicity should have been rejected"),
        };

        assert!(
            message.contains("config.max_edge_multiplicity"),
            "the error should name the Python attribute path, not the bare TOML field, \
             got: {message}"
        );
    }

    #[test]
    fn from_config_accepts_a_python_objective_and_set_fitness_function_then_works() {
        // The two halves of the Python front end meeting: a config built in
        // Python selecting a callable registered from Python.
        Python::attach(|py| {
            let mut config = a_valid_config();
            config.fitness = PyFitnessConfig::Python();

            let mut evolver = GraphEvolver::from_config(py, &config)
                .expect("a python objective is a valid config");

            let callable = py
                .eval(
                    c"lambda batch: [float(len(edges)) for (n, edges) in batch]",
                    None,
                    None,
                )
                .expect("the lambda compiles");

            evolver
                .set_fitness_function(&callable, "maximize")
                .expect("registering against a python config succeeds");
            assert!(evolver.python_fitness().is_ok());
        });
    }
    /// Both front ends reject zero replicates, and the Rust one does so before
    /// touching the config file — the path here does not exist.
    #[test]
    fn run_many_from_toml_rejects_zero_replicates() {
        match run_many_from_toml("no/such/config.toml", 7, 0) {
            Ok(_) => panic!("zero replicates should be rejected"),
            Err(err) => assert!(err.contains("n_runs must be at least 1"), "got: {err}"),
        }
    }
}
