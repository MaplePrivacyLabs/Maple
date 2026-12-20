import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import unittest

import publish
import verify


def _generate_keypair(directory):
    secret = Path(directory, "test.key")
    public = Path(directory, "test.pub")
    subprocess.run(
        ["minisign", "-G", "-W", "-s", str(secret), "-p", str(public)],
        stdin=subprocess.DEVNULL, capture_output=True, check=True,
    )
    pub_key = public.read_text().splitlines()[1].strip()
    return str(secret), pub_key


def _build_fixture(version, build, sha, secret_key, pub_key, tmp_dir):
    routes = {}
    redirects = {}
    release_prefix = f"/agent/stable/releases/{version}/"
    common = {
        "product": "maple-agent",
        "channel": "stable",
        "version": version,
        "build": build,
        "source_sha": sha,
        "pub_date": "2026-12-20T02:20:00Z",
        "notes": "Test release notes.",
    }

    for platform, format_, envelope_name, pointer, target, suffix, download_key, download_suffix in publish.FEEDS:
        records = []
        for wanted in (suffix, download_suffix):
            filename = f"maple-agent-prod-{version}-{sha[:7]}-{platform}{wanted}"
            path = f"{release_prefix}{filename}"
            payload = f"payload:{filename}".encode()
            routes[path] = payload
            records.append({
                "path": path,
                "size": len(payload),
                "sha256": hashlib.sha256(payload).hexdigest(),
            })
        manifest = publish.encode({
            **common,
            "format": format_,
            "artifacts": {target: records[0]},
            "downloads": {download_key: records[1]},
        })
        signature = publish.sign(manifest, version, secret_key)
        envelope = publish.encode({"manifest": manifest.decode(), "signature": signature})
        routes[f"/agent/stable/{pointer}"] = envelope
        routes[f"{release_prefix}{envelope_name}"] = envelope
        redirects[f"/download/agent/stable/{verify.DOWNLOAD_ROUTES[download_key]}"] = records[1]["path"]

    profiles = Path(tmp_dir, "release-profiles.json")
    profiles.write_text(json.dumps({"prod": {"update_public_keys": [pub_key]}}))
    return routes, redirects, profiles


class _MockServer:
    def __init__(self, routes, redirects):
        self.routes = routes
        self.redirects = redirects

        outer = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path in outer.redirects:
                    self.send_response(302)
                    self.send_header("Location", outer.redirects[self.path])
                    self.end_headers()
                    return
                if self.path in outer.routes:
                    body = outer.routes[self.path]
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                self.send_response(404)
                self.end_headers()

            def log_message(self, format, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        self.server.server_close()


@unittest.skipUnless(shutil.which("minisign"), "minisign is required")
class VerifyReleaseTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.version = "0.0.32"
        self.build = "1274"
        self.sha = "eea5e040913fd5c8dcb08a32dc2651631cc8b494"
        self.secret_key, self.pub_key = _generate_keypair(self.tmp.name)
        self.routes, self.redirects, self.profiles = _build_fixture(
            self.version, self.build, self.sha, self.secret_key, self.pub_key, self.tmp.name
        )

    def test_verifies_full_release_across_two_hosts(self):
        with _MockServer(dict(self.routes), dict(self.redirects)) as host1, \
             _MockServer(dict(self.routes), dict(self.redirects)) as host2:
            files = verify.verify_release(
                version=self.version,
                build=self.build,
                source_sha=self.sha,
                hosts=(host1.url, host2.url),
                release_profiles=self.profiles,
            )
            self.assertEqual(len(files), 7)

    def test_rejects_mismatched_build(self):
        with _MockServer(dict(self.routes), dict(self.redirects)) as host:
            with self.assertRaisesRegex(ValueError, "build="):
                verify.verify_release(
                    version=self.version,
                    build="9999",
                    source_sha=self.sha,
                    hosts=(host.url,),
                    release_profiles=self.profiles,
                    skip_downloads=True,
                )

    def test_rejects_tampered_manifest_signature(self):
        routes = dict(self.routes)
        env = json.loads(routes["/agent/stable/latest.json"])
        env["manifest"] = env["manifest"].replace("Test release notes.", "Tampered notes.")
        tampered = publish.encode(env)
        routes["/agent/stable/latest.json"] = tampered
        routes[f"/agent/stable/releases/{self.version}/manifest.json"] = tampered
        with _MockServer(routes, dict(self.redirects)) as host:
            with self.assertRaisesRegex(ValueError, "minisign verification failed"):
                verify.verify_release(
                    version=self.version,
                    build=self.build,
                    source_sha=self.sha,
                    hosts=(host.url,),
                    release_profiles=self.profiles,
                    skip_downloads=True,
                )

    def test_rejects_versioned_manifest_drift(self):
        routes = dict(self.routes)
        routes[f"/agent/stable/releases/{self.version}/manifest.json"] = b"{}"
        with _MockServer(routes, dict(self.redirects)) as host:
            with self.assertRaisesRegex(ValueError, "bytes differ"):
                verify.verify_release(
                    version=self.version,
                    build=self.build,
                    source_sha=self.sha,
                    hosts=(host.url,),
                    release_profiles=self.profiles,
                    skip_downloads=True,
                )

    def test_rejects_wrong_redirect_location(self):
        redirects = dict(self.redirects)
        redirects["/download/agent/stable/linux"] = "/agent/stable/releases/0.0.31/wrong.tar.gz"
        with _MockServer(dict(self.routes), redirects) as host:
            with self.assertRaisesRegex(ValueError, "Location"):
                verify.verify_release(
                    version=self.version,
                    build=self.build,
                    source_sha=self.sha,
                    hosts=(host.url,),
                    release_profiles=self.profiles,
                    skip_downloads=True,
                )

    def test_rejects_corrupted_artifact_bytes(self):
        routes = dict(self.routes)
        dmg_path = self.redirects["/download/agent/stable/macos"]
        routes[dmg_path] = b"X" * len(routes[dmg_path])
        with _MockServer(routes, dict(self.redirects)) as host:
            with self.assertRaisesRegex(ValueError, "sha256"):
                verify.verify_release(
                    version=self.version,
                    build=self.build,
                    source_sha=self.sha,
                    hosts=(host.url,),
                    release_profiles=self.profiles,
                )

    def test_rejects_unpinned_signing_key(self):
        with tempfile.TemporaryDirectory() as other_dir:
            _, other_pub = _generate_keypair(other_dir)
            other_profiles = Path(other_dir, "release-profiles.json")
            other_profiles.write_text(json.dumps({"prod": {"update_public_keys": [other_pub]}}))
            with _MockServer(dict(self.routes), dict(self.redirects)) as host:
                with self.assertRaisesRegex(ValueError, "minisign verification failed"):
                    verify.verify_release(
                        version=self.version,
                        build=self.build,
                        source_sha=self.sha,
                        hosts=(host.url,),
                        release_profiles=other_profiles,
                        skip_downloads=True,
                    )


if __name__ == "__main__":
    unittest.main()
