#!/usr/bin/env python3
"""Verify a published Maple Work release across all update feeds and both domains.

Usage:
  nix develop --no-update-lock-file .#ci -c python3 services/agent-updates/verify.py \
    --version VERSION --sha SHA (--build BUILD | --run-id RUN_ID)

Checks every feed pointer, versioned manifest, minisign signature against
apps/maple-agent/release-profiles.json, installer 302 redirects, and streamed
artifact sizes and SHA-256 digests on both updates.maple.ai and updates.trymaple.ai.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request

from publish import FEEDS

DEFAULT_HOSTS = ("https://updates.maple.ai", "https://updates.trymaple.ai")
DEFAULT_REPO = "MaplePrivacyLabs/Maple"
DEFAULT_RELEASE_PROFILES = Path(__file__).resolve().parents[2] / "apps/maple-agent/release-profiles.json"
PROBE_HEADERS = {"X-Maple-Download-Probe": "1", "User-Agent": "maple-agent-release-verify"}

MANIFEST_KEYS = frozenset({
    "format", "product", "channel", "version", "build",
    "source_sha", "pub_date", "notes", "artifacts", "downloads",
})
RECORD_KEYS = frozenset({"path", "size", "sha256"})
DOWNLOAD_ROUTES = {
    "macos": "macos",
    "linux-bundle": "linux",
    "windows": "windows",
    "windows-arm64": "windows-arm64",
}


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def fetch_bytes(url, *, follow_redirects=True, timeout=60):
    request = urllib.request.Request(url, headers=PROBE_HEADERS)
    if follow_redirects:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, dict(response.headers), response.read()
    opener = urllib.request.build_opener(_NoRedirect)
    try:
        with opener.open(request, timeout=timeout) as response:
            return response.status, dict(response.headers), response.read()
    except urllib.error.HTTPError as error:
        with error:
            return error.code, dict(error.headers), error.read()


def stream_hash_and_size(url, *, timeout=180):
    request = urllib.request.Request(url, headers=PROBE_HEADERS)
    digest = hashlib.sha256()
    total = 0
    with urllib.request.urlopen(request, timeout=timeout) as response:
        if response.status != 200:
            raise ValueError(f"{url}: expected HTTP 200, got {response.status}")
        while chunk := response.read(1 << 20):
            digest.update(chunk)
            total += len(chunk)
    return total, digest.hexdigest()


def resolve_build_number(run_id, repo):
    result = subprocess.run(
        ["gh", "run", "view", str(run_id), "--repo", repo, "--json", "number", "--jq", ".number"],
        capture_output=True, text=True, check=True,
    )
    build = result.stdout.strip()
    if not build.isdigit():
        raise ValueError(f"unexpected build number from run {run_id}: {build!r}")
    return build


def load_prod_public_keys(release_profiles_path):
    profiles = json.loads(Path(release_profiles_path).read_text())
    keys = profiles.get("prod", {}).get("update_public_keys", [])
    if not keys or not all(isinstance(key, str) and key for key in keys):
        raise ValueError(f"no prod update_public_keys in {release_profiles_path}")
    return keys


def verify_minisign(manifest_bytes, signature_text, version, public_keys):
    lines = signature_text.splitlines()
    if len(lines) != 4:
        raise ValueError(f"expected 4-line minisign signature, got {len(lines)} lines")
    expected_comment = f"trusted comment: product=maple-agent channel=stable version={version}"
    if lines[2] != expected_comment:
        raise ValueError(f"trusted comment mismatch: got {lines[2]!r}, expected {expected_comment!r}")

    with tempfile.TemporaryDirectory() as temporary:
        message = Path(temporary, "manifest.json")
        signature = Path(temporary, "manifest.json.minisig")
        message.write_bytes(manifest_bytes)
        signature.write_text(signature_text)
        errors = []
        for key in public_keys:
            result = subprocess.run(
                ["minisign", "-V", "-m", str(message), "-x", str(signature), "-P", key],
                capture_output=True, text=True,
            )
            if result.returncode == 0:
                return key
            errors.append(result.stderr.strip() or result.stdout.strip())
    raise ValueError(f"minisign verification failed against all pinned prod keys: {'; '.join(errors)}")


def verify_record(record, prefix, label):
    if not isinstance(record, dict) or set(record.keys()) != RECORD_KEYS:
        raise ValueError(f"{label}: expected record keys {sorted(RECORD_KEYS)}, got {record!r}")
    path, size, digest = record["path"], record["size"], record["sha256"]
    if not isinstance(path, str) or not path.startswith(prefix):
        raise ValueError(f"{label}: path {path!r} must start with {prefix!r}")
    if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
        raise ValueError(f"{label}: invalid size {size!r}")
    if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
        raise ValueError(f"{label}: invalid sha256 {digest!r}")
    return path, size, digest


def verify_release(
    *,
    version,
    build,
    source_sha,
    hosts=DEFAULT_HOSTS,
    release_profiles=DEFAULT_RELEASE_PROFILES,
    skip_downloads=False,
):
    public_keys = load_prod_public_keys(release_profiles)
    release_prefix = f"/agent/stable/releases/{version}/"
    expected_files = {}

    for raw_host in hosts:
        host = raw_host.rstrip("/")
        for _, format_, envelope_name, pointer, target, _, download_key, _ in FEEDS:
            feed_url = f"{host}/agent/stable/{pointer}"
            status, _, body = fetch_bytes(feed_url)
            if status != 200:
                raise ValueError(f"{feed_url}: expected HTTP 200, got {status}")

            versioned_url = f"{host}{release_prefix}{envelope_name}"
            v_status, _, v_body = fetch_bytes(versioned_url)
            if v_status != 200:
                raise ValueError(f"{versioned_url}: expected HTTP 200, got {v_status}")
            if v_body != body:
                raise ValueError(f"{versioned_url}: bytes differ from {feed_url}")

            envelope = json.loads(body)
            if not isinstance(envelope, dict) or set(envelope.keys()) != {"manifest", "signature"}:
                raise ValueError(f"{feed_url}: unexpected envelope keys {list(envelope.keys())}")
            manifest_text = envelope["manifest"]
            signature_text = envelope["signature"]
            if not isinstance(manifest_text, str) or not isinstance(signature_text, str):
                raise ValueError(f"{feed_url}: manifest and signature must be strings")

            matched_key = verify_minisign(manifest_text.encode("utf-8"), signature_text, version, public_keys)

            manifest = json.loads(manifest_text)
            if not isinstance(manifest, dict) or set(manifest.keys()) != MANIFEST_KEYS:
                raise ValueError(f"{feed_url}: unexpected manifest keys {sorted(manifest.keys())}")
            for field, expected in (
                ("format", format_),
                ("product", "maple-agent"),
                ("channel", "stable"),
                ("version", version),
                ("build", str(build)),
                ("source_sha", source_sha),
            ):
                if manifest[field] != expected:
                    raise ValueError(f"{feed_url}: {field}={manifest[field]!r}, expected {expected!r}")

            if set(manifest["artifacts"].keys()) != {target}:
                raise ValueError(f"{feed_url}: artifacts keys {list(manifest['artifacts'].keys())} != [{target!r}]")
            if set(manifest["downloads"].keys()) != {download_key}:
                raise ValueError(f"{feed_url}: downloads keys {list(manifest['downloads'].keys())} != [{download_key!r}]")

            art_rec = verify_record(manifest["artifacts"][target], release_prefix, f"{feed_url} artifact {target}")
            dl_rec = verify_record(manifest["downloads"][download_key], release_prefix, f"{feed_url} download {download_key}")
            for path, size, digest in (art_rec, dl_rec):
                previous = expected_files.get(path)
                if previous is not None and previous != (size, digest):
                    raise ValueError(f"conflicting metadata for {path}: {previous} vs {(size, digest)}")
                expected_files[path] = (size, digest)

            route = DOWNLOAD_ROUTES[download_key]
            redirect_url = f"{host}/download/agent/stable/{route}"
            r_status, r_headers, _ = fetch_bytes(redirect_url, follow_redirects=False)
            location = next((v for k, v in r_headers.items() if k.lower() == "location"), None)
            dl_path = dl_rec[0]
            if r_status != 302:
                raise ValueError(f"{redirect_url}: expected HTTP 302, got {r_status}")
            if location not in (dl_path, f"{host}{dl_path}"):
                raise ValueError(f"{redirect_url}: Location {location!r} != {dl_path!r}")

            print(f"OK {feed_url} (key={matched_key[:12]}..., 302 -> {location})")

    if not skip_downloads:
        for raw_host in hosts:
            host = raw_host.rstrip("/")
            for path, (exp_size, exp_sha) in sorted(expected_files.items()):
                url = f"{host}{path}"
                got_size, got_sha = stream_hash_and_size(url)
                if got_size != exp_size:
                    raise ValueError(f"{url}: size {got_size} != signed {exp_size}")
                if got_sha != exp_sha:
                    raise ValueError(f"{url}: sha256 {got_sha} != signed {exp_sha}")
                print(f"OK {url} ({got_size} bytes, sha256={got_sha[:16]}...)")

    return expected_files


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="Expected Maple Work release version (e.g. 0.0.32)")
    parser.add_argument("--sha", required=True, help="Expected full git commit SHA")
    build_group = parser.add_mutually_exclusive_group(required=True)
    build_group.add_argument("--build", help="Expected workflow run number / build string")
    build_group.add_argument("--run-id", help="GitHub Actions run ID to resolve the build number from")
    parser.add_argument("--repo", default=DEFAULT_REPO, help=f"GitHub repository for --run-id (default: {DEFAULT_REPO})")
    parser.add_argument("--hosts", nargs="+", default=list(DEFAULT_HOSTS), help="Base URLs to verify")
    parser.add_argument("--release-profiles", default=str(DEFAULT_RELEASE_PROFILES), help="Path to release-profiles.json")
    parser.add_argument("--skip-downloads", action="store_true", help="Skip streaming payload hash/size verification")
    args = parser.parse_args(argv)

    build = args.build if args.build is not None else resolve_build_number(args.run_id, args.repo)
    try:
        files = verify_release(
            version=args.version,
            build=build,
            source_sha=args.sha,
            hosts=args.hosts,
            release_profiles=args.release_profiles,
            skip_downloads=args.skip_downloads,
        )
    except Exception as error:
        print(f"Verification failed: {error}", file=sys.stderr)
        return 1

    action = "feeds/signatures/redirects" if args.skip_downloads else f"feeds/signatures/redirects and {len(files)} artifacts"
    print(f"Verified Maple Work {args.version} (build {build}, {args.sha[:8]}) {action} across {len(args.hosts)} host(s).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
