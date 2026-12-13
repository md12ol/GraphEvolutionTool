"""Tests for the Dublin converter.

The conversion tests are stdlib-only and always run. The round trip needs the
built `get` module and skips with a message when it is not importable.

    python3 -m unittest discover -s tools -v
"""

import os
import re
import shutil
import tempfile
import unittest
import warnings

import dublin_to_get as converter

FIXTURE = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "testdata", "dublin_tiny"
)
RAW = os.path.join(FIXTURE, "raw_network.txt")
DAT = os.path.join(FIXTURE, "dublin_graph.dat")

# What `dublin_tiny/README.md` says the fixture holds.
EXPECTED_TEXT = (
    "# nodes = 6\n"
    "# min_node_index = 0\n"
    "0,1,2\n"
    "0,2,1\n"
    "1,2,5\n"
    "2,4,3\n"
    "4,5,1\n"
)
EXPECTED_EDGES = [(0, 1, 2), (0, 2, 1), (1, 2, 5), (2, 4, 3), (4, 5, 1)]

GOOD_DAT = "6 5 12\n2 1 1 0 1\n1 1 2\n0 0 2 2 2 2 2\n0 1 1 1 1 1 4 4 4\n\n2 2 2 5\n4\n"


class ConversionTest(unittest.TestCase):
    def setUp(self):
        self.workspace = tempfile.mkdtemp(prefix="dublin_convert_")

    def tearDown(self):
        shutil.rmtree(self.workspace, ignore_errors=True)

    def output(self, name="out.csv"):
        return os.path.join(self.workspace, name)

    # guards: a format misread writes a wrong base graph that still loads
    # (contract: graph_io.rs reads the header and rows)
    def test_both_formats_write_the_same_file(self):
        cases = [(RAW, 6), (DAT, None), (DAT, 6)]
        for source, nodes in cases:
            with self.subTest(source=os.path.basename(source), nodes=nodes):
                path = self.output()
                summary = converter.convert(source, path, nodes=nodes, quiet=True)
                with open(path) as handle:
                    self.assertEqual(handle.read(), EXPECTED_TEXT)
                self.assertEqual(summary["num_edges"], 5)
                self.assertEqual(summary["total_weight"], 12)

        # With no --nodes, raw_network.txt is the Dublin network's 200 nodes.
        path = self.output()
        summary = converter.convert(RAW, path, quiet=True)
        with open(path) as handle:
            self.assertEqual(handle.readline(), "# nodes = 200\n")
        self.assertEqual(summary["isolated"], 200 - 5)

    # guards: malformed input converted under a guess (contract: the ruling's
    # refuse-rather-than-guess list in tools/README.md)
    def test_refusals(self):
        dat = GOOD_DAT.replace
        # (name, file text, --nodes, a phrase the message must carry)
        cases = [
            ("raw --nodes too small", "0\t1\t2\n1\t4\t1\n", 3, "node 4"),
            ("raw past 200", "0\t1\t2\n1\t200\t1\n", None, "node 200"),
            ("raw non-integer", "0\t1\tx\n0\t2\t1\n", 3, "not a whole number"),
            ("raw float weight", "0\t1\t2.0\n0\t2\t1\n", 3, "not a whole number"),
            ("raw column count", "0\t1\t2\n0\t2\t1\n0\t3\n", 4, "3 fields"),
            ("raw self-loop", "0\t1\t2\n2\t2\t1\n", 3, "self-loop"),
            ("raw conflicting duplicate", "0\t1\t2\n1\t0\t3\n", 2, "weight 2"),
            ("raw repeated edge", "0\t1\t2\n0\t1\t2\n", 2, "already"),
            ("raw zero weight", "0\t1\t0\n0\t2\t1\n", 3, "at least 1"),
            ("raw negative index", "0\t1\t2\n-1\t2\t1\n", 3, "negative"),
            ("raw no node 0", "1\t2\t2\n2\t3\t1\n", 4, "node 0"),
            ("empty file", "\n\n", 3, "empty"),
            ("neither format", "6 5 12\n2 1 1 0\n", None, "neither"),
            ("dat header fields", dat("6 5 12", "6 5 12 1"), None, "neither"),
            ("dat --nodes disagrees", GOOD_DAT, 7, "6 nodes"),
            ("dat edge count", dat("6 5 12", "6 4 12"), None, "4 edges"),
            ("dat total weight", dat("6 5 12", "6 5 13"), None, "13"),
            ("dat weight counts", dat("2 1 1 0 1", "1 2 1 0 1"), None, "weight 1"),
            ("dat too few rows", dat("6 5 12", "7 5 12"), None, "7 rows"),
            ("dat extra row", GOOD_DAT + "0\n", None, "row 6"),
            ("dat asymmetric", dat("0 0 2 2", "0 2 2 2"), None, "weight 2"),
            ("dat self-loop", dat("\n4\n", "\n4 5\n"), None, "self-loop"),
            ("dat out of range", dat("\n4\n", "\n4 9\n"), None, "node 9"),
            ("dat non-integer", dat("\n4\n", "\n4 a\n"), None, "not a whole number"),
        ]
        for name, text, nodes, phrase in cases:
            with self.subTest(name):
                source = self.output("input.txt")
                with open(source, "w") as handle:
                    handle.write(text)
                path = self.output()
                with self.assertRaises(converter.ConversionError) as caught:
                    converter.convert(source, path, nodes=nodes, quiet=True)
                self.assertIn(phrase, str(caught.exception))
                # A refusal writes nothing, so no half-converted file is left.
                self.assertFalse(os.path.exists(path))

    # guards: --nodes not reaching the converter (contract: the README command lines)
    def test_main_reports_a_refusal_as_exit_1(self):
        self.assertEqual(converter.main([RAW, self.output(), "--nodes", "3"]), 1)
        quiet = [RAW, self.output(), "--nodes", "6", "--quiet"]
        self.assertEqual(converter.main(quiet), 0)


