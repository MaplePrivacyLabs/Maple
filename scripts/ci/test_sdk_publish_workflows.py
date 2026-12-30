"""Regression tests for the SDK publication privilege and artifact boundaries."""

import functools
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]


@functools.cache
def workflow(kind):
    result = subprocess.run(
        ["yq", "-o=json", ".", str(ROOT / f".github/workflows/sdk-publish-{kind}.yml")],
        check=True, capture_output=True, text=True,
    )
    return json.loads(result.stdout)


def strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for key, child in value.items():
            yield str(key)
            yield from strings(child)
    elif isinstance(value, list):
        for child in value:
            yield from strings(child)


class SDKPublishingWorkflowTests(unittest.TestCase):
    def test_only_manual_master_publication_and_independent_serialization(self):
        groups = set()
        for kind in ("npm", "rust"):
            with self.subTest(kind=kind):
                config = workflow(kind)
                self.assertEqual(set(config["on"]), {"workflow_dispatch"})
                inputs = config["on"]["workflow_dispatch"]["inputs"]
                # The Rust workflow also publishes the proxy crate (see below).
                self.assertEqual(set(inputs), {"version", "mode", "dry_run"} | ({"package"} if kind == "rust" else set()))
                self.assertTrue(inputs["version"]["required"])
                self.assertEqual(inputs["mode"]["options"], ["trusted", "bootstrap"])
                self.assertEqual(inputs["mode"]["default"], "trusted")
                self.assertIs(inputs["dry_run"]["default"], True)
                self.assertIs(config["concurrency"]["cancel-in-progress"], False)
                groups.add(config["concurrency"]["group"])
                for job in config["jobs"].values():
                    condition = job["if"]
                    for guard in (
                        "github.event_name == 'workflow_dispatch'",
                        "github.ref == 'refs/heads/master'",
                        "github.repository == 'MaplePrivacyLabs/Maple'",
                        "github.repository_id == '923138240'",
                        "github.repository_owner_id == '322649754'",
                    ):
                        self.assertIn(guard, condition)
                self.assertIn("!inputs.dry_run", config["jobs"]["publish"]["if"])
                self.assertEqual(config["jobs"]["publish"]["needs"], "build")
        self.assertEqual(len(groups), 2)

    def test_rust_workflow_selects_one_of_two_crates_by_fixed_values(self):
        config = workflow("rust")
        package = config["on"]["workflow_dispatch"]["inputs"]["package"]
        self.assertEqual(package["type"], "choice")
        self.assertEqual(package["options"], ["maple-sdk", "maple-proxy"])
        # Existing SDK dispatches name no crate and must keep publishing the SDK.
        self.assertEqual(package["default"], "maple-sdk")
        self.assertEqual(config["env"]["SDK_KIND"], "${{ inputs.package == 'maple-proxy' && 'proxy' || 'rust' }}")
        self.assertEqual(config["env"]["SDK_PACKAGE"],
                         "${{ inputs.package == 'maple-proxy' && 'maple-proxy' || 'maple-sdk' }}")
        # Each crate serializes by itself: a proxy run waiting for approval must
        # not hold back the SDK.
        self.assertEqual(config["concurrency"]["group"],
                         "sdk-crates-publish${{ inputs.package == 'maple-proxy' && '-proxy' || '' }}")
        # The choice is read only by those expressions and the run title.
        uses = [text for text in strings({key: value for key, value in config.items() if key != "on"})
                if "inputs.package" in text]
        self.assertEqual(sorted(uses), sorted([config["env"]["SDK_KIND"], config["env"]["SDK_PACKAGE"],
                                               config["concurrency"]["group"], config["run-name"]]))
        for job in config["jobs"].values():
            for step in job["steps"]:
                run = step.get("run", "")
                for script in ("sdk_publish.py", "build-sdk-publish.sh"):
                    if script in run:
                        self.assertIn('"$SDK_KIND"', run)
                        self.assertNotRegex(run, r"--kind (?:rust|proxy)\b|build-sdk-publish\.sh (?:rust|proxy)\b")
                if "sdk_crates_upload.py" in run:
                    self.assertIn('--package "$SDK_PACKAGE"', run)

    def test_builders_cannot_receive_registry_or_oidc_credentials(self):
        for kind in ("npm", "rust"):
            with self.subTest(kind=kind):
                config = workflow(kind)
                self.assertEqual(config["permissions"], {"contents": "read"})
                job = config["jobs"]["build"]
                self.assertNotIn("environment", job)
                self.assertNotIn("permissions", job)
                for value in strings(job):
                    self.assertNotRegex(value, r"\bsecrets\b|github\.token|id-token|NODE_AUTH_TOKEN|CARGO_REGISTRY_TOKEN")
                self.assertIn("sdk_publish.py source", job["steps"][1]["run"])
                uploads = [step for step in job["steps"] if "upload-artifact@" in step.get("uses", "")]
                self.assertEqual(len(uploads), 1)
                self.assertEqual(uploads[0]["with"]["path"], "${{ runner.temp }}/sdk-bundle/")
                self.assertEqual(uploads[0]["with"]["if-no-files-found"], "error")
                self.assertEqual(job["outputs"]["artifact_id"], "${{ steps.bundle.outputs.artifact-id }}")

    def test_pypi_trust_is_limited_to_attesting_and_uploading_the_same_run(self):
        config = workflow("pypi")
        self.assertEqual(set(config["on"]), {"workflow_dispatch"})
        inputs = config["on"]["workflow_dispatch"]["inputs"]
        self.assertEqual(set(inputs), {"version", "dry_run"})
        self.assertTrue(inputs["version"]["required"])
        self.assertIs(inputs["dry_run"]["default"], True)
        self.assertIs(config["concurrency"]["cancel-in-progress"], False)
        jobs = config["jobs"]
        self.assertEqual(jobs["build"]["needs"], "validate")
        self.assertEqual(jobs["attest"]["needs"], "build")
        self.assertEqual(jobs["publish"]["needs"], "attest")
        for name in ("validate", "attest", "publish"):
            self.assertIn("github.ref == 'refs/heads/master'", jobs[name]["if"])
            self.assertIn("github.workflow_sha == github.sha", jobs[name]["if"])
            self.assertIn("github.repository == 'MaplePrivacyLabs/Maple'", jobs[name]["if"])
        self.assertIn("!inputs.dry_run", jobs["publish"]["if"])
        for name in ("validate", "build"):
            self.assertNotIn("permissions", jobs[name])
            self.assertNotIn("environment", jobs[name])
        validate_run = next(step["run"] for step in jobs["validate"]["steps"] if "run" in step)
        self.assertIn("packaging==", validate_run)
        self.assertIn("from packaging.version import", validate_run)

        matrix_rows = jobs["build"]["strategy"]["matrix"]["include"]
        macos_entries = [row for row in matrix_rows if row["target"].endswith("-apple-darwin")]
        self.assertEqual(len(macos_entries), 2)
        for row in macos_entries:
            self.assertEqual(row["macosx_deployment_target"], "11.0")

        build_steps = jobs["build"]["steps"]
        maturin_steps = [step for step in build_steps if "maturin build" in step.get("run", "")]
        self.assertEqual(len(maturin_steps), 2)
        for step in maturin_steps:
            self.assertRegex(step["run"], r"maturin build\b[^\n]*(?:\\\n[^\n]*)*--auditwheel check\b")

        built_wheel_idx = next(i for i, step in enumerate(build_steps) if step.get("id") == "built_wheel")
        twine_idx = next(i for i, step in enumerate(build_steps) if "twine check" in step.get("run", ""))
        check_wheel_idx = next(i for i, step in enumerate(build_steps) if "check-wheel.sh" in step.get("run", ""))
        post_digest_idx = next(
            i for i, step in enumerate(build_steps)
            if step.get("env", {}).get("EXPECTED_SHA256") == "${{ steps.built_wheel.outputs.sha256 }}"
        )
        upload_idx = next(i for i, step in enumerate(build_steps)
                          if step.get("uses", "").startswith("actions/upload-artifact@"))
        self.assertLess(max(build_steps.index(s) for s in maturin_steps), built_wheel_idx)
        self.assertLess(built_wheel_idx, twine_idx)
        self.assertLess(twine_idx, check_wheel_idx)
        self.assertLess(check_wheel_idx, post_digest_idx)
        self.assertLess(post_digest_idx, upload_idx)

        twine_step = build_steps[twine_idx]
        self.assertEqual(twine_step["env"]["WHEEL"], "${{ steps.built_wheel.outputs.wheel }}")
        self.assertRegex(
            twine_step["run"],
            r"uvx --isolated --no-build --python 3\.11 --from twine==7\.0\.0 twine check --strict\b",
        )
        post_digest_step = build_steps[post_digest_idx]
        self.assertEqual(post_digest_step["env"]["EXPECTED_WHEEL"], "${{ steps.built_wheel.outputs.wheel }}")
        self.assertEqual(build_steps[upload_idx]["with"]["path"],
                         "sdk/python/dist/${{ steps.built_wheel.outputs.wheel }}")

        for name in ("attest", "publish"):
            self.assertFalse(any(step.get("uses", "").startswith("actions/checkout@")
                                 for step in jobs[name]["steps"]))
        self.assertNotIn("environment", jobs["attest"])
        self.assertEqual(jobs["attest"]["permissions"],
                         {"contents": "read", "id-token": "write", "attestations": "write"})
        attest_download = next(step for step in jobs["attest"]["steps"]
                               if step.get("uses", "").startswith("actions/download-artifact@"))
        self.assertIs(attest_download["with"].get("merge-multiple"), False)
        self.assertEqual(attest_download["with"]["pattern"],
                         "sdk-wheel-${{ github.run_id }}-${{ github.run_attempt }}-*")
        self.assertEqual(attest_download["with"]["path"], "artifacts")
        checksum = next(step for step in jobs["attest"]["steps"] if step.get("id") == "verify")
        self.assertEqual(checksum["env"]["LC_ALL"], "C")
        for row in matrix_rows:
            self.assertIn(f'"{row["target"]}"', checksum["run"])
        self.assertIn('"macosx_11_0_arm64"', checksum["run"])
        self.assertIn('"macosx_11_0_x86_64"', checksum["run"])
        self.assertNotIn("macosx_*", checksum["run"])

        publish = jobs["publish"]
        self.assertEqual(publish["environment"], "sdk-pypi")
        self.assertEqual(publish["permissions"], {"contents": "read", "id-token": "write"})
        download, setup_uv, verify, upload, confirm = publish["steps"]
        self.assertTrue(download["uses"].startswith("actions/download-artifact@"))
        self.assertEqual(download["with"]["artifact-ids"], "${{ needs.attest.outputs.artifact_id }}")
        self.assertTrue(setup_uv["uses"].startswith("astral-sh/setup-uv@"))
        self.assertIs(setup_uv["with"]["enable-cache"], False)
        self.assertEqual(verify["env"]["LC_ALL"], "C")
        self.assertEqual(verify["env"]["EXPECTED_DIGEST"], "${{ needs.attest.outputs.digest }}")
        self.assertEqual(verify["env"]["ATTEMPT"], "${{ needs.attest.outputs.attempt }}")
        self.assertIn("uv run --isolated --no-project --no-build --with packaging==26.4 --python 3.11 python -I -",
                      verify["run"])
        self.assertIn("https://pypi.org/pypi/maple-sdk/json", verify["run"])
        self.assertTrue(upload["uses"].startswith("pypa/gh-action-pypi-publish@"))
        self.assertEqual(upload["id"], "publish")
        self.assertTrue(upload["continue-on-error"])
        self.assertEqual(upload["with"]["packages-dir"], download["with"]["path"])
        self.assertNotIn("password", upload["with"])
        self.assertIn("always()", confirm["if"])
        self.assertIn("steps.publish.outcome != 'skipped'", confirm["if"])
        self.assertIn("https://pypi.org/pypi/maple-sdk/", confirm["run"])
        self.assertNotIn("env", confirm)

    def test_all_actions_are_pinned_and_checkout_cannot_change_source(self):
        for kind in ("npm", "rust", "pypi"):
            for job in workflow(kind)["jobs"].values():
                for step in job["steps"]:
                    self.assertNotIn("${{", step.get("run", ""))
                    if "python3" in step.get("run", ""):
                        self.assertNotRegex(step["run"], r"python3 (?!-I\b)")
                    action = step.get("uses", "")
                    if action:
                        self.assertRegex(action, r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}$")
                    if action.startswith("actions/checkout@"):
                        self.assertIs(step["with"]["persist-credentials"], False)
                        self.assertNotIn("submodules", step["with"])
                        self.assertEqual(step["with"]["ref"], "${{ github.sha }}")
                    if action.startswith("DeterminateSystems/determinate-nix-action@"):
                        self.assertEqual(step["with"]["github-token"], "")

    def test_publishers_only_upload_validated_same_run_artifacts(self):
        for kind, environment, token in (
            ("npm", "sdk-npm", "NPM_BOOTSTRAP_TOKEN"),
            ("rust", "sdk-crates", "CARGO_REGISTRY_TOKEN"),
        ):
            with self.subTest(kind=kind):
                job = workflow(kind)["jobs"]["publish"]
                self.assertEqual(job["environment"], environment)
                self.assertEqual(job["permissions"], {"contents": "read", "id-token": "write"})
                downloads = [step for step in job["steps"] if "download-artifact@" in step.get("uses", "")]
                self.assertEqual(len(downloads), 1)
                self.assertEqual(downloads[0]["with"], {
                    "artifact-ids": "${{ needs.build.outputs.artifact_id }}",
                    "merge-multiple": True,
                    "path": "${{ runner.temp }}/sdk-bundle",
                })
                publication = next(step for step in job["steps"] if step.get("id") == "publish")
                self.assertTrue(publication["continue-on-error"])
                self.assertEqual(set(publication["env"]), {token})
                before = job["steps"][:job["steps"].index(publication)]
                self.assertTrue(any("sdk_publish.py verify" in step.get("run", "") for step in before))
                final = job["steps"][-1]
                self.assertIn("always()", final["if"])
                self.assertIn("steps.publish.outcome != 'skipped'", final["if"])
                self.assertIn("sdk_publish.py confirm", final["run"])
                self.assertNotIn("env", final)
                for step in job["steps"]:
                    for text in strings(step):
                        self.assertNotRegex(text, r"actions/cache@|rust-cache@|nix-installer-action@|\bnpm (?:ci|install)\b|\bbun\b|\bcargo (?:build|test|package|publish)\b")
                    if step is not publication:
                        for text in strings(step):
                            self.assertNotIn("secrets.", text)

    def test_no_workflow_creates_releases_tags_or_write_contents(self):
        for kind in ("npm", "rust", "pypi"):
            config = workflow(kind)
            for text in strings(config):
                self.assertNotRegex(text, r"contents: write|gh release|git (?:push|tag)|releases/latest|softprops/action-gh-release")
            self.assertEqual(config["permissions"], {"contents": "read"})


