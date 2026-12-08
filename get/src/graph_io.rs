//! Reading graphs from edge-list files.
//!
//! One edge per line, `start,end,weight`, any line ending.
//!
//! **A `#` line is a comment, and every file must carry `# nodes = N`.** The
//! edges cannot supply that count: a node with no edges is invisible to
//! `highest index + 1`, so a count taken from the data is short by exactly the
//! nodes hardest to notice, and short silently.
//!
//! **Every file must also carry `# min_node_index = N`**, the index its own
//! numbering starts at, for the same reason: a file whose node 0 has no edges
//! reads exactly like a 1-indexed one. Every index is shifted to 0 here, once,
//! on the way in, by the file's own line, so one folder may hold files
//! numbered differently.
//!
//! An optional `# patient_zero = N` names the node a run's epidemics started
//! from, in the same numbering as the rows, so it is shifted with them.
//!
//! A result file also carries `# evaluations = N` and `# prior_evaluations = N`,
//! the evaluations its run spent and those spent by the runs before it, and a
//! `# genome` block that ends at `# nodes`. A file without them reads as 0, 0
//! and no genome, since a graph written by hand records no run.
//!
//! **Everything is validated before anything is built**, because
//! [`Graph::set_edge`](crate::graph::Graph::set_edge) absorbs the failures this
//! module reports — returning early on a bad endpoint or a self-loop, clamping
//! an over-cap weight — so a graph built first would already have lost the edge
//! there was to name.
//!
//! A repeated edge (last occurrence wins) and a zero-weight edge (kept as
//! given) are warnings rather than errors: the file still describes a graph.

use std::path::Path;

use crate::graph::Graph;

/// A validated edge list, plus whatever was worth saying about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeFile {
    /// Every surviving edge as `(u, v, multiplicity)`, already shifted to
    /// 0-indexing and with duplicates collapsed. First-appearance order.
    pub edges: Vec<(usize, usize, u32)>,
    /// Non-fatal findings, in the order they were met.
    pub warnings: Vec<LoadWarning>,
    /// What to call this in a message — a path, or a caller's own label.
    pub source: String,
    /// The node count from the file's `# nodes = N` header.
    pub num_nodes: usize,
    /// The lowest node index from the file's `# min_node_index = N` line: the
    /// numbering its rows were written in, which `edges` has been shifted out of.
    pub min_node_index: i64,
    /// The node from the file's `# patient_zero = N` header, shifted to
    /// 0-indexing like the edges. `None` when the file has no such header.
    pub patient_zero: Option<usize>,
    /// The evaluations the run that wrote this file spent, from its
    /// `# evaluations = N` header; 0 without one.
    pub evaluations: usize,
    /// The evaluations spent before that run, from `# prior_evaluations = N`;
    /// 0 without one.
    pub prior_evaluations: usize,
    /// The `# genome` block as written, `#` prefixes included: the
    /// `# genome =` line and every comment line after it up to `# nodes`.
    /// `None` when the file has no such block.
    pub genome: Option<String>,
}

impl EdgeFile {
    /// Build the graph these edges describe, sized from this file's own
    /// `# nodes = N` header.
    ///
    /// The `num_nodes` handed to the loader is an upper bound used to reject
    /// wild indices, not the size of any one file — a folder of differently
    /// sized graphs loads under one generous cap and each file still builds at
    /// its own size.
    pub fn to_graph(&self, max_edge_multiplicity: u32) -> Graph {
        let mut graph = Graph::new(self.num_nodes, max_edge_multiplicity);
        graph.set_edges(&self.edges);
        graph
    }

    /// The `# genome` block with its comment marks taken off: the text the
    /// run's `Genome::print` returned, one line per line. `None` when the file
    /// has no such block.
    pub fn genome_text(&self) -> Option<String> {
        let block = self.genome.as_ref()?;
        let mut text = String::new();
        let mut first = true;
        for line in block.lines() {
            let comment = line.trim_start().strip_prefix('#').unwrap_or(line);
            let value = if first {
                header_value(comment, "genome").unwrap_or(comment)
            } else {
                comment
            };
            first = false;
            // The writer puts one space after `#` and after `=`.
            text.push_str(value.strip_prefix(' ').unwrap_or(value));
            text.push('\n');
        }
        Some(text)
    }
}

