#!/usr/bin/env python3
"""Tests for publish_embedded_bundle_refresh_pr.sh and its workflow."""

from __future__ import annotations

import base64
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import test_refresh_embedded_release_bundles as refresh_tests

ROOT = Path(__file__).resolve().parents[2]
PUBLISH_SCRIPT = SCRIPT_DIR / "publish_embedded_bundle_refresh_pr.sh"
REFRESH_SCRIPT = SCRIPT_DIR / "refresh_embedded_release_bundles.sh"


def git(cwd: Path, *args: str) -> str:
    env = {
        **os.environ,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_AUTHOR_NAME": "Test",
        "GIT_AUTHOR_EMAIL": "test@example.com",
        "GIT_COMMITTER_NAME": "Test",
        "GIT_COMMITTER_EMAIL": "test@example.com",
    }
    res = subprocess.run(
        ["git", "-c", "commit.gpgsign=false", *args],
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    return res.stdout.strip()


def make_stub_gh(bin_dir: Path, log_path: Path, state_path: Path) -> None:
    script = bin_dir / "gh"
    script.write_text(f"""#!{sys.executable}
import json, os, sys
from pathlib import Path

log_path = Path({str(log_path)!r})
state_path = Path({str(state_path)!r})
args = sys.argv[1:]
with log_path.open("a", encoding="utf-8") as handle:
    handle.write(json.dumps({{"args": args, "token_set": bool(os.environ.get("GH_TOKEN"))}}) + "\\n")

state = json.loads(state_path.read_text()) if state_path.exists() else {{"prs": {{}}, "fail_create": None}}

if args[:2] == ["pr", "list"]:
    head = args[args.index("--head") + 1]
    pr = state["prs"].get(head)
    print(json.dumps([pr] if pr else []))
    sys.exit(0)

if args[:2] == ["pr", "create"]:
    if state.get("fail_create"):
        print(state["fail_create"], file=sys.stderr)
        sys.exit(1)
    head = args[args.index("--head") + 1]
    title = args[args.index("--title") + 1]
    body = args[args.index("--body") + 1]
    num = len(state["prs"]) + 101
    url = f"https://github.com/MaplePrivacyLabs/Maple/pull/{{num}}"
    state["prs"][head] = {{"number": num, "url": url, "title": title, "body": body}}
    state_path.write_text(json.dumps(state))
    print(url)
    sys.exit(0)

if args[:2] == ["pr", "edit"]:
    num = int(args[2])
    title = args[args.index("--title") + 1]
    body = args[args.index("--body") + 1]
    for pr in state["prs"].values():
        if pr["number"] == num:
            pr["title"] = title
            pr["body"] = body
            state_path.write_text(json.dumps(state))
            print(pr["url"])
            sys.exit(0)
    print(f"PR #{{num}} not found", file=sys.stderr)
    sys.exit(1)

print(f"unexpected gh args: {{args}}", file=sys.stderr)
sys.exit(2)
""")
    script.chmod(script.stat().st_mode | stat.S_IEXEC)


class PublishEmbeddedBundlePRTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.base = Path(self.temp.name)
        self.remote = self.base / "origin.git"
        self.root = self.base / "work"
        self.bin_dir = self.base / "bin"
        self.bin_dir.mkdir()
        self.gh_log = self.base / "gh.jsonl"
        self.gh_state = self.base / "gh-state.json"
        self.curl_cfg = self.base / "curl.json"
        self.curl_log = self.base / "curl.jsonl"
        self.bun_cfg = self.base / "bun.json"
        self.bun_log = self.base / "bun.jsonl"
        self.summary = self.base / "summary.md"

        make_stub_gh(self.bin_dir, self.gh_log, self.gh_state)
        refresh_tests.make_stub_curl(self.bin_dir, self.curl_cfg, self.curl_log)
        refresh_tests.make_stub_bun(self.bin_dir, self.bun_cfg, self.bun_log)

        git(self.base, "init", "--bare", "--initial-branch=master", str(self.remote))
        git(self.base, "clone", str(self.remote), str(self.root))
        refresh_tests.write_pcr_files(self.root, dev=refresh_tests.DEV, prod=refresh_tests.PROD)
        refresh_tests.write_embedded(self.root, "development", refresh_tests.DEV)
        refresh_tests.write_embedded(self.root, "production", refresh_tests.PROD)
        dest_refresh = self.root / "scripts" / "ci" / "refresh_embedded_release_bundles.sh"
        dest_refresh.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REFRESH_SCRIPT, dest_refresh)
        git(self.root, "add", ".")
        git(self.root, "commit", "-m", "initial")
        git(self.root, "push", "-u", "origin", "master")

    def tearDown(self):
        self.temp.cleanup()

    def commit_pcr_update(self, *, dev=refresh_tests.DEV, prod=refresh_tests.PROD) -> tuple[str, str]:
        before = git(self.root, "rev-parse", "HEAD")
        refresh_tests.write_pcr_files(self.root, dev=dev, prod=prod)
        git(self.root, "add", "services/opensecret")
        git(self.root, "commit", "-m", "update pcr snapshot")
        git(self.root, "push", "origin", "master")
        after = git(self.root, "rev-parse", "HEAD")
        return before, after

    def configure_curl_for_disk(self, fail_env: str = "") -> None:
        mapping = {}
        for name, host in refresh_tests.ATTESTATION_URLS.items():
            doc = json.loads((self.root / refresh_tests.PCR_FILES[name]).read_text())
            triple = {k: doc[k] for k in ("PCR0", "PCR1", "PCR2")}
            url = f"{host}/{triple['PCR0']}.json"
            if name == fail_env:
                mapping[url] = {"exit_code": 22, "stderr": f"injected failure for {name}"}
            else:
                body = refresh_tests.fake_bundle(name, triple)
                mapping[url] = {"status": 200, "body_b64": base64.b64encode(body).decode("ascii")}
        self.curl_cfg.write_text(json.dumps(mapping))

    def run_publish(self, event_name: str, *, before: str = "", after: str = "", input_env: str = "", fail_env: str = ""):
        self.configure_curl_for_disk(fail_env=fail_env)
        event_path = self.base / "event.json"
        if event_name == "push":
            event_path.write_text(json.dumps({"before": before, "after": after}))
        env = {
            "PATH": f"{self.bin_dir}:{os.environ['PATH']}",
            "HOME": str(self.base),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GITHUB_TOKEN": "test-token",
            "GITHUB_REPOSITORY": "MaplePrivacyLabs/Maple",
            "GITHUB_EVENT_NAME": event_name,
            "GITHUB_EVENT_PATH": str(event_path),
            "GITHUB_SHA": after or git(self.root, "rev-parse", "HEAD"),
            "GITHUB_RUN_ID": "99999",
            "GITHUB_STEP_SUMMARY": str(self.summary),
            "INPUT_ENVIRONMENT": input_env,
        }
        res = subprocess.run(
            ["bash", str(PUBLISH_SCRIPT)],
            cwd=self.root,
            env=env,
            capture_output=True,
            text=True,
        )
        return res.returncode, res.stdout + res.stderr

    def gh_calls(self) -> list[dict]:
        if not self.gh_log.exists():
            return []
        return [json.loads(line) for line in self.gh_log.read_text().splitlines() if line.strip()]

    def gh_prs(self) -> dict:
        return json.loads(self.gh_state.read_text())["prs"] if self.gh_state.exists() else {}

    def test_push_updating_prod_opens_only_prod_pr_with_only_six_files(self):
        self.commit_pcr_update(dev=refresh_tests.DEV_NEXT, prod=refresh_tests.PROD)
        prod_next = {"PCR0": "51" * 48, "PCR1": "52" * 48, "PCR2": "53" * 48}
        before, after = self.commit_pcr_update(dev=refresh_tests.DEV_NEXT, prod=prod_next)

        code, output = self.run_publish("push", before=before, after=after)
        self.assertEqual(code, 0, output)

        prs = self.gh_prs()
        self.assertEqual(list(prs.keys()), ["sdk/embedded-release-bundle-prod"])
        self.assertIn(prod_next["PCR0"][:12], prs["sdk/embedded-release-bundle-prod"]["title"])
        self.assertIn(prod_next["PCR0"], prs["sdk/embedded-release-bundle-prod"]["body"])

        changed = set(git(self.remote, "diff", "--name-only", after, "refs/heads/sdk/embedded-release-bundle-prod").splitlines())
        self.assertEqual(changed, refresh_tests.expected_relative_paths("production"))
        self.assertEqual(git(self.root, "status", "--porcelain"), "")

    def test_push_updating_both_opens_one_pr_per_environment_and_reruns_are_noop(self):
        prod_next = {"PCR0": "61" * 48, "PCR1": "62" * 48, "PCR2": "63" * 48}
        before, after = self.commit_pcr_update(dev=refresh_tests.DEV_NEXT, prod=prod_next)

        code, output = self.run_publish("push", before=before, after=after)
        self.assertEqual(code, 0, output)
        self.assertEqual(
            set(self.gh_prs().keys()),
            {"sdk/embedded-release-bundle-dev", "sdk/embedded-release-bundle-prod"},
        )

        dev_tip_before = git(self.remote, "rev-parse", "refs/heads/sdk/embedded-release-bundle-dev")
        calls_before = len(self.gh_calls())
        code, output = self.run_publish("workflow_dispatch", input_env="both")
        self.assertEqual(code, 0, output)
        self.assertIn("already has these exact bundle files", output)
        self.assertEqual(git(self.remote, "rev-parse", "refs/heads/sdk/embedded-release-bundle-dev"), dev_tip_before)
        new_calls = self.gh_calls()[calls_before:]
        self.assertTrue(all(call["args"][:2] == ["pr", "list"] for call in new_calls), new_calls)

    def test_subsequent_pcr_update_updates_existing_pr_instead_of_creating_a_second(self):
        before1, after1 = self.commit_pcr_update(dev=refresh_tests.DEV_NEXT)
        code, output = self.run_publish("push", before=before1, after=after1)
        self.assertEqual(code, 0, output)
        pr_number = self.gh_prs()["sdk/embedded-release-bundle-dev"]["number"]

        dev_third = {"PCR0": "71" * 48, "PCR1": "72" * 48, "PCR2": "73" * 48}
        before2, after2 = self.commit_pcr_update(dev=dev_third)
        code, output = self.run_publish("push", before=before2, after=after2)
        self.assertEqual(code, 0, output)

        pr = self.gh_prs()["sdk/embedded-release-bundle-dev"]
        self.assertEqual(pr["number"], pr_number)
        self.assertIn(dev_third["PCR0"][:12], pr["title"])
        self.assertIn(dev_third["PCR0"], pr["body"])

    def test_skips_when_already_up_to_date(self):
        code, output = self.run_publish("workflow_dispatch", input_env="both")
        self.assertEqual(code, 0, output)
        self.assertEqual(self.gh_calls(), [])
        self.assertIn("already up to date", output)

    def test_refuses_to_overwrite_branch_with_unrelated_commits(self):
        git(self.root, "checkout", "-b", "sdk/embedded-release-bundle-dev")
        (self.root / "UNRELATED.txt").write_text("do not clobber\n")
        git(self.root, "add", "UNRELATED.txt")
        git(self.root, "commit", "-m", "unrelated work")
        git(self.root, "push", "origin", "sdk/embedded-release-bundle-dev")
        unrelated_tip = git(self.root, "rev-parse", "HEAD")
        git(self.root, "checkout", "master")
        git(self.root, "branch", "-D", "sdk/embedded-release-bundle-dev")

        before, after = self.commit_pcr_update(dev=refresh_tests.DEV_NEXT)
        code, output = self.run_publish("push", before=before, after=after)
        self.assertEqual(code, 1)
        self.assertIn("outside", output)
        self.assertEqual(git(self.remote, "rev-parse", "refs/heads/sdk/embedded-release-bundle-dev"), unrelated_tip)

    def test_gh_pr_create_failure_leaves_branch_pushed_and_writes_compare_url(self):
        self.gh_state.write_text(json.dumps({
            "prs": {},
            "fail_create": "GitHub Actions is not permitted to create or approve pull requests",
        }))
        before, after = self.commit_pcr_update(dev=refresh_tests.DEV_NEXT)
        code, output = self.run_publish("push", before=before, after=after)
        self.assertEqual(code, 1)
        self.assertIn("compare/master...sdk/embedded-release-bundle-dev", output)
        self.assertIn("compare/master...sdk/embedded-release-bundle-dev", self.summary.read_text())
        self.assertTrue(git(self.remote, "rev-parse", "refs/heads/sdk/embedded-release-bundle-dev"))

    def test_one_env_failure_does_not_block_the_other_environment(self):
        prod_next = {"PCR0": "81" * 48, "PCR1": "82" * 48, "PCR2": "83" * 48}
        before, after = self.commit_pcr_update(dev=refresh_tests.DEV_NEXT, prod=prod_next)
        code, output = self.run_publish("push", before=before, after=after, fail_env="development")
        self.assertEqual(code, 1)
        self.assertIn("injected failure for development", output)
        self.assertEqual(list(self.gh_prs().keys()), ["sdk/embedded-release-bundle-prod"])

    def test_rejects_unsupported_event_name(self):
        code, output = self.run_publish("pull_request")
        self.assertNotEqual(code, 0)
        self.assertIn("unsupported GITHUB_EVENT_NAME", output)


class WorkflowContractTests(unittest.TestCase):
    def test_workflow_triggers_permissions_and_install_flags_match_contract(self):
        import test_workflow_policy

        workflow = test_workflow_policy.load(
            ROOT / ".github/workflows/embedded-release-bundles-refresh.yml"
        )
        push = workflow["on"]["push"]
        self.assertEqual(push["branches"], ["master"])
        self.assertEqual(
            set(push["paths"]),
            {str(path) for path in refresh_tests.PCR_FILES.values()},
        )
        self.assertIs(workflow["concurrency"]["cancel-in-progress"], False)

        job = workflow["jobs"]["refresh"]
        self.assertEqual(job["permissions"], {"contents": "write", "pull-requests": "write"})
        self.assertNotIn("environment", job)
        runs = "\n".join(step.get("run", "") for step in job["steps"])
        self.assertIn("bun install --cwd sdk --frozen-lockfile --ignore-scripts", runs)
        self.assertIn("bash scripts/ci/publish_embedded_bundle_refresh_pr.sh", runs)


if __name__ == "__main__":
    unittest.main()
