"""Exercise release planning and tagging with real Git and Cargo, without GitHub."""

import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import release
from release import run


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(temp.name)
        env = patch.dict(
            os.environ,
            GITHUB_REPOSITORY="example/mumbl",
            RUNNER_TEMP=temp.name,
            GITHUB_OUTPUT="output",
            GIT_CONFIG_GLOBAL=os.devnull,
            CARGO_NET_OFFLINE="true",
        )
        env.start()
        self.addCleanup(env.stop)
        for name in ("api", "create_draft"):
            stub = patch.object(release, name)
            setattr(self, name, stub.start())
            self.addCleanup(stub.stop)

        run("git", "init", "-q", "-b", "main")
        run("git", "config", "user.email", "test@example.invalid")
        run("git", "config", "user.name", "Test")
        run("git", "init", "-q", "--bare", "origin.git")
        run("git", "remote", "add", "origin", "origin.git")
        Path("Cargo.toml").write_text(
            '[workspace]\nmembers = ["app"]\n[workspace.package]\nversion = "0.6.2"\n'
        )
        Path("app/src").mkdir(parents=True)
        Path("app/Cargo.toml").write_text('[package]\nname = "app"\nversion.workspace = true\n')
        Path("app/src/lib.rs").touch()
        run("cargo", "generate-lockfile")
        run("git", "add", "Cargo.toml", "Cargo.lock", "app")
        run("git", "commit", "-qm", "Release v0.6.2")

    def test_no_proposal_while_waiting_for_tag_or_without_new_changes(self):
        release.prepare("auto")
        run("git", "tag", "v0.6.2")
        release.prepare("auto")
        self.api.assert_not_called()
        self.assertFalse(Path("output").exists())
        self.assertFalse(run("git", "diff"))

    def test_rebased_feature_includes_one_note_and_resets_patch(self):
        run("git", "tag", "v0.6.2")
        for message in ("Feature", "Review feedback", "fix: paste"):
            run("git", "commit", "--allow-empty", "-qm", message)
        pr = {
            "merged_at": "today",
            "base": {"ref": "main"},
            "head": {"ref": "auto/issue-9"},
            "labels": [{"name": "enhancement"}],
            "number": 9,
            "title": "New setting",
        }
        self.api.side_effect = [[], [pr], [pr]]
        release.prepare("auto")
        self.assertEqual(Path("output").read_text(), "version=0.7.0\n")
        notes = Path("release-notes.md").read_text()
        self.assertEqual(notes.count("New setting (#9)"), 1)
        self.assertIn("## Fixes\n\n- fix: paste", notes)
        self.assertIn('version = "0.7.0"', Path("Cargo.lock").read_text())
        run("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1")

    def test_patch_and_manual_override(self):
        run("git", "tag", "v0.6.2")
        run("git", "commit", "--allow-empty", "-qm", "Resolve a crash")
        self.api.return_value = []
        release.prepare("auto")
        self.assertEqual(release.version(Path("Cargo.toml").read_text()), "0.6.3")
        run("git", "restore", "Cargo.toml", "Cargo.lock")
        release.prepare("minor")
        self.assertEqual(release.version(Path("Cargo.toml").read_text()), "0.7.0")
        self.assertEqual(release.classify("Add a feature", "feat/thing"), "Features")
        self.assertEqual(release.classify("feat(ui): button"), "Features")

    def merged_release(self):
        run("git", "tag", "v0.6.2")
        run("git", "commit", "--allow-empty", "-qm", "Fix a bug")
        self.api.return_value = []
        release.prepare("patch")
        run("git", "commit", "-qam", "Release v0.6.3")
        sha = run("git", "rev-parse", "HEAD")
        run("git", "commit", "--allow-empty", "-qm", "Later change")
        self.pr = {
            "merged": True,
            "base": {"ref": "main"},
            "title": "Release v0.6.3",
            "body": "Notes",
            "head": {"ref": "release/next", "repo": {"full_name": "example/mumbl"}},
            "merge_commit_sha": sha,
        }
        self.ci = {"workflow_runs": [{"head_sha": sha, "conclusion": "success"}]}
        return sha

    def test_drafts_merge_not_later_tip_and_retries_safely(self):
        sha = self.merged_release()
        self.api.side_effect = [self.pr, self.ci, self.pr, self.ci, [{"tag_name": "v0.6.3"}]]
        release.draft("42")
        self.assertEqual(run("git", "--git-dir=origin.git", "rev-parse", "v0.6.3^{commit}"), sha)
        release.draft("42")
        self.create_draft.assert_called_once_with("example/mumbl", "v0.6.3", "Notes")

    def test_manual_release_branch_recovers_after_draft_failure(self):
        sha = self.merged_release()
        self.pr["head"]["ref"] = "release/v0.6.3"
        run("git", "tag", "v0.6.3", sha)
        self.api.side_effect = [self.pr, self.ci, []]
        release.draft("42")
        self.create_draft.assert_called_once_with("example/mumbl", "v0.6.3", "Notes")

    def test_rejects_unrelated_manifest_edits(self):
        run("git", "tag", "v0.6.2")
        run("git", "commit", "--allow-empty", "-qm", "Fix")
        self.api.return_value = []
        with open("Cargo.toml", "a") as manifest:
            manifest.write('license = "MIT"\n')
        with self.assertRaisesRegex(ValueError, "only workspace version changes"):
            release.prepare("auto")
        self.assertFalse(Path("output").exists())

    def test_no_tag_on_wrong_pr_missing_failed_pending_or_unrelated_ci(self):
        sha = self.merged_release()
        self.api.return_value = dict(self.pr, merged=False)
        with self.assertRaises(ValueError):
            release.draft("42")
        for runs in [
            [],
            [{"conclusion": None, "head_sha": sha}],
            [{"conclusion": "failure", "head_sha": sha}],
            [{"conclusion": "success", "head_sha": "wrong"}],
        ]:
            self.api.side_effect = [self.pr, {"workflow_runs": runs}]
            with self.assertRaises(ValueError):
                release.draft("42")
        self.assertFalse(run("git", "tag", "--list", "v0.6.3"))
        run("git", "tag", "v0.6.3", "HEAD")
        self.api.side_effect = [self.pr, self.ci]
        with self.assertRaises(ValueError):
            release.draft("42")
        self.create_draft.assert_not_called()


if __name__ == "__main__":
    unittest.main()
