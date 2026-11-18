import contextlib
import io
from pathlib import Path
import tempfile
import subprocess
import unittest
from unittest.mock import patch

from coverage import LAYERS, grcov, summary, totals


class CoverageTests(unittest.TestCase):
    def test_grcov_diagnostics_fail_even_with_a_zero_exit_code(self):
        result = subprocess.CompletedProcess([], 0, stdout="{}", stderr="error: invalid instrumentation profile")
        with patch("coverage.subprocess.run", return_value=result):
            with self.assertRaisesRegex(ValueError, "invalid instrumentation profile"):
                grcov([], "covdir")

    def test_sdk_filter_excludes_the_agent_and_dependencies(self):
        with tempfile.TemporaryDirectory() as temporary:
            report = Path(temporary) / "coverage.info"
            report.write_text(
                "SF:/src/src/lib.rs\nDA:1,2\nDA:2,0\nend_of_record\n"
                "SF:/src/integration/src/bin/agent.rs\nDA:1,10\nend_of_record\n"
                "SF:/other/dependency/lib.rs\nDA:1,10\nend_of_record\n"
            )
            result = totals([report])
            self.assertEqual((result["linesCovered"], result["linesTotal"]), (1, 2))
            report.write_text("SF:/src/integration/src/bin/agent.rs\nDA:1,1\nend_of_record\n")
            with self.assertRaisesRegex(ValueError, "no SDK line coverage"):
                totals([report])

    def test_summary_uses_the_union_and_reports_missing_suites(self):
        with tempfile.TemporaryDirectory() as temporary, patch("coverage.OUTPUT", Path(temporary)):
            for index, layer in enumerate(LAYERS):
                (Path(temporary) / f"{layer}.info").write_text(
                    f"SF:src/lib.rs\nDA:1,{index % 2}\nDA:2,{1 - index % 2}\nend_of_record\n"
                )
            with patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}), contextlib.redirect_stdout(io.StringIO()):
                summary()
            self.assertIn("| Combined available reports | 2 | 2 | 100.00% |", (Path(temporary) / "summary.md").read_text())
            (Path(temporary) / "integration-live.info").unlink()
            with patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}), contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(ValueError, "Missing coverage reports"):
                    summary()
            self.assertIn("| integration-live | missing | missing | missing |", (Path(temporary) / "summary.md").read_text())


if __name__ == "__main__":
    unittest.main()
