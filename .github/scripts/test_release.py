import json
import os
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from release import next_version, prepare, release_notes


class VersionTests(unittest.TestCase):
    def test_release_choices(self):
        cases = [
            ("0.0.1", "patch", "stable", "0.0.2"),
            ("0.0.1", "minor", "stable", "0.1.0"),
            ("0.1.3", "major", "rc", "1.0.0-rc.1"),
            ("0.0.1", "minor", "beta", "0.1.0-beta.1"),
            ("0.1.0", "prerelease", "stable", "0.1.1-beta.1"),
            ("0.1.0-beta.9", "prerelease", "stable", "0.1.0-beta.10"),
            ("0.1.0-beta.9", "prerelease", "rc", "0.1.0-rc.1"),
            ("0.1.0-rc.1", "promote", "stable", "0.1.0"),
        ]
        for current, bump, channel, expected in cases:
            with self.subTest(current=current, bump=bump, channel=channel):
                self.assertEqual(next_version(current, bump, channel), expected)

    def test_invalid_transitions(self):
        for current, bump, channel in [
            ("0.1.0", "promote", "stable"),
            ("0.1.0-beta.1", "promote", "rc"),
            ("0.1.0-rc.1", "prerelease", "beta"),
        ]:
            with self.subTest(current=current, bump=bump, channel=channel), self.assertRaises(ValueError):
                next_version(current, bump, channel)


class PrepareTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(tmp.name)
        Path("integration").mkdir()
        package = 'name = "bedrock-agentcore"\nversion = "0.1.0"\n'
        Path("Cargo.toml").write_text("[package]\n" + package)
        self.lock = '[[package]]\n' + package + '\n[[package]]\nname = "other"\nversion = "0.1.0"\n'
        for filename in ("Cargo.lock", "integration/Cargo.lock"):
            Path(filename).write_text(self.lock)
        Path("CHANGELOG.md").write_text("# Changelog\n\n## v0.1.0\n\nOlder notes.\n")

    def test_only_sdk_entries_change_and_notes_round_trip(self):
        notes = "## What's Changed\n\n* Support `$example`."
        prepare("0.1.1", notes)
        for filename in ("Cargo.lock", "integration/Cargo.lock"):
            self.assertEqual(Path(filename).read_text(), self.lock.replace('"0.1.0"', '"0.1.1"', 1))
        self.assertIn('version = "0.1.1"', Path("Cargo.toml").read_text())
        changelog = Path("CHANGELOG.md").read_text()
        self.assertEqual(release_notes("0.1.1", changelog), notes)
        self.assertEqual(release_notes("0.1.0", changelog), "Older notes.")

    def test_stale_integration_lock_leaves_release_files_intact(self):
        Path("integration/Cargo.lock").write_text(self.lock.replace("0.1.0", "0.0.1"))
        before = {path: path.read_bytes() for path in Path.cwd().rglob("*") if path.is_file()}
        with self.assertRaisesRegex(ValueError, "integration/Cargo.lock"):
            prepare("0.1.1", "Notes")
        self.assertEqual({path: path.read_bytes() for path in before}, before)


class PublishRetryTests(unittest.TestCase):
    """Exercise the registry checksum check without uploading a crate."""

    def setUp(self):
        self.script = Path(__file__).with_name("release-package.sh").resolve()
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name)
        subprocess.run(["git", "init", "-q"], cwd=self.repo, check=True)
        self.repo.joinpath("Cargo.toml").write_text('[package]\nversion = "1.2.3"\n')
        scripts = self.repo / ".github/scripts"
        scripts.mkdir(parents=True)
        (scripts / "release.py").symlink_to(self.script.with_name("release.py"))
        for name, body in {
            "curl": "cat registry-response",
            "cargo": "touch cargo-was-called; exit 1",
        }.items():
            cmd = self.repo / name
            cmd.write_text(f"#!/bin/sh\n{body}\n")
            cmd.chmod(0o755)
        self.env = dict(os.environ, PATH=f"{self.repo}:{os.environ['PATH']}", EXPECTED_CHECKSUM="a" * 64)

    def publish(self, checksum):
        (self.repo / "registry-response").write_text(json.dumps({"vers": "1.2.3", "cksum": checksum}))
        return subprocess.run(["bash", str(self.script), "publish"], cwd=self.repo, env=self.env,
                              capture_output=True, text=True)

    def test_matching_registry_checksum_skips_publication(self):
        result = self.publish("a" * 64)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.repo / "cargo-was-called").exists())

    def test_conflicting_registry_checksum_stops(self):
        result = self.publish("b" * 64)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match", result.stderr)
        self.assertFalse((self.repo / "cargo-was-called").exists())
