"""Exercise release preparation with temporary Git repositories."""

from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import prepare


GIT = prepare.run
BOT = "41898282+github-actions[bot]@users.noreply.github.com"
NOTES = Path("docs/releases/1.2.4.md")


class PrepareTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        repo = root / "source"
        repo.mkdir()
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(repo)
        self.remote = root / "remote.git"
        GIT("git", "init", "--bare", "-b", "main", str(self.remote))
        GIT("git", "init", "-b", "main")
        GIT("git", "config", "user.name", "Release Test")
        GIT("git", "config", "user.email", "release-test@example.test")
        GIT("git", "config", "core.autocrlf", "false")
        GIT("git", "config", "commit.gpgsign", "false")
        GIT("git", "remote", "add", "origin", str(self.remote))
        NOTES.parent.mkdir(parents=True)
        crate = Path("crates/fixture")
        (crate / "src").mkdir(parents=True)
        (crate / "src/lib.rs").write_text("", encoding="utf-8")
        (crate / "Cargo.toml").write_text(
            "[package]\nname = 'fixture'\nversion.workspace = true\nedition = '2021'\n", encoding="utf-8"
        )
        self.manifest("1.2.3")
        for readme in ("README.md", "README.ru.md"):
            Path(readme).write_text("# Rook\n\nPrevious release\n\nKeep this text.\n", encoding="utf-8")
        self.commit("last published source")
        GIT("git", "tag", "v1.2.3")
        Path("agent.txt").write_text("first change\n", encoding="utf-8")
        self.commit("fix: preserve provider errors")
        self.output = root / "outputs"
        self.dispatches = []

    def manifest(self, value):
        Path("Cargo.toml").write_text(
            f'[workspace]\nmembers = ["crates/fixture"]\nresolver = "2"\n'
            f'[workspace.package]\nversion = "{value}"\n', encoding="utf-8"
        )

    def commit(self, subject):
        GIT("git", "add", "--all")
        GIT("git", "commit", "-m", subject)
        return GIT("git", "rev-parse", "HEAD")

    def setup_generated_candidate(self):
        self.manifest("1.2.4")
        NOTES.write_text(
            "# Rook 1.2.4\n\n## Changes since v1.2.3\n\n- fix: preserve provider errors\n", encoding="utf-8"
        )
        GIT("git", "config", "user.email", BOT)
        candidate = self.commit("release: prepare 1.2.4")
        GIT("git", "config", "user.email", "release-test@example.test")
        Path("agent.txt").write_text("second change\n", encoding="utf-8")
        self.commit("fix: fit actual model window")
        GIT("git", "config", "user.email", BOT)
        return candidate

    def invoke(self, *, dry_run=False, ci_source="", dispatch=False, published_hours=4, runs=()):
        def commands(*args):
            if args[0] == "git":
                return GIT(*args)
            if args == ("gh", "release", "view", "--json", "tagName,publishedAt"):
                published = datetime.now(timezone.utc) - timedelta(hours=published_hours)
                return json.dumps({"tagName": "v1.2.3", "publishedAt": published.isoformat().replace("+00:00", "Z")})
            if args == ("gh", "run", "list", "--workflow", "periodic-release.yml", "--limit", "50", "--json", "status"):
                return json.dumps([{"status": status} for status in runs])
            self.assertEqual(args, ("gh", "workflow", "run", "periodic-release.yml", "--ref", "main",
                                    "-f", "dry_run=false", "-f", f"ci_source={ci_source}"))
            self.dispatches.append(ci_source)
            return "https://example.test/workflow/1"

        self.output.unlink(missing_ok=True)
        argv = ["prepare.py", f"--ci-source={ci_source}"]
        if dry_run:
            argv.append("--dry-run")
        if dispatch:
            argv.append("--dispatch-if-due")
        with patch.object(prepare, "run", commands), patch.object(sys, "argv", argv), patch.dict(
            os.environ, GITHUB_OUTPUT=str(self.output), CARGO_NET_OFFLINE="true"
        ):
            prepare.main()
        if not self.output.exists():
            return None
        return dict(line.split("=", 1) for line in self.output.read_text(encoding="utf-8").splitlines())

    def assert_pushed(self, source):
        self.assertEqual(source, GIT("git", "rev-parse", "HEAD"))
        self.assertEqual(source, GIT("git", "--git-dir", str(self.remote), "rev-parse", "refs/heads/main"))

    def test_initial_preparation_commits_version_lock_and_notes(self):
        output = self.invoke()
        self.assertEqual(output["tag"], "v1.2.4")
        self.assert_pushed(output["source"])
        self.assertIn('version = "1.2.4"', GIT("git", "show", "HEAD:Cargo.lock"))
        self.assertIn("fix: preserve provider errors", GIT("git", "show", f"HEAD:{NOTES.as_posix()}"))
        for readme in ("README.md", "README.ru.md"):
            self.assertIn(NOTES.as_posix(), GIT("git", "show", f"HEAD:{readme}"))

    def test_retry_refreshes_generated_notes_and_is_idempotent(self):
        self.setup_generated_candidate()
        original = GIT("git", "rev-parse", "HEAD")
        self.assertIsNone(self.invoke(dry_run=True))
        self.assertEqual(GIT("git", "rev-parse", "HEAD"), original)
        self.assertEqual(GIT("git", "status", "--porcelain"), "")
        output = self.invoke()
        self.assertNotEqual(output["source"], original)
        self.assert_pushed(output["source"])
        self.assertEqual(
            GIT("git", "show", f"{output['source']}:{NOTES.as_posix()}"),
            "# Rook 1.2.4\n\n## Changes since v1.2.3\n\n"
            "- fix: fit actual model window\n- fix: preserve provider errors",
        )
        self.assertEqual(self.invoke(), output)
        self.assertEqual(GIT("git", "status", "--porcelain"), "")

    def test_manual_notes_survive_preparation(self):
        self.setup_generated_candidate()
        GIT("git", "config", "user.email", "release-test@example.test")
        NOTES.write_text("Curated release notes.\n", encoding="utf-8")
        source = self.commit("release: refresh 1.2.4")
        self.assertEqual(self.invoke()["source"], source)
        self.assertEqual(NOTES.read_text(encoding="utf-8"), "Curated release notes.\n")

    def test_existing_draft_keeps_its_tagged_source(self):
        candidate = self.setup_generated_candidate()
        GIT("git", "tag", "-a", "v1.2.4", "-m", "Rook scheduled release v1.2.4", candidate)
        with patch.object(prepare, "check_draft", return_value=True):
            self.assertEqual(self.invoke(), {"tag": "v1.2.4", "source": candidate, "has_draft": "true"})
        self.assertEqual(GIT("git", "status", "--porcelain"), "")

    def test_fallback_only_dispatches_a_current_source_when_due_and_idle(self):
        source = GIT("git", "rev-parse", "HEAD")
        self.invoke(ci_source=GIT("git", "rev-parse", "HEAD^"), dispatch=True)
        self.invoke(ci_source=source, dispatch=True, published_hours=2)
        self.invoke(ci_source=source, dispatch=True, runs=("completed", "queued"))
        self.assertEqual(self.dispatches, [])
        self.assertIsNone(self.invoke(ci_source=source, dispatch=True, published_hours=3, runs=("completed",)))
        self.assertEqual(self.dispatches, [source])
        self.assertEqual(GIT("git", "rev-parse", "HEAD"), source)
        self.assertEqual(GIT("git", "status", "--porcelain"), "")

    def test_fallback_planner_rechecks_the_revision_and_publication_time(self):
        source = GIT("git", "rev-parse", "HEAD")
        self.assertIsNone(self.invoke(ci_source=GIT("git", "rev-parse", "HEAD^")))
        self.assertIsNone(self.invoke(ci_source=source, published_hours=2))
        self.assertEqual(GIT("git", "rev-parse", "HEAD"), source)
        self.assertEqual(GIT("git", "status", "--porcelain"), "")
        output = self.invoke(ci_source=source, published_hours=3)
        self.assertEqual(output["tag"], "v1.2.4")
        self.assert_pushed(output["source"])


if __name__ == "__main__":
    unittest.main()
