#!/usr/bin/env python3
"""Read-only Research release CI evidence, including unchanged ancestor inputs."""

import argparse
import json
import re
import subprocess
import sys


WORKFLOWS = {
    "frontend-tests.yml": ("test-frontend",),
    "rust-tests.yml": ("rust-tests",),
    "web-build.yml": ("build-web-master", "verify-web-master-artifact"),
    "desktop-build.yml": (
        "build-macos", "build-linux", "build-windows",
        "verify-macos-desktop-artifacts", "verify-linux-desktop-artifacts",
        "verify-windows-desktop-artifacts", "verify-desktop-artifacts",
    ),
    "android-build.yml": ("build-android", "verify-android-artifacts"),
    "mobile-build.yml": ("build-ios", "verify-ios-artifacts", "submit-ios-testflight"),
    # CodeQL must not be red on the release commit or its ancestors (select_codeql).
    "codeql.yml": (),
}


class EvidenceError(RuntimeError):
    pass


def command(*args):
    return subprocess.check_output(args, text=True)


def api(repo, path):
    return json.loads(command("gh", "api", f"repos/{repo}/{path}"))


GLOBAL_UNRELATED_PREFIXES = (
    "apps/maple-agent/",
    "apps/maple-auth/",
    "apps/maple-research/docs/",
    "services/opensecret/",
    "services/updates/",
    "services/download-tracking/",
    "docs/",
    ".agents/",
)
GLOBAL_UNRELATED_FILES = frozenset({
    "AGENTS.md",
    "scripts/ci/test-release-gates.sh",
})
PROXY_STANDALONE_PREFIXES = (
    "proxy/tests/",
    "proxy/examples/",
    "proxy/.githooks/",
)
PROXY_STANDALONE_FILES = frozenset({
    "proxy/.env.example",
    "proxy/.gitignore",
    "proxy/Cargo.lock",
    "proxy/Dockerfile",
    "proxy/LICENSE",
    "proxy/README.md",
    "proxy/clippy.toml",
    "proxy/deny.toml",
    "proxy/docker-compose.yml",
    "proxy/flake.lock",
    "proxy/flake.nix",
    "proxy/justfile",
    "proxy/rust-toolchain.toml",
    "proxy/rustfmt.toml",
})
PURE_FRONTEND_PREFIXES = (
    "apps/maple-research/frontend/public/",
    "apps/maple-research/frontend/src/",
)
PURE_FRONTEND_FILES = frozenset({
    "apps/maple-research/frontend/icon.svg",
    "apps/maple-research/frontend/index.html",
})
TAURI_PREFIX = "apps/maple-research/frontend/src-tauri/"
TAURI_CSP_CONFIG = TAURI_PREFIX + "tauri.conf.json"


def unrelated_path(path, workflow=None):
    # Deliberately conservative: unknown files, shared CI/Nix, and every input
    # the target Research workflow consumes invalidate reuse. Independent
    # applications and services do not affect Research builds.
    if path.startswith(GLOBAL_UNRELATED_PREFIXES) or path in GLOBAL_UNRELATED_FILES:
        return True
    if workflow is None:
        return False
    if workflow == "frontend-tests.yml":
        # frontend-tests reads tauri.conf.json (tauriCsp.test.ts), not the rest
        # of src-tauri, proxy, or the Rust SDK.
        if path == TAURI_CSP_CONFIG:
            return False
        return path.startswith((TAURI_PREFIX, "proxy/", "sdk/rust/"))
    if workflow == "web-build.yml":
        return path.startswith((TAURI_PREFIX, "proxy/", "sdk/rust/"))
    if workflow == "rust-tests.yml":
        if path.startswith(PURE_FRONTEND_PREFIXES) or path in PURE_FRONTEND_FILES:
            return True
        if path.startswith("sdk/") and not path.startswith("sdk/rust/"):
            return True
        return path.startswith(PROXY_STANDALONE_PREFIXES) or path in PROXY_STANDALONE_FILES
    if workflow == "desktop-build.yml":
        return path.startswith(PROXY_STANDALONE_PREFIXES) or path in PROXY_STANDALONE_FILES
    if workflow in ("android-build.yml", "mobile-build.yml"):
        # Mobile builds do not compile maple-proxy (desktop-only dependency).
        return path.startswith("proxy/")
    return False


def jobs_executed(jobs, required):
    by_name = {job["name"]: job for job in jobs}
    if not required:
        required = tuple(name for name in by_name if name.startswith("Analyze ("))
        if not required:
            raise EvidenceError("CodeQL analysis jobs are missing")
    if any(name not in by_name for name in required):
        raise EvidenceError("required jobs are missing")
    selected = [by_name[name] for name in required]
    if all(job.get("conclusion") == "skipped" for job in selected):
        return False
    if any(job.get("status") != "completed" or job.get("conclusion") != "success"
           for job in selected):
        raise EvidenceError("required jobs did not all execute successfully")
    return True


def eligible_runs(runs, repo, workflow):
    expected_path = f".github/workflows/{workflow}"
    events = {"push", "schedule", "workflow_dispatch"} if workflow == "codeql.yml" else {"push"}
    return sorted((run for run in runs
                   if run.get("event") in events and run.get("head_branch") == "master"
                   and run.get("head_repository", {}).get("full_name") == repo
                   and run.get("path") == expected_path),
                  key=lambda run: (run["created_at"], run["id"]), reverse=True)


