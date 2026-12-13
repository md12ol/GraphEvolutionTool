# `dublin_tiny`: hand-written fixture for `dublin_to_get.py`

One six-node weighted network written in both old Dublin formats, so the two
must convert to the same GET file.

| Edge | Weight |
|---|---|
| 0-1 | 2 |
| 0-2 | 1 |
| 1-2 | 5 |
| 2-4 | 3 |
| 4-5 | 1 |

Node 3 is isolated: `dublin_graph.dat` gives it a blank row, and
`raw_network.txt` cannot show it at all, which is why the tests convert that
format with `--nodes 6` rather than the default of 200. 5 edges, total weight
12.

- `raw_network.txt`: tab-separated `u v weight`, one undirected edge per line,
  written out of order and with `4 2` reversed.
- `dublin_graph.dat`: a `nodes edges total_weight` line, a line counting the
  edges of weight 1 to 5, then row `i` lists node `i`'s neighbours, each
  repeated as many times as the edge's weight.
