# GET — Official Spec Sheet

The design of the Graph Evolution Tool: what each component **is**, the contract it offers, and
the invariants that are not obvious from its signature.

**This document does not sequence work.** No build order, no task list, no "what's left". Those
live in a separate planning document.

**The tracker's milestones are the live view of what is built**, and this document is not a source
for build status. A hand-maintained list of what is built rots by construction. This document
describes the design, and the design is the same whether a thing is built or not.

---

## 1. Pipeline

```
Genome  --express(context)-->  Graph  --Fitness-->  f64
   ^                                                 |
   |          Evolver<G> selects / breeds / mutates  |
   +-------------------------------------------------+
```

Each stage is an independent trait, so representations and objectives swap without touching the
engine. The engine is **statically generic** over the genome: `Evolver::run<F>` is a generic
method, so `Box<dyn Evolver>` is not viable and runtime choice is resolved by a dispatch `match`
that instantiates concrete types (§8).

**The two dispatch axes are not symmetric, and only one of them is a match.** `Genome` cannot be a
trait object — `mutate` and `crossover` are generic over the RNG, `crossover` takes `&mut Self`,
`Clone` requires `Sized`, and `Context` is an associated type that differs per representation. So
strategy × genome stays a `match`. `Fitness` has none of those problems: no generic methods, no
`Self` in argument position, and `dyn Fitness` is `Send + Sync` through its supertrait. The
objective is therefore **erased to `Box<dyn Fitness>` before the evolver is instantiated** (§8),
which collapses dispatch from strategy × genome × objective to strategy × genome.

**Three bounds make the pipeline parallel, and each is load-bearing.** An implementor who sees
them undocumented will try to remove one.

- `Genome: Clone + Send + Sync` — the population is expressed across rayon workers. `Clone` is
  how an individual is copied; there is no `copy` method.
- `Genome::Context: Send + Sync` — one `&Context` is shared by every worker during expression.
  Parallel expression does not compile without it.
- `Fitness: Send + Sync` — the default batch scorer fans out with `par_iter`.

Net effect: expression and native scoring are both parallel and free of the Python GIL. That
property is what makes the Python fitness design in §8 matter.

---

## 2. `Graph`

An undirected **multigraph** on a fixed node count, stored as a symmetric adjacency matrix of
`u32` weights. Weight `0` means no edge; `k > 1` means `k` parallel edges. Every graph carries
its own `max_edge_multiplicity`; `1` makes it a simple unweighted graph.

| Behaviour | Consequence |
|---|---|
| `set_edge` **clamps** to the cap rather than rejecting | Feeding a cap-5 result into a cap-1 run silently collapses every weight to 1 (§8, base graph) |
| Self-loops and out-of-range vertices are **silently ignored** by `set_edge` and `weight` | Genome expression does not rely on this: every edge-edit operation checks its own vertices before it edits, and SDA expression names only pairs inside the graph |
| `neighbour_count` counts **distinct neighbours**, not edge copies | A vertex's degree. On a multigraph it differs from the total edge weight, its strength. The edit operations' minimum-neighbour checks read the degree |
| `get_neighbour_at_index` picks **in proportion to edge weight**: the index wraps modulo the vertex's total edge weight, and each neighbour answers for as many indices as its edge has copies | Weights 3 and 1 are picked 75% and 25% of the time. Lets an arbitrary 32-bit neighbour index always name a real neighbour. `None` only for an isolated or invalid node |
| `get_edge_list` returns each edge once, `u < v`, row-major | The shape the Python `run` returns. SDA expression writes in a different order, along diagonals (§3.2) |

`add_edge` adds one parallel edge, saturating at the cap, and reports whether the multiplicity
actually changed. `remove_edge` removes one copy.

**Undirected is a decision.** `set_edge` writes both `adjacency[u][v]` and `adjacency[v][u]`, so
every graph is symmetric and a network with asymmetric transmission cannot be expressed. The
epidemic logic and the edit operations both assume it, so neither can change without the other: a
directed graph scored by a symmetric simulation would be a silently wrong run rather than a compile
error.

---

## 3. Genomes

```rust
pub trait Genome: Clone + Send + Sync {
    type Context: Send + Sync;
    fn express(&self, context: &Self::Context) -> Graph;
    fn crossover<R: Rng + ?Sized>(&mut self, other: &mut Self, rng: &mut R);
    fn mutate<R: Rng + ?Sized>(&mut self, context: &Self::Context, rng: &mut R);
    fn print(&self) -> String;
}
```

`crossover` recombines **in place**, leaving one child in each parent — it inherently produces
two children, and an engine that keeps only one wastes half of every crossover.

`print` is the **type-erasure hook**: it lets the non-generic Python entry point record which
individual won without knowing its representation (§8).

`Context` carries run-level expression configuration and is the authority on graph size and edge
cap — `SdaContext` states them directly, `EdgeEditContext` through its base graph.

### 3.1 `EdgeEditGenome` — an edit script over a base graph

A `Vec` of genes, each a struct of typed fields, drawn when the gene is made:

| Field | Drawn from | Read by |
|---|---|---|
| `op` | the operation weights | every gene |
| `a`, `b` | two vertices, uniform over `0..n` | `a` by every operation but `Null`; `b` by `Toggle`, `Add`, `Delete` and `Swap` |
| `i`, `j` | two neighbour indices, uniform over the full 32-bit range, reduced modulo the vertex's total edge weight when applied (§2) | `Hop`, `Swap` and the three `Local*` |
| `increase` | a direction flag, uniform over false and true; on an edge neither absent nor at the cap, true adds a copy and false removes one | `Toggle` and `LocalToggle` |
| `fill_or_clear` | true with probability `fill_or_clear_probability` (default `0.0`) | `Add` and `Delete` only |

Every field is drawn for every gene, whatever its operation, so changing a gene's operation never
leaves a field out of range. Each vertex field is exactly uniform, and a neighbour index is uniform
over the vertex's edge copies to within `total edge weight / 2³²`, on any network size.

**A heavier edge is likelier to be walked, and that is a decision.** Every operation that names a
neighbour picks it in proportion to edge weight, `Swap` included, while the thresholds below count
distinct neighbours, so two copies of one edge are still one neighbour. Every neighbour stays
reachable. At `max_edge_multiplicity = 1` the pick is uniform over the neighbours.

Expression clones `context.base_graph` and applies every gene in order. On a zero-node graph
every gene is a no-op. The genome is a *script*, not a graph: the same genome expressed
against a different base graph gives a different result.

The nine operations, all no-ops when their preconditions fail:

| | |
|---|---|
| `Add` / `Delete` | add or remove one edge copy between `a, b`. When the gene's `fill_or_clear` is true, `Add` fills the edge to the cap and `Delete` removes every copy |
| `Toggle` | absent → add; at cap → remove; otherwise `increase` decides |
| `LocalAdd` / `LocalDelete` / `LocalToggle` | add one copy up to the cap, remove one copy, or toggle by `increase`, but the far endpoint is reached by a **two-hop walk** from `a` (neighbour `i`, then its neighbour `j`), rejecting a walk that returns to the start or passes a node with fewer than 2 neighbours. The endpoint may already be joined to `a`. `fill_or_clear` never applies to them |
| `Hop` | move an edge: add one copy of `a` to its two-hop endpoint, which may already be an edge below the cap, then drop one copy of the edge to the intermediate neighbour. Only if the new copy actually took |
| `Swap` | 2-opt rewire. Given two non-adjacent vertices `a` and `b`, each with at least 3 neighbours, and one neighbour each (`i`, `j`), move one copy of each edge to cross-connect, but only if all four vertices are distinct and neither of the two would-be edges already exists. A third check, `has_edge(first_neighbour, second_neighbour)`, guards a pair the swap never creates: it is an anti-clustering guard, not a would-be edge. Requires ≥ 4 nodes |
| `Null` | deliberate no-op; weight it to 0 to make every gene do something |

Two thresholds guard these operations, and they answer different questions. The **two-hop walk**
needs its middle vertex to have at least 2 neighbours, because it must have somewhere to go besides
back to the start. **Swap** needs each of its two vertices to have at least 3 neighbours; that bound
is inherited from the original code, every published run used it, and no paper in the lineage
defines or explains it. Each is named at its definition in the code, and neither is configurable.

Five of the nine (`Swap`, `Hop`, the three `Local*`) are **inert on an empty base graph** — they
need existing structure to walk. A from-scratch edge-edit run therefore does nothing until
`Add`/`Toggle` have built something. Self-correcting, and not a bug.

**Operation weights** are each operation's own probability: the nine sum to 1 within `1e-9`, an
operation left out of the table is `0.0`, and with no table every operation is `1/9`. They are
validated once at startup into a shared `Arc<EdgeEditOperators>` holding a prebuilt sampler. The
whole population shares one pointer rather than a copy of the weights, and a block that sums to
anything else is rejected at load with a message naming the earlier relative reading. `0.0`
disables an operation outright.

**Crossover:** two-point, over genes. Draw two distinct cut points uniformly over the shared prefix,
never the pair that spans all of it, and swap the segment between them, as the crossover contract
below states for both genomes (§3.2). A shared length under two genes leaves no pair to draw and is
left alone.

**Printing and reading back.** `print` writes `EdgeEditGenome(<count> ops): [<gene> ...]`, each gene
one space-separated token `op:a,b,i,j,increase,fill_or_clear`, the operation by name and the two
flags as `0` or `1`, so the text carries every field of every gene. `EdgeEditGenome::parse_genes`
reads that text back into the same genes, for `new_with_operators` to rebuild the genome. Malformed
text, including a count that disagrees with the genes listed, fails with a message naming the
problem.

### 3.2 `SdaGenome` — a self-driving automaton generating a graph from scratch

A finite-state machine: an `init_char`, a `[state][char] -> next state` transition table, and a
`[state][char] -> Vec<char>` response table. `max_resp_len` is stored rather than derived because
it is not observable from the current data.

**Expression emits one character per upper-triangle pair, and each character's raw value *is*
that edge's weight.**

- Output length is `n(n-1)/2`. Index `i` maps onto the `i`-th pair in **diagonal order**: the first
  diagonal `(0,1), (1,2), …, (n-2,n-1)`, then `(0,2), (1,3), …`, and so on to the last diagonal, the
  single pair `(0,n-1)`. So `output[0]` is `init_char`, and the initial character directly sets edge
  `(0,1)`. The first `n-1` characters are the path through every node in order, which is what makes
  a chain cheap for an SDA to reach. This is the only order, and it is not `get_edge_list`'s
  row-major one (§2).
- The run starts in `init_state` and **consumes its own output as the driving tape**: the
  character at the read head selects a transition, that transition's response is appended
  (truncated if it would overshoot), the state advances, and the head moves on.
- Every response is at least one character long, so the run always terminates. No step cap is
  needed.
- Fewer than two nodes yields an empty graph without running the automaton.