/// Why one row was rejected, apart from the wording used to report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowProblem {
    /// Not three comma-separated fields. Carries how many there were.
    ColumnCount(usize),
    /// A field that is not an integer. Carries which one — `start`, `end` or
    /// `weight`.
    NonNumeric(&'static str),
    /// `start == end`, which this graph cannot represent. Carries the node.
    SelfLoop(i64),
    /// A node index outside `min_node_index ..= min_node_index + num_nodes - 1`.
    /// Carries the index and the range it missed.
    NodeOutOfRange { index: i64, low: i64, high: i64 },
    /// A negative weight. Carries it.
    NegativeWeight(i64),
    /// A weight above the configured `max_edge_multiplicity`. Carries the weight
    /// and the cap.
    WeightAboveCap { weight: i64, cap: u32 },
    /// A `# nodes` header whose value is not a whole number of nodes.
    NonNumericNodeCount,
    /// A second `# nodes` header. Carries the line the first one was on.
    RepeatedNodeCount { first: usize },
    /// A `# nodes` header naming fewer nodes than the file's own edges use.
    /// Carries the count and the smallest one that would fit the data.
    NodeCountBelowIndices { declared: usize, needed: usize },
    /// A `# nodes` header above the count this run allows. Carries both.
    NodeCountAboveCap { declared: usize, cap: usize },
    /// A `# patient_zero` header whose value is not a whole number.
    NonNumericPatientZero,
    /// A second `# patient_zero` header. Carries the line the first one was on.
    RepeatedPatientZero { first: usize },
    /// A `# patient_zero` header naming a node outside the file's own
    /// `# nodes` range. Carries the index and the range it missed.
    PatientZeroOutOfRange { index: i64, low: i64, high: i64 },
    /// A `# evaluations` or `# prior_evaluations` header whose value is not a
    /// whole number of 0 or more. Carries the key.
    NonNumericCount { key: &'static str },
    /// A second `# evaluations`, `# prior_evaluations` or `# genome` header.
    /// Carries the key and the line the first one was on.
    RepeatedHeader { key: &'static str, first: usize },
    /// A header the loader reads, written inside an open `# genome` block.
    /// Carries the key and the line the block opened on.
    HeaderInsideGenome { key: &'static str, genome: usize },
    /// A `# min_node_index` line whose value is not a whole number of 0 or more.
    NonNumericMinNodeIndex,
    /// A second `# min_node_index` line. Carries the line the first one was on.
    RepeatedMinNodeIndex { first: usize },
    /// A `# min_node_index` so high that numbering this run's nodes from it
    /// passes the largest index GET can hold. Carries the value and the count.
    MinNodeIndexTooHigh { lowest: i64, num_nodes: usize },
}

impl std::fmt::Display for RowProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RowProblem::ColumnCount(found) => write!(
                f,
                "expected 3 comma-separated fields, `start,end,weight`, but found {found}"
            ),
            RowProblem::NonNumeric(field) => {
                write!(f, "the `{field}` field is not a whole number")
            }
            RowProblem::SelfLoop(node) => write!(
                f,
                "({node}, {node}) is a self-loop, which this graph cannot represent; \
                 a self-loop in caller data usually means the indices are wrong, so it \
                 is reported rather than dropped"
            ),
            RowProblem::NodeOutOfRange { index, low, high } => write!(
                f,
                "node {index} is outside {low}..={high}; an out-of-range edge would be \
                 dropped without a word, so it is rejected instead"
            ),
            RowProblem::NegativeWeight(weight) => write!(
                f,
                "weight {weight} is negative, and an edge multiplicity counts copies of \
                 an edge"
            ),
            RowProblem::WeightAboveCap { weight, cap } => write!(
                f,
                "weight {weight} is above this config's max_edge_multiplicity of {cap}; \
                 raise the cap or lower the weight rather than having it silently clamped"
            ),
            RowProblem::NonNumericNodeCount => write!(
                f,
                "the `# nodes` header is not a whole number of nodes; write it as \
                 `# nodes = 200`"
            ),
            RowProblem::RepeatedNodeCount { first } => write!(
                f,
                "a second `# nodes` header, line {first} having already given one; a \
                 file states one node count, and two is a contradiction rather than \
                 an override"
            ),
            RowProblem::NodeCountBelowIndices { declared, needed } => write!(
                f,
                "the `# nodes` header says {declared}, but this file's own edges need \
                 at least {needed}; the header is what the graph is sized from, so a \
                 count below the data would drop edges without a word"
            ),
            RowProblem::NodeCountAboveCap { declared, cap } => write!(
                f,
                "the `# nodes` header says {declared}, above the {cap} this run allows; \
                 an index that high is rejected row by row, and a header claiming one \
                 is rejected for the same reason"
            ),
            RowProblem::NonNumericPatientZero => write!(
                f,
                "the `# patient_zero` header is not a whole number; write it as \
                 `# patient_zero = 0`"
            ),
            RowProblem::RepeatedPatientZero { first } => write!(
                f,
                "a second `# patient_zero` header, line {first} having already given \
                 one; a run has one patient zero, so two is a contradiction rather than \
                 an override"
            ),
            RowProblem::PatientZeroOutOfRange { index, low, high } => write!(
                f,
                "the `# patient_zero` header names node {index}, outside this file's \
                 {low}..={high}; patient zero must be a node of the graph"
            ),
            RowProblem::NonNumericCount { key } => write!(
                f,
                "the `# {key}` header is not a whole number of 0 or more; write it as \
                 `# {key} = 0`"
            ),
            RowProblem::RepeatedHeader { key, first } => write!(
                f,
                "a second `# {key}` header, line {first} having already given one; a \
                 file records one run, so two is a contradiction rather than an override"
            ),
            RowProblem::HeaderInsideGenome { key, genome } => write!(
                f,
                "a `# {key}` header inside the `# genome` block opened on line {genome}; \
                 that block runs to `# nodes` or the first edge row, so the header would \
                 be read as genome text; write the genome directly above `# nodes` and \
                 this header below it"
            ),
            RowProblem::NonNumericMinNodeIndex => write!(
                f,
                "the `# min_node_index` line is not a whole number of 0 or more; write \
                 it as `# min_node_index = 0` or `# min_node_index = 1`"
            ),
            RowProblem::RepeatedMinNodeIndex { first } => write!(
                f,
                "a second `# min_node_index` line, line {first} having already given \
                 one; a file is numbered one way, so two is a contradiction rather than \
                 an override"
            ),
            RowProblem::MinNodeIndexTooHigh { lowest, num_nodes } => write!(
                f,
                "the `# min_node_index` line says {lowest}, and numbering {num_nodes} \
                 nodes from there passes the largest node index GET can hold; write it \
                 as `# min_node_index = 0` or `# min_node_index = 1`"
            ),
        }
    }
}

/// Why a file could not be turned into a graph.
#[derive(Debug)]
pub enum GraphLoadError {
    /// The file or folder could not be read.
    Io {
        /// What was being read.
        path: String,
        source: std::io::Error,
    },
    /// One row did not survive validation.
    Row {
        path: String,
        /// 1-based, so the user can go straight to it.
        line: usize,
        problem: RowProblem,
    },
    /// No `# nodes = N` header — a file-level failure, with no one line to
    /// point at.
    MissingNodeCount { path: String },
    /// No `# min_node_index = N` line: like a missing count, a file-level
    /// failure with no one line to point at.
    MissingMinNodeIndex { path: String },
}

impl std::fmt::Display for GraphLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphLoadError::Io { path, source } => {
                write!(f, "could not read `{path}`: {source}")
            }
            GraphLoadError::Row {
                path,
                line,
                problem,
            } => write!(f, "`{path}`, line {line}: {problem}"),
            GraphLoadError::MissingNodeCount { path } => write!(
                f,
                "`{path}` has no `# nodes = N` header, and a node count cannot be read \
                 from edges: a node with no edges is invisible there, so an inferred \
                 count is short by exactly the nodes that were hardest to notice. \
                 State it, e.g. `# nodes = 200`"
            ),
            GraphLoadError::MissingMinNodeIndex { path } => write!(
                f,
                "`{path}` has no `# min_node_index = N` line saying where its node \
                 numbering starts, and the edges cannot say: a file whose node 0 has no \
                 edges reads exactly like a 1-indexed one. Add the line \
                 `# min_node_index = 0` if the file counts from 0, or \
                 `# min_node_index = 1` if it counts from 1"
            ),
        }
    }
}

impl std::error::Error for GraphLoadError {}

/// Something worth telling the caller that does not stop the load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadWarning {
    /// The same pair appeared more than once. Pairs are compared canonically,
    /// so `2,5` and `5,2` collide, and the last occurrence is the one kept.
    DuplicateEdge {
        /// The pair, in the caller's own indexing.
        edge: (usize, usize),
        /// The multiplicity that survived.
        kept: u32,
        /// Where the winning occurrence was, when it came from a file.
        line: Option<usize>,
    },
    /// A zero-weight edge, which is no edge at all. Kept as given.
    ZeroWeight {
        /// The pair, in the caller's own indexing.
        edge: (usize, usize),
        /// Where it was, when it came from a file.
        line: Option<usize>,
    },
    /// The file held no edges. The graph is empty.
    EmptyFile,
    /// The config pins a patient zero other than the file's own
    /// `# patient_zero`. The pin is used, so the file's graph is scored under
    /// a node it was not evolved under. Both are in the file's numbering.
    PatientZeroOverridden {
        /// The config's `patient_zero`.
        pinned: usize,
        /// The file's `# patient_zero`.
        file: usize,
    },
}

impl std::fmt::Display for LoadWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadWarning::DuplicateEdge {
                edge: (u, v),
                kept,
                line,
            } => {
                write!(f, "edge ({u}, {v}) appears more than once")?;
                if let Some(line) = line {
                    write!(f, ", last at line {line}")?;
                }
                write!(f, "; kept with multiplicity {kept}")
            }
            LoadWarning::ZeroWeight { edge: (u, v), line } => {
                write!(f, "edge ({u}, {v})")?;
                if let Some(line) = line {
                    write!(f, " at line {line}")?;
                }
                write!(f, " has weight 0, which is no edge at all; kept as given")
            }
            LoadWarning::EmptyFile => write!(f, "holds no edges; the graph will be empty"),
            LoadWarning::PatientZeroOverridden { pinned, file } => write!(
                f,
                "carries `# patient_zero = {file}`, but the config pins patient_zero = \
                 {pinned}, so every epidemic starts at {pinned}; write patient_zero = \
                 \"from_file\" to keep the file's node"
            ),
        }
    }
}

