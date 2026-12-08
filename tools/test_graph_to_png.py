"""Tests for `graph_to_png.py`'s edge-file reader.

Stdlib-only, so they always run. `testdata/one_indexed_graph.csv` is shared
with `get/src/graph_io.rs`'s tests, which expect the same 0-based graph from
it: the two readers agree about what a file says only while both pass.

    python3 -m unittest discover -s tools -v
"""

import os
import tempfile
import unittest

import graph_to_png

FIXTURE = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "testdata", "one_indexed_graph.csv"
)


class ReadGraphInFull(unittest.TestCase):
    def test_the_shared_fixture_reads_as_graph_io_reads_it(self):
        self.assertEqual(
            graph_to_png.read_graph_in_full(FIXTURE),
            (5, [(0, 1, 1), (1, 2, 2), (0, 4, 1)], 4, 1),
        )

    def test_a_file_without_its_numbering_line_is_refused_naming_the_line(self):
        with open(FIXTURE, encoding="utf-8") as handle:
            kept = []
            for line in handle:
                if not line.startswith("# min_node_index"):
                    kept.append(line)

        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "unnumbered.csv")
            with open(path, "w", encoding="utf-8") as handle:
                handle.writelines(kept)

            with self.assertRaises(SystemExit) as caught:
                graph_to_png.read_graph_in_full(path)

        message = str(caught.exception)
        self.assertIn("# min_node_index = 0", message)
        self.assertIn("# min_node_index = 1", message)


if __name__ == "__main__":
    unittest.main()