**The alphabet is derived, not configured.** `num_chars = max_edge_multiplicity + 1`, so
characters are exactly `0..=cap` and every character is a legal edge weight that `set_edge` will
never clamp. This closes two silent failures: an alphabet larger than the cap biases the graph
toward the cap as surplus characters clamp down onto it, and a smaller one makes the upper
weights unreachable, quietly exploring less space than configured. Unweighted (`cap = 1`) gives a
binary alphabet reading as absent/present.

Consequence: `max_edge_multiplicity` must satisfy `1 <= cap <= 255` — `0` yields a one-character
alphabet and a permanently empty graph, and `256` exceeds the `u8` response storage.

**`init_state` is run configuration, not genome data.** It lives on `SdaContext` because
mutation and crossover never touch it. It must be `< num_states`: expression indexes the response
table with it, so an out-of-range value panics. Graphs of two nodes never run the loop, so the
bug hides at small sizes.

**A new SDA's responses can start biased toward zero.** One probability, `zero_probability`,
applies when an SDA is created at random: each response character is `0` with that probability and
drawn uniformly from `1..=cap` otherwise. Unset, the draw is uniform over the whole alphabet. The
bias applies to creation only: mutation redraws a response character uniformly over the whole
alphabet, and `init_char` is never biased.

**An SDA's network can be filtered for viability.** The necrotic filter (§5.5) applies to this
genome and to no other.

**Crossover:** two-point over **states** — swap a contiguous band of states, transitions and
responses together. Swapping state 0 also swaps `init_char`, since together they determine the
automaton's first transition. Any band of states can cross, the last state included, except the band
of every state.

**Crossover contract, shared by both genomes.** Both genomes draw two distinct cut points
uniformly over the shared prefix (`min(self.len(), other.len())`), except the one pair
`(0, shared length)` that spans all of it, and swap the segment between them element-wise; the
sampling is identical, not merely similar. With both parents the same length, that pair would swap
them whole and change nothing, so it is never drawn; every other band can cross, the last state or
gene included, and each is equally likely. A shared length of 1 has no other pair, so neither genome
crosses at all: SDA does not swap state 0 and `init_char` there, and edge-edit does not swap its one
gene. A future genome's crossover must state whether it follows this contract, or name its own.

---

## 4. Variation

**Crossover** is gated by `crossover_rate`, rolled once per pair. Both children are kept.

Each genome offers **one** crossover operator today, and both offer the *same* one: two-point, over
genes for edge-edit and over states for SDA (§3).

**Operator selection is built, and it is asymmetric: crossover is shared, mutation is per genome.**

- **One `Crossover` enum for every genome.** It is chosen once per run under `[crossover]`,
  `two_point` when omitted, and `Crossover::recombine` hands each pair to `Genome::crossover`, which
  is what two-point means for every representation. `Config::validate_crossover` pairs the operator
  with the selected genome, so an operator a representation cannot honour is refused at load; with
  one operator there is nothing to refuse. `crossover_rate` is engine-level as well.

  **What sharing costs.** A second operator needs a second method on the `Genome` trait and an
  implementation in every representation, and `Genome` is documented public API, so each new
  crossover operator is a breaking change for third-party implementors and obliges every
  representation to implement an operator that may be meaningless for it.
- **One mutation enum *per genome*.** Their mutations share no shape at all: edge-edit rerolls a
  gene, SDA redraws `init_char` or a transition. A shared `MutationConfig` would therefore carry
  variants that are dead for one genome from its first release, and a config would accept them.

**Adding a mutation operator follows `Selection`, once per genome**: one new variant plus one match
arm, mapping onto a `config.toml` field. Adding a crossover operator also needs the `Genome` method
above.

**Mutation is two independent rolls, both owned by the engine, never by the genome:**

1. `mutation_rate` — whether this child mutates at all.
2. `max_mutations` — if it does, how many mutations it takes, drawn uniformly from
   `1..=max_mutations`.

**`Genome::mutate` applies exactly one mutation per call.** This is a trait-level contract, not a
per-representation choice: a genome that rolls its own count internally makes `max_mutations`
mean nothing for that representation, and nothing would report it.

What "one mutation" *is* belongs to the representation:

- **edge-edit**: reroll one whole gene, its operation drawn from the operation mix (§3.1's operation
  weights) and every other field redrawn with it.
- **SDA**: redraw either `init_char`, one transition target, or one response. Both choices are
  user-configurable (§7): `init_char_mutation_rate` (default `0.04`, matching previous work) picks
  `init_char` versus the rest, and `transition_vs_response_rate` (default `0.5`) then splits the
  remainder between a transition target and a response. Carried on `SdaContext`, not on the genome —
  the same reasoning that keeps `init_state` off the genome (§3.2). An `init_char` redraw draws
  uniformly from the characters other than the current one, so it always changes `init_char`; under
  a binary alphabet (`max_edge_multiplicity = 1`) that is a flip. The one exception is an alphabet of
  a single character, which no config can produce (§3.2): there the redraw changes nothing.

Both rates are config fields because an internal probability shaping a run defaults to
user-editable, and a private constant needs justifying rather than the reverse.

Both rolls happen in one shared helper, so the two evolution strategies cannot drift apart on
mutation semantics the way they did on selection sampling (§6.1).

---

## 5. Fitness

```rust
pub trait Fitness: Send + Sync {
    fn evaluate(&self, graph: &Graph) -> f64;
    fn direction(&self) -> Direction { Direction::Minimize }
    fn evaluate_batch(&self, graphs: &[Graph]) -> Vec<f64> { /* par_iter over evaluate */ }
    fn evaluate_each(&self, graphs: &[Graph]) -> Vec<f64> { self.evaluate_batch(graphs) }
    fn set_patient_zero(&self, _node: usize) {}
}
```

`evaluate` returns a score **in the objective's own units and sign**. `direction` declares
whether bigger or smaller is better. The engine minimizes internally, converting once, so logs
and the value handed back to Python stay in the user's units.

Declaring a direction rather than making each objective negate itself is deliberate: if
`evaluate` returned an already-negated value *and* the trait declared `Maximize`, the two could
silently disagree, and a run optimizing backwards is indistinguishable from one that simply is
not converging.

**Direction belongs to the objective, never to config.** One fitness function is always maximized
or always minimized — it is a property of what the function computes, not of the run. The native
objectives fix their own (§5.2). A user-supplied Python objective declares its direction **when
the callable is registered**, because nothing can infer it from the function.

**`NaN` is forbidden and enforced, not merely documented.** Every value entering the engine
passes through one gate, which panics on `NaN`. The reason is sharper than it looks: under
minimization `NaN` sorts beyond `+inf` and reads as worst, which is safe — but under `Maximize`
the value is negated, and `-NaN` sorts *below* `-inf`, making it the **best** individual in every
tournament it enters. One `NaN` from a maximizing objective fills the population with whatever
genome produced it and leaves a run that looks converged.

**`±inf` is allowed.** `+inf` under `Minimize` is the sanctioned way to say "this individual is
invalid, never select it". Removing it would push users toward a magic large number, which is
worse because it stays silently comparable.

**`set_patient_zero` moves every later epidemic to one node**, in the engine's numbering. The three
SIR objectives (§5.2) honour it; every other objective ignores it, which is the default. It takes
`&self` because the objective reaches the evolver read-only: GET sets a run's starting patient zero,
when it has one, through it once the objective is built, and a sweep (§5.2) sets each candidate
node, then the one it keeps.

### 5.1 Where the conversion happens — one gate, named `express_and_score`

```
common::express_and_score(batch, context, fitness, randomness) -> (Vec<Graph>, Vec<Option<f64>>)
```

Expresses every genome in parallel, scores the batch, and **applies the direction conversion
exactly once**. The fitnesses it returns are always lower-is-better, whatever the objective. Index
`i` of both vectors is `population[i]`. `randomness` is the evolver's choice between one seed for the
batch and one per network (§5.2), and picks `evaluate_batch` or `evaluate_each`. A dead individual
(§5.5) has no score.

This is the engine's single point of conversion, and the reason is that it is the only place the
whole population is scored — so it is the only place "exactly once" can be *guaranteed* rather
than remembered. The alternative, a direction-aware comparator, needs the direction at every
comparison site: tournament ordering, the generational argmin, the steady-state best. A missed
one fails **silently**, and a run optimizing backwards is indistinguishable from one that simply
is not converging.

It is also the `NaN` gate above. Orientation and rejection share one door by design.

**Invariant: the engine never calls `Fitness::evaluate`, `evaluate_batch` or `evaluate_each`
directly.** `express_and_score` is the sole path from a batch of genomes to a set of fitnesses —
generational scoring, steady-state child scoring, everything. The three trait methods exist to be
*implemented* by an objective and to be *called by* `express_and_score`, never by the engine.

This is what makes the guarantees above structural rather than habitual. A direct call would
bypass orientation (producing raw values that compare backwards under `Maximize`) and bypass the
`NaN` rejection, and neither failure announces itself. Any new evolution strategy scores its
population through this function or it is wrong.

The name says both phases out loud, and the split between them is load-bearing: expression is
parallel and GIL-free, scoring is the single batched crossing into Python. It also removes a
collision — `Fitness::evaluate` scores one graph in the user's units, and this scores a
population in the engine's, which are different enough jobs to deserve different names.

**Fixing the double flip: convert out once, at the edge of the system — not inside the engine.**

The wart was that `generation_stats` and the run outcome each converted *back* immediately, so a
number flipped twice on a short trip and every internal type had to know the direction. The rule
instead:

- Everything inside the engine — the fitness arrays, `GenerationStats`, `EvolutionOutcome` — is
  in **engine orientation**, lower-is-better. Nothing in the middle converts.
- The **Python boundary** converts once on the way out: the returned best fitness, the CSV log,
  the results file. It holds the direction because `EvolutionOutcome` carries it.

Three things fall out, and the third is the real prize:

1. Exactly **two conversions per run**, at the two edges, instead of one per stats row.
2. `generation_stats` loses its `direction` parameter entirely.
3. **The `std_dev` special case disappears.** Standard deviation is invariant under negation, so a
   converting `generation_stats` had to deliberately *not* convert it — an asymmetry that looked
   like a missed case and had to be defended by a test. When nothing converts internally, there is
   nothing to except.

Cost, stated plainly: a Rust embedder reading `EvolutionOutcome` directly gets engine-oriented
numbers. That is what the direction on the outcome is for, and the field names should say so.

#### Your units and the engine's, end to end

There are two number systems, and every value belongs to exactly one of them.

- **Your units** — whatever your objective naturally returns. `epi_spread` counts infected nodes,
  so bigger is better. `epi_prof_match` is an RMSE, so smaller is better. Nothing is normalized,
  scaled, or sign-flipped for you.
- **Engine orientation** — one rule, no exceptions: **lower is better**. Selection, elitism and
  replacement all assume it, which is what lets them work without ever asking what the objective
  was.

The conversion between them is a negation, and negation is its own inverse — so one function maps
both ways, and the entire design is about calling it in exactly two places.