/// One validated edge together with where it came from.
///
/// `line` is `None` for edges handed over by a setter call, which have no file
/// behind them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SourcedEdge {
    pub(crate) u: usize,
    pub(crate) v: usize,
    pub(crate) weight: u32,
    pub(crate) line: Option<usize>,
}

/// Collapse repeated pairs, last occurrence winning, and report each collapse.
///
/// Comparison is canonical, so an undirected edge written either way round
/// does not slip through as two. Survivors keep first-appearance order.
///
/// `shift` is applied to nothing that is kept — it only shifts the pairs named
/// in warnings *back* into the caller's own indexing.
pub(crate) fn canonicalize(
    edges: &[SourcedEdge],
    shift: i64,
) -> (Vec<(usize, usize, u32)>, Vec<LoadWarning>) {
    let mut kept: Vec<(usize, usize, u32)> = Vec::with_capacity(edges.len());
    let mut warnings = Vec::new();

    for edge in edges {
        let pair = (edge.u.min(edge.v), edge.u.max(edge.v));

        let mut existing = None;
        for (index, &(u, v, _)) in kept.iter().enumerate() {
            if (u, v) == pair {
                existing = Some(index);
                break;
            }
        }

        match existing {
            Some(index) => {
                kept[index].2 = edge.weight;
                warnings.push(LoadWarning::DuplicateEdge {
                    edge: unshift(pair, shift),
                    kept: edge.weight,
                    line: edge.line,
                });
            }
            None => kept.push((pair.0, pair.1, edge.weight)),
        }
    }

    (kept, warnings)
}

/// Put a canonical pair back into the caller's indexing, for a message.
fn unshift(pair: (usize, usize), shift: i64) -> (usize, usize) {
    let restore = |node: usize| -> usize {
        let raw = node as i64 + shift;
        // An index that passed the range check cannot go negative; saturate
        // anyway, rather than panicking inside a warning.
        raw.max(0) as usize
    };
    (restore(pair.0), restore(pair.1))
}

/// Parse and validate an edge list held in memory.
///
/// `source` is what a message calls this text. Every index is shifted by the
/// text's own `# min_node_index`, so the returned edges are 0-based whatever
/// went in.
///
/// Blank lines are skipped.
pub fn parse_edge_list(
    text: &str,
    source: &str,
    num_nodes: usize,
    max_edge_multiplicity: u32,
) -> Result<EdgeFile, GraphLoadError> {
    let min_node_index = declared_min_node_index(text, source, num_nodes)?;

    // Signed on purpose: with `num_nodes == 0` this must fall below
    // `min_node_index`, leaving a range that accepts no index at all. Cannot
    // overflow, because `declared_min_node_index` refuses a numbering that would.
    let highest = min_node_index + num_nodes as i64 - 1;

    let mut parsed: Vec<SourcedEdge> = Vec::new();
    let mut warnings = Vec::new();
    let mut declared_nodes: Option<(usize, usize)> = None;
    let mut declared_patient_zero: Option<(i64, usize)> = None;
    let mut declared_evaluations: Option<(usize, usize)> = None;
    let mut declared_prior_evaluations: Option<(usize, usize)> = None;
    let mut genome: Option<(String, usize)> = None;
    let mut genome_open = false;

    for (index, raw_line) in text.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw_line.trim();

        // A genome's printed lines are free text, so inside the block nothing
        // is read as a header; the block is closed by `# nodes` or by the
        // first line that is not a comment. A header this loop reads would be
        // swallowed there unseen, so one inside the block is refused instead;
        // `# min_node_index` is read by its own pass, wherever it sits.
        if genome_open {
            let closes = match trimmed.strip_prefix('#') {
                Some(comment) => {
                    for key in ["genome", "evaluations", "prior_evaluations", "patient_zero"] {
                        if header_value(comment, key).is_some() {
                            let opened = genome.as_ref().map_or(line, |(_, first)| *first);
                            return Err(GraphLoadError::Row {
                                path: source.to_string(),
                                line,
                                problem: RowProblem::HeaderInsideGenome {
                                    key,
                                    genome: opened,
                                },
                            });
                        }
                    }
                    header_value(comment, "nodes").is_some()
                }
                None => true,
            };
            if closes {
                genome_open = false;
            } else if let Some((block, _)) = genome.as_mut() {
                block.push_str(raw_line);
                block.push('\n');
                continue;
            }
        }

        if trimmed.is_empty() {
            continue;
        }

        if let Some(comment) = trimmed.strip_prefix('#') {
            if header_value(comment, "genome").is_some() {
                if let Some((_, first)) = genome {
                    return Err(GraphLoadError::Row {
                        path: source.to_string(),
                        line,
                        problem: RowProblem::RepeatedHeader {
                            key: "genome",
                            first,
                        },
                    });
                }
                genome = Some((format!("{raw_line}\n"), line));
                genome_open = true;
                continue;
            }

            if let Some(value) = header_value(comment, "evaluations") {
                record_count(
                    &mut declared_evaluations,
                    "evaluations",
                    value,
                    source,
                    line,
                )?;
                continue;
            }

            if let Some(value) = header_value(comment, "prior_evaluations") {
                record_count(
                    &mut declared_prior_evaluations,
                    "prior_evaluations",
                    value,
                    source,
                    line,
                )?;
                continue;
            }

            if let Some(value) = header_value(comment, "patient_zero") {
                let Ok(node) = value.trim().parse::<i64>() else {
                    return Err(GraphLoadError::Row {
                        path: source.to_string(),
                        line,
                        problem: RowProblem::NonNumericPatientZero,
                    });
                };

                if let Some((_, first)) = declared_patient_zero {
                    return Err(GraphLoadError::Row {
                        path: source.to_string(),
                        line,
                        problem: RowProblem::RepeatedPatientZero { first },
                    });
                }

                declared_patient_zero = Some((node, line));
                continue;
            }

            let Some(value) = header_value(comment, "nodes") else {
                continue;
            };

            let count = match value.trim().parse::<i64>() {
                Ok(count) if count >= 0 => count as usize,
                _ => {
                    return Err(GraphLoadError::Row {
                        path: source.to_string(),
                        line,
                        problem: RowProblem::NonNumericNodeCount,
                    });
                }
            };

            if let Some((_, first)) = declared_nodes {
                return Err(GraphLoadError::Row {
                    path: source.to_string(),
                    line,
                    problem: RowProblem::RepeatedNodeCount { first },
                });
            }

            if count > num_nodes {
                return Err(GraphLoadError::Row {
                    path: source.to_string(),
                    line,
                    problem: RowProblem::NodeCountAboveCap {
                        declared: count,
                        cap: num_nodes,
                    },
                });
            }

            declared_nodes = Some((count, line));
            continue;
        }

        let fields: Vec<&str> = trimmed.split(',').collect();
        if fields.len() != 3 {
            return Err(GraphLoadError::Row {
                path: source.to_string(),
                line,
                problem: RowProblem::ColumnCount(fields.len()),
            });
        }

        // Signed, so a negative index or weight is reported as negative rather
        // than collapsing into "not a number".
        let start = parse_field(fields[0], "start", source, line)?;
        let end = parse_field(fields[1], "end", source, line)?;
        let weight = parse_field(fields[2], "weight", source, line)?;

        if start == end {
            return Err(GraphLoadError::Row {
                path: source.to_string(),
                line,
                problem: RowProblem::SelfLoop(start),
            });
        }

        for node in [start, end] {
            if node < min_node_index || node > highest {
                return Err(GraphLoadError::Row {
                    path: source.to_string(),
                    line,
                    problem: RowProblem::NodeOutOfRange {
                        index: node,
                        low: min_node_index,
                        high: highest,
                    },
                });
            }
        }

        if weight < 0 {
            return Err(GraphLoadError::Row {
                path: source.to_string(),
                line,
                problem: RowProblem::NegativeWeight(weight),
            });
        }

        if weight > max_edge_multiplicity as i64 {
            return Err(GraphLoadError::Row {
                path: source.to_string(),
                line,
                problem: RowProblem::WeightAboveCap {
                    weight,
                    cap: max_edge_multiplicity,
                },
            });
        }

        if weight == 0 {
            warnings.push(LoadWarning::ZeroWeight {
                edge: (start as usize, end as usize),
                line: Some(line),
            });
        }

        parsed.push(SourcedEdge {
            u: (start - min_node_index) as usize,
            v: (end - min_node_index) as usize,
            weight: weight as u32,
            line: Some(line),
        });
    }

    if parsed.is_empty() {
        warnings.push(LoadWarning::EmptyFile);
    }

    // Checked after the rows, because the header may come last.
    let Some((count, header_line)) = declared_nodes else {
        return Err(GraphLoadError::MissingNodeCount {
            path: source.to_string(),
        });
    };

    let mut needed = 0;
    for edge in &parsed {
        if edge.u + 1 > needed {
            needed = edge.u + 1;
        }
        if edge.v + 1 > needed {
            needed = edge.v + 1;
        }
    }

    if count < needed {
        return Err(GraphLoadError::Row {
            path: source.to_string(),
            line: header_line,
            problem: RowProblem::NodeCountBelowIndices {
                declared: count,
                needed,
            },
        });
    }

    let mut patient_zero = None;
    if let Some((node, line)) = declared_patient_zero {
        let last = min_node_index + count as i64 - 1;
        if node < min_node_index || node > last {
            return Err(GraphLoadError::Row {
                path: source.to_string(),
                line,
                problem: RowProblem::PatientZeroOutOfRange {
                    index: node,
                    low: min_node_index,
                    high: last,
                },
            });
        }
        patient_zero = Some((node - min_node_index) as usize);
    }

    let (edges, duplicates) = canonicalize(&parsed, min_node_index);
    warnings.extend(duplicates);

    Ok(EdgeFile {
        edges,
        warnings,
        source: source.to_string(),
        num_nodes: count,
        min_node_index,
        patient_zero,
        evaluations: declared_evaluations.map_or(0, |(count, _)| count),
        prior_evaluations: declared_prior_evaluations.map_or(0, |(count, _)| count),
        genome: genome.map(|(block, _)| block),
    })
}

