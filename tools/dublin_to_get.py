#!/usr/bin/env python3
"""Convert the old Dublin contact network into a GET base-graph edge file.

Standard library only. Reads either file the earlier Dublin code kept the
network in, telling them apart by their first two lines:

    raw_network.txt    `u v weight` per line, tab-separated, one undirected
                       edge per line, nodes 0-based. It states no node count,
                       so the Dublin network's 200 is assumed unless --nodes
                       says otherwise.
    dublin_graph.dat   `nodes edges total_weight`, then the number of edges of
                       weight 1 to 5, then row i lists node i's neighbours,
                       each repeated as many times as the edge's weight. A node
                       with no neighbours is a blank row.

Writes `# nodes = N`, `# min_node_index = 0`, then `u,v,weight` per edge with
u < v, sorted. The output is a base graph for an edge-edit run; nothing here
flattens the weights, and it is never a `struct_match` reference.

Anything that would need a guess is refused, and nothing is written.
"""

import argparse
import os
import sys

# The `.dat` second line counts the edges of each weight from 1 to this.
DAT_WEIGHT_COUNTS = 5

# A node with no edges appears on no `raw_network.txt` line, so the count cannot
# come from the data; the Dublin network has this many.
DUBLIN_NODES = 200


class ConversionError(Exception):
    """Input that cannot be converted without guessing at what was meant."""


def whole_number(token, path, line_number, what):
    """`int(token)`, or a refusal naming where it was."""
    try:
        return int(token)
    except ValueError:
        raise ConversionError(
            "{}, line {}: {} {!r} is not a whole number".format(
                path, line_number, what, token
            )
        )


def detect_format(lines, path):
    """`"raw"` or `"dat"`, from the field counts of the first two non-blank lines."""
    counts = []
    for line in lines:
        if line.strip():
            counts.append(len(line.split()))
            if len(counts) == 2:
                break

    if not counts:
        raise ConversionError(
            "{} is empty; there is no network to convert".format(path)
        )
    if counts[0] == 3 and (len(counts) == 1 or counts[1] == 3):
        return "raw"
    if counts[0] == 3 and counts[1] == DAT_WEIGHT_COUNTS:
        return "dat"

    raise ConversionError(
        "{}: the first two lines have {} fields, which is neither format: "
        "raw_network.txt has 3 per line, and dublin_graph.dat has 3 then {}".format(
            path, " and ".join(str(count) for count in counts), DAT_WEIGHT_COUNTS
        )
    )


def add_edge(edges, u, v, weight, where):
    """Store `(min, max) -> weight`, refusing a pair already given."""
    pair = (min(u, v), max(u, v))
    if pair in edges:
        raise ConversionError(
            "{}: edge {}-{} was already given with weight {}; a repeat is refused "
            "rather than read as either a correction or extra weight".format(
                where, pair[0], pair[1], edges[pair]
            )
        )
    edges[pair] = weight


def read_raw(lines, path, nodes):
    """Edges and node count from `raw_network.txt`; `nodes` None means `DUBLIN_NODES`."""
    edges = {}
    highest = -1
    touches_zero = False

    for index, line in enumerate(lines):
        if not line.strip():
            continue
        line_number = index + 1
        fields = line.split()
        if len(fields) != 3:
            raise ConversionError(
                "{}, line {}: expected 3 fields, `u v weight`, but found {}".format(
                    path, line_number, len(fields)
                )
            )

        u = whole_number(fields[0], path, line_number, "node")
        v = whole_number(fields[1], path, line_number, "node")
        weight = whole_number(fields[2], path, line_number, "weight")

        if u < 0 or v < 0:
            raise ConversionError(
                "{}, line {}: a negative node index".format(path, line_number)
            )
        if u == v:
            raise ConversionError(
                "{}, line {}: a self-loop on node {}".format(path, line_number, u)
            )
        if weight < 1:
            raise ConversionError(
                "{}, line {}: weight {} must be at least 1".format(
                    path, line_number, weight
                )
            )

        add_edge(edges, u, v, weight, "{}, line {}".format(path, line_number))
        highest = max(highest, u, v)
        if u == 0 or v == 0:
            touches_zero = True

    # Without an edge on node 0 a 1-based file reads exactly like a 0-based one.
    if not touches_zero:
        raise ConversionError(
            "{}: no edge touches node 0, so whether the file counts from 0 or 1 "
            "cannot be told".format(path)
        )

    if nodes is None:
        nodes = DUBLIN_NODES
    if highest >= nodes:
        raise ConversionError(
            "{}: a node count of {} numbers nodes 0 to {}, but an edge names node "
            "{}; give the right count with --nodes".format(
                path, nodes, nodes - 1, highest
            )
        )

    return nodes, edges


