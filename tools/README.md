# `tools/` — one-shot scripts that sit outside the crate

Nothing here is part of GET. These are standard-library Python scripts, run by
hand, that prepare data for it or read what it produced. They are not a package,
not an entry point in `pyproject.toml`, and not built into the wheel.

## `make_base_graphs.py`

Writes the three base graphs the example bundle feeds to edge editing — a
double ring, an empty graph, and a power-law cluster graph.

```bash
python3 tools/make_base_graphs.py get-examples
```

One optional argument, the output directory, defaulting to the working
directory. It overwrites the three files rather than merging into them.

The three share a node count so one config can name any of them in turn and the
results are comparable; they differ only in structure. The ring joins each node
to its ±1 *and* ±2 neighbours, for a degree of 4 — a plain cycle leaves every
node at degree 2, where most of edge-edit's operations have nothing to work on.

Regenerating is byte-stable: the ring is deterministic by construction and the
power-law graph is seeded, so a rerun that changes a file means this script
changed. **Output is 0-indexed**, and each file says so in its
`# min_node_index = 0` line.

## `build_bundle.py`

Builds the two things the website serves for the example bundle, both from
`get-examples/` and both checked in:

```bash
python3 tools/build_bundle.py           # write them
python3 tools/build_bundle.py --check   # compare against what is committed
```

Run it after changing anything under `get-examples/`. `--check` is a required CI
step in both `ci.yml` and `pages.yml`, so a bundle that was edited without a
rebuild fails the pull request rather than shipping a download one version
behind the page describing it.

Entry order is sorted and every timestamp is fixed, because `zipfile` otherwise
stamps each entry with its file's mtime and a rebuild would show up as a diff
for no reason. That is not enough to make the archive byte-stable across
machines, and `--check` does not assume it is: DEFLATE output depends on the
zlib build, so zlib-ng and stock zlib compress the same files to different
bytes. The check compares the archive's **members and their contents** against
`get-examples/` instead — a hash comparison fails on whichever machine did not
build the committed zip, which is a red check that detects nothing. Two things
are deliberately excluded —
`__pycache__`, and everything under `output/` except the `.gitkeep` that carries
the empty directory into the archive. That second one matters: this script is
normally run by someone who has been running the examples, and without it the
published zip would ship whoever built it last.

## `graph_to_png.py`

Draws a GET edge file as a PNG — a run's `best_individual.txt`, a base graph, a
reference graph, anything carrying the `# nodes = N` and `# min_node_index = N`
lines GET itself requires.

```bash
python3 tools/graph_to_png.py best_individual.txt              # -> best_individual.png
python3 tools/graph_to_png.py best_individual.txt out/win.png  # -> out/win.png
```

One required argument, the graph file; an optional second says where the image
goes, defaulting to the input path with a `.png` extension.

A file carrying `# patient_zero = N`, which a run whose epidemics all start at
one node writes with its best individual, has that node drawn in red with a
dark ring. A file without the line draws every node alike.

Standard library only, like everything else here: the PNG is encoded with
`zlib` and the layout is a plain force-directed one, so there is no matplotlib
and no install step. It draws a readable diagram, not a publication figure —
for the latter, read the edge list into whichever library you already use.

Deterministic, with no seed to pass: the layout starts from a circle rather
than from random positions, so two runs over one file produce byte-identical
images and a picture is safe to check in beside a result.

**It reads the numbering from the file's own `# min_node_index` line**, as GET
does, so a 1-indexed file such as `examples/base_graph.csv` draws exactly as its
0-indexed twin would. A file without the line is refused with the line to add,
rather than drawn under a guess. Patient zero is reported in the file's own
numbering.

## `tudataset_to_get.py`

Converts a [TUDataset](https://chrsmrrs.github.io/datasets/) collection into a
folder of per-graph edge files that `load_edge_folder` reads — the reference set
`struct_match` matches against.

```bash
python3 tools/tudataset_to_get.py ~/datasets/MUTAG out/mutag_reference
```

It prints the largest graph's node count, which is the floor for `network_size`.

### The four things it has to get right

Each is silent if wrong — the run completes and the numbers are wrong.

1. **Renumber global to local, 0-based**, from `DS_graph_indicator.txt` rather
   than from edge structure, so a node with no edges still gets a number, and
   say so in a `# min_node_index = 0` line, which GET requires of every file.
2. **Write each undirected edge once**, as `u < v`. `DS_A.txt` carries both
   directions; GET warns per collapsed duplicate but still loads, so emitting
   both produces a wrong reference set that looks fine.
3. **Write three comma-separated fields**, `u,v,1`. GET's parser splits on `,`
   and rejects anything else as a bad column count. *GitHub #137 describes the
   format as whitespace-separated; it is not, and the parser is what runs.*
4. **Take the node count from the indicator file** and write it as the
   `# nodes = N` header. A graph whose last nodes have no edges is invisible to
   edge-based inference, which is the one thing a TUDataset-aware converter
   knows that GET's loader structurally cannot.

### The `# nodes = N` header

Every file GET reads states its own node count on a `#` comment line, and the
loader refuses a file without one. That is the whole reason a converter can be
faithful here: a graph with a trailing isolated node loads at its real size
rather than one node short, and short is not cosmetic — all three reference
histograms count isolated nodes as real observations and normalize over the node
count, so a lost node shifts every distribution the evolver optimizes toward.

The header is checked against the file's own edges (a count below them is an
error, not a truncation) and against the count the run allows, so a typo is
rejected rather than silently sizing a graph nobody can index.