/// Record a `# <key> = N` evaluation count, refusing a value that is not a
/// whole number of 0 or more and a second line for the same key.
fn record_count(
    slot: &mut Option<(usize, usize)>,
    key: &'static str,
    value: &str,
    source: &str,
    line: usize,
) -> Result<(), GraphLoadError> {
    let Ok(count) = value.trim().parse::<usize>() else {
        return Err(GraphLoadError::Row {
            path: source.to_string(),
            line,
            problem: RowProblem::NonNumericCount { key },
        });
    };

    if let Some((_, first)) = *slot {
        return Err(GraphLoadError::Row {
            path: source.to_string(),
            line,
            problem: RowProblem::RepeatedHeader { key, first },
        });
    }

    *slot = Some((count, line));
    Ok(())
}

/// The text's `# min_node_index = N`.
///
/// Read in a pass of its own before any row, because every row's range check
/// needs it and the line may come anywhere in the file, as `# nodes` may.
/// Negative is rejected: results are shifted back out into this numbering, and
/// an output index cannot be negative. So is a value too high for `num_nodes`
/// nodes numbered from it to fit, per [`numbering_fits`].
fn declared_min_node_index(
    text: &str,
    source: &str,
    num_nodes: usize,
) -> Result<i64, GraphLoadError> {
    let mut declared: Option<(i64, usize)> = None;

    for (index, raw_line) in text.lines().enumerate() {
        let line = index + 1;
        let Some(comment) = raw_line.trim().strip_prefix('#') else {
            continue;
        };
        let Some(value) = header_value(comment, "min_node_index") else {
            continue;
        };

        let lowest = match value.trim().parse::<i64>() {
            Ok(lowest) if lowest >= 0 => lowest,
            _ => {
                return Err(GraphLoadError::Row {
                    path: source.to_string(),
                    line,
                    problem: RowProblem::NonNumericMinNodeIndex,
                });
            }
        };

        if let Some((_, first)) = declared {
            return Err(GraphLoadError::Row {
                path: source.to_string(),
                line,
                problem: RowProblem::RepeatedMinNodeIndex { first },
            });
        }

        if !numbering_fits(lowest, num_nodes) {
            return Err(GraphLoadError::Row {
                path: source.to_string(),
                line,
                problem: RowProblem::MinNodeIndexTooHigh { lowest, num_nodes },
            });
        }

        declared = Some((lowest, line));
    }

    match declared {
        Some((lowest, _)) => Ok(lowest),
        None => Err(GraphLoadError::MissingMinNodeIndex {
            path: source.to_string(),
        }),
    }
}

/// Whether `num_nodes` nodes numbered from `min_node_index` all have an index
/// that fits in both `i64` and `usize`, the two types an index passes through
/// when results are shifted back out into that numbering.
pub(crate) fn numbering_fits(min_node_index: i64, num_nodes: usize) -> bool {
    let Ok(count) = i64::try_from(num_nodes) else {
        return false;
    };
    // One past the highest index, so it fitting means every index does.
    let Some(end) = min_node_index.checked_add(count) else {
        return false;
    };
    usize::try_from(end).is_ok()
}

/// The value of a `# <key> = N` header, or `None` for any other comment.
///
/// `comment` is what followed the `#`. The key is matched case-insensitively
/// and the `=` is required, so `# nodes: 5` and `# 200 nodes` are prose: they
/// are skipped, and a file whose count is written that way fails as though it
/// stated none.
fn header_value<'a>(comment: &'a str, wanted: &str) -> Option<&'a str> {
    let (key, value) = comment.split_once('=')?;
    if key.trim().eq_ignore_ascii_case(wanted) {
        Some(value)
    } else {
        None
    }
}

/// Read one field as a whole number, naming it if it is not one.
fn parse_field(
    field: &str,
    name: &'static str,
    source: &str,
    line: usize,
) -> Result<i64, GraphLoadError> {
    match field.trim().parse::<i64>() {
        Ok(value) => Ok(value),
        Err(_) => Err(GraphLoadError::Row {
            path: source.to_string(),
            line,
            problem: RowProblem::NonNumeric(name),
        }),
    }
}