def select_evidence(runs, head, required, get_jobs, compatible):
    for run in runs:
        sha = run["head_sha"]
        if not re.fullmatch(r"[0-9a-f]{40}", sha):
            raise EvidenceError("invalid run commit")
        # Never choose an older green run over a newer failure or pending run.
        if run.get("status") != "completed" or run.get("conclusion") != "success":
            raise EvidenceError(f"run {run['id']} is {run.get('status')}/{run.get('conclusion')}")
        if not compatible(sha):
            raise EvidenceError(f"run {run['id']} is not an ancestor with unchanged Research inputs")
        if not jobs_executed(get_jobs(run["id"]), required):
            continue
        return {"run_id": run["id"], "url": run["html_url"], "head_sha": sha,
                "reused": sha != head}
    raise EvidenceError("no successful executed master run found in the bounded run history")


def select_codeql(runs, head, get_jobs, ancestor):
    """The newest finished CodeQL scan of the release commit or an ancestor must be green.

    A release does not wait for the scan of its own commit: a scan still running,
    or cancelled, neither helps nor blocks. A red scan blocks."""
    for run in runs:
        sha = run["head_sha"]
        if not re.fullmatch(r"[0-9a-f]{40}", sha):
            raise EvidenceError("invalid run commit")
        if run.get("status") != "completed" or run.get("conclusion") in ("cancelled", "skipped"):
            continue
        if not ancestor(sha):
            continue
        if run.get("conclusion") != "success":
            raise EvidenceError(f"run {run['id']} is red ({run.get('conclusion')})")
        if not jobs_executed(get_jobs(run["id"]), ()):
            continue
        return {"run_id": run["id"], "url": run["html_url"], "head_sha": sha,
                "reused": sha != head}
    raise EvidenceError("no finished scan of the release commit or an ancestor in the bounded run history")


def trees_compatible(before, after, workflow=None):
    def entries(tree):
        if tree.get("truncated") is not False:
            raise EvidenceError("Git tree inventory is incomplete")
        return {entry["path"]: (entry["sha"], entry["mode"], entry["type"])
                for entry in tree["tree"] if entry["type"] != "tree"}
    left, right = entries(before), entries(after)
    return all(unrelated_path(path, workflow) for path in left.keys() | right.keys()
               if left.get(path) != right.get(path))


def collect(repo, head):
    ancestry = {head: True}
    diff_paths = {head: ()}
    trees = {}
    head_local = subprocess.run(
        ["git", "cat-file", "-e", f"{head}^{{commit}}"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ).returncode == 0

    def tree(sha):
        if sha not in trees:
            trees[sha] = api(repo, f"git/trees/{sha}?recursive=1")
        return trees[sha]

    def ancestor(sha):
        if sha not in ancestry:
            ancestry[sha] = api(repo, f"compare/{sha}...{head}")["status"] in ("ahead", "identical")
        return ancestry[sha]

    def changed_paths(sha):
        if sha not in diff_paths:
            # Never use GitHub compare's truncated 300-file diff. Prefer
            # local objects, otherwise demand complete recursive Git trees.
            if head_local and subprocess.run(
                ["git", "cat-file", "-e", f"{sha}^{{commit}}"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            ).returncode == 0:
                raw = command("git", "diff", "--name-only", "--no-renames", "-z", sha, head)
                diff_paths[sha] = tuple(path for path in raw.split("\0") if path)
            else:
                before, after = tree(sha), tree(head)
                if before.get("truncated") is not False or after.get("truncated") is not False:
                    raise EvidenceError("Git tree inventory is incomplete")
                left = {entry["path"]: (entry["sha"], entry["mode"], entry["type"])
                        for entry in before["tree"] if entry["type"] != "tree"}
                right = {entry["path"]: (entry["sha"], entry["mode"], entry["type"])
                         for entry in after["tree"] if entry["type"] != "tree"}
                diff_paths[sha] = tuple(
                    path for path in left.keys() | right.keys()
                    if left.get(path) != right.get(path)
                )
        return diff_paths[sha]

    def compatible(workflow, sha):
        if not ancestor(sha):
            return False
        return all(unrelated_path(path, workflow) for path in changed_paths(sha))

    evidence = {}
    for workflow, required in WORKFLOWS.items():
        # Filter locally: require the canonical workflow, master source and permitted event.
        runs = api(repo, f"actions/workflows/{workflow}/runs?per_page=100")["workflow_runs"]

        def get_jobs(run_id):
            data = api(repo, f"actions/runs/{run_id}/jobs?per_page=100")
            if data["total_count"] > len(data["jobs"]):
                raise EvidenceError("job inventory is incomplete")
            return data["jobs"]

        try:
            if workflow == "codeql.yml":
                evidence[workflow] = select_codeql(
                    eligible_runs(runs, repo, workflow), head, get_jobs, ancestor)
            else:
                evidence[workflow] = select_evidence(
                    eligible_runs(runs, repo, workflow), head, required, get_jobs,
                    lambda sha, wf=workflow: compatible(wf, sha))
        except EvidenceError as error:
            raise EvidenceError(f"{workflow}: {error}") from error
    return evidence


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--head", required=True)
    args = parser.parse_args()
    if args.repo != "MaplePrivacyLabs/Maple" or not re.fullmatch(r"[0-9a-f]{40}", args.head):
        parser.error("expected canonical Maple repository and full commit SHA")
    try:
        print(json.dumps(collect(args.repo, args.head), indent=2))
    except (EvidenceError, subprocess.CalledProcessError, KeyError, ValueError) as error:
        print(f"release preflight: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