class RoundTripTest(unittest.TestCase):
    """Convert, then load through GET itself as a base graph."""

    @classmethod
    def setUpClass(cls):
        try:
            import get
        except ImportError as error:
            raise unittest.SkipTest(
                "the built `get` module is not importable ({}); build it with "
                "`maturin develop` to run the round trip".format(error)
            )
        # Run from the repository root, the crate's `get/` folder imports as an
        # empty namespace package.
        if not hasattr(get, "GraphEvolver"):
            raise unittest.SkipTest(
                "`get` resolved to {}, not the built module; build it with "
                "`maturin develop` to run the round trip".format(list(get.__path__))
            )

    def setUp(self):
        self.workspace = tempfile.mkdtemp(prefix="dublin_roundtrip_")
        self.folder = os.path.join(self.workspace, "graph")
        os.makedirs(self.folder)
        self.path = os.path.join(self.folder, "dublin.csv")

        repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        with open(os.path.join(repo, "config.example.toml")) as handle:
            text = handle.read()
        text = re.sub(r"(?m)^network_size\s*=\s*\d+", "network_size = 6", text)
        text = re.sub(
            r"(?m)^max_edge_multiplicity\s*=\s*\d+", "max_edge_multiplicity = 5", text
        )
        self.config = os.path.join(self.workspace, "config.toml")
        with open(self.config, "w") as handle:
            handle.write(text)

    def tearDown(self):
        shutil.rmtree(self.workspace, ignore_errors=True)

    # guards: a file GET refuses or reads differently
    # (contract: set_base_graph_from_file)
    def test_both_formats_load_as_a_base_graph(self):
        import get

        for source, nodes in [(RAW, 6), (DAT, None)]:
            with self.subTest(source=os.path.basename(source)):
                converter.convert(source, self.path, nodes=nodes, quiet=True)
                evolver = get.GraphEvolver(self.config)
                with warnings.catch_warnings():
                    # A repeated or zero-weight edge warns, and neither belongs here.
                    warnings.simplefilter("error")
                    evolver.set_base_graph_from_file(self.path)

                    # The only loader that hands the parsed edges back; the
                    # file is read, not used as a reference.
                    loaded = evolver.load_reference_graphs(self.folder)
                self.assertEqual(len(loaded), 1)
                _, num_nodes, edges = loaded[0]
                self.assertEqual(num_nodes, 6)
                self.assertEqual(sorted(edges), EXPECTED_EDGES)


if __name__ == "__main__":
    unittest.main()
