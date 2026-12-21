#!/usr/bin/env python3
"""Tests for refresh_embedded_release_bundles.sh and scripts/ci/verify_release_bundle.ts.

Drives the real Bash script offline against temporary repository trees with
stubbed curl/bun binaries on PATH. RealVerifierTests drives the real bun
verifier wrapper against the signed fixture bundle when bun and
sdk/node_modules are present.
"""

from __future__ import annotations

import base64
import hashlib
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
SCRIPT = SCRIPT_DIR / "refresh_embedded_release_bundles.sh"
ROOT = SCRIPT.resolve().parents[2]

TS_DIR = Path("sdk/src/lib/releaseEvidence/published")
RUST_DIR = Path("sdk/rust/assets/release")
PCR_FILES = {
    "development": Path("services/opensecret/pcrDev.json"),
    "production": Path("services/opensecret/pcrProd.json"),
}
ATTESTATION_URLS = {
    "development": "https://attestations-dev.maple.ai",
    "production": "https://attestations.maple.ai",
}

DEV = {"PCR0": "11" * 48, "PCR1": "12" * 48, "PCR2": "13" * 48}
PROD = {"PCR0": "21" * 48, "PCR1": "22" * 48, "PCR2": "23" * 48}
DEV_NEXT = {"PCR0": "41" * 48, "PCR1": "42" * 48, "PCR2": "43" * 48}

FIXTURE_BUNDLE = ROOT / "sdk" / "test" / "fixtures" / "published" / "dev-b422d5fc.sigstore.json"
FIXTURE_TRIPLE = {
    "PCR0": "b422d5fcb25929a1b76f0eb8aa10c26a78c635a86a58039b48f22eb0dc4dc6f8ae6e646aa2fbbc57db756e6f06cad3dc",
    "PCR1": "e83dc536d4cf82daf0e0821e7fdbddf25cd76090602cb67bef7c9d5ab2914417ee6a94bd0c9c1e7ed15a3c3c3bfcc0a3",
    "PCR2": "57b7e86919f571beff7539cb8643baafe81ec9f2ffb3434d683268978675a664e0d043dead3367aba14a5d2814a4be97",
}


def expected_relative_paths(environment: str) -> set[str]:
    name = f"{environment}.sigstore.json"
    return {
        str(TS_DIR / name),
        str(TS_DIR / f"{name}.sha256"),
        str(TS_DIR / f"{environment}.pcr0"),
        str(RUST_DIR / environment / name),
        str(RUST_DIR / environment / f"{name}.sha256"),
        str(RUST_DIR / environment / f"{environment}.pcr0"),
    }


def fake_bundle(environment: str, triple: dict[str, str]) -> bytes:
    statement = {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": "image.eif", "digest": {"sha256": "ab" * 32}}],
        "predicateType": "https://maple.ai/attestations/enclave-release/v1",
        "predicate": {
            "environment": environment,
            "measurements": dict(triple),
        },
    }
    payload = base64.b64encode(json.dumps(statement).encode()).decode()
    bundle = {
        "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
        "verificationMaterial": {},
        "dsseEnvelope": {
            "payloadType": "application/vnd.in-toto+json",
            "payload": payload,
            "signatures": [{"sig": "c2ln"}],
        },
    }
    return json.dumps(bundle).encode()


def write_pcr_files(root: Path, dev=DEV, prod=PROD) -> None:
    for environment, triple in (("development", dev), ("production", prod)):
        path = root / PCR_FILES[environment]
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"HashAlgorithm": "Sha384 { ... }", **triple}))


def write_embedded(root: Path, environment: str, triple: dict[str, str]) -> bytes:
    bundle = fake_bundle(environment, triple)
    digest = hashlib.sha256(bundle).hexdigest()
    filename = f"{environment}.sigstore.json"
    for directory in (root / TS_DIR, root / RUST_DIR / environment):
        directory.mkdir(parents=True, exist_ok=True)
        (directory / filename).write_bytes(bundle)
        (directory / f"{filename}.sha256").write_text(f"{digest}  {filename}\n")
        (directory / f"{environment}.pcr0").write_text(triple["PCR0"] + "\n")
    return bundle