class NPMPublishCommandTests(unittest.TestCase):
    def run_publish(self, mode, token=""):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        tools = root / "bin"
        tools.mkdir()
        (root / "sdk-bundle").mkdir()
        (root / "sdk-bundle/package.tgz").write_bytes(b"fixture package")
        # A checkout .npmrc must never be used by the privileged npm invocation.
        checkout = root / "checkout"
        checkout.mkdir()
        (checkout / ".npmrc").write_text("registry=https://attacker.invalid/\n")
        (tools / "node").write_text("#!/bin/sh\necho v24.14.0\n")
        (tools / "npm").write_text(
            # Linux Nix sandboxes do not provide /usr/bin/env.
            f"#!{sys.executable}\n"
            "import json, os, pathlib, sys\n"
            "if sys.argv[1:] == ['--version']:\n"
            "    print('11.9.0')\n"
            "    sys.exit(0)\n"
            "config = pathlib.Path(os.environ['NPM_CONFIG_USERCONFIG'])\n"
            "pathlib.Path(os.environ['RESULT']).write_text(json.dumps({\n"
            "  'args': sys.argv[1:], 'cwd': os.getcwd(),\n"
            "  'config': config.read_text(),\n"
            "  'global': os.environ.get('NPM_CONFIG_GLOBALCONFIG'),\n"
            "  'has_auth': bool(os.environ.get('NODE_AUTH_TOKEN')),\n"
            "  'has_bootstrap': 'NPM_BOOTSTRAP_TOKEN' in os.environ,\n"
            "  'has_legacy': 'NPM_TOKEN' in os.environ,\n"
            "}))\n"
        )
        for path in tools.iterdir():
            path.chmod(0o755)
        command = next(step["run"] for step in workflow("npm")["jobs"]["publish"]["steps"]
                       if step.get("id") == "publish")
        result = subprocess.run(["bash", "-c", command], cwd=checkout,
                                env={**os.environ, "PATH": f"{tools}:{os.environ['PATH']}",
                                     "RUNNER_TEMP": str(root), "SDK_MODE": mode,
                                     "NPM_BOOTSTRAP_TOKEN": token, "NODE_AUTH_TOKEN": "ambient-fixture",
                                     "NPM_TOKEN": "ambient-fixture", "RESULT": str(root / "result")},
                                text=True, capture_output=True)
        return result, root

    def test_trusted_mode_uses_no_fallback_token_or_checkout_config(self):
        result, root = self.run_publish("trusted")
        self.assertEqual(result.returncode, 0, result.stderr)
        recorded = json.loads((root / "result").read_text())
        self.assertFalse(recorded["has_auth"])
        self.assertFalse(recorded["has_bootstrap"])
        self.assertFalse(recorded["has_legacy"])
        self.assertEqual(recorded["config"], "")
        self.assertEqual(recorded["global"], "/dev/null")
        self.assertNotEqual(recorded["cwd"], str(root / "checkout"))
        self.assertEqual(recorded["args"], [
            "publish", str(root / "sdk-bundle/package.tgz"), "--ignore-scripts", "--provenance",
            "--access", "public", "--tag", "latest", "--fetch-retries=0",
            "--registry", "https://registry.npmjs.org/",
        ])

    def test_bootstrap_token_is_step_local_and_not_written_to_disk_or_logs(self):
        result, root = self.run_publish("bootstrap", "bootstrap-fixture-value")
        self.assertEqual(result.returncode, 0, result.stderr)
        recorded = json.loads((root / "result").read_text())
        self.assertTrue(recorded["has_auth"])
        self.assertFalse(recorded["has_bootstrap"])
        self.assertEqual(recorded["config"], "//registry.npmjs.org/:_authToken=${NODE_AUTH_TOKEN}\n")
        self.assertNotIn("bootstrap-fixture-value", result.stdout + result.stderr)
        self.assertFalse(list(root.glob("sdk-npm-publish.*")))

    def test_missing_bootstrap_secret_or_invalid_mode_never_invokes_publish(self):
        for mode in ("bootstrap", "anything-else"):
            with self.subTest(mode=mode):
                result, root = self.run_publish(mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((root / "result").exists())


def extract_heredoc(run_script: str) -> str:
    marker = "<<'PY'\n"
    start = run_script.index(marker) + len(marker)
    end = run_script.index("\nPY", start)
    return run_script[start:end] + "\n"


class PyPIPublishScriptTests(unittest.TestCase):
    def _run_embedded(self, source: str, cwd: Path, env: dict, responses: list):
        """Run an embedded PyPI workflow script with urllib.request.urlopen mocked."""
        runner = (
            "import io, json, sys, urllib.error, urllib.request\n"
            "queue = json.loads(sys.argv[1])\n"
            "class FakeResp(io.BytesIO):\n"
            "    def __enter__(self): return self\n"
            "    def __exit__(self, *a): return False\n"
            "def fake_urlopen(url, timeout=30):\n"
            "    item = queue.pop(0) if len(queue) > 1 else queue[0]\n"
            "    if item['status'] >= 400:\n"
            "        raise urllib.error.HTTPError(url, item['status'], 'err', {}, None)\n"
            "    return FakeResp(json.dumps(item['body']).encode())\n"
            "urllib.request.urlopen = fake_urlopen\n"
            "exec(compile(sys.argv[2], '<workflow>', 'exec'), {'__name__': '__main__'})\n"
        )
        return subprocess.run(
            [sys.executable, "-c", runner, json.dumps(responses), source],
            cwd=cwd,
            env={**os.environ, **env},
            capture_output=True,
            text=True,
        )

    def test_pypi_non_musl_build_passes_auditwheel_check_for_every_target(self):
        build_job = workflow("pypi")["jobs"]["build"]
        non_musl_rows = [
            row for row in build_job["strategy"]["matrix"]["include"]
            if row.get("compatibility") != "musllinux_1_2"
        ]
        self.assertEqual(len(non_musl_rows), 5)
        build_step = next(
            step for step in build_job["steps"]
            if step.get("if") == "matrix.compatibility != 'musllinux_1_2'" and "maturin build" in step.get("run", "")
        )
        bash = shutil.which("bash") or "bash"

        for row in non_musl_rows:
            with self.subTest(target=row["target"]), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                tools = root / "bin"
                tools.mkdir()
                log_path = root / "invocations.jsonl"
                uv_stub = tools / "uv"
                uv_stub.write_text(
                    f"#!{sys.executable}\n"
                    "import json, os, pathlib, sys\n"
                    "log = pathlib.Path(os.environ['LOG_PATH'])\n"
                    "with log.open('a') as f:\n"
                    "    f.write(json.dumps({'tool': 'uv', 'args': sys.argv[1:]}) + '\\n')\n"
                    "if sys.argv[1:2] == ['venv']:\n"
                    "    venv = pathlib.Path(sys.argv[-1]) / 'bin'\n"
                    "    venv.mkdir(parents=True, exist_ok=True)\n"
                    "    maturin = venv / 'maturin'\n"
                    "    maturin.write_text(\n"
                    f"        '#!{sys.executable}\\n'\n"
                    "        'import json, os, pathlib, sys\\n'\n"
                    "        'with pathlib.Path(os.environ[\"LOG_PATH\"]).open(\"a\") as f:\\n'\n"
                    "        '    f.write(json.dumps({\"tool\": \"maturin\", \"args\": sys.argv[1:], '\n"
                    "        '\"macos_min\": os.environ.get(\"MACOSX_DEPLOYMENT_TARGET\")}) + \"\\\\n\")\\n'\n"
                    "    )\n"
                    "    maturin.chmod(0o755)\n"
                )
                uv_stub.chmod(0o755)
                env = {
                    **os.environ,
                    "PATH": f"{tools}{os.pathsep}{os.environ['PATH']}",
                    "LOG_PATH": str(log_path),
                    "RUSTUP_TOOLCHAIN": "1.94.1",
                    "TARGET": row["target"],
                    "COMPATIBILITY": row.get("compatibility", ""),
                    "MACOS_MIN": row.get("macosx_deployment_target", ""),
                }
                env.pop("MACOSX_DEPLOYMENT_TARGET", None)
                result = subprocess.run([bash, "-c", build_step["run"]], cwd=root, env=env,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                records = [json.loads(line) for line in log_path.read_text().splitlines()]
                maturin_calls = [r for r in records if r["tool"] == "maturin"]
                self.assertEqual(len(maturin_calls), 1)
                args = maturin_calls[0]["args"]
                self.assertIn("--auditwheel", args)
                self.assertEqual(args[args.index("--auditwheel") + 1], "check")
                self.assertEqual(args[args.index("--target") + 1], row["target"])
                if row["target"].endswith("-apple-darwin"):
                    self.assertEqual(maturin_calls[0]["macos_min"], "11.0")
                else:
                    self.assertIsNone(maturin_calls[0]["macos_min"])
                if row.get("compatibility"):
                    self.assertIn("--zig", args)
                    self.assertEqual(args[args.index("--compatibility") + 1], row["compatibility"])
                else:
                    self.assertNotIn("--zig", args)

    def test_pypi_pre_and_post_test_wheel_digest_binding(self):
        build_steps = workflow("pypi")["jobs"]["build"]["steps"]
        record_step = next(step for step in build_steps if step.get("id") == "built_wheel")
        confirm_step = next(
            step for step in build_steps
            if step.get("env", {}).get("EXPECTED_SHA256") == "${{ steps.built_wheel.outputs.sha256 }}"
        )
        record_src = extract_heredoc(record_step["run"])
        confirm_src = extract_heredoc(confirm_step["run"])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = root / "dist"
            dist.mkdir()
            wheel_name = "maple_sdk-0.1.0-cp311-abi3-macosx_11_0_arm64.whl"
            wheel_bytes = b"built-wheel-bytes"
            (dist / wheel_name).write_bytes(wheel_bytes)
            gh_output = root / "github_output"

            rec = subprocess.run(
                [sys.executable, "-I", "-c", record_src],
                cwd=root,
                env={**os.environ, "SDK_VERSION": "0.1.0", "GITHUB_OUTPUT": str(gh_output)},
                capture_output=True, text=True,
            )
            self.assertEqual(rec.returncode, 0, rec.stderr)
            outputs = dict(line.split("=", 1) for line in gh_output.read_text().splitlines())
            self.assertEqual(outputs["wheel"], wheel_name)
            self.assertEqual(outputs["sha256"], hashlib.sha256(wheel_bytes).hexdigest())

            # Unchanged wheel passes post-test verification.
            ok = subprocess.run(
                [sys.executable, "-I", "-c", confirm_src],
                cwd=root,
                env={**os.environ, "EXPECTED_WHEEL": outputs["wheel"], "EXPECTED_SHA256": outputs["sha256"]},
                capture_output=True, text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)

            # Mutated wheel bytes fail post-test verification.
            (dist / wheel_name).write_bytes(b"tampered-wheel-bytes")
            tampered = subprocess.run(
                [sys.executable, "-I", "-c", confirm_src],
                cwd=root,
                env={**os.environ, "EXPECTED_WHEEL": outputs["wheel"], "EXPECTED_SHA256": outputs["sha256"]},
                capture_output=True, text=True,
            )
            self.assertNotEqual(tampered.returncode, 0)
            self.assertIn("digest changed", tampered.stderr)

            # Extra file added to dist/ fails post-test verification.
            (dist / wheel_name).write_bytes(wheel_bytes)
            (dist / "extra.whl").write_bytes(b"extra")
            extra = subprocess.run(
                [sys.executable, "-I", "-c", confirm_src],
                cwd=root,
                env={**os.environ, "EXPECTED_WHEEL": outputs["wheel"], "EXPECTED_SHA256": outputs["sha256"]},
                capture_output=True, text=True,
            )
            self.assertNotEqual(extra.returncode, 0)
            (dist / "extra.whl").unlink()

            # Symlinked wheel fails both pre-test recording and post-test verification.
            real = root / "real.whl"
            real.write_bytes(wheel_bytes)
            (dist / wheel_name).unlink()
            (dist / wheel_name).symlink_to(real)
            for src, env in (
                (record_src, {"SDK_VERSION": "0.1.0", "GITHUB_OUTPUT": str(gh_output)}),
                (confirm_src, {"EXPECTED_WHEEL": outputs["wheel"], "EXPECTED_SHA256": outputs["sha256"]}),
            ):
                res = subprocess.run([sys.executable, "-I", "-c", src], cwd=root,
                                     env={**os.environ, **env}, capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0)

    def test_pypi_attest_enforces_one_to_one_target_to_wheel_identity(self):
        verify_step = next(step for step in workflow("pypi")["jobs"]["attest"]["steps"] if step.get("id") == "verify")
        source = extract_heredoc(verify_step["run"])
        mapping = {
            "aarch64-apple-darwin": "macosx_11_0_arm64",
            "x86_64-apple-darwin": "macosx_11_0_x86_64",
            "x86_64-pc-windows-msvc": "win_amd64",
            "x86_64-unknown-linux-gnu": "manylinux_2_28_x86_64",
            "aarch64-unknown-linux-gnu": "manylinux_2_28_aarch64",
            "x86_64-unknown-linux-musl": "musllinux_1_2_x86_64",
            "aarch64-unknown-linux-musl": "musllinux_1_2_aarch64",
        }
        base_env = {
            **os.environ,
            "SDK_VERSION": "0.1.0",
            "GITHUB_RUN_ID": "424242",
            "GITHUB_RUN_ATTEMPT": "2",
        }

        def populate(root: Path, overrides=None):
            artifacts = root / "artifacts"
            artifacts.mkdir()
            overrides = overrides or {}
            for target, platform in mapping.items():
                target_dir = artifacts / f"sdk-wheel-424242-2-{target}"
                target_dir.mkdir()
                files = overrides.get(target, [(f"maple_sdk-0.1.0-cp311-abi3-{platform}.whl", f"bytes-{target}".encode())])
                for name, data in files:
                    (target_dir / name).write_bytes(data)

        # Valid 1:1 target -> wheel set stages all 7 wheels into dist/.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            populate(root)
            res = subprocess.run([sys.executable, "-I", "-c", source], cwd=root, env=base_env,
                                 capture_output=True, text=True)
            self.assertEqual(res.returncode, 0, res.stderr)
            staged = sorted(p.name for p in (root / "dist").iterdir())
            self.assertEqual(len(staged), 7)
            for target, platform in mapping.items():
                self.assertEqual((root / "dist" / f"maple_sdk-0.1.0-cp311-abi3-{platform}.whl").read_bytes(),
                                 f"bytes-{target}".encode())

        # Swapped wheels between two targets fail 1:1 identity check.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            populate(root, overrides={
                "aarch64-apple-darwin": [("maple_sdk-0.1.0-cp311-abi3-win_amd64.whl", b"swapped")],
                "x86_64-pc-windows-msvc": [("maple_sdk-0.1.0-cp311-abi3-macosx_11_0_arm64.whl", b"swapped")],
            })
            res = subprocess.run([sys.executable, "-I", "-c", source], cwd=root, env=base_env,
                                 capture_output=True, text=True)
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("must contain only", res.stderr)

        # Extra file inside a target artifact fails.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            populate(root, overrides={
                "x86_64-pc-windows-msvc": [
                    ("maple_sdk-0.1.0-cp311-abi3-win_amd64.whl", b"ok"),
                    ("maple_sdk-0.1.0-cp311-abi3-macosx_11_0_arm64.whl", b"injected"),
                ],
            })
            res = subprocess.run([sys.executable, "-I", "-c", source], cwd=root, env=base_env,
                                 capture_output=True, text=True)
            self.assertNotEqual(res.returncode, 0)

        # Extra unexpected artifact directory fails.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            populate(root)
            (root / "artifacts" / "sdk-wheel-424242-2-unexpected-target").mkdir()
            res = subprocess.run([sys.executable, "-I", "-c", source], cwd=root, env=base_env,
                                 capture_output=True, text=True)
            self.assertNotEqual(res.returncode, 0)

        # Wrong run attempt prefix fails.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            populate(root)
            res = subprocess.run([sys.executable, "-I", "-c", source], cwd=root,
                                 env={**base_env, "GITHUB_RUN_ATTEMPT": "3"},
                                 capture_output=True, text=True)
            self.assertNotEqual(res.returncode, 0)

        # Symlink wheel fails.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            populate(root)
            target_wheel = root / "artifacts" / "sdk-wheel-424242-2-aarch64-apple-darwin" / "maple_sdk-0.1.0-cp311-abi3-macosx_11_0_arm64.whl"
            external = root / "external.whl"
            external.write_bytes(b"external")
            target_wheel.unlink()
            target_wheel.symlink_to(external)
            res = subprocess.run([sys.executable, "-I", "-c", source], cwd=root, env=base_env,
                                 capture_output=True, text=True)
            self.assertNotEqual(res.returncode, 0)

    def test_pypi_confirm_verifies_exact_digests_and_retries_404(self):
        confirm_step = workflow("pypi")["jobs"]["publish"]["steps"][-1]
        source = extract_heredoc(confirm_step["run"])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = root / "dist"
            dist.mkdir()
            wheels = []
            for idx in range(7):
                name = f"maple_sdk-0.1.0-cp311-abi3-plat{idx}.whl"
                data = f"wheel-{idx}".encode()
                (dist / name).write_bytes(data)
                wheels.append({"filename": name, "digests": {"sha256": hashlib.sha256(data).hexdigest()}})

            env = {
                "SDK_VERSION": "0.1.0",
                "PYPI_CONFIRM_TIMEOUT_S": "0.2",
                "PYPI_CONFIRM_INTERVAL_S": "0.01",
            }
            # Initial 404 followed by matching 7 wheels succeeds.
            ok = self._run_embedded(source, root, env, [
                {"status": 404},
                {"status": 200, "body": {"info": {"name": "maple-sdk", "version": "0.1.0"}, "urls": wheels}},
            ])
            self.assertEqual(ok.returncode, 0, ok.stderr)

            # Mismatched digest fails immediately.
            bad_wheels = [dict(w) for w in wheels]
            bad_wheels[0] = {"filename": wheels[0]["filename"], "digests": {"sha256": "0" * 64}}
            bad = self._run_embedded(source, root, env, [
                {"status": 200, "body": {"info": {"name": "maple-sdk", "version": "0.1.0"}, "urls": bad_wheels}},
            ])
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("mismatched", bad.stderr)

            # Extra unexpected wheel fails immediately.
            extra = self._run_embedded(source, root, env, [
                {"status": 200, "body": {
                    "info": {"name": "maple-sdk", "version": "0.1.0"},
                    "urls": wheels + [{"filename": "maple_sdk-0.1.0.tar.gz", "digests": {"sha256": "a" * 64}}],
                }},
            ])
            self.assertNotEqual(extra.returncode, 0)
            self.assertIn("extra", extra.stderr)

            # Partial upload (missing wheel) fails after timeout.
            partial = self._run_embedded(source, root, env, [
                {"status": 200, "body": {"info": {"name": "maple-sdk", "version": "0.1.0"}, "urls": wheels[:-1]}},
            ])
            self.assertNotEqual(partial.returncode, 0)
            self.assertIn("missing", partial.stderr)

    def test_pypi_validate_and_publish_recheck_reject_pep440_history_conflicts(self):
        try:
            import packaging.version  # noqa: F401
        except ImportError:
            self.skipTest("packaging not installed in this Python")

        jobs = workflow("pypi")["jobs"]
        validate_run = next(step["run"] for step in jobs["validate"]["steps"] if "run" in step)
        publish_verify_run = next(
            step["run"] for step in jobs["publish"]["steps"]
            if "https://pypi.org/pypi/maple-sdk/json" in step.get("run", "")
        )
        scripts = (
            ("validate", extract_heredoc(validate_run)),
            ("publish", extract_heredoc(publish_verify_run)),
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "pyproject.toml").write_text('[project]\nname = "maple-sdk"\nversion = "0.1.0"\n')
            (root / "Cargo.toml").write_text('[package]\nname = "maple-sdk-python"\nversion = "0.1.0"\n')

            for stage, source in scripts:
                for label, resp, expect_ok in (
                    ("first-release-404", {"status": 404}, True),
                    ("older-stable-0.0.9", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.0.9": []}}}, True),
                    ("older-post-0.0.9.post1", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.0.9.post1": []}}}, True),
                    ("prerelease-before-stable", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.1.0rc1": []}}}, True),
                    ("future-prerelease-only", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.2.0a1": []}}}, True),
                    ("dev-release-only", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.1.0.dev1": []}}}, True),
                    ("equivalent-two-part-0.1", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.1": []}}}, False),
                    ("equivalent-four-part-0.1.0.0", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.1.0.0": []}}}, False),
                    ("higher-two-part-0.2", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.2": []}}}, False),
                    ("post-release-0.1.0.post1", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.1.0.post1": []}}}, False),
                    ("same-0.1.0", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"0.1.0": []}}}, False),
                    ("epoch-1!0.0.1", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"1!0.0.1": []}}}, False),
                    ("non-pep440", {"status": 200, "body": {"info": {"name": "maple-sdk"}, "releases": {"not-a-version": []}}}, False),
                    ("http-500", {"status": 500}, False),
                    ("unexpected-project", {"status": 200, "body": {"info": {"name": "other-sdk"}, "releases": {}}}, False),
                ):
                    with self.subTest(stage=stage, case=label):
                        res = self._run_embedded(source, root, {"SDK_VERSION": "0.1.0"}, [resp])
                        self.assertEqual(res.returncode == 0, expect_ok,
                                         f"{stage}/{label}: stdout={res.stdout} stderr={res.stderr}")

            # Publish pre-upload re-check also rejects non-stable SDK_VERSION without source checkout.
            res = self._run_embedded(scripts[1][1], root, {"SDK_VERSION": "0.1.0rc1"}, [{"status": 404}])
            self.assertNotEqual(res.returncode, 0)


if __name__ == "__main__":
    unittest.main()