```
  ┌───────────────────────────────────────────────────────────────────────┐
  │  YOUR UNITS                                                           │
  │  epi_spread → 1470 nodes infected          direction = Maximize       │
  └───────────────────────────────────────────────────────────────────────┘
                                   │
                       Fitness::evaluate  →  1470.0
                                   │
  ══════════════ common::express_and_score ══════════════════════════════
     express the batch in parallel  ·  score the batch
     reject NaN  ·  ORIENT — the one and only flip inward
                                   │
                          1470.0  ──→  −1470.0
                                   ▼
  ┌───────────────────────────────────────────────────────────────────────┐
  │  ENGINE ORIENTATION — lower is better. Nothing here converts.         │
  │                                                                       │
  │    tournament ranking   ·   elitism   ·   replace-worst   ·   argmin  │
  │    GenerationStats      ·   EvolutionOutcome                          │
  │                                                                       │
  │    None of these know, ask, or store which way the objective ran.     │
  └───────────────────────────────────────────────────────────────────────┘
                                   │
                         −1470.0  ──→  1470.0
                                   │
  ══════════════════════ Python boundary ═══════════════════════════════
     ORIENT BACK — the one and only flip outward
                                   │
                                   ▼
  ┌───────────────────────────────────────────────────────────────────────┐
  │  YOUR UNITS AGAIN — 1470, exactly what your function returned.        │
  │  std_dev crosses unchanged: deviation is identical in either sign.    │
  └───────────────────────────────────────────────────────────────────────┘
```

Read the diagram as a claim about *where the flips are*, not how many arithmetic operations
happen. Two flips per run, at the two edges. Everything between them is a plain `f64` comparison
with no direction in sight — which is precisely why a missed conversion is impossible rather than
merely unlikely.

### 5.2 One simulator, three objectives

The expensive part is the epidemic; all three objectives want the same one. So a single
simulation returns everything, and each objective is a thin reading of it.

```
sir_sim(graph, params, rng) -> Epidemic { length, spread, profile }
```

**The model:** SIR with a **one-timestep infectious period**. A node infected during a step
spends the *following* step infectious — transmitting to each still-susceptible neighbour with
probability `infection_rate` per edge — then becomes recovered and never infects again. A single
`patient_zero` seeds the outbreak, which runs until no infected nodes remain.

`profile[t]` is the count of **newly infected** nodes at timestep `t`, with `profile[0] = 1` for
patient zero and a **terminating zero** as its last element. `length` counts every timestep the
epidemic occupied, including the final one in which the last infectious node recovers without
transmitting. So an outbreak that infects nobody beyond patient zero has `length = 1`,
`spread = 1`, and `profile = [1, 0]`; a 6-node path burning through at `infection_rate = 1.0` has
`length = 6`, `spread = 6`, and `profile = [1, 1, 1, 1, 1, 1, 0]`.

**Short epidemics are re-rolled.** An outbreak that burns out in fewer than
`min_epidemic_length` timesteps is discarded and re-simulated, up to `max_epidemic_retries` times
after the first attempt, so one epidemic takes at most `max_epidemic_retries + 1` simulations;
whatever the final attempt produces is kept regardless. Both are config fields, defaulting to
`max_epidemic_retries = 4` and `min_epidemic_length = 3`.

```
attempts = 0
repeat
    run = sir_sim(graph, params, rng);  attempts += 1
until run.length >= min_epidemic_length or attempts > max_epidemic_retries
```

**Why it exists:** a fizzled outbreak carries no information about the graph. It reports that the
dice went badly, not that the network is poor, and without the re-roll a large share of evaluations
return near-nothing and selection chases the dice instead of structure.

**Be clear about what it is: a biased resample, not variance reduction.** It shifts expected
fitness upward, by an amount that depends on how often a given graph fizzles — so it is *not*
interchangeable with raising `num_epidemics`, and the two do different jobs. This is accepted
deliberately, and is why both values are exposed rather than hardcoded.

**Disabling it** is `min_epidemic_length = 1`: every epidemic has `length >= 1` under the
convention above, so nothing is ever re-rolled. `max_epidemic_retries = 0` gives one attempt and is
equivalent. `min_epidemic_length` must be at least 1; `max_epidemic_retries` may be 0 (§7).

**Seed epidemics by position, using the same scheme as replicate seeding (§8.1).** The seed a
network is scored under (see the dice below) seeds a generator whose output stream *is* the epidemic
seed list, and epidemic `i` attempt `a` takes draw
`i × (max_epidemic_retries + 1) + a`. Not a second mechanism: the identical one, applied to a
different index, and it inherits §8.1's reasoning wholesale, including why the index must not be
folded in with `xor`.

**This is what keeps the re-roll compatible with common random numbers**, which a generational run
scores under, and drawing the epidemics sequentially from one stream instead would not. Whether a graph re-rolls depends on its own
outcome, so a graph that retries consumes extra draws — and under sequential drawing every
subsequent epidemic in that evaluation is then offset from the graphs that did not retry, for the
rest of the batch. Position-indexed seeds resynchronise at the next epidemic index, exactly as
asking for 50 replicates leaves the first 30 unchanged.

The property this preserves is worth stating precisely, because "the re-roll breaks CRN" is the
easy misreading. **Every graph in a generation draws from an identical pool of dice**:
`h(batch, i, 0) … h(batch, i, max_epidemic_retries)` are the same for all of them, and none is
graph-specific. What differs between graphs is only *which* of those common draws each one stops
on, and that is what a retry **is**. The randomness is common; the stopping rule is
outcome-dependent, deliberately.

Position-indexing is also what makes scoring order-independent, so a population evaluated across
rayon workers reproduces exactly regardless of which worker reaches which graph first.

**The `num_epidemics` simulations for one evaluation run sequentially**, never concurrently.
Parallelism comes from the two levels above — replicates and the population (§8.1) — which
together already provide far more independent work than any core count, and a third nesting level
would add scheduling overhead for nothing. Keeping the epidemics serial also makes each
population-level task substantially larger, which improves the amortization of the two levels that
do run in parallel.

| Objective | Reads | Direction |
|---|---|---|
| `epi_spread` | total ever-infected | **Maximize** |
| `epi_length` | timesteps to burn out | **Maximize** |
| `epi_prof_match` | **RMSE** between `profile` and the target | **Minimize** |

Each direction is fixed by the objective and is never configurable — see §5.

**`epi_prof_match` RMSE when the lengths differ.**
The target and the run will usually be different lengths, and the rule is fixed by the **target**:

- iterate `0 .. target.len()`, never the run's length;
- where the run is shorter, treat its value as `0` — the epidemic had ended, so nobody was newly
  infected that day;
- where the run is **longer, the surplus is ignored**;
- divide by `target.len()` always, then take the square root.

So a run that burns out early is penalised by the whole remaining target, and a run that outlasts
the target is not penalised for the overshoot at all. That asymmetry is deliberate, and it is worth
knowing when reading a score: this objective rewards *matching or exceeding* the target's tail, not
matching it exactly. **Why:** an epidemic that dies out too soon is the failure profile matching
exists to catch, while a tail past the target is not part of the profile being matched.

**The target starts at patient zero.** A run's `profile[0]` is the patient zero step, so a target
must carry that step too: a profile file holding only the steps after patient zero needs a leading
`1` before it is used, and is scaled to the network being built. Nothing is prepended or rescaled
for the user (§7).

**`num_epidemics`** — how many independent epidemics one evaluation averages over, set by the
user. It is not a tuning nicety: a single SIR draw is very noisy, and selection will happily chase
that noise instead of graph structure. It also dominates run time, since everything else in an
evaluation is cheap by comparison.

#### Dice: shared across a generation, a network's own in steady-state

**No network keeps getting the same epidemic**, under either strategy. Otherwise the run optimizes
against one frozen sample of the disease rather than the disease. Which networks share their
epidemics depends on the evolver:

- **Generational: one seed per scored generation.** Every population member faces the *same*
  epidemic draws. That is common random numbers: the whole population is rescored together and
  compared only with itself, so fitness differences reflect the graph rather than the dice.
- **Steady-state: every network its own seed, at every scoring.** That covers the starting
  population, every member under every candidate node of a patient zero sweep, the rescore under the
  chosen node, and each of the two children of a mating event.

**Why steady-state does not share.** Its scores are compared across events, so a child mostly meets
scores drawn under other dice and sharing one event's seed buys little. In a sweep sharing does
harm: a population holds many near-copies of one network, and under one seed they repeat one draw
instead of averaging several, so the chosen node follows the luck of that draw. Measured at 5
epidemics per score, own seeds while the candidate nodes are compared improved the average run's
network by 2.9% to 11.2% on six of seven problems, the smallest of these gains within noise on a
rank test, with no clear effect on the seventh. Own seeds for the rescore, the children and the
starting population are argued, not measured.

The trait forces the mechanism. `evaluate` takes `&self` and `Fitness: Sync`, so an objective
cannot carry a mutable RNG across a parallel population. So:

> The objective holds a **run seed** plus an **atomic counter**, and derives the seed a network is
> scored under from `(run_seed, counter)`. `evaluate_batch` takes one step of the counter and simulates every graph
> in the batch from that one seed; `evaluate_each` takes one step per graph, all in a single
> increment, and graph `i` always gets the `i`-th of them. Either way the next call gets fresh
> seeds, and no seed depends on which worker reaches which graph first.

**The evolver chooses, by naming one of the two where it scores** (§5.1). `evaluate_each` defaults to
`evaluate_batch`, which is exact for an objective that draws no randomness and keeps a Python
objective at one call per batch; an objective with randomness of its own overrides both. The choice
is not a config key.

**The counter is per-run state, not shared.** Each run owns its own objective instance and
therefore its own counter. A counter shared across concurrently executing runs (§8.1) would let
thread scheduling decide which run sees which epidemic seed, and reproducibility would evaporate
in a way that only shows up under load.

**There is one seed for the whole run**, supplied to the Python `run` call, and everything derives
from it: the starting population, the evolution loop, and the epidemics. `[fitness]` carries no
seed of its own — a separately configured fitness seed would mean replicate runs at different
evolution seeds still faced *identical* epidemic draws, which is exactly the thing replicates
exist to vary.

Deriving the seed from the graph's contents instead would be wrong under either strategy: it would
freeze each network's epidemic forever.

**Known limitation, accepted: steady-state carries stale fitnesses.** Steady-state scores only the
two new children per mating event. The fitness values sitting in the population were computed under
different dice than the children being compared against them, and an individual that drew lucky dice keeps its inflated score until a patient zero
sweep, if the run has any left, rescores it. Generational is immune: it rescores everyone each
generation under one seed.

This is inherent to combining incremental scoring with a stochastic objective: the alternatives
(rescoring the population periodically, or freezing the seed across a generation-equivalent) each
trade it for a different distortion rather than removing it. **Prefer
generational when the objective is stochastic and the comparison needs to be fair.**