def snapshot(root: Path) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    for base in (root / "sdk", root / "services"):
        if not base.exists():
            continue
        for path in base.rglob("*"):
            if path.is_file():
                files[str(path.relative_to(root))] = path.read_bytes()
    return files


def make_stub_curl(bin_dir: Path, config_path: Path, log_path: Path) -> None:
    stub = bin_dir / "curl"
    stub.write_text(f"""#!{sys.executable}
import base64, json, sys
from pathlib import Path

config = json.loads(Path({str(config_path)!r}).read_text())
args = sys.argv[1:]
url = args[-1]
out_path = Path(args[args.index("-o") + 1])
with Path({str(log_path)!r}).open("a", encoding="utf-8") as handle:
    handle.write(json.dumps({{"url": url, "args": args}}) + "\\n")

# Assert curl transport flags stay locked down: no -L/--location, HTTPS only, size cap, timeout.
assert "-L" not in args and "--location" not in args, f"redirects must not be followed: {{args}}"
assert "--proto" in args and args[args.index("--proto") + 1] == "=https", args
assert "--max-filesize" in args and int(args[args.index("--max-filesize") + 1]) == 262144, args
assert "--max-time" in args, args

entry = config.get(url) or config.get("*")
if entry is None:
    print(f"stub curl: unexpected url {{url}}", file=sys.stderr)
    sys.exit(22)
if entry.get("exit_code", 0) != 0:
    print(entry.get("stderr", "network error"), file=sys.stderr)
    sys.exit(entry["exit_code"])
out_path.write_bytes(base64.b64decode(entry["body_b64"]))
sys.stdout.write(str(entry.get("status", 200)))
""")
    stub.chmod(stub.stat().st_mode | stat.S_IEXEC)


def make_stub_bun(bin_dir: Path, config_path: Path, log_path: Path) -> None:
    stub = bin_dir / "bun"
    stub.write_text(f"""#!{sys.executable}
import base64, binascii, json, sys
from pathlib import Path

config = json.loads(Path({str(config_path)!r}).read_text()) if Path({str(config_path)!r}).exists() else {{}}
args = sys.argv[1:]
bundle_path = Path(args[args.index("--bundle") + 1])
environment = args[args.index("--environment") + 1]
measurements = {{
    "PCR0": args[args.index("--pcr0") + 1],
    "PCR1": args[args.index("--pcr1") + 1],
    "PCR2": args[args.index("--pcr2") + 1],
}}
with Path({str(log_path)!r}).open("a", encoding="utf-8") as handle:
    handle.write(json.dumps({{"environment": environment, "measurements": measurements}}) + "\\n")

fail_env = config.get("fail_env")
if fail_env in ("*", environment):
    print(config.get("fail_message", "injected rejection"), file=sys.stderr)
    sys.exit(1)

try:
    content = json.loads(bundle_path.read_bytes().decode("utf-8"))
    payload = base64.b64decode(content["dsseEnvelope"]["payload"], validate=True)
    predicate = json.loads(payload)["predicate"]
    env_ok = predicate["environment"] == environment
    pcr_ok = predicate["measurements"] == measurements
except (ValueError, KeyError, UnicodeDecodeError, binascii.Error) as error:
    print(f"unreadable bundle: {{error}}", file=sys.stderr)
    sys.exit(1)

if not env_ok:
    print("statement environment mismatch", file=sys.stderr)
    sys.exit(1)
if not pcr_ok:
    print("statement measurements mismatch", file=sys.stderr)
    sys.exit(1)

print(json.dumps({{"ok": True, "commit": "abc123", "buildRunId": "1", "buildRunAttempt": 1, "logIndex": "42"}}))
""")
    stub.chmod(stub.stat().st_mode | stat.S_IEXEC)


class RefreshScriptTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.base = Path(self.temporary.name)
        self.root = self.base / "repo"
        self.bin_dir = self.base / "bin"
        self.bin_dir.mkdir()
        self.curl_cfg = self.base / "curl.json"
        self.curl_log = self.base / "curl.jsonl"
        self.bun_cfg = self.base / "bun.json"
        self.bun_log = self.base / "bun.jsonl"
        make_stub_curl(self.bin_dir, self.curl_cfg, self.curl_log)
        make_stub_bun(self.bin_dir, self.bun_cfg, self.bun_log)

        write_pcr_files(self.root)
        write_embedded(self.root, "development", DEV)
        write_embedded(self.root, "production", PROD)

    def tearDown(self):
        self.temporary.cleanup()

    def run_script(self, *args: str, extra_bin: Path | None = None) -> tuple[int, str]:
        path_entries = [str(extra_bin)] if extra_bin else []
        path_entries.extend([str(self.bin_dir), os.environ["PATH"]])
        env = {**os.environ, "PATH": ":".join(path_entries)}
        res = subprocess.run(
            ["bash", str(SCRIPT), *args, "--root", str(self.root)],
            cwd=self.root,
            env=env,
            capture_output=True,
            text=True,
        )
        return res.returncode, res.stdout + res.stderr

    def set_curl_responses(self, mapping: dict[str, dict]) -> None:
        self.curl_cfg.write_text(json.dumps(mapping))

    def set_default_curl_for_disk(self) -> None:
        mapping = {}
        for name, base_url in ATTESTATION_URLS.items():
            doc = json.loads((self.root / PCR_FILES[name]).read_text())
            triple = {k: doc[k] for k in ("PCR0", "PCR1", "PCR2")}
            body = fake_bundle(name, triple)
            mapping[f"{base_url}/{triple['PCR0']}.json"] = {
                "status": 200,
                "body_b64": base64.b64encode(body).decode("ascii"),
            }
        self.set_curl_responses(mapping)

    def curl_calls(self) -> list[dict]:
        if not self.curl_log.exists():
            return []
        return [json.loads(line) for line in self.curl_log.read_text().splitlines() if line.strip()]

    def bun_calls(self) -> list[dict]:
        if not self.bun_log.exists():
            return []
        return [json.loads(line) for line in self.bun_log.read_text().splitlines() if line.strip()]

    # --check tests
    def test_check_passes_when_consistent(self):
        code, output = self.run_script("--check")
        self.assertEqual(code, 0, output)
        self.assertIn("up to date", output)

    def test_check_reports_stale_development(self):
        write_pcr_files(self.root, dev=DEV_NEXT, prod=PROD)
        code, output = self.run_script("--check")
        self.assertEqual(code, 1)
        self.assertIn("development", output)
        self.assertIn("stale: embedded PCR0", output)
        self.assertIn("just refresh-embedded-release-bundles", output)

    def test_check_reports_stale_production(self):
        write_pcr_files(self.root, dev=DEV, prod=DEV_NEXT)
        code, output = self.run_script("--check")
        self.assertEqual(code, 1)
        self.assertIn("production", output)
        self.assertIn("stale: embedded PCR0", output)

    def test_check_fails_when_typescript_pin_mismatches(self):
        (self.root / TS_DIR / "development.sigstore.json.sha256").write_text(
            "0" * 64 + "  development.sigstore.json\n"
        )
        code, output = self.run_script("--check", "--env", "dev")
        self.assertEqual(code, 1)
        self.assertIn("TypeScript bundle does not match", output)

    def test_check_fails_when_rust_pin_mismatches(self):
        (self.root / RUST_DIR / "production" / "production.sigstore.json.sha256").write_text(
            "0" * 64 + "  production.sigstore.json\n"
        )
        code, output = self.run_script("--check", "--env", "prod")
        self.assertEqual(code, 1)
        self.assertIn("Rust bundle does not match", output)

    def test_check_fails_when_sdks_diverge(self):
        rust_bundle = self.root / RUST_DIR / "development" / "development.sigstore.json"
        rust_bundle.write_bytes(rust_bundle.read_bytes() + b" ")
        rust_pin = self.root / RUST_DIR / "development" / "development.sigstore.json.sha256"
        rust_pin.write_text(f"{hashlib.sha256(rust_bundle.read_bytes()).hexdigest()}  development.sigstore.json\n")
        code, output = self.run_script("--check")
        self.assertEqual(code, 1)
        self.assertIn("embedded bundles differ", output)

    def test_check_fails_when_sidecar_disagrees_with_bundle(self):
        (self.root / TS_DIR / "development.pcr0").write_text("ff" * 48 + "\n")
        code, output = self.run_script("--check", "--env", "dev")
        self.assertEqual(code, 1)
        self.assertIn(".pcr0", output)

    def test_check_fails_when_files_are_missing(self):
        (self.root / RUST_DIR / "production" / "production.pcr0").unlink()
        code, output = self.run_script("--check", "--env", "prod")
        self.assertEqual(code, 1)
        self.assertIn("missing", output)

    # --refresh tests
    def test_refresh_writes_both_sdks_and_then_check_passes(self):
        write_pcr_files(self.root, dev=DEV_NEXT, prod=PROD)
        self.set_default_curl_for_disk()
        code, output = self.run_script("--refresh")
        self.assertEqual(code, 0, output)
        bundle = fake_bundle("development", DEV_NEXT)
        for directory in (self.root / TS_DIR, self.root / RUST_DIR / "development"):
            self.assertEqual((directory / "development.sigstore.json").read_bytes(), bundle)
            self.assertEqual(
                (directory / "development.sigstore.json.sha256").read_text(),
                f"{hashlib.sha256(bundle).hexdigest()}  development.sigstore.json\n",
            )
            self.assertEqual((directory / "development.pcr0").read_text(), DEV_NEXT["PCR0"] + "\n")
        self.assertEqual(
            [c["url"] for c in self.curl_calls()],
            [
                f"https://attestations-dev.maple.ai/{DEV_NEXT['PCR0']}.json",
                f"https://attestations.maple.ai/{PROD['PCR0']}.json",
            ],
        )
        self.assertEqual(
            [(c["environment"], c["measurements"]) for c in self.bun_calls()],
            [("development", DEV_NEXT), ("production", PROD)],
        )
        code, output = self.run_script("--check")
        self.assertEqual(code, 0, output)

    def test_refresh_env_flag_limits_scope(self):
        write_pcr_files(self.root, dev=DEV_NEXT, prod=PROD)
        before = snapshot(self.root)
        self.set_default_curl_for_disk()
        code, output = self.run_script("--refresh", "--env", "dev")
        self.assertEqual(code, 0, output)
        self.assertEqual(len(self.curl_calls()), 1)
        for rel in expected_relative_paths("production"):
            self.assertEqual((self.root / rel).read_bytes(), before[rel], rel)

    def test_refresh_leaves_everything_untouched_when_second_env_fails_verification(self):
        write_pcr_files(self.root, dev=DEV_NEXT, prod=PROD)
        before = snapshot(self.root)
        self.set_default_curl_for_disk()
        self.bun_cfg.write_text(json.dumps({"fail_env": "production"}))
        code, output = self.run_script("--refresh")
        self.assertEqual(code, 1)
        self.assertIn("no files were changed", output)
        self.assertEqual(snapshot(self.root), before)

    def test_refresh_rejects_redirects_http_errors_timeouts_bom_oversize_empty_and_bad_utf8(self):
        write_pcr_files(self.root, dev=DEV_NEXT, prod=PROD)
        before = snapshot(self.root)
        cases = (
            ("redirect 302", {"status": 302, "body_b64": ""}, "redirect"),
            ("http 500", {"status": 500, "body_b64": ""}, "HTTP 500"),
            ("curl timeout", {"exit_code": 28, "stderr": "Operation timed out"}, "Operation timed out"),
            ("empty body", {"status": 200, "body_b64": ""}, "empty body"),
            ("oversized body", {"status": 200, "body_b64": base64.b64encode(b"x" * 262145).decode("ascii")}, "exceeds 262144"),
            ("utf8 bom", {"status": 200, "body_b64": base64.b64encode(b"\xef\xbb\xbf{}").decode("ascii")}, "byte order mark"),
            ("invalid utf8", {"status": 200, "body_b64": base64.b64encode(fake_bundle("development", DEV_NEXT) + b"\xff\xfe").decode("ascii")}, "UTF-8"),
        )
        for label, response, expected_msg in cases:
            with self.subTest(case=label):
                self.set_curl_responses({"*": response})
                code, output = self.run_script("--refresh", "--env", "dev")
                self.assertEqual(code, 1, output)
                self.assertIn(expected_msg, output)
                self.assertIn("no files were changed", output)
                self.assertEqual(snapshot(self.root), before)

    def test_failed_mv_cleans_up_all_tmp_files_and_retry_succeeds(self):
        write_pcr_files(self.root, dev=DEV_NEXT, prod=PROD)
        self.set_default_curl_for_disk()
        mv_dir = self.base / "mv_stub"
        mv_dir.mkdir()
        counter_file = self.base / "mv_count"
        real_mv = shutil.which("mv")
        mv_stub = mv_dir / "mv"
        mv_stub.write_text(f"""#!{sys.executable}
import os, sys
from pathlib import Path
counter = Path({str(counter_file)!r})
n = int(counter.read_text()) + 1 if counter.exists() else 1
counter.write_text(str(n))
if n == 2:
    print("injected mv failure", file=sys.stderr)
    sys.exit(1)
os.execv({real_mv!r}, [{real_mv!r}, *sys.argv[1:]])
""")
        mv_stub.chmod(mv_stub.stat().st_mode | stat.S_IEXEC)

        code, output = self.run_script("--refresh", extra_bin=mv_dir)
        self.assertEqual(code, 1)
        self.assertIn("could not publish", output)
        self.assertEqual(list(self.root.rglob("*.tmp")), [])

        code, output = self.run_script("--refresh")
        self.assertEqual(code, 0, output)
        self.assertEqual(list(self.root.rglob("*.tmp")), [])
        code, _ = self.run_script("--check")
        self.assertEqual(code, 0)


