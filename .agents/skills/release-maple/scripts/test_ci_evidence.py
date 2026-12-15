"""Release gating regressions: never confuse workflow success with build proof."""

import subprocess
import tempfile
import unittest
from pathlib import Path

from ci_evidence import (EvidenceError, eligible_runs, jobs_executed, select_codeql, select_evidence,
                         trees_compatible, unrelated_path)


HEAD = "a" * 40
ANCESTOR = "b" * 40
REPO = "MaplePrivacyLabs/Maple"


def run(sha=HEAD, **changes):
    value = {"id": 20, "head_sha": sha, "status": "completed", "conclusion": "success",
             "event": "push", "head_branch": "master", "head_repository": {"full_name": REPO},
             "path": ".github/workflows/frontend-tests.yml", "created_at": "2026-10-05T08:00:00Z",
             "html_url": "https://github.com/MaplePrivacyLabs/Maple/actions/runs/20"}
    value.update(changes)
    return value


def job(name="test-frontend", conclusion="success", status="completed"):
    return {"name": name, "conclusion": conclusion, "status": status}


class EvidenceTests(unittest.TestCase):
    def select(self, runs, jobs=None, compatible=lambda sha: True, **kwargs):
        return select_evidence(runs, HEAD, ("test-frontend",),
                               lambda run_id: (jobs or {20: [job()]})[run_id], compatible, **kwargs)

    def test_exact_head_success(self):
        self.assertFalse(self.select([run()])["reused"])

    def test_unchanged_ancestor_records_reused_sha(self):
        result = self.select([run(ANCESTOR)])
        self.assertTrue(result["reused"])
        self.assertEqual(result["head_sha"], ANCESTOR)

    def test_green_skipped_build_is_not_evidence(self):
        with self.assertRaises(EvidenceError):
            self.select([run()], {20: [job(conclusion="skipped")]})

    def test_skipped_current_build_finds_executed_ancestor(self):
        result = self.select([run(), run(ANCESTOR, id=19)],
                             {20: [job(conclusion="skipped")], 19: [job()]})
        self.assertEqual(result["run_id"], 19)

    def test_changed_inputs_or_non_ancestor_fail(self):
        with self.assertRaises(EvidenceError):
            self.select([run(ANCESTOR)], compatible=lambda sha: False)

    def test_newer_failure_pending_or_cancelled_cannot_fall_back(self):
        for changes in ({"conclusion": "failure"}, {"status": "in_progress", "conclusion": None},
                        {"conclusion": "cancelled"}):
            with self.subTest(changes=changes), self.assertRaises(EvidenceError):
                self.select([run(**changes), run(ANCESTOR, id=19)])

    def test_failed_or_pending_job_in_green_workflow_is_rejected(self):
        for item in (job(conclusion="failure"), job(status="in_progress", conclusion=None)):
            with self.subTest(item=item), self.assertRaises(EvidenceError):
                self.select([run()], {20: [item]})

    def test_missing_required_job_is_rejected(self):
        with self.assertRaises(EvidenceError):
            self.select([run()], {20: [job("unrelated")]})

    def test_partial_platform_build_is_rejected(self):
        with self.assertRaises(EvidenceError):
            jobs_executed([job("macos"), job("windows", "skipped")], ("macos", "windows"))

    def test_codeql_requires_analysis(self):
        with self.assertRaises(EvidenceError):
            jobs_executed([job("changes")], ())
        self.assertTrue(jobs_executed([job("Analyze (rust)")], ()))

    def test_invalid_commit_is_rejected(self):
        with self.assertRaises(EvidenceError):
            self.select([run("not-a-sha")])

    def test_empty_history_is_rejected(self):
        with self.assertRaises(EvidenceError):
            self.select([])

    def test_only_canonical_master_push_can_supply_evidence(self):
        wrong = [{"event": "pull_request"}, {"event": "workflow_dispatch"}, {"event": "schedule"},
                 {"head_branch": "feature"}, {"head_repository": {"full_name": "attacker/Maple"}},
                 {"path": ".github/workflows/other.yml"}]
        runs = [run(**changes) for changes in wrong] + [run()]
        self.assertEqual(eligible_runs(runs, REPO, "frontend-tests.yml"), [run()])

    def test_codeql_accepts_only_canonical_master_scan_events(self):
        for event in ("push", "schedule", "workflow_dispatch"):
            candidate = run(event=event, path=".github/workflows/codeql.yml")
            with self.subTest(event=event):
                self.assertEqual(eligible_runs([candidate], REPO, "codeql.yml"), [candidate])
            wrong = [{"event": "pull_request"}, {"event": "workflow_run"},
                     {"head_branch": "feature"},
                     {"head_repository": {"full_name": "attacker/Maple"}},
                     {"path": ".github/workflows/other.yml"}]
            for changes in wrong:
                with self.subTest(event=event, changes=changes):
                    self.assertEqual(eligible_runs([candidate | changes], REPO, "codeql.yml"), [])

    def test_codeql_only_needs_the_newest_finished_scan_to_be_green(self):
        analyses = [job(f"Analyze ({language})")
                    for language in ("actions", "javascript-typescript", "python", "rust")]
        newer = "c" * 40  # a master commit after the release commit

        def codeql(sha=HEAD, **changes):
            return run(sha, path=".github/workflows/codeql.yml", **changes)

        def select(runs, jobs=analyses):
            return select_codeql(runs, HEAD, lambda _: jobs, lambda sha: sha in (HEAD, ANCESTOR))

        # The release commit's own scan, or the newest finished ancestor scan.
        self.assertFalse(select([codeql()])["reused"])
        self.assertTrue(select([codeql(ANCESTOR)])["reused"])
        for event in ("schedule", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assertTrue(select([codeql(ANCESTOR, event=event)])["reused"])
        # Still running or cancelled: does not block, the older green scan counts.
        for changes in ({"status": "in_progress", "conclusion": None}, {"conclusion": "cancelled"}):
            with self.subTest(changes=changes):
                self.assertEqual(select([codeql(id=21, **changes), codeql(ANCESTOR)])["head_sha"], ANCESTOR)
        # A later commit's scan is not part of the release, red or not.
        self.assertEqual(select([codeql(newer, id=22, conclusion="failure"), codeql()])["head_sha"], HEAD)
        # Red blocks, even with an older green scan behind it.
        for conclusion in ("failure", "timed_out", "startup_failure"):
            with self.subTest(conclusion=conclusion), self.assertRaises(EvidenceError):
                select([codeql(conclusion=conclusion), codeql(ANCESTOR, id=21)])
        for jobs in ([job("Analyze (rust)", "skipped")], [job("Analyze (rust)", "failure")]):
            with self.subTest(jobs=jobs), self.assertRaises(EvidenceError):
                select([codeql()], jobs)
        for runs in ([], [codeql(newer)], [codeql(status="in_progress", conclusion=None)], [codeql("not-a-sha")]):
            with self.subTest(runs=runs), self.assertRaises(EvidenceError):
                select(runs)

    def test_newest_push_orders_before_old_green(self):
        old = run(ANCESTOR, id=19, created_at="2026-10-04T08:00:00Z")
        self.assertEqual(eligible_runs([old, run()], REPO, "frontend-tests.yml"), [run(), old])

    def test_only_known_independent_changes_can_reuse(self):
        for path in ("apps/maple-agent/scripts/macos-release-app.sh",
                     "apps/maple-auth/src/main.tsx",
                     "apps/maple-research/docs/pdf-ocr.md",
                     "services/opensecret/pcrDev.json",
                     "services/updates/package.json",
                     "services/download-tracking/src/index.ts",
                     "docs/repository-workflows.md",
                     ".agents/skills/release-maple/scripts/preflight.sh", "AGENTS.md",
                     "apps/maple-research/AGENTS.md", "apps/maple-research/README.md",
                     "justfile", "scripts/ci/test-release-gates.sh"):
            self.assertTrue(unrelated_path(path), path)
        for path in ("apps/maple-research/frontend/src/app.tsx", "proxy/src/lib.rs", "sdk/src/lib/pcr.ts",
                     "crates/shared/src/lib.rs", "flake.nix", "flake.lock", "scripts/ci/frontend.sh",
                     ".github/workflows/frontend-tests.yml", "services/agent-updates/src/index.ts", "new-input"):
            self.assertFalse(unrelated_path(path), path)

    def test_per_workflow_unrelated_paths_match_workflow_boundaries(self):
        # frontend-tests reads tauri.conf.json for CSP checks, not Rust/proxy files.
        for path in ("apps/maple-research/frontend/src-tauri/Cargo.lock",
                     "apps/maple-research/frontend/src-tauri/src/lib.rs",
                     "proxy/Cargo.toml", "proxy/src/lib.rs", "sdk/rust/src/lib.rs"):
            self.assertTrue(unrelated_path(path, "frontend-tests.yml"), path)
            self.assertTrue(unrelated_path(path, "web-build.yml"), path)
        self.assertFalse(unrelated_path("apps/maple-research/frontend/src-tauri/tauri.conf.json", "frontend-tests.yml"))
        self.assertTrue(unrelated_path("apps/maple-research/frontend/src-tauri/tauri.conf.json", "web-build.yml"))
        for wf in ("frontend-tests.yml", "web-build.yml"):
            for path in ("apps/maple-research/frontend/src/app.tsx",
                         "apps/maple-research/frontend/package.json",
                         "sdk/src/lib/pcr.ts", "flake.nix"):
                self.assertFalse(unrelated_path(path, wf), (wf, path))

        # rust-tests ignores all non-Tauri frontend files, TypeScript SDK, and standalone proxy files.
        for path in ("apps/maple-research/frontend/src/app.tsx",
                     "apps/maple-research/frontend/public/logo.svg",
                     "apps/maple-research/frontend/index.html",
                     "apps/maple-research/frontend/bunfig.toml",
                     "apps/maple-research/frontend/package.json",
                     "apps/maple-research/frontend/bun.lock",
                     "sdk/src/lib/pcr.ts", "sdk/bunfig.toml",
                     "proxy/Cargo.lock", "proxy/README.md",
                     "proxy/tests/health_test.rs"):
            self.assertTrue(unrelated_path(path, "rust-tests.yml"), path)
        for path in ("apps/maple-research/frontend/src-tauri/Cargo.lock",
                     "apps/maple-research/frontend/src-tauri/Cargo.toml",
                     "proxy/Cargo.toml", "proxy/src/lib.rs",
                     "sdk/rust/src/lib.rs", "flake.lock"):
            self.assertFalse(unrelated_path(path, "rust-tests.yml"), path)

        # desktop-build ignores standalone proxy files, but builds proxy/Cargo.toml and proxy/src.
        for path in ("proxy/Cargo.lock", "proxy/README.md", "proxy/tests/health_test.rs", "proxy/Dockerfile"):
            self.assertTrue(unrelated_path(path, "desktop-build.yml"), path)
        for path in ("proxy/Cargo.toml", "proxy/src/lib.rs",
                     "apps/maple-research/frontend/src/app.tsx", "sdk/src/lib/pcr.ts", "sdk/rust/src/lib.rs"):
            self.assertFalse(unrelated_path(path, "desktop-build.yml"), path)

        # Mobile builds never compile maple-proxy, but still depend on src-tauri, frontend, and both SDKs.
        for wf in ("android-build.yml", "mobile-build.yml"):
            for path in ("proxy/Cargo.toml", "proxy/src/lib.rs", "proxy/Cargo.lock"):
                self.assertTrue(unrelated_path(path, wf), (wf, path))
            for path in ("apps/maple-research/frontend/src-tauri/Cargo.lock",
                         "apps/maple-research/frontend/src/app.tsx",
                         "sdk/src/lib/pcr.ts", "sdk/rust/src/lib.rs"):
                self.assertFalse(unrelated_path(path, wf), (wf, path))

    def test_remote_git_trees_must_be_complete(self):
        with self.assertRaises(EvidenceError):
            trees_compatible({"truncated": True, "tree": []}, {"truncated": False, "tree": []})

    def test_remote_git_tree_changes_include_modes_and_shared_inputs(self):
        before = {"truncated": False, "tree": [
            {"path": "shared/input", "sha": HEAD, "mode": "100644", "type": "blob"}]}
        after = {"truncated": False, "tree": [
            {"path": "shared/input", "sha": HEAD, "mode": "100755", "type": "blob"}]}
        self.assertFalse(trees_compatible(before, after))
        self.assertTrue(trees_compatible(before, before))

    def test_local_tree_diff_covers_more_than_github_file_limit_and_renames(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            def git(*args):
                return subprocess.check_output(["git", "-C", directory, *args], text=True)
            git("init", "-q"); git("config", "user.email", "test@example.invalid")
            git("config", "user.name", "Release gate test")
            (root / "apps/maple-agent").mkdir(parents=True)
            for index in range(301):
                (root / f"apps/maple-agent/{index}").write_text("before")
            git("add", "."); git("commit", "-qm", "before")
            before = git("rev-parse", "HEAD").strip()
            for index in range(301):
                (root / f"apps/maple-agent/{index}").write_text("after")
            (root / "shared").mkdir()
            (root / "apps/maple-agent/0").rename(root / "shared/input")
            git("add", "."); git("commit", "-qm", "after")
            paths = git("diff", "--name-only", "--no-renames", "-z", before, "HEAD").split("\0")
            self.assertGreater(len([path for path in paths if path]), 300)
            self.assertFalse(all(unrelated_path(path) for path in paths if path))


if __name__ == "__main__":
    unittest.main()
