import hashlib
import json
import os
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from release import next_version, prepare, release_notes, reviewed_notes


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
            ("0.1.0-beta.2", "patch", "stable"),
            ("0.1.0-beta.2", "minor", "beta"),
            ("0.1.0-beta.2", "major", "stable"),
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
        subprocess.run(["git", "init", "-q"], check=True)
        subprocess.run(["git", "add", "."], check=True)
        self.base = self.commit("Initial SDK")

    def commit(self, subject):
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
                        "commit", "-qm", subject, "--allow-empty"], check=True)
        return subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()

    def test_only_sdk_entries_change_and_notes_round_trip(self):
        notes = "## What's Changed\n\n* Support `$example`."
        prepare("0.1.1", notes, self.base)
        for filename in ("Cargo.lock", "integration/Cargo.lock"):
            self.assertEqual(Path(filename).read_text(), self.lock.replace('"0.1.0"', '"0.1.1"', 1))
        self.assertIn('version = "0.1.1"', Path("Cargo.toml").read_text())
        changelog = Path("CHANGELOG.md").read_text()
        self.assertEqual(reviewed_notes("release/v0.1.1", self.base), notes)
        self.assertEqual(release_notes("0.1.0", changelog), "Older notes.")

    def test_stale_integration_lock_leaves_release_files_intact(self):
        Path("integration/Cargo.lock").write_text(self.lock.replace("0.1.0", "0.0.1"))
        files = [Path(path) for path in ("Cargo.toml", "Cargo.lock", "integration/Cargo.lock", "CHANGELOG.md")]
        before = {path: path.read_bytes() for path in files}
        with self.assertRaisesRegex(ValueError, "integration/Cargo.lock"):
            prepare("0.1.1", "Notes", self.base)
        self.assertEqual({path: path.read_bytes() for path in files}, before)

    def test_reviewed_notes_include_main_changes_after_preparation(self):
        before = self.commit("Fix the runtime response")
        prepare("0.1.1", "Edited notes.", self.base)
        self.commit("Prepare release")
        notes = reviewed_notes("release/v0.1.1", before)
        self.assertIn("Edited notes.", notes)
        self.assertIn("Fix the runtime response", notes)
        self.assertNotIn("Initial SDK", notes)
        self.assertNotIn("Prepare release", notes)

    def test_reject_reserved_heading_and_existing_empty_section(self):
        with self.assertRaisesRegex(ValueError, "reserved"):
            prepare("0.1.1", "Notes\n\n## v0.3.0", self.base)
        with Path("CHANGELOG.md").open("a") as changelog:
            changelog.write("\n## v0.1.1\n")
        with self.assertRaisesRegex(ValueError, "already contains"):
            prepare("0.1.1", "Notes", self.base)

    def test_release_pr_validates_branch_and_edited_heading(self):
        prepare("0.1.1", "Notes", self.base)
        with self.assertRaisesRegex(ValueError, "release branch"):
            reviewed_notes("release/v9.0.0")
        path = Path("CHANGELOG.md")
        path.write_text(path.read_text().replace("## v0.1.1", "## v0.1.1 (2026-12-01)"))
        with self.assertRaisesRegex(ValueError, "expected ## v0.1.1"):
            reviewed_notes("release/v0.1.1")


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

    def test_index_delay_after_upload_is_retryable(self):
        archive = self.repo / "target/package/bedrock-agentcore-1.2.3.crate"
        archive.parent.mkdir(parents=True)
        archive.write_bytes(b"verified archive")
        self.env["EXPECTED_CHECKSUM"] = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.repo / "cargo").write_text("#!/bin/sh\necho \"$1\" >> cargo-calls\n")
        sleep = self.repo / "sleep"
        sleep.write_text("#!/bin/sh\nexit 0\n")
        sleep.chmod(0o755)
        (self.repo / "registry-response").write_text("")
        result = subprocess.run(["bash", str(self.script), "publish"], cwd=self.repo, env=self.env,
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Rerun the failed job", result.stderr)
        self.assertEqual((self.repo / "cargo-calls").read_text().splitlines(), ["package", "publish"])