def read_dat(lines, path, nodes):
    """Edges and node count from `dublin_graph.dat`, checked against its header."""
    if len(lines) < 2 or not lines[0].strip() or not lines[1].strip():
        raise ConversionError(
            "{}: the header must be the first two lines, with no blank line "
            "before them".format(path)
        )

    header = []
    for token in lines[0].split():
        header.append(whole_number(token, path, 1, "header value"))
    stated_nodes, stated_edges, stated_weight = header
    if stated_nodes < 1:
        raise ConversionError(
            "{}, line 1: a node count of {}".format(path, stated_nodes)
        )

    stated_counts = []
    for token in lines[1].split():
        stated_counts.append(whole_number(token, path, 2, "weight count"))

    if nodes is not None and nodes != stated_nodes:
        raise ConversionError(
            "{}: --nodes {} disagrees with the header, which says {} nodes".format(
                path, nodes, stated_nodes
            )
        )

    rows = lines[2:]
    # Rows past the last node may only be blank: a trailing newline, not a node.
    for index in range(stated_nodes, len(rows)):
        if rows[index].strip():
            raise ConversionError(
                "{}, line {}: row {} lists neighbours, but the header says {} "
                "nodes".format(path, index + 3, index, stated_nodes)
            )
    if len(rows) < stated_nodes:
        raise ConversionError(
            "{}: the header says {} nodes, so {} rows, but the file has {}".format(
                path, stated_nodes, stated_nodes, len(rows)
            )
        )

    # weight_from[u][v]: how often row u lists v.
    weight_from = []
    for node in range(stated_nodes):
        line_number = node + 3
        counts = {}
        for token in rows[node].split():
            neighbour = whole_number(token, path, line_number, "neighbour")
            if neighbour == node:
                raise ConversionError(
                    "{}, line {}: a self-loop on node {}".format(
                        path, line_number, node
                    )
                )
            if neighbour < 0 or neighbour >= stated_nodes:
                raise ConversionError(
                    "{}, line {}: node {} is outside 0 to {}".format(
                        path, line_number, neighbour, stated_nodes - 1
                    )
                )
            counts[neighbour] = counts.get(neighbour, 0) + 1
        weight_from.append(counts)

    edges = {}
    for u in range(stated_nodes):
        for v in sorted(weight_from[u]):
            forward = weight_from[u][v]
            backward = weight_from[v].get(u, 0)
            if forward != backward:
                raise ConversionError(
                    "{}: row {} gives edge {}-{} weight {} but row {} gives it "
                    "weight {}".format(path, u, u, v, forward, v, backward)
                )
            if u < v:
                edges[(u, v)] = forward

    total = 0
    by_weight = [0] * DAT_WEIGHT_COUNTS
    for (u, v), weight in edges.items():
        total += weight
        if weight > DAT_WEIGHT_COUNTS:
            raise ConversionError(
                "{}: edge {}-{} has weight {}, which the header's weight counts "
                "cannot hold".format(path, u, v, weight)
            )
        by_weight[weight - 1] += 1

    if len(edges) != stated_edges:
        raise ConversionError(
            "{}: the header says {} edges but the rows hold {}".format(
                path, stated_edges, len(edges)
            )
        )
    if total != stated_weight:
        raise ConversionError(
            "{}: the header says total weight {} but the rows hold {}".format(
                path, stated_weight, total
            )
        )
    for index in range(DAT_WEIGHT_COUNTS):
        if by_weight[index] != stated_counts[index]:
            raise ConversionError(
                "{}: line 2 says {} edges of weight {} but the rows hold {}".format(
                    path, stated_counts[index], index + 1, by_weight[index]
                )
            )

    return stated_nodes, edges


def convert(input_path, output_path, nodes=None, quiet=False):
    """Convert one file. Returns a summary of what was written."""
    with open(input_path, "r") as handle:
        lines = handle.read().splitlines()

    kind = detect_format(lines, input_path)
    if kind == "raw":
        num_nodes, edges = read_raw(lines, input_path, nodes)
    else:
        num_nodes, edges = read_dat(lines, input_path, nodes)

    total = 0
    largest = 0
    touched = set()
    for (u, v), weight in edges.items():
        total += weight
        largest = max(largest, weight)
        touched.add(u)
        touched.add(v)

    # Written only once the whole input has passed, so a refusal leaves no file.
    with open(output_path, "w") as handle:
        handle.write("# nodes = {}\n".format(num_nodes))
        handle.write("# min_node_index = 0\n")
        for u, v in sorted(edges):
            handle.write("{},{},{}\n".format(u, v, edges[(u, v)]))

    summary = {
        "format": kind,
        "num_nodes": num_nodes,
        "num_edges": len(edges),
        "total_weight": total,
        "max_weight": largest,
        "isolated": num_nodes - len(touched),
    }
    if not quiet:
        report(output_path, summary)
    return summary


def report(output_path, summary):
    """Print what was written and the config values it needs."""
    print(
        "{}: {} nodes ({} with no edges), {} edges, total weight {}".format(
            output_path,
            summary["num_nodes"],
            summary["isolated"],
            summary["num_edges"],
            summary["total_weight"],
        )
    )
    print(
        "set network_size = {} and max_edge_multiplicity to at least {}".format(
            summary["num_nodes"], summary["max_weight"]
        )
    )


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Convert the old Dublin network into a GET base-graph edge file."
    )
    parser.add_argument("input", help="raw_network.txt or dublin_graph.dat")
    parser.add_argument("output", help="the GET edge file to write")
    parser.add_argument(
        "--nodes",
        type=int,
        default=None,
        help="the node count of raw_network.txt, which states none (default "
        "{}, the Dublin network's); checked against the header of "
        "dublin_graph.dat".format(DUBLIN_NODES),
    )
    parser.add_argument("--quiet", action="store_true", help="suppress the summary")
    args = parser.parse_args(argv)

    if os.path.abspath(args.input) == os.path.abspath(args.output):
        sys.stderr.write("error: the output would overwrite the input\n")
        return 1

    try:
        convert(args.input, args.output, args.nodes, args.quiet)
    except ConversionError as error:
        sys.stderr.write("error: {}\n".format(error))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