**This replaced a zero-weight sentinel row**, `0,<n-1>,0`, which carried the
count on warning-level behaviour and could not express a one-node graph at all —
a sentinel needs two endpoints, and `u == v` is a self-loop. Both of those go
away with the header: a one-node graph is a header and no rows.

### What it drops, and what it refuses

**Self-loops are dropped and counted.** GET rejects an entire file for one
self-loop, which would take a usable graph with it.

**These are errors, naming the line** — each means the input is corrupt, and
guessing would be worse than stopping: an edge naming a node the indicator file
does not have; an edge spanning two graphs; a row that is not a pair of ids.

**Labels and attributes are ignored.** `DS_node_labels.txt`,
`DS_edge_labels.txt`, `DS_graph_labels.txt` and the attribute files have no
representation in GET's edge format.

### The manifest

Written **beside** the output folder, never inside it — `load_edge_folder` reads
every regular file in the folder and would reject a manifest as a bad edge file.
It records `file,graph_id,num_nodes,num_edges` per graph — a human-readable
record of the conversion, not something GET reads: the node count each graph
loads at is in the file itself, as the header.

### Tests

```bash
python3 -m unittest discover -s tools -v
```

The conversion tests are stdlib-only. The round-trip tests need the built `get`
module and skip with a message without it — this lives outside the crate, so
`cargo test` does not build it.

`testdata/tiny_tu/` is a hand-written four-graph fixture covering the ordinary
case, a trailing isolated node, a graph with no edges, and a graph following an
empty one. Real datasets do not reliably contain the isolated-node case —
MUTAG has none in 188 graphs — which is why it is constructed.

`testdata/one_indexed_graph.csv` is read both by `test_graph_to_png.py` and by a
test in `get/src/graph_io.rs`, each expecting the same 0-based graph, so
`graph_to_png.py` and GET's loader are held to one reading of a file.

### Verified against a real dataset

MUTAG: 188 graphs, 3371 nodes, 3721 edges converted and loaded back
through `get` with zero node-count or edge-count mismatches, matching the
dataset's own file counts and its published graph count.

## `dublin_to_get.py`

Converts the weighted Dublin contact network the earlier epidemic code used into
one GET edge file, to give an edge-edit run as its base graph.

```bash
python3 tools/dublin_to_get.py dublin_graph.dat dublin.csv
python3 tools/dublin_to_get.py raw_network.txt dublin.csv
```

It reads either old file and tells them apart by their first two lines, not by
name:

- `raw_network.txt`: `u v weight` per line, tab-separated, one undirected edge
  per line, nodes counted from 0.
- `dublin_graph.dat`: a `nodes edges total_weight` line, a line counting the
  edges of weight 1 to 5, then row `i` lists node `i`'s neighbours, each
  repeated as many times as the edge's weight.

The output is `# nodes = N`, `# min_node_index = 0`, then `u,v,weight` per edge
with `u < v`, sorted, so both inputs write the same bytes. It prints the node
count and the largest weight: the run needs `network_size` equal to the first
and `max_edge_multiplicity` at least the second. The weights are kept; there is
no option to flatten them.

**It is a base graph, never a `struct_match` reference.** `struct_match` is
unweighted by construction, so this file has no place in a reference folder.

**`raw_network.txt` is taken as 200 nodes, the Dublin network's count.** It
states no node count, and a node with no edges appears on no line, so a count
taken from the highest index could be short. `--nodes N` gives another count for
it, and an edge on a node past the count is refused. `dublin_graph.dat` states
its own, and `--nodes`, if given, must agree.

### What it refuses

Anything that would need a guess is refused with the line it is on, and no file
is written: a field that is not a whole number, a line with the wrong number of
fields, a self-loop, a negative index, a weight below 1, an edge given twice
(whether or not the weights agree), a raw file with no edge on node 0 (which
would read the same counted from 0 or from 1), a `.dat` whose two rows give one
edge different weights, a `.dat` whose rows disagree with its header's node,
edge, total-weight or per-weight counts, and a file that fits neither format.

### Tests

`test_dublin_to_get.py` converts `testdata/dublin_tiny/`, one six-node network
with an isolated node written in both formats, checks both write the same file,
and runs every refusal above. Its round trip loads the result through `get` as a
base graph and skips without the built module.

### Verified against the real files

The old `raw_network.txt` and `dublin_graph.dat` both convert to the same file:
200 nodes, none isolated, 714 edges, total weight 1210 (2026-12-13).