**One key, `[fitness] patient_zero`, says where epidemics start, in one of four forms.** A node
index such as `4` pins it, `"random"` draws a fresh node per epidemic, `"from_file"` takes the
`# patient_zero` line of the base graph or saved SDA the run starts from (§6.4), and
`{ sweeps = N }` chooses it over the population (below). Omitted, it draws a fresh node per
epidemic, except beside an input file that carries a node, where it is refused, naming the choices,
rather than resolved either way. A file's node is used only under `"from_file"`, which is refused
when there is no file or the file carries no node; a pin that differs from the file's node is
honoured, with a load warning.

A pin is read in the numbering of the base graph or saved SDA the run starts from when there is
one, and 0-based otherwise, so a node copied from a result file's `# patient_zero` line names the
same node. It must be a real node, so its range is checked where that file is loaded, or against
`network_size` when the run has none (§7).

**Patient zero can be optimised over the population.** A sweep tries every node as patient zero:
the whole population is scored under each node, the node with the best total is kept, and the
population is rescored under it. From then on the run has one patient zero, used for every epidemic
until the next sweep. `{ sweeps = N }` sets how many sweeps a run makes, at least one, evenly spaced
from the start: `2` is the start and the halfway point, `1` is the start only. Sweeps are
steady-state only, and a generational config that asks for them is refused (§7). The evolver runs
the sweep (§6.3), and the node it chose is run state, not configuration.

**Every member faces its own epidemics under every candidate node**, like any other steady-state
scoring, so a candidate's total adds up independent draws. A seed shared across the whole sweep would
not replay the same outbreak from a different starting node, so it would buy little.

**Guidance:** keep hot objectives native in Rust. The Python adapter (§8) is for prototyping,
where developer speed matters more than run time.

### 5.3 Four ways in, and a user objective never enters the config

All four are supported and none is a fallback for another.

| | Route | For |
|---|---|---|
| **Python, objects** | fill typed config objects, register a callable with `set_fitness_function(callable, direction)` if needed (§8) | most users, and any prototype. No Rust, no compilation |
| **Python, hand-written TOML** | not a separate parser — Python objects *serialize to* TOML, and that TOML is what Rust parses (§8) | the same door as above, without the builder |
| **Rust, as a library** | depend on the crate, `impl Fitness` for your own type, and drive an evolver directly | a hot native objective, or a frozen fork, without going through a config file at all |
| **Rust, driven by a config file** | `get-run config.toml` — no Python interpreter, no `.so` build | reproducing a run with only a pinned crate version and a TOML file; a config-driven route for someone who cannot or will not install Python |

**Who the Rust route is for: the embedder *and* the researcher, both correctly.** An embedder —
someone shipping GET inside their own package — cannot fork; every upstream fix would then have to
be carried by hand forever, and §5.3's library shape (`impl Fitness`, drive an evolver directly)
serves them exactly. A researcher writing one objective for one paper is different: forking GET is
not a failure mode for them, it is *better* than depending on it as a library — a frozen fork is a
reproducible artifact, the exact code behind a paper's published numbers, where depending on GET as
a library makes results depend on whichever version happened to be installed. Both users are
designed for.

**Distribution: both registries, and a release is not complete until both are published.** GET is
distributed as a PyPI wheel (§8) and as a crates.io crate named `graph-evolution-tool`. `get` is
unavailable on both registries (taken on crates.io since 2024-03-14, blocked outright on PyPI), so
both share one name; the crate keeps `[lib] name = "get"` so `use get::` is unaffected and so
`import get` does not break.

The requirement to publish both binds releases numbered 1.0 and above. Publishing is automated on
the version tag rather than performed by hand, so neither registry can be forgotten.

**How a route-4 user obtains `get-run`: from source, and it is not in the wheel.** Route 4 is
reached by cloning or forking the repository and building the binary — `cargo build --features cli`
— which is the same act as the route it serves: the researcher who wants a pinned, frozen copy of
the code behind a paper's numbers, with the freedom to change the library for their own work. A
`pip install` that dropped a `get-run` binary into a virtualenv would serve the opposite user, the
one who never wanted the source in the first place, and would oblige the wheel to carry a
per-platform executable it otherwise has no reason to build.

Two obligations follow:

- **CI builds `get-run` on every change**, because nothing else does. It is gated behind the `cli`
  feature, so an ordinary `cargo build`, `cargo test` and the wheel job all skip it — which is how
  it can go stale unnoticed while the Python path changes around it. A route is not supported if
  the build that proves it works is one nobody runs.
- **Source-only is not second-class.** Route 4 carries the same *configuration* compatibility as the
  other three: a config file that route 1 or 2 accepts is a config file `get-run` accepts, because
  all of them converge on the same parser and the same `dispatch` match before anything is
  constructed. **The binary's own surface is not covered by that promise** — argument order, the
  names of the three files it writes, and that it writes them into the working directory may all
  change. The promise is scoped this way because the parser is the only thing the four routes
  actually share; a route-4 user pins a commit of the source, which is the point of the route.

**Route 4 needs its own construction path, because it cannot reuse route 3's.** `mod dispatch` is
private, so an external crate can turn neither a TOML nor anything else into a run — route 4 is
therefore built *inside* the crate (`GraphEvolver::run_from_toml`, and the `get-run` binary that
calls it), reusing the same `dispatch` match route 1/2 already go through. It is not a subset of
route 3: assembling a run from a config file needs the dispatch layer, which route 3 explicitly
does not have access to.

**The Rust-library route needs no dispatch arm, because it does not go through dispatch.**
`Evolver::run` is generic over the objective — `fn run<F: Fitness>(&mut self, fitness: &F, seed: u64)`
— so a caller who already holds a concrete `F` instantiates the evolver with it and never touches the
`match` in §8. That `match` exists to turn *a config document* into concrete types; a route-3 user is
a library consumer rather than a config consumer, and the two front doors are independent.

**Therefore a user-supplied objective never gets a `FitnessConfig` variant, and this is
deliberate.** The alternative — a string-keyed registry that config could name — would move
validation out of serde, which is the exact failure §7's "serde *is* the validation" exists to
prevent. Keeping user objectives out of the config schema means nothing user-supplied is ever
deserialized, so there is nothing new to validate. This is why route 4 cannot reach a user-supplied
objective at all — only the objectives §5.2/§5.4 already name and whatever route 1's Python callable
supplies.

**What this obliges the dispatch layer to preserve.** Dispatch must not become the *only* way to
construct a run. These stay public and usable from outside the crate, and narrowing any of them
would kill the Rust-library route silently, with no compile error inside `get`:

- the `Fitness` trait, and `Direction`
- the `Genome` implementations and their `Context` types
- `SharedEvolutionContext`, each strategy's `TypeContext`, and `Evolver::new`
- `Evolver::run`, `EvolutionOutcome` and `TooManyDead`

**Not in scope here:** the ergonomics of assembling a population and contexts by hand. That is a
real cost of the Rust-library route and may deserve a builder later; it is not a reason to route
user objectives through the config enum instead.

### 5.4 A second native objective: structural distance to a reference set

Every objective in §5.2 reads one SIR
simulation, so §5's architecture and §5.2's epidemiology have never been distinguishable on a first
read. This objective shares none of the epidemic vocabulary: no `evaluate_batch` or `evaluate_each`
override, no seed counter, no common-random-numbers concern, no stale-fitness caveat: it is
deterministic, so a second call on the same graph gives the same score.

**What it computes.** Three structural statistics of a graph — degree histogram, clustering-
coefficient histogram, Laplacian spectrum — each compared by an RBF kernel against the same
statistics computed from a **reference set** of graphs, weighted and summed. **Minimize.**
Scoring one graph against a distribution this way is an exact positive affine transform of the full
two-sample MMD² (`MMD² = 2D + (C_Y − 1)`, where `C_Y` is constant across the graphs being scored) —
rank-based selection is therefore invariant to the missing terms, and this is not an incomplete MMD,
it is the part of it that varies.

**Refuses a multigraph rather than coercing one.** These statistics are defined on simple graphs;
the two plausible repairs (collapsing parallel edges, or reading only presence/absence) each
silently compute a different quantity than the reference statistics were computed under. This
objective is the first place in the sheet where an objective constrains the graph configuration
rather than accepting whatever `Graph` produces.

**The reference set arrives as a folder of edge files, named by the config's `reference_folder`.**
The config names the objective and the folder; the graphs stay on disk until the objective is
built. A reference set is hundreds of graphs and tens of thousands of numbers, so it is not inline
TOML: `target_profile` (§7) is already close to the readable limit at ten numbers, four orders of
magnitude short of this. `Config::validate` checks only that the name is not blank; an unreadable
folder, an empty one or a file that does not parse is reported when the run starts, which makes
`reference_folder` the one named exception to §7's check-at-load rule. Nothing user-supplied is
deserialized, so §7's "serde *is* the validation" still holds.

**Reference graphs, and any base graph supplied for edge-edit seeding, may use a caller's own node
indexing.** Each graph's lowest node index, declared by its edge file or passed to the in-memory
setter as `min_node_index`, shifts every supplied index to 0 once on the way in; only the
run's *evolved* output graph is shifted back on the way out (§6, §8) — the reference set is
input-only and is never remapped, the same "once in, once out" shape `Direction`'s erase/orient step
already uses.

**An edge file declares its own lowest node index**, and the file loaders take no parameter for it,
so a folder may hold graphs numbered differently. A file with no declaration is an error rather than
a default.

**The in-memory setter takes it as a parameter**,
`set_base_graph(num_nodes, edges, min_node_index=0)`, since an in-memory list has no file to carry
the declaration. **The evolved output is written in the base graph's numbering**, from the file's
declaration or the setter's argument; reference files may each be numbered differently and never
affect it, and a run with no base graph writes 0-indexed. Without the parameter the setter would be
the single path still requiring a caller to renumber data by hand, which is the burden this
parameter exists to remove.

### 5.5 The necrotic filter, SDA only

An SDA can express a network that is nearly empty or nearly complete, and evolving toward one is
wasted search. Four bounds, each **per node**, mark such a network as dead: a minimum and a maximum
number of edges, and a minimum and a maximum total weight. Each bound is multiplied by
`network_size` and compared with the expressed graph's edge count or its total weight.

- **A dead individual scores 10% worse than the worst living individual**, taken in engine
  orientation, where lower is better. The dead score follows the worst living score as the
  population changes, so it is always 10% worse.
- **Every random member of the starting population is redrawn until it is alive.** After 10,000 dead
  draws in a row the run stops with an error naming the bounds. A saved SDA
  (§6) cannot be redrawn, so a dead one is refused when the config is loaded.
- **A mating event is never repeated because its children are dead.** They take the dead score and
  the run moves on. A dead child counts as one evaluation (§6), though the objective never sees it.
- **A run stops with an error when more than 80% of its population is dead.** The error names the
  mating event or generation, the number dead and the limit. Exactly 80% does not stop it. Both
  evolvers check after every scoring that can change who is alive, and nothing of the stopped run is
  reported as a result. `max_dead_fraction` sets the share and defaults to `0.8`.
- **At `max_dead_fraction = 1.0` nothing stops a run.** If every individual is then dead, the dead
  keep their last score, and the statistics of a log row taken then cover them.