/// Read and validate one edge-list file.
pub fn load_edge_file(
    path: &Path,
    num_nodes: usize,
    max_edge_multiplicity: u32,
) -> Result<EdgeFile, GraphLoadError> {
    let source = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|error| GraphLoadError::Io {
        path: source.clone(),
        source: error,
    })?;

    parse_edge_list(&text, &source, num_nodes, max_edge_multiplicity)
}

/// Read every edge-list file in a folder, one file per graph.
///
/// **Results are sorted by file name, and each carries the name it came from.**
/// A reference set is consumed positionally and filesystem order is not
/// reproducible across machines, so leaving the order to the directory would
/// make a run's numbers depend on how its data reached disk.
///
/// Sub-directories are skipped; every regular file is read, whatever its
/// extension. Each file is shifted by its own `# min_node_index`, so the files
/// need not agree on a numbering.
pub fn load_edge_folder(
    folder: &Path,
    num_nodes: usize,
    max_edge_multiplicity: u32,
) -> Result<Vec<EdgeFile>, GraphLoadError> {
    let folder_name = folder.display().to_string();

    let entries = std::fs::read_dir(folder).map_err(|error| GraphLoadError::Io {
        path: folder_name.clone(),
        source: error,
    })?;

    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| GraphLoadError::Io {
            path: folder_name.clone(),
            source: error,
        })?;

        let path = entry.path();
        if path.is_file() {
            paths.push(path);
        }
    }

    paths.sort();

    let mut loaded = Vec::with_capacity(paths.len());
    for path in &paths {
        loaded.push(load_edge_file(path, num_nodes, max_edge_multiplicity)?);
    }

    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::{
        EdgeFile, GraphLoadError, LoadWarning, RowProblem, load_edge_file, load_edge_folder,
        parse_edge_list,
    };
    use std::io::Write;

    /// Parse with the settings most tests want: 10 nodes, cap 3, 0-indexed.
    ///
    /// The `# nodes` and `# min_node_index` lines every file must carry are
    /// **appended**, not prepended, so a fixture's own rows keep the line
    /// numbers its assertions name. Tests about either line write their own and
    /// call [`parse_raw`] or [`parse_edge_list`] directly.
    fn parse(text: &str) -> Result<EdgeFile, GraphLoadError> {
        let body = text.trim_end_matches('\n');
        parse_edge_list(
            &format!("{body}\n# nodes = 10\n# min_node_index = 0\n"),
            "test",
            10,
            3,
        )
    }

    /// [`parse`]'s settings, with the `# nodes` header exactly as written, for
    /// the tests about that header, which supply their own or deliberately
    /// none. Only the 0-indexed numbering line is appended; tests about that
    /// line call [`parse_edge_list`] directly.
    fn parse_raw(text: &str) -> Result<EdgeFile, GraphLoadError> {
        parse_edge_list(&format!("{text}# min_node_index = 0\n"), "test", 10, 3)
    }

    /// The `problem` of a rejection, or a panic naming what came back instead.
    fn problem(result: Result<EdgeFile, GraphLoadError>) -> (usize, RowProblem) {
        match result {
            Err(GraphLoadError::Row { line, problem, .. }) => (line, problem),
            Err(other) => panic!("expected a rejected row, got {other}"),
            Ok(file) => panic!("expected a rejection, got {} edges", file.edges.len()),
        }
    }

    #[test]
    fn a_well_formed_file_loads_with_no_warnings() {
        let loaded = parse("0,1,1\n1,2,3\n").expect("valid");

        assert_eq!(loaded.edges, vec![(0, 1, 1), (1, 2, 3)]);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.patient_zero, None);
        // A graph written by hand records no run, and a hand-off from it
        // carries nothing rather than being refused.
        assert_eq!((loaded.evaluations, loaded.prior_evaluations), (0, 0));
        assert_eq!(loaded.genome, None);
    }

    /// What a result file holds above its rows, read the way a later run reads
    /// it: the genome block verbatim, and the counts written after `# nodes`
    /// so the block cannot take them in.
    #[test]
    fn a_result_files_genome_block_ends_at_the_node_count_and_its_counts_are_read() {
        let loaded = parse_raw(
            "# best_fitness = 12.5\n\
             # genome = init_char: 0\n\
             # 0 + 0 -> 1 [ 1 1 1 ]\n\
             # 0 + 1 -> 1 [ 0 1 ]\n\
             # nodes = 5\n\
             # evaluations = 1200\n\
             # prior_evaluations = 300\n\
             0,1,1\n",
        )
        .expect("a result file loads as an edge list");

        assert_eq!(
            loaded.genome.as_deref(),
            Some("# genome = init_char: 0\n# 0 + 0 -> 1 [ 1 1 1 ]\n# 0 + 1 -> 1 [ 0 1 ]\n")
        );
        // What a seeded SDA run parses: the genome's own text, marks removed.
        assert_eq!(
            loaded.genome_text().as_deref(),
            Some("init_char: 0\n0 + 0 -> 1 [ 1 1 1 ]\n0 + 1 -> 1 [ 0 1 ]\n")
        );
        assert_eq!((loaded.evaluations, loaded.prior_evaluations), (1200, 300));
        assert_eq!(loaded.num_nodes, 5);
    }

    #[test]
    fn blank_lines_and_spacing_are_tolerated() {
        // Trailing newlines, a blank separator line, padded fields and \r\n all
        // arrive from real editors; none of them is a malformed row.
        let loaded = parse(" 0 , 1 , 2 \n\n1,2,1\r\n").expect("valid");

        assert_eq!(loaded.edges, vec![(0, 1, 2), (1, 2, 1)]);
    }

    /// The whole point of the header: a graph whose last nodes have no edges.
    /// The edges cannot say so, which is why the count is stated and not
    /// inferred.
    #[test]
    fn the_node_count_header_sizes_the_graph_past_its_highest_edge() {
        let loaded = parse_raw("# nodes = 6\n0,1,1\n1,2,1\n").expect("valid");

        assert_eq!(loaded.num_nodes, 6);
        assert_eq!(loaded.to_graph(3).num_nodes, 6);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        // Nodes 3, 4 and 5 are real and isolated: present in the graph, absent
        // from every edge, and counted by anything that reads degrees.
        let graph = loaded.to_graph(3);
        assert_eq!(graph.neighbour_count(5), 0);
    }

    /// Missing is an error, not a fallback. The alternative — infer when the
    /// header is absent — is two ways to reach a node count, one of which is
    /// wrong by exactly the nodes nobody can see.
    #[test]
    fn a_file_that_does_not_state_its_size_is_rejected() {
        match parse_raw("0,1,1\n1,2,1\n") {
            Err(GraphLoadError::MissingNodeCount { path }) => assert_eq!(path, "test"),
            other => panic!("expected a missing-header rejection, got {other:?}"),
        }
    }

    /// Spelling the parser accepts, and prose it leaves alone. A comment that
    /// is not a header must not be half-read, or a provenance note becomes a
    /// silent resize.
    #[test]
    fn comments_are_skipped_and_only_header_keys_are_read() {
        let loaded =
            parse_raw("# converted from MUTAG\n#NODES=7\n0,1,1\n# trailing note\n").expect("valid");

        assert_eq!(loaded.num_nodes, 7);
        assert_eq!(loaded.edges, vec![(0, 1, 1)]);

        // Neither of these is a header, so the file states nothing and is
        // rejected — a near-miss spelling must not be read as a count.
        assert!(matches!(
            parse_raw("# 7 nodes\n# nodes: 7\n0,1,1\n"),
            Err(GraphLoadError::MissingNodeCount { .. })
        ));
    }

    /// The node count is a count and must not be shifted: a 1-indexed file of
    /// 5 nodes says 5, not 6. Patient zero is an index and must be, or it
    /// names a different node from the rows beside it.
    #[test]
    fn the_node_count_is_not_shifted_by_min_node_index_and_patient_zero_is() {
        let loaded = parse_edge_list(
            "# nodes = 5\n# min_node_index = 1\n# patient_zero = 5\n1,2,1\n2,3,1\n",
            "test",
            10,
            3,
        )
        .expect("a 1-indexed file that states five nodes");

        assert_eq!(loaded.num_nodes, 5);
        assert_eq!(loaded.edges, vec![(0, 1, 1), (1, 2, 1)]);
        assert_eq!(loaded.patient_zero, Some(4));
    }

    /// A file that does not say where its numbering starts would have to be
    /// read under a guess, and a 1-indexed file read as 0-indexed loads with
    /// every edge on the wrong node. Such a file is refused instead, with a
    /// message naming the line to add.
    #[test]
    fn a_file_that_does_not_state_its_numbering_is_rejected_naming_the_line_to_add() {
        match parse_edge_list("# nodes = 3\n1,2,1\n", "test", 10, 3) {
            Err(error @ GraphLoadError::MissingMinNodeIndex { .. }) => {
                let message = error.to_string();
                assert!(message.contains("`# min_node_index = 0`"), "{message}");
                assert!(message.contains("`# min_node_index = 1`"), "{message}");
            }
            other => panic!("expected a missing-numbering rejection, got {other:?}"),
        }
    }

    #[test]
    fn a_malformed_or_repeated_header_is_rejected() {
        assert_eq!(
            problem(parse_raw("# nodes = many\n0,1,1\n")),
            (1, RowProblem::NonNumericNodeCount)
        );
        assert_eq!(
            problem(parse_raw("# nodes = -4\n0,1,1\n")),
            (1, RowProblem::NonNumericNodeCount)
        );
        assert_eq!(
            problem(parse_raw("# nodes = 5\n0,1,1\n# nodes = 6\n")),
            (3, RowProblem::RepeatedNodeCount { first: 1 })
        );
        assert_eq!(
            problem(parse_raw("# nodes = 5\n# patient_zero = first\n0,1,1\n")),
            (2, RowProblem::NonNumericPatientZero)
        );
        assert_eq!(
            problem(parse_raw(
                "# patient_zero = 1\n# nodes = 5\n0,1,1\n# patient_zero = 1\n"
            )),
            (4, RowProblem::RepeatedPatientZero { first: 1 })
        );
        assert_eq!(
            problem(parse_raw("# nodes = 5\n# evaluations = -3\n0,1,1\n")),
            (2, RowProblem::NonNumericCount { key: "evaluations" })
        );
        assert_eq!(
            problem(parse_raw(
                "# nodes = 5\n# prior_evaluations = 1\n# prior_evaluations = 2\n"
            )),
            (
                3,
                RowProblem::RepeatedHeader {
                    key: "prior_evaluations",
                    first: 2,
                }
            )
        );
        assert_eq!(
            problem(parse_raw("# genome = a\n# nodes = 5\n# genome = b\n")),
            (
                3,
                RowProblem::RepeatedHeader {
                    key: "genome",
                    first: 1,
                }
            )
        );
        // A block opened below `# nodes` runs to the first edge row, so the
        // pin under it would otherwise vanish into the genome text.
        assert_eq!(
            problem(parse_raw(
                "# nodes = 5\n# genome = x\n# patient_zero = 2\n0,1,1\n"
            )),
            (
                3,
                RowProblem::HeaderInsideGenome {
                    key: "patient_zero",
                    genome: 2,
                }
            )
        );
        // Checked against the file's own count, not the caller's cap of 10.
        assert_eq!(
            problem(parse_raw("# nodes = 5\n# patient_zero = 5\n0,1,1\n")),
            (
                2,
                RowProblem::PatientZeroOutOfRange {
                    index: 5,
                    low: 0,
                    high: 4,
                }
            )
        );
        // Negative is refused rather than shifted by: results go back out into
        // this numbering, and an output index cannot be negative.
        let numbered = |text: &str| parse_edge_list(text, "test", 10, 3);
        assert_eq!(
            problem(numbered("# min_node_index = one\n# nodes = 5\n")),
            (1, RowProblem::NonNumericMinNodeIndex)
        );
        assert_eq!(
            problem(numbered("# min_node_index = -1\n# nodes = 5\n")),
            (1, RowProblem::NonNumericMinNodeIndex)
        );
        assert_eq!(
            problem(numbered(
                "# min_node_index = 0\n# nodes = 5\n0,1,1\n# min_node_index = 1\n"
            )),
            (4, RowProblem::RepeatedMinNodeIndex { first: 1 })
        );
        // Refused rather than overflowing when the range's top is computed.
        assert_eq!(
            problem(numbered(&format!(
                "# min_node_index = {}\n# nodes = 5\n",
                i64::MAX - 5
            ))),
            (
                1,
                RowProblem::MinNodeIndexTooHigh {
                    lowest: i64::MAX - 5,
                    num_nodes: 10,
                }
            )
        );
    }

    /// Both directions the header can disagree with its surroundings: below the
    /// file's own edges, and above what the caller allows.
    #[test]
    fn a_node_count_that_fits_neither_the_data_nor_the_cap_is_rejected() {
        // The header is checked after the rows, so it is caught wherever it sits.
        assert_eq!(
            problem(parse_raw("0,1,1\n2,4,1\n# nodes = 3\n")),
            (
                3,
                RowProblem::NodeCountBelowIndices {
                    declared: 3,
                    needed: 5,
                }
            )
        );
        assert_eq!(
            problem(parse_raw("# nodes = 11\n0,1,1\n")),
            (
                1,
                RowProblem::NodeCountAboveCap {
                    declared: 11,
                    cap: 10,
                }
            )
        );
    }

    #[test]
    fn a_self_loop_is_rejected_and_names_its_line() {
        assert_eq!(
            problem(parse("0,1,1\n4,4,1\n")),
            (2, RowProblem::SelfLoop(4))
        );
    }

    #[test]
    fn a_row_with_the_wrong_column_count_is_rejected() {
        assert_eq!(problem(parse("0,1\n")), (1, RowProblem::ColumnCount(2)));
        assert_eq!(problem(parse("0,1,1,1\n")), (1, RowProblem::ColumnCount(4)));
    }

    #[test]
    fn a_non_numeric_field_is_rejected_and_names_which() {
        assert_eq!(
            problem(parse("a,1,1\n")),
            (1, RowProblem::NonNumeric("start"))
        );
        assert_eq!(
            problem(parse("0,b,1\n")),
            (1, RowProblem::NonNumeric("end"))
        );
        assert_eq!(
            problem(parse("0,1,heavy\n")),
            (1, RowProblem::NonNumeric("weight"))
        );
    }

    #[test]
    fn an_out_of_range_node_is_rejected_rather_than_dropped() {
        // The whole point of the check: `Graph::set_edge` would discard this
        // edge in silence, so the file must not be allowed to build one.
        assert_eq!(
            problem(parse("0,10,1\n")),
            (
                1,
                RowProblem::NodeOutOfRange {
                    index: 10,
                    low: 0,
                    high: 9
                }
            )
        );
    }

    #[test]
    fn a_negative_weight_is_rejected_rather_than_read_as_unparseable() {
        assert_eq!(
            problem(parse("0,1,-2\n")),
            (1, RowProblem::NegativeWeight(-2))
        );
    }

    #[test]
    fn a_negative_node_index_reports_the_range_it_missed() {
        assert_eq!(
            problem(parse("-1,1,1\n")),
            (
                1,
                RowProblem::NodeOutOfRange {
                    index: -1,
                    low: 0,
                    high: 9
                }
            )
        );
    }

    #[test]
    fn a_weight_above_the_cap_is_rejected_rather_than_clamped() {
        assert_eq!(
            problem(parse("0,1,4\n")),
            (1, RowProblem::WeightAboveCap { weight: 4, cap: 3 })
        );
    }

    #[test]
    fn a_repeated_edge_overwrites_with_a_warning() {
        let loaded = parse("0,1,1\n2,3,1\n0,1,3\n").expect("valid");

        // Last occurrence wins, and it keeps the position of the first, so the
        // result does not depend on iteration order anywhere.
        assert_eq!(loaded.edges, vec![(0, 1, 3), (2, 3, 1)]);
        assert_eq!(
            loaded.warnings,
            vec![LoadWarning::DuplicateEdge {
                edge: (0, 1),
                kept: 3,
                line: Some(3),
            }]
        );
    }

    #[test]
    fn a_reversed_repeat_is_the_same_edge() {
        // `5,2` after `2,5` is one edge written twice, not two edges.
        let loaded = parse("2,5,1\n5,2,2\n").expect("valid");

        assert_eq!(loaded.edges, vec![(2, 5, 2)]);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    }

    #[test]
    fn a_zero_weight_edge_warns_and_is_kept() {
        let loaded = parse("0,1,0\n").expect("valid");

        assert_eq!(loaded.edges, vec![(0, 1, 0)]);
        assert_eq!(
            loaded.warnings,
            vec![LoadWarning::ZeroWeight {
                edge: (0, 1),
                line: Some(1),
            }]
        );
    }

    #[test]
    fn an_empty_file_warns_and_yields_no_edges() {
        let loaded = parse("\n\n").expect("valid");

        assert!(loaded.edges.is_empty());
        assert_eq!(loaded.warnings, vec![LoadWarning::EmptyFile]);
    }

    /// The fixture's numbering line comes last on purpose: every row's range
    /// check needs it, so a parser that met it only after the rows would reject
    /// the file. `tools/test_graph_to_png.py` reads the same fixture and
    /// expects the same result, which is what keeps the two readers agreeing.
    #[test]
    fn min_node_index_shifts_every_index_to_zero() {
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tools/testdata/one_indexed_graph.csv"
        );
        let loaded = load_edge_file(std::path::Path::new(fixture), 5, 3).expect("valid");

        assert_eq!(loaded.num_nodes, 5);
        assert_eq!(loaded.edges, vec![(0, 1, 1), (1, 2, 2), (0, 4, 1)]);
        assert_eq!(loaded.patient_zero, Some(4));
        assert_eq!(loaded.min_node_index, 1);
    }

    #[test]
    fn min_node_index_moves_the_accepted_range_rather_than_widening_it() {
        // 0 is below a 1-indexed file's own range: shifting is not the same as
        // accepting both indexings.
        assert_eq!(
            problem(parse_edge_list(
                "0,1,1\n# min_node_index = 1\n",
                "test",
                3,
                3
            )),
            (
                1,
                RowProblem::NodeOutOfRange {
                    index: 0,
                    low: 1,
                    high: 3
                }
            )
        );
    }

    #[test]
    fn a_warning_names_the_indices_the_caller_wrote() {
        // The user reads their own file, not our 0-based copy of it — and the
        // line is the file's own line 3, header included, since that is the
        // line they would go to.
        let loaded = parse_edge_list(
            "# nodes = 3\n1,2,1\n2,1,3\n# min_node_index = 1\n",
            "test",
            3,
            3,
        )
        .expect("valid");

        assert_eq!(
            loaded.warnings,
            vec![LoadWarning::DuplicateEdge {
                edge: (1, 2),
                kept: 3,
                line: Some(3),
            }]
        );
    }

    #[test]
    fn a_missing_file_is_a_loud_error() {
        let missing = std::path::Path::new("no_such_directory_here/no_such_file.csv");

        match load_edge_file(missing, 10, 3) {
            Err(GraphLoadError::Io { path, .. }) => assert!(path.contains("no_such_file")),
            other => panic!("expected an Io error, got {other:?}"),
        }
    }

    /// Write `files` into a fresh temporary folder and hand back its path.
    ///
    /// Each file gains the `# nodes = 10` and `# min_node_index = 0` lines the
    /// loader requires, appended for the same reason [`parse`] appends them.
    fn folder_of(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("get_graph_io_{name}"));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("temp folder");

        for (file_name, text) in files {
            let mut file = std::fs::File::create(folder.join(file_name)).expect("temp file");
            file.write_all(format!("{text}# nodes = 10\n# min_node_index = 0\n").as_bytes())
                .expect("write");
        }

        folder
    }

    #[test]
    fn a_folder_is_read_in_sorted_order_and_says_which_file_is_which() {
        let folder = folder_of(
            "sorted",
            &[
                ("c.csv", "0,1,1\n"),
                ("a.csv", "1,2,1\n"),
                ("b.csv", "2,3,1\n"),
            ],
        );

        let loaded = load_edge_folder(&folder, 10, 3).expect("valid");

        let names: Vec<String> = loaded
            .iter()
            .map(|file| {
                std::path::Path::new(&file.source)
                    .file_name()
                    .expect("file name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["a.csv", "b.csv", "c.csv"]);
        assert_eq!(loaded[0].edges, vec![(1, 2, 1)]);

        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    /// One folder may hold graphs numbered differently: each is read by its
    /// own line, and all land in the same 0-based form.
    #[test]
    fn a_folder_may_hold_files_numbered_differently() {
        let folder = folder_of("mixed_numbering", &[]);
        std::fs::write(
            folder.join("a.csv"),
            "# nodes = 3\n# min_node_index = 0\n0,1,1\n1,2,1\n",
        )
        .expect("write");
        std::fs::write(
            folder.join("b.csv"),
            "# nodes = 3\n# min_node_index = 1\n1,2,1\n2,3,1\n",
        )
        .expect("write");

        let loaded = load_edge_folder(&folder, 10, 3).expect("both numberings load");

        assert_eq!(loaded[0].edges, vec![(0, 1, 1), (1, 2, 1)]);
        assert_eq!(loaded[1].edges, vec![(0, 1, 1), (1, 2, 1)]);
        assert_eq!((loaded[0].min_node_index, loaded[1].min_node_index), (0, 1));

        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    #[test]
    fn one_bad_file_rejects_the_whole_folder_and_names_it() {
        let folder = folder_of("one_bad", &[("a.csv", "0,1,1\n"), ("b.csv", "4,4,1\n")]);

        match load_edge_folder(&folder, 10, 3) {
            Err(GraphLoadError::Row { path, line, .. }) => {
                assert!(path.ends_with("b.csv"), "{path}");
                assert_eq!(line, 1);
            }
            other => panic!("expected a rejected row, got {other:?}"),
        }

        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    #[test]
    fn every_regular_file_is_read_whatever_it_is_called() {
        // There is no extension convention: an edge list is whatever the
        // caller put in the folder. Every other folder test here uses `.csv`,
        // so a filter narrowing the load to one extension — and silently
        // dropping data the caller meant to include — would pass all of them.
        let folder = folder_of(
            "any_extension",
            &[("a.csv", "0,1,1\n"), ("b.txt", "1,2,1\n"), ("c", "2,3,1\n")],
        );

        let loaded = load_edge_folder(&folder, 10, 3).expect("valid");

        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].edges, vec![(0, 1, 1)]);
        assert_eq!(loaded[1].edges, vec![(1, 2, 1)]);
        assert_eq!(loaded[2].edges, vec![(2, 3, 1)]);

        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    #[test]
    fn a_sub_directory_is_skipped_rather_than_read() {
        // Handed to load_edge_file a directory fails the read, so skipping it
        // is what keeps a folder with any structure in it loadable at all.
        let folder = folder_of("with_subdir", &[("a.csv", "0,1,1\n")]);
        std::fs::create_dir_all(folder.join("nested")).expect("nested folder");

        let loaded = load_edge_folder(&folder, 10, 3).expect("valid");

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].edges, vec![(0, 1, 1)]);

        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    #[test]
    fn an_empty_folder_loads_as_an_empty_set() {
        let folder = folder_of("empty", &[]);

        let loaded = load_edge_folder(&folder, 10, 3).expect("an empty folder is readable");

        assert!(loaded.is_empty());

        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    /// The variants are what the tests above assert on, deliberately, so the
    /// wording stays free to improve. What is not free to change is that a
    /// message still names the numbers telling the user what to fix — a
    /// dropped interpolation leaves prose that reads fine and helps nobody.
    #[test]
    fn a_rejection_renders_carrying_the_numbers_that_locate_it() {
        let contains_all = |rendered: &str, numbers: &[&str]| {
            for number in numbers {
                assert!(
                    rendered.contains(number),
                    "`{number}` missing from: {rendered}"
                );
            }
        };

        contains_all(
            &RowProblem::NodeOutOfRange {
                index: 42,
                low: 7,
                high: 31,
            }
            .to_string(),
            &["42", "7", "31"],
        );
        contains_all(
            &RowProblem::WeightAboveCap { weight: 48, cap: 6 }.to_string(),
            &["48", "6"],
        );
        contains_all(
            &RowProblem::NodeCountBelowIndices {
                declared: 13,
                needed: 27,
            }
            .to_string(),
            &["13", "27"],
        );
        contains_all(
            &RowProblem::NodeCountAboveCap {
                declared: 91,
                cap: 24,
            }
            .to_string(),
            &["91", "24"],
        );
        contains_all(&RowProblem::ColumnCount(5).to_string(), &["5"]);
        contains_all(
            &RowProblem::RepeatedNodeCount { first: 18 }.to_string(),
            &["18"],
        );
        contains_all(&RowProblem::NonNumeric("weight").to_string(), &["weight"]);
        contains_all(
            &RowProblem::RepeatedPatientZero { first: 23 }.to_string(),
            &["23"],
        );
        contains_all(
            &RowProblem::RepeatedMinNodeIndex { first: 29 }.to_string(),
            &["29"],
        );
        contains_all(
            &RowProblem::RepeatedHeader {
                key: "evaluations",
                first: 31,
            }
            .to_string(),
            &["evaluations", "31"],
        );
        contains_all(
            &RowProblem::HeaderInsideGenome {
                key: "patient_zero",
                genome: 37,
            }
            .to_string(),
            &["patient_zero", "37"],
        );
        contains_all(
            &RowProblem::PatientZeroOutOfRange {
                index: 64,
                low: 3,
                high: 57,
            }
            .to_string(),
            &["64", "3", "57"],
        );

        // A rejected row reports where it was and keeps the problem's own
        // words, rather than replacing them with a summary of its own.
        let row = GraphLoadError::Row {
            path: "graphs/mutag_17.csv".to_string(),
            line: 42,
            problem: RowProblem::NegativeWeight(-3),
        }
        .to_string();
        contains_all(&row, &["graphs/mutag_17.csv", "42"]);
        assert!(
            row.contains(&RowProblem::NegativeWeight(-3).to_string()),
            "{row}"
        );
    }

    #[test]
    fn a_missing_folder_is_a_loud_error() {
        let missing = std::path::Path::new("no_such_directory_here");

        match load_edge_folder(missing, 10, 3) {
            Err(GraphLoadError::Io { path, .. }) => assert!(path.contains("no_such_directory")),
            other => panic!("expected an Io error, got {other:?}"),
        }
    }

    #[test]
    fn to_graph_sizes_each_file_from_its_own_header() {
        // The point of the method: one folder-wide `num_nodes` is an upper
        // bound for validation, and each file's real size is its own business.
        let small = parse_raw("# nodes = 3\n0,1,1\n1,2,1\n").expect("a three-node file");
        let large = parse_raw("# nodes = 6\n0,1,1\n1,5,1\n").expect("a six-node file");

        assert_eq!(small.to_graph(1).num_nodes, 3);
        assert_eq!(large.to_graph(1).num_nodes, 6);
    }

    #[test]
    fn to_graph_carries_every_edge_across() {
        let file = parse_raw("# nodes = 3\n0,1,1\n1,2,1\n0,2,1\n").expect("a valid triangle");

        let graph = file.to_graph(1);

        assert_eq!(graph.num_nodes, 3);
        for node in 0..3 {
            assert_eq!(
                graph.neighbour_count(node),
                2,
                "every node of a triangle has degree 2"
            );
        }
    }

    /// A file with no edges is still a graph, and its header still says how
    /// big: five nodes, none of them connected. Under an inferred count this
    /// case was indistinguishable from an empty graph.
    #[test]
    fn to_graph_of_an_edgeless_file_is_as_big_as_its_header_says() {
        let file = parse_raw("# nodes = 5\n").expect("a header alone is a valid file");

        let graph = file.to_graph(1);
        assert_eq!(graph.num_nodes, 5);
        assert_eq!(graph.neighbour_count(4), 0);
        assert_eq!(file.warnings, vec![LoadWarning::EmptyFile]);

        // Zero is expressible too, and means what it says.
        let empty = parse_raw("# nodes = 0\n").expect("zero nodes is a valid claim");
        assert_eq!(empty.to_graph(1).num_nodes, 0);
    }

    /// The failure the header exists to remove, kept as a test of the new
    /// behaviour rather than deleted: node 3 appears in no edge, and the file
    /// is the only thing that can say it is there.
    #[test]
    fn to_graph_sees_a_trailing_isolated_node_because_the_file_states_it() {
        let file = parse_raw("# nodes = 4\n0,1,1\n1,2,1\n").expect("a valid file");

        assert_eq!(
            file.to_graph(1).num_nodes,
            4,
            "the header is the whole reason the fourth node survives the format"
        );
    }
}
