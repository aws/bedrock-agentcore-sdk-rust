import contextlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from coverage import LAYERS, line_hits, normalize, summary


class CoverageTests(unittest.TestCase):
    def test_agent_paths_map_to_sdk_sources_and_dependencies_are_excluded(self):
        report = (
            "SF:/src/src/lib.rs\nDA:1,2\nDA:2,0\nend_of_record\n"
            "SF:/src/integration/src/bin/agent.rs\nDA:1,10\nend_of_record\n"
            "SF:/usr/local/cargo/registry/src/dependency/lib.rs\nDA:1,10\nend_of_record\n"
        )
        self.assertEqual(line_hits(normalize(report)), {("src/lib.rs", 1): 2, ("src/lib.rs", 2): 0})

    def test_normalization_preserves_uncovered_lines_and_is_idempotent(self):
        report = "SF:src/lib.rs\nDA:1,0\nDA:2,4\nend_of_record\n"
        self.assertEqual(normalize(report), report)
        self.assertEqual(len(line_hits(report)), 2)

    def test_repeated_lines_are_counted_once_and_any_hit_covers_them(self):
        report = "SF:src/lib.rs\nDA:1,0\nDA:1,3\nDA:2,0\nend_of_record\n"
        self.assertEqual(line_hits(report), {("src/lib.rs", 1): 3, ("src/lib.rs", 2): 0})

    def test_record_terminator_in_a_function_name_does_not_split_the_record(self):
        report = "SF:src/lib.rs\nFN:1,is_end_of_record\nFNDA:1,is_end_of_record\nDA:1,1\nend_of_record\n"
        self.assertEqual(normalize(report), report)

    def test_missing_sdk_data_and_malformed_records_fail(self):
        cases = (
            "",
            "SF:/src/integration/src/bin/agent.rs\nDA:1,1\nend_of_record\n",
            "SF:src/lib.rs\nDA:0,1\nend_of_record\n",
            "SF:src/lib.rs\nDA:1,-1\nend_of_record\n",
            "SF:src/lib.rs\nSF:src/context.rs\nDA:1,1\nend_of_record\n",
            "DA:1,1\nend_of_record\n",
            "SF:src/missing.rs\nDA:1,1\nend_of_record\n",
        )
        for report in cases:
            with self.subTest(report=report), self.assertRaises(ValueError):
                normalize(report)

    def test_summary_merges_line_hits_without_summing_suite_percentages(self):
        with tempfile.TemporaryDirectory() as temporary, patch("coverage.OUTPUT", Path(temporary)):
            for index, layer in enumerate(LAYERS):
                (Path(temporary) / f"{layer}.info").write_text(
                    f"SF:src/lib.rs\nDA:1,{index % 2}\nDA:2,{1 - index % 2}\nend_of_record\n"
                )
            with patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}), contextlib.redirect_stdout(io.StringIO()):
                summary()
            self.assertIn("| Combined available reports | 2 | 2 | 100.00% |", (Path(temporary) / "summary.md").read_text())

    def test_summary_reports_missing_layers_and_fails(self):
        with tempfile.TemporaryDirectory() as temporary, patch("coverage.OUTPUT", Path(temporary)):
            (Path(temporary) / "unit.info").write_text("SF:src/lib.rs\nDA:1,1\nend_of_record\n")
            with patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}), contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(ValueError, "Missing coverage reports"):
                    summary()
            self.assertIn("| integration-live | missing | missing | missing |", (Path(temporary) / "summary.md").read_text())


if __name__ == "__main__":
    unittest.main()