def verifier_available() -> bool:
    if shutil.which("bun") is None:
        return False
    return (ROOT / "sdk" / "node_modules" / "@freedomofpress" / "sigstore-browser").is_dir()


@unittest.skipUnless(verifier_available(), "needs bun and an installed sdk/node_modules")
class RealVerifierTests(unittest.TestCase):
    """Drives scripts/ci/verify_release_bundle.ts via bun against the real signed fixture."""

    def verify(self, bundle: bytes, environment: str, triple: dict[str, str]) -> subprocess.CompletedProcess[str]:
        key = ROOT / "scripts/ci/opensecret-release" / ("dev-signing-key.pem" if environment == "development" else "prod-signing-key.pem")
        with tempfile.NamedTemporaryFile(prefix="maple-test-bundle-", suffix=".json") as handle:
            handle.write(bundle)
            handle.flush()
            return subprocess.run(
                [
                    "bun", str(ROOT / "scripts/ci/verify_release_bundle.ts"),
                    "--bundle", handle.name,
                    "--environment", environment,
                    "--key", str(key),
                    "--trusted-root", str(ROOT / "scripts/ci/opensecret-release/trusted_root.json"),
                    "--pcr0", triple["PCR0"],
                    "--pcr1", triple["PCR1"],
                    "--pcr2", triple["PCR2"],
                ],
                cwd=ROOT,
                capture_output=True,
                text=True,
            )

    def test_accepts_the_signed_fixture_bundle(self):
        res = self.verify(FIXTURE_BUNDLE.read_bytes(), "development", FIXTURE_TRIPLE)
        self.assertEqual(res.returncode, 0, res.stderr)
        result = json.loads(res.stdout)
        self.assertTrue(result["ok"])
        self.assertEqual(result["environment"], "development")

    def test_rejects_the_dev_bundle_under_the_production_key(self):
        res = self.verify(FIXTURE_BUNDLE.read_bytes(), "production", FIXTURE_TRIPLE)
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("dsse-signature-invalid", res.stderr + res.stdout)

    def test_rejects_each_changed_measurement(self):
        bundle = FIXTURE_BUNDLE.read_bytes()
        for pcr in ("PCR0", "PCR1", "PCR2"):
            with self.subTest(pcr=pcr):
                triple = dict(FIXTURE_TRIPLE)
                triple[pcr] = ("0" if triple[pcr][0] != "0" else "1") + triple[pcr][1:]
                res = self.verify(bundle, "development", triple)
                self.assertNotEqual(res.returncode, 0)
                self.assertIn("statement-measurement-mismatch", res.stderr + res.stdout)

    def test_rejects_a_bundle_that_is_not_valid_utf8(self):
        probe = b'{"x-probe":"\xff\xfe",' + FIXTURE_BUNDLE.read_bytes()[1:]
        res = self.verify(probe, "development", FIXTURE_TRIPLE)
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("not valid UTF-8", res.stderr + res.stdout)


if __name__ == "__main__":
    unittest.main()