- **Off unless the bounds are set**, and a config that sets them for any other genome is rejected
  (§7).

It acts at the scoring gate (§5.1) and is not `struct_match`'s density penalty (§5.4), which pulls
the edge count toward a reference mean inside one objective.

---

## 6. Evolvers

```rust
pub trait Evolver<G: Genome> {
    type TypeContext;
    fn new(shared: SharedEvolutionContext<G>, type_context: Self::TypeContext, population: Vec<G>) -> Self;
    fn run<F: Fitness>(&mut self, fitness: &F, seed: u64) -> Result<EvolutionOutcome<G>, TooManyDead>;
}
```

The one error is §5.5's: too much of the population is dead.

**The evolver does not build genomes.** Constructors differ per representation and some are
fallible, so a generic evolver cannot mint a `G`. The dispatch layer builds the starting
population, where genome-specific knowledge already lives, and hands it in. This keeps `run`'s
signature clean, surfaces bad dimensions at startup rather than mid-run, and makes evolvers
directly testable from a hand-built population.

**The starting population.** Generation 0 is `population_size` genomes drawn at random, for both
representations, **except** that when edge-edit has a base graph set (§8's `set_base_graph`), one
slot is filled with a genome of only `NULL_GENE`s instead: every gene `Null`, so it expresses to exactly the
supplied base graph. A config switch, `seed_base_graph`, on by default, turns this off, and every
slot is then a random edit script. Without the `NULL_GENE` genome, a seeded run's generation 0 contains
nothing near the graph the user supplied, and a run can return something worse than its own input if
nothing beats
it by chance. The guarantee this buys is a **soft floor under a stochastic objective** (§6.2 rescores
elites every generation, so a bad draw can still evict that individual), and a genuine
monotone guarantee only under a deterministic objective, such as §5.4's.

**A saved SDA is the second exception.** When the SDA genome's `seeded_sda` names a saved SDA, it
takes one slot of generation 0 and every other slot is a fresh random SDA. Left out, or set to `""`,
every slot is random. There is no separate switch, because a saved SDA has no job besides seeding.
The value names a result file an SDA run wrote, read from the config file's own directory unless it
is absolute, and the file is read and checked when the config file is loaded; a configuration built
in Python has no such key, having no file to resolve it against. It is refused unless it exists, its
`# nodes` equals `network_size`, and its `# genome` block holds an SDA with this run's `num_states`,
an alphabet of `max_edge_multiplicity + 1` characters and no response longer than `max_resp_len`.
That SDA, expressed under this config, must give back the file's own edge rows: the printed genome
does not record `init_state`, so the comparison is what proves the run that wrote it used the same
one. A saved SDA that is dead under this run's necrotic bounds (§5.5) is refused too, since it
cannot be redrawn. The file hands on what a base graph's does (§6.4): its `# evaluations` plus
`# prior_evaluations` become the run's prior evaluations, and its `# patient_zero` is the node the
run starts under when `patient_zero = "from_file"`, with a pinned `patient_zero` read in the file's
numbering. The run's results are still written 0-indexed.

**Every value has one source of truth.** `SharedEvolutionContext` carries only the genome
context, the rates, `max_mutations`, the scope, the selection strategy, the crossover operator and
`max_dead_fraction`. Population size is
`population.len()`. Network size and edge cap belong to the genome context. Config still carries
all three, but the dispatch layer is the only place they are read — a second copy on the context
could drift, and nothing would report the disagreement.

`EvolutionOutcome` carries the best genome, **its already-expressed graph**, its fitness, and the
run history.

**Reproducibility:** both strategies seed `ChaCha8Rng` from `run`'s `seed`. Not `StdRng`, whose
algorithm may change between `rand` releases — which would defeat the entire purpose of a seed
argument. The same seed must mean the same thing in both strategies.

**A run can be budgeted in fitness evaluations.** One evaluation is one individual scored at
`express_and_score` (§5.1), so the starting population, every child, and every individual scored
during a patient zero sweep (§5.2) count alike. A run sized by `max_evaluations` treats it as an
exact upper bound: it stops before the generation, mating event or patient zero sweep that would
take the count past it, so it finishes at or under the budget and never over. An evaluation is not a fixed amount of
compute, since a re-rolled epidemic costs more; that is the accepted cost of the unit.

### 6.1 Scope, selection and replacement

A breeding event is **three independent choices**, each its own enum, each one variant plus one
match arm to extend:

| Axis | Question | Variants today |
|---|---|---|
| `Scope` | which individuals may this event touch at all? | `Global` · `RandomSubset { size }` |
| `Selection` | which of them become parents? | `Best` · `Tournament { tournament_size }` |
| `Replacement` | which of them do the children overwrite? | `Worst` · `Random` |

Every combination is legal; there is deliberately no scheme-by-strategy rejection table. The two
shipped strategies are two points in that space:

- **Generational** is `Global + Tournament{k}`, plus `elite_count`. Replacement does not arise —
  the whole population is rebuilt.
- **Steady-state** is `RandomSubset{k} + Best + Worst`. "Tournament selection with tournament-local
  replacement" is what those three decompose into once the draw is a step of its own.

Answering *who breeds* and *who dies* from a single draw would make one parameter size a
tournament, a replacement pool and a distinctness guarantee simultaneously, and would leave a scheme
with no tournament no way to say how large a pool it wanted.

Ordering is by fitness, and **a tie breaks uniformly at random** among the tied members, for
selection and replacement alike; a lower index carries no advantage. One event ranks its scope
once, so `Best` and `Worst` read the same tie-break and a tie never makes one member both a parent
and one of the replaced. A `Tournament` pick keeps whichever of its tied entrants was drawn first.
The tie-break draws on the run's seeded generator, so a seeded run still repeats exactly. Outside an
event, the elites a generation copies forward and the reported best still break a tie by lower
index.

**Each axis owns its own parameters.** `size` belongs to `[scope]`, `tournament_size` to
`[selection]`, and neither reads the other. `elite_count` stays out of `Replacement`: "who survives
untouched" is a different question from "who dies to make room", and generational is the only
strategy that asks the first.

**`RandomSubset` draws distinct individuals; `Tournament` samples with replacement.** The
distinctness is not a stylistic choice — a replacement policy naming "the worst two members" means
nothing over a multiset. Within a scope, sampling with replacement is the textbook default and
stands. The consequence for generational: two picks can be the same individual, so crossover
between a genome and its own clone does nothing but mutate. Steady-state cannot self-mate, because
its scope is drawn distinct.

**The config requires a scope rather than defaulting one per strategy.** An implied scope would
let one selection parameter size two independent things.

**Arity is fixed at 2 parents, 2 children, 2 replaced.** What varies is the scope's floor, and it is
*derived* from the arity — `PARENTS_PER_EVENT + REPLACED_PER_EVENT` — rather than written as a
literal, so the floor tracks the numbers instead of restating them. Generalising the three would
turn a clean scheme rejection into an arity rejection for combinations nobody has asked for; the
obstacles to doing it later are recorded, not forgotten.

### 6.2 Generational

The whole population is replaced each generation. Per generation: score the population, log a
stats row, then advance — copy `elite_count` best individuals forward unchanged, then fill the
remaining slots by selecting parent pairs, recombining by `crossover_rate`, and mutating by §4.

**The reported best is the best of the final population, for both strategies** — not a running
best carried across generations. Generational takes the winner out of the graphs
its last scoring pass already built, so the winner is never re-expressed; steady-state re-expresses
its winner, having no such vector to hand. Both return the identical graph, since expression is
deterministic — the difference is cost, not behaviour. Comparison is by total order rather than
`partial_cmp().unwrap()`.

Two reasons this is the honest number rather than a limitation. Fitness is stochastic between
batches (§8.1), so a running best is substantially a record of which generation drew the luckiest
sample — the same argument that rejects freezing an elite's old score three paragraphs below. And
at `elite_count = 0`, which §7 permits, a non-elitist generational GA genuinely can lose its best
individual: the run really did end without it, and a report claiming otherwise describes a
population that no longer exists. **At `elite_count = 0` the divergence is a property of the
configuration, not of the report.**

**Odd slot count.** Crossover yields two children, but `population_size - elite_count` may be odd.
The last pair contributes **one** child; the other is discarded. Only the final pair is ever
affected.

**Elites are rescored every generation**, like everyone else — they are simply copied forward
unchanged, not exempted from scoring. Under a stochastic objective this means an elite's recorded
fitness moves between generations while its genome does not. That is correct: the new number is a
fresh sample of the same individual, and freezing the old one would let a lucky draw persist
(§5.2).

**Logs the initial population as generation 0**, matching steady-state, so the two strategies'
histories share an axis.

### 6.3 Steady-state

One mate-and-replace event at a time; most of the population persists between events.

**Each event draws a single scope of distinct individuals, selects two parents within it, and
overwrites two of its members with the children.** Scope-local, not global. What this section calls
"a tournament" is the scope `RandomSubset { size }`, and the default configuration,
`RandomSubset{k} + Best + Worst` (§6.1), is tournament-local replacement. Everything below holds
for that default; a different `Selection` or `Replacement` changes only the sentence it names.

- **Self-elitist under `Worst` only.** Under `Replacement::Worst` the scope's best is never among
  the replaced, so the population's best is never discarded and no explicit elitism is needed.
  **`Replacement::Random` can overwrite the scope's best, and under `Scope::Global` that is the
  population's best.** Explicit elitism is what replaces the guarantee for any policy that draws;
  see below.

**Explicit elitism.** Steady-state takes an elitism parameter on its context, the same key
regardless of evolver, and it **shields rather than copies**: the top N of the **population** cannot
be selected for replacement by any policy, ranked over the whole population each event, because
protecting the scope's top N would guarantee nothing under `Scope::RandomSubset`.

- A protected individual **can still be selected as a parent**. Elitism shields from replacement only,
  so the best individual still contributes its genes.
- A policy that draws a protected individual **redraws** rather than skipping the event or falling
  through to a deterministic pick, so the policy is honoured as far as it can be.
- The interaction is **reported once at config load**, not per occurrence: at `elite_count / scope_size`
  a collision happens thousands of times in a long run.
- Under `Replacement::Worst` the whole mechanism is a **no-op**, since worst-first can never pick the
  scope's best.
- It carries a validation rule: `size >= elite_count + 2` for `Scope::RandomSubset` and
  `population >= elite_count + 2` for `Scope::Global`, so a shielded top N still leaves two
  replaceable members in the worst-case draw. Without it the redraw can fail to terminate. §7 states
  the same rule where it lists validation.

`PyRunResult::best_fitness` is the best of the **final population**; with elitism shielding the top
N, the best cannot be discarded, so it is the best the run found.
- **Diversity-preserving.** A globally poor individual survives until it happens to be drawn.
- **Cheap** — `O(k log k)` per event rather than an `O(population)` scan for the global worst,
  which matters at 100,000 events. Choosing `Scope::Global` here is legal and gives that cost back.
- **Replacement is unconditional** — a child takes its slot even if it scores worse than what it
  displaces. The best-never-discarded guarantee comes from the tournament structure, not a
  comparison.

**A scope of at least four is required**, and the population must be at least that large. Two
parents and the two individuals they replace must be distinct: three still preserves the scope's
best but makes the second parent one of the replaced; two breaks self-elitism outright, since both
parents are replaced by their own children. The floor is *derived* from the arity —
`PARENTS_PER_EVENT + REPLACED_PER_EVENT` — not written as a literal. The constraint is
**strategy-specific**: generational has no such floor, and the same `[scope] size` that is rejected
here is accepted there.

Scoring is incremental: only the two new children are evaluated per event, in one call that gives
each its own epidemics (§5.2). Correct and cheap for a native objective; for a Python-backed one it
means one FFI hop per *event* instead of per generation, which makes steady-state a poor fit for
Python fitness.

**Between patient zero sweeps, an individual that is not replaced keeps the fitness it has.**
It is the opposite of what §6.2 argues for. §6.2 rescores elites every generation on the
grounds that the new number is a fresh sample of the same individual and that freezing the old one
lets a lucky draw persist; here a mating event scores nothing but its two new children, so until a
patient zero sweep rescores the population a score can stand for thousands of events. The bias
compounds in the worst available direction, since a lucky score makes an individual both likelier to
be selected and less likely to be replaced. The exception is a dead
individual (§5.5), which was never measured: its score follows the worst living score, and no
objective is called to move it.

The reason is cost, and it is the same reason this strategy draws a scope at all: rescoring per
event is the `O(population)` work that scope-local replacement exists to avoid, and against a
Python-backed objective it is one FFI hop per individual per event.

**Patient zero sweeps (§5.2) happen between events.** The first follows the scoring of the starting
population (under a fresh node per epidemic) and precedes the log's row 0, so every logged row is
scored under a chosen node unless the run ends before its first sweep; a sweep that falls due at a
logged event likewise runs before that row.
The rest are evenly spaced along whatever sizes the run: along the evaluation budget when
`max_evaluations` is set, and along `num_mating_events` otherwise, so two sweeps fall at the start
and at the halfway point either way. A sweep costs `(network_size + 1) × population_size`
evaluations, the population under every node and then under the chosen one, and one that would
take the count past `max_evaluations` is not run: the run ends before it, as it does before a
mating event that would pass it. Every event costs the same, so this is known at load, and a config
whose runs all end at a sweep, either before one or with too little of the budget left for a mating
event after the last, draws a warning naming `patient_zero`. The rescore under the chosen node is
the one place steady-state rescores individuals it did not just breed.

**Logging cadence:** the starting population as iteration 0, then one row every `log_interval`
mating events; omitted, `log_interval` is `population_size`, a "generation equivalent". The interval
counts events whether `num_mating_events` or `max_evaluations` sizes the run. A run whose last event
falls between two rows, whether `max_evaluations` or `num_mating_events` stopped it, logs one
closing row stamped with that event, so the last row always carries the result's evaluation count.
So `history.len() == num_mating_events.div_ceil(log_interval) + 1`.
Logging every event would give a 100,000-row history; the iteration-0 row is what makes a log
self-contained, and without it a run shorter than one interval produced nothing at all.

### 6.4 Run output

Every run that finishes produces two things: a **convergence log** and a **best individual**. A run
stopped for its dead (§5.5) produces neither.

**The log** — one row per logged iteration, which is every generation for generational and every
`log_interval` mating events for steady-state (§6.3):

| Column | |
|---|---|
| `iteration` | generation number, or mating-event number |
| `best_fitness` | best among the living at that iteration |
| `mean_fitness` | mean over the living |
| `std_dev` | **population** deviation over the living (divides by `n`, the number living, since these are all the individuals there are and not a sample; a single individual has deviation zero) |
| `ci_95` | 95% confidence interval half-width on the mean — see the caveat below |
| `num_dead` | individuals in the population that the necrotic filter (§5.5) marks dead at that iteration; 0 in a run without the filter |

The living are the whole population unless the necrotic filter marks some of it dead. A row taken
when nobody is alive covers everyone (§5.5).

**The best individual** — the most fit genome (via `Genome::print`), the network it expressed as
a weighted edge list, and its fitness.

**The evaluation count and the patient zero travel with the output.** A run reports how many
evaluations it spent (§6), in the log and with the result. With the result it also reports
`prior_evaluations`, what the runs before it spent as the base graph or saved SDA it started from
recorded them, and 0 without one or for a file that records no run. The output file carries both
counts, and a later run that starts from it reports their sum as its own `prior_evaluations`, while
its `evaluations` counts only what it spent itself. A run whose patient zero is pinned, taken
from its input file or swept has exactly one when it ends, and that node is written with the best
individual; a run that draws a fresh node per epidemic records none. A swept run's result also lists
every sweep it made, in order: the mating events and the evaluations before it, and the node it
chose, numbered like the best individual's edges. Only the last of those nodes reaches the output
file.

**The output file is the hand-off between stages.** A later run names the file as its base graph
and starts under the file's patient zero when its config says `patient_zero = "from_file"`.
Any other form sets that node aside, and a pin naming a different node is honoured with a load
warning; a config that leaves `patient_zero` out beside a file carrying a node is refused, naming
the choices. What is handed on is the best of the **final population**, not the best the run ever saw.
Chaining runs, and pairing one stage's replicates with the next stage's, is the caller's business.

Everything in the log is in **engine orientation** while inside the engine; the Python boundary
converts `best_fitness` and `mean_fitness` on the way out and leaves `std_dev` and `ci_95` alone,
since a spread is identical under negation.

**`ci_95` is within-population, per iteration.** Half-width `1.96 · s / √n`, where `s` is the
**sample** deviation (divides by `n-1`). It answers "how tightly is this generation clustered
around its mean". Note the deliberate mismatch with the `std_dev` column beside it, which is the
**population** deviation: `std_dev` describes the population as the complete thing it is, while a
confidence interval is inherently a sampling statistic and needs the sampling denominator to mean
anything. Reporting both is fine; computing the interval from the population deviation would not
be. A single individual has `std_dev = 0` and an undefined `ci_95`, which is reported as `0`.

This is the *within-run* band. The **across-run** band — mean best-fitness over `n` replicates with
a spread showing run-to-run variability, which is the usual published convergence plot — is a
different number and is computed when the replicate logs are aggregated, not here. Both are
legitimate; they answer different questions, and the run index on every row (below) is what makes
the second one possible.

**Also worth carrying, and cheap:** the run's seed and run index on every row, so 30 runs can be
concatenated into one file and still be separable; and the generated TOML (§8) written alongside
the results as the provenance record of what produced them.

---

## 7. Configuration and validation

```toml
population_size       = 200
network_size          = 100
max_edge_multiplicity = 1     # 1..=255; 1 = unweighted (default)
crossover_rate        = 0.9
mutation_rate         = 0.2   # roll 1: is this child mutated?
max_mutations         = 1     # roll 2: how many, uniform 1..=max (default 1)

[evolution]                   # generational | steady_state
type            = "generational"
num_generations = 500
elite_count     = 1
# max_evaluations = 100000    a budget in fitness evaluations; a run never exceeds it (§6)
# log_interval = 500          steady_state only; events per log row; omitted, population_size (§6.3)

[scope]                       # global | random_subset
type = "global"
# size = 6                    random_subset only; distinct members per event (§6.1)

[selection]                   # best | tournament
type            = "tournament"
tournament_size = 5

[crossover]                   # two_point; the table may be omitted
type = "two_point"

[genome]                      # edge_edit | sda
type        = "edge_edit"
gene_length = 256
# [genome.operation_weights]  probabilities summing to 1; omitted 0.0; no table, all 1/9
# fill_or_clear_probability = 0.0      edge_edit only; chance an Add or Delete gene fills or clears (§3.1)
# init_char_mutation_rate = 0.04       sda only; picks init_char vs. the rest
# transition_vs_response_rate = 0.5    sda only; splits the remainder
# seed_base_graph = true               edge_edit only; false leaves out the unedited individual (§6)
# zero_probability = 0.9               sda only; biases a new SDA's responses toward 0 (§3.2)
# seeded_sda = "best_sda.txt"          sda only; a saved SDA seeds one slot of generation 0 (§6)
# min_edges_per_node = 1               sda only; the four necrotic bounds (§5.5)
# max_edges_per_node = 4
# min_weight_per_node = 4
# max_weight_per_node = 16
# max_dead_fraction = 0.8              sda only; a run with more of its population dead stops (§5.5)

[fitness]                     # epi_spread | epi_length | epi_prof_match | struct_match | python
type           = "epi_spread"
infection_rate = 0.05
num_epidemics  = 30           # epidemics averaged per evaluation
# patient_zero = 0            a pin, in the base graph's numbering when one is set; or "random",
#                             "from_file" or { sweeps = N }, steady-state only; omitted, random,
#                             but refused beside an input file carrying a node (§5.2)
# min_epidemic_length = 3     re-roll outbreaks shorter than this; 1 disables
# max_epidemic_retries = 4    re-runs of a short outbreak after the first; 0 disables
```

**No seed appears in the config.** One master seed is supplied to the Python `run` call and
everything derives from it — the starting population, evolution, epidemics, and the per-replicate
seed stream (§8.1). Run count is likewise a `run` parameter, not config: both describe *this
invocation*, while the config describes the experiment.

The SDA genome takes `num_states`, `max_resp_len` and `init_state` (default 0) — **not**
`num_chars`, which is derived from the edge cap (§3.2).

**`patient_zero` is one key with four forms** (§5.2): a node index, `"random"`, `"from_file"`, or
the inline table `{ sweeps = N }`. Any other string, a negative number, a table with any key but
`sweeps`, or a count below 1 is refused when the config is parsed, naming the forms.

The three SIR objectives share their parameters; only `epi_prof_match` adds a target. Flatten the
shared block rather than triplicating it, so the TOML stays flat and the Rust stays DRY.

**Validation is a function, not a side effect of parsing.** Today deserialization *is* the
validation: missing fields, wrong types, unknown keys. **One exception:**
`[fitness]`'s variants `#[serde(flatten)]` their shared SIR block, and `deny_unknown_fields` cannot
fire through a flatten, so a misspelled key there is silently ignored rather than rejected. `seed` and
`patient_zero_updates`, neither of them a key, and a misplaced `target_profile` are caught by name; nothing else in that block is. A second construction path from Python
(§8) bypasses serde entirely, so unless validation is an explicit `Config::validate` that **both
front ends call**, the Python path silently accepts configurations the TOML path rejects. That is
the worse direction, because Python is the path users actually take.

Everything belongs there, not scattered through dispatch. **Every constraint that can be checked
without reading a file is checked there, at load**, so a bad value fails when the config is built
rather than when a run starts; `reference_folder`, whose files are read when a run starts, is the
named exception:

- `init_state < num_states`
- `1 <= max_edge_multiplicity <= 255`
- `1 <= [scope] size <= population_size` for `random_subset`, under either strategy: a scope of
  nobody has no parents to draw, and distinct individuals cannot be drawn from fewer
- `[scope] size >= 4` **for steady-state only**, because a steady-state event needs two parents
  and the two individuals they replace to be distinct. `tournament_size` has no floor beyond 1,
  and a tournament may legitimately exceed the population because it samples with replacement.
  Generational has no population floor at all, and that asymmetry is intended: it follows from the
  shape of a steady-state event rather than from an oversight.
  **With elitism (§6.3) the scope rule gains a term:** `size >= elite_count + 2` for
  `Scope::RandomSubset` and `population >= elite_count + 2` for `Scope::Global`, so a shielded top N
  still leaves two replaceable members in the worst-case draw
- `max_mutations >= 1`
- operation weights finite, non-negative, summing to 1 within `1e-9`
- `0.0 <= fill_or_clear_probability <= 1.0`, edge-edit only (§3.1)
- `max_evaluations >= population_size`, since the starting population is scored before any
  breeding; and a config gives exactly one of `max_evaluations` and the strategy's own count (§6)
- `log_interval >= 1`, steady-state only, and refused in a generational config, naming the key and
  the evolver: rows fall every `log_interval` mating events (§6.3)
- `seeded_sda`, SDA only, is not checked here: the file it names is read and checked when the
  config file is loaded (§6)
- a pinned `patient_zero` is a node of the network (§5.2): `< network_size` here for an SDA config
  with no `seeded_sda`; beside a base graph or saved SDA, in that file's numbering, checked when it
  is loaded; and for an edge-edit run given no base graph, `< network_size` when the run starts,
  since a setter can supply one until then
- `patient_zero = "from_file"` is rejected for an SDA config with no `seeded_sda`, which has no file
  to take a node from
- `patient_zero = { sweeps = N }` is rejected for a generational config, naming the key and the
  evolver, since sweeps fall between steady-state mating events (§6.3)
- `0.0 <= crossover_rate <= 1.0`, `0.0 <= mutation_rate <= 1.0`, `0.0 <= infection_rate <= 1.0` —
  they are probabilities
- `num_epidemics >= 1`
- `min_epidemic_length >= 1`, defaulting to 3; `min_epidemic_length = 1` disables the re-roll
  rather than being an error (§5.2). `max_epidemic_retries` defaults to 4 and has no floor: 0 runs
  each epidemic once
- `elite_count < population_size` — equal means no breeding happens and the run is a fixed point
- base graph node count and cap narrowing (§8)
- `0.0 <= init_char_mutation_rate <= 1.0` and `0.0 <= transition_vs_response_rate <= 1.0` — SDA
  only (§4), probabilities like the others above
- `0.0 <= zero_probability <= 1.0` when set, SDA only (§3.2)
- the necrotic bounds are rejected for any genome but SDA (§5.5)
- `0.0 <= max_dead_fraction <= 1.0`, SDA only, and refused when none of the four necrotic bounds is
  set, since it could never act (§5.5)
- a warning, not an error: a steady-state config under `max_evaluations` whose runs all end at a
  patient zero sweep, before one that would pass the budget or with too little of it left for a
  mating event after the last (§6.3)
- base-graph and reference-set file loaders (§5.4, §8): self-loops, out-of-range or malformed
  edges, and a weight above `max_edge_multiplicity` are rejected before anything is built, the same
  eager-and-named-field shape as everything else in this list

**It runs in Rust, before anything is done** — before a population is minted, a graph allocated,
or a generation run. Everything downstream may then assume a valid config.

**It returns an error; it does not panic.** A bad config is a user mistake, not a bug, so it must
surface as a proper Python exception naming the offending field and its constraint — not as a
panic crossing the FFI boundary, which reaches the user as an opaque `PanicException` they cannot
act on. The `assert!`s inside the evolvers are backstops for direct Rust use (tests, embedding);
a config-driven run must never reach one.

Note `max_edge_multiplicity` is not an SDA-only concern despite motivating the alphabet in §3.2 —
a cap of `0` clamps every edge to zero weight and yields a permanently empty graph under *any*
genome, and the resulting run looks like a broken fitness function rather than a bad config.

**Direction is not a config field, and this is settled.** One fitness function is always maximized
or always minimized; it is a property of what the function computes. `epi_spread` and `epi_length`
maximize, `epi_prof_match` minimizes, and a config that could say otherwise would only let it
contradict the objective. A Python objective supplies its direction when the callable is
registered (§8).

---

## 8. Python interface

A pyo3 extension module (`abi3-py38`). The user fills typed configuration objects in Python and
passes them to an evolver. A hand-written TOML file is the other way in.

**How the user obtains it: `pip install`, from PyPI.** Three points, all binding:
- **Wheels are built for the three platforms**, not source-only. Requiring a Rust toolchain to
  install contradicts the promise this section opens with.
- **Built with maturin**, as an `abi3-py38` wheel — the ABI tag this section already names, so one
  wheel per platform serves every supported Python.
- **The demo layer stays in `examples/`.** matplotlib and networkx are documented extras of the
  demo, never dependencies of the wheel.

Distribution is PyPI rather than a GitHub-release URL, so `pip install` is the literal command
rather than an approximation of it. What ships in the wheel is a decided list, not whatever happens
to sit in the tree: the working documents under `.claude/`, this sheet and `documentation/` are all
excluded.

**The Python objects serialize to TOML, and that TOML is what Rust parses.** Python is a *builder*
for the config format, not a second parser of it:

```
Python config objects ──serialize──> TOML ──serde──> Config ──validate──> run
                                              hand-written TOML ─┘
```

The two front ends therefore converge **before** anything is parsed, so there is exactly one
parser and one validator and no way for the Python path to accept something the TOML path rejects.
It also gives run provenance for free: the generated TOML *is* the record of what was run, and can
be written next to the results and re-run verbatim.

Two consequences to design around. Error messages will reference a TOML document the user never
wrote, so field errors need mapping back to the Python attribute that produced them or they are
useless. And anything large or awkward in TOML, such as a base graph, is better delivered through a
setter than serialized into the document (see below). The target profile is not one: it is an
ordinary inline config value, and the reasoning is below.

**The objective is erased before dispatch; the genome is not.** The config's
fitness variant is turned into one `Box<dyn Fitness>` *first*, in a match that touches neither
strategy nor genome, and the dispatch below then instantiates only strategy × genome. A new
objective is one arm in that first match and never touches dispatch at all — where a
three-axis match would have cost one arm per strategy × genome combination.

Three things this requires, each of which fails silently if missed:

- **A forwarding `impl Fitness for Box<dyn Fitness>`**, which must live beside the trait — the
  orphan rule rejects it anywhere else. It exists because `Evolver::run<F>` needs `F: Fitness`, and
  a `Box` holding a `Fitness` is not itself one until said so.
- **Every method forwarded, including the four defaulted ones.** `direction`, `evaluate_batch`,
  `evaluate_each` and `set_patient_zero` have defaults, so omitting any one compiles and is wrong: a
  maximizing objective would silently run backwards, a Python objective would fall back to the
  per-individual rayon fan-out that §8 exists to prevent, an SIR objective would share one seed where
  steady-state asked for one each (§5.2), and it would keep the patient zero it was
  built with, so neither a hand-off file's node nor a sweep (§5.2) would reach it.
- **A factory, not a value.** Replicates need per-run objective instances (§8.1), so the erasing
  match must be re-run once per replicate rather than producing one shared box — a single boxed
  objective handed to `n` concurrent runs is exactly the shared-counter bug §8.1 warns about.

The cost is one virtual call per `evaluate`, which for an SIR objective sits behind
`num_epidemics` complete epidemics and is not measurable. The parallelism story is unaffected:
`dyn Fitness` is `Send + Sync`, and `PyFitness`'s `evaluate_batch` override is still reached
through the box.

**The entry point cannot be generic.** `#[pyclass]` types cannot carry a type parameter, but
`EvolutionOutcome<G>` does. So each dispatch arm must **erase the genome type before it returns**,
keeping only: best fitness, the run history, the best graph's edge list, and the best genome's
`print()` string. That last one is what `Genome::print` exists for — it lets a non-generic entry
point record which individual won without knowing its representation.

**`run` returns a result object, and there is no `best_fitness()` accessor.** The erased outcome
above *is* the return value — best fitness, best edge list, best genome string, and the log rows —
so a separate getter would be a second way to read state the caller already holds. Returning it
also removes a wart: a cached-fitness accessor has to answer *something* before any run has
happened, and the honest answer is infinity, which under a maximizing objective converts back into
a suspiciously excellent score.

State lives in the returned value, not on the evolver. The evolver is then reusable across
replicate runs without stale results from the previous one hanging off it.

### 8.1 Replicate runs

Research use is `n` runs at identical parameters, so run count is a user parameter and `run`
returns a **list** of results, one per replicate. Each replicate makes its own patient zero sweeps
(§6.3), so each result carries its own sweep record and the node it ended under (§6.4).

**Seeding: one master seed, not `n` of them.** The master seed seeds a generator whose output
stream *is* the per-run seed list — run `i` takes draw `i`. One parameter, fully reproducible, and
with one property worth preserving deliberately: **a run's seed must not depend on how many runs
were requested.** Drawing from a stream gives that for free — asking for 50 runs reproduces the
first 30 exactly, so extending an experiment never invalidates the replicates you already have.
Deriving from `master + i` or `hash(master, i)` works equally well; `master ^ i` does not, because
nearby masters collide across run indices.

**Replicates run in parallel only with a native Rust objective.** Replicates are independent, so
concurrency across them is nearly free — but only when the scoring is Rust. With
`fitness = "python"`, `n` concurrent runs means `n` threads contending for one GIL: slower than
sequential *and* contended. So parallel replicates are a **Rust-fitness-only** capability.

**The engine chooses the mode; the user does not.** The fitness type already determines the
correct answer, so exposing it as a setting only creates a way to choose wrong:

| Objective | Replicates |
|---|---|
| native Rust (`epi_spread`, `epi_length`, `epi_prof_match`) | **parallel** |
| `python` | **sequential** |

**The user caps the cores, and that is the only knob.** A `max_cores` parameter on the `run` call —
like the seed and run count, it describes *this invocation*, not the experiment. Unset means all
available; `1` means fully sequential. There is no point exceeding the replicate count, so the
effective figure is `min(max_cores, n)`. Under a Python objective the cap is moot for replicates,
since those are sequential regardless.

**Sequential replicates does not mean a sequential run.** Expression is pure Rust and GIL-free, so
a Python-fitness run still expresses its population across threads — only the single scoring call
per batch is serialized. The cap governs both levels: one thread pool of at most `max_cores`
threads, from which replicate-level and population-level work both draw, so total concurrency stays
bounded no matter how the two nest.

> **Build that pool locally, not globally.** Rayon's global pool can be configured only once per
> process. This crate is a Python extension module imported once per session, so a global
> configuration would make `max_cores` a property of whichever `run` call happened first — and the
> second call with a different cap would fail outright.

**`max_cores` is a memory knob as much as a CPU one, and the three sizes multiply.**
Expression materializes the whole population as `Vec<Graph>` before scoring, and
`Graph` is a **dense** `network_size × network_size` matrix however sparse the graph actually is
(§2). Peak memory is therefore roughly

```
network_size² × 4 bytes × population_size × min(max_cores, n_replicates)
```

because each concurrently-executing replicate holds its own expressed population. The three
parameters interact rather than adding, so raising any one of them scales the whole product:

| `network_size` | one graph | population of 200 | × 8 concurrent replicates |
|---|---|---|---|
| 100 | 40 KB | 8 MB | 64 MB |
| 500 | 1 MB | 200 MB | 1.6 GB |
| 1000 | 4 MB | 800 MB | 6.4 GB |

The failure mode is unintuitive and worth stating plainly: a user who has run a configuration
successfully and then raises `max_cores` to use a bigger machine multiplies peak memory by the same
factor, and can exhaust it on hardware that handled the smaller setting comfortably. **The Python
layer must surface this** — documented on `run`, beside `max_cores` and the run count, not left for
the user to derive from the Rust internals.

**Where the parallelism actually comes from, which is not symmetric across strategies.** Replicates
are embarrassingly parallel — independent, long-running, no synchronization. Population-level work
is not: every generation is a barrier, so a generation costs as long as its slowest individual, and
under a stochastic objective evaluation times vary widely (a fizzled outbreak returns almost
immediately; one that burns through the graph does not). Prefer replicate-level concurrency where
there is a choice.

Steady-state has no choice: it scores only the two new children per mating event (§6.3), so its
population-level parallelism is **two-way regardless of `max_cores`**. A single steady-state run on
a large machine will leave most of it idle, and replicates are the only way to use it. This is the
same conclusion §6.3 reaches from the FFI-cost side.

Two further constraints make parallel replicates correct rather than merely fast:

1. **Per-run state must be per-run.** Each run needs its own objective instance, hence its own
   epidemic counter (§5.2). Sharing one across concurrent runs lets thread scheduling determine
   which run sees which epidemic seed, and reproducibility disappears in exactly the conditions
   that are hardest to debug.
2. **Results are collected in run order**, never completion order, or the same master seed yields
   differently ordered output on different machines.

Runtime configuration beyond scalar settings is selected by config and arrives in one of three
ways: through a setter before `run`, as an inline config value, or as files a config field names:

- **A Python fitness callable, with its direction.** Config says `type = "python"`; the callable
  and its `Direction` are registered together, since nothing can infer whether the user's function
  is meant to be maximized (§5). It must implement the **batched** contract — one call receiving
  the whole population — because the alternative serializes every callback behind the GIL, losing
  all rayon parallelism *and* paying lock contention, on top of Python being far slower for the
  same arithmetic. A naive per-individual objective can be hundreds of times slower wall-clock
  than parallel Rust; batched, only the speed of the Python body remains.

  The surface is modelled on **pymoo's `Problem._evaluate`** — a batch of solutions in, an array
  of objective values out, vectorized in numpy. That idiom is already familiar to the audience,
  and it is the same shape the batching argument above demands, so the ergonomic choice and the
  performance choice agree.

- **The target profile for `epi_prof_match`.** A user-supplied vector of newly-infected counts. It
  is an **ordinary inline config value**, `target_profile`, written into the document like any other
  field: a TOML array for the file front end, a Python list on `FitnessConfig.EpiProfMatch` for the
  Python one. Both front ends therefore hand over the same list of numbers, and no setter is
  involved.

  **Why it is in the config.** Keeping it out of the document would protect readability at the cost
  of the thing the document exists for: a run whose target lived outside the config could not be
  reproduced from the config alone, so `to_toml()`'s provenance record would be incomplete for
  exactly one objective. A verbose `[fitness]` block is a smaller price than a provenance document
  that silently omits the thing being matched against.

  Validated non-empty and finite by `Config::validate` alongside every other check, so a malformed
  target fails before any evolution starts rather than producing an RMSE against nothing. Required
  whenever `type = "epi_prof_match"`, and rejected as a contradiction if supplied for any other
  objective.

  **The profile is the target verbatim.** GET neither prepends patient zero nor rescales the
  profile: a target is compared exactly as the user wrote it, at the size of the network being built.
  Two conventions that would change it silently are deliberately absent, namely prepending the first
  element and multiplying every value to normalize against a fixed node count. A
  silent one-step shift and a silent rescale are two ways to get a wrong number rather than an
  error, and neither is worth carrying for comparability with archived runs whose network size is
  usually not 128 anyway.
- **An edge-edit base graph.** Either data the user brings or the output of a previous run. It
  arrives through a setter, or as a file that `[genome] base_graph` names in a config file; the
  graph itself is never written into the config. Since `run` already returns
  `(u, v, multiplicity)` triples, the two representations **stack with no new data format**: evolve a topology with SDA, then refine it
  with edge-edit. The output file carries the run's patient zero, when it has one, and both
  evaluation counts beside the edges, and the next stage reads them as §6.4 describes.
- **The reference set for §5.4's structural-distance objective**, a folder of edge files named by
  `reference_folder`. Bulk graph data like the base graph, so the config carries the folder's name
  rather than the graphs, and no setter is involved (§5.4).

Two structural rules keep the parallelism real: expression happens in parallel *before* any Python
is called — never call Python from inside a rayon closure — and the long Rust portion releases the
GIL, with the Python adapter re-acquiring it per batch.

**Four checks the base-graph setter owes**, all of which fail quietly if skipped:

1. **The node count argument must match the configured network size.** This catches a caller who
   derives the count from their data and hands over a graph of the wrong size.
2. **Every edge's endpoints must be `< num_nodes`, and no edge may be a self-loop.** This is a
   separate question from check 1 — check 1 asks whether the *argument* agrees with the config,
   this asks whether the *data* agrees with the argument, and only this one prevents edges being
   silently dropped. A caller who reads the node count off their config rather than their data
   passes check 1 while `set_edge` discards every out-of-range edge: on a 200-node graph handed to
   a 100-node run, about three quarters of them. 1-indexed edge-list data is worse still — the top
   node's edges vanish and every survivor lands on the wrong vertex.
3. **Cap narrowing must be rejected**, because `set_edge` clamps and piping a cap-5 result into a
   cap-1 run silently collapses every weight (this is the main stacking trap).
4. **With no base graph supplied the run starts from an empty graph**, which leaves five of the nine
   operations inert until `Add`/`Toggle` build some structure (§3.1); with one supplied, generation 0
   also seeds a genome of `NULL_GENE`s (§6).

Checks 1–3 **reject**, raising an error that names the offending value. They do not clamp and do not
drop. `Graph::set_edge` stays permissive by contrast, and deliberately: every engine caller has
already checked its vertices (§2) and never asks for more than the cap, so a fallible `set_edge`
would hand each of them an error that cannot occur. Permissiveness that is right for engine-generated
indices is wrong for caller-supplied data at the boundary.

**A base graph may arrive from a file as well as from a setter call, and a reference set (§5.4)
arrives only as files.**
One edge per line, `start,end,weight`, comma-delimited, any line ending; a **bulk reference set is
one such file per graph in a folder**, read in a fixed and reported order. An edge file declares its
own lowest node index (§5.4). A caller whose own data is not 0-indexed does not have to renumber it
by hand — every index shifts to 0 once on the way in, and only the run's evolved output graph shifts
back on the way out (§5.4, §6), into the base graph's numbering (§5.4). Validated
eagerly, whole-file, before anything is built — the same shape as checks 1–3 above: a self-loop
(`start == end`) or a malformed row is rejected outright, an out-of-range or over-cap edge is
rejected outright and names the offending line, a repeated edge (canonicalized as
`(min(u,v), max(u,v))`, so order never hides a duplicate) overwrites with a warning, a zero-weight
edge warns, a negative weight is rejected, a missing file is a loud error, and an empty file is a
warning with an empty graph. Weights are whole numbers, and a fractional one is rejected.

**Every caller-supplied edge file carries `# nodes = N`, and there is no inference fallback.**
A line beginning `#` is a comment; only `nodes`, `min_node_index`, `patient_zero`, `evaluations`,
`prior_evaluations` and a `genome` block are read from one, so
every file that already existed stays syntactically valid and line 1 never becomes permanently
special-cased. A file without the header is **rejected** — not inferred from `highest index + 1`,
because two ways to reach a node count means one right and one quietly wrong by exactly the trailing
isolated nodes, chosen by whether the file's author remembered. The header is checked against the
file's own indices and against the cap the caller allows.

The failure it prevents is silent and directional: §5.4's degree, clustering and spectral histograms
each count an isolated node as a real observation and normalize over the node count, so a count short
by one shifts every distribution the run optimizes toward, with nothing printed.

Three consequences, all deliberate:

- **A base-graph header disagreeing with `network_size` is a hard error.** The setter already caught
  the reverse case; the gap the header closes is a file you believe is 200 nodes which is really 180,
  loading happily as 200.
- **A reference graph's size is never an error** and must not become one. Reference graphs are real
  data of varying size, and §5.4 compares normalized distributions precisely so that they can be.
- **GET writes the format it reads.** The run output of §6.4 is a loadable edge file, so a run's
  winner is meant to go straight back in as the next run's base graph. `GraphEvolver` has
  `set_base_graph` and `set_base_graph_from_file`, and the config's `base_graph` key names one for
  the TOML and the CLI. The file declares its own lowest node index, so a written file records it
  and a file without the header is an error.

---

## 9. Open decisions

The open design questions are the open issues labelled `needs-ruling` on GitHub, in
`md12ol/GraphEvolutionTool`. A ruling on one that changes the design is written into this sheet.

Where this sheet and the code disagree,
**this sheet is the intent** — that is the one place the usual "the repo wins" rule is inverted,
because the code may not have caught up yet.

---

## 10. Non-goals

Stated so their absence reads as a decision rather than an oversight.

- **Single objective.** One `f64` per individual. The pymoo-shaped interface (§8) is about the
  batched call signature, not multi-objective optimization — there is no Pareto front, no
  non-dominated sorting, no crowding distance.
- **Fixed-length runs.** A run ends after `num_generations` or `num_mating_events`, or at its
  `max_evaluations` budget (§6). Its one early stop is the error of §5.5. There is no
  convergence detection, no stagnation cutoff, no target-fitness early stop.
- **Fixed-size genomes.** `gene_length` and the SDA dimensions are set once per run. Crossover
  tolerates unequal lengths defensively, but nothing produces them.
- **No random immigrants or restarts.** Adding them would require reintroducing genome-minting
  capability into the engine, which §6 deliberately removes.
- **Fixed node count.** Every graph in a run has `network_size` nodes.
- **One population.** No islands, no migration.

---

## Conventions

Lower is better inside the engine, always — selection, elitism and replacement all assume it.
Fitness values cross back into the objective's own units only at the reporting boundary.
All randomness derives from one user seed. Absolute dates, never relative.
