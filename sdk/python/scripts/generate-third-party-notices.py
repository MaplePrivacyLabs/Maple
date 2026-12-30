#!/usr/bin/env python3
"""Generate sdk/python/THIRD_PARTY_NOTICES.md from cargo metadata and crate license files."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "THIRD_PARTY_NOTICES.md"
LICENSE_NAME_RE = re.compile(
    r"^(?:license|licence|notice|copying|unlicense|copyright)(?:[._-].*)?$",
    re.IGNORECASE,
)
SKIP_SUFFIXES = frozenset({".rs", ".c", ".h", ".py", ".sh", ".json", ".toml", ".yml", ".yaml"})


def collect_license_files(crate_dir: Path, declared_file: str | None) -> list[Path]:
    found: dict[Path, None] = {}
    if declared_file:
        candidate = (crate_dir / declared_file).resolve()
        if candidate.is_file() and candidate.is_relative_to(crate_dir.resolve()):
            found[candidate] = None
    if crate_dir.is_dir():
        for entry in sorted(crate_dir.iterdir(), key=lambda p: p.name.lower()):
            if not entry.is_file():
                continue
            if entry.suffix.lower() in SKIP_SUFFIXES:
                continue
            if LICENSE_NAME_RE.match(entry.name):
                found[entry.resolve()] = None
    return list(found)


def normalize_text(raw: bytes) -> str:
    text = raw.decode("utf-8", errors="replace").replace("\r\n", "\n").replace("\r", "\n")
    lines = [line.rstrip() for line in text.split("\n")]
    return "\n".join(lines).strip() + "\n"


def fence_for(text: str) -> str:
    longest = max((len(m.group(0)) for m in re.finditer(r"`+", text)), default=2)
    return "`" * max(3, longest + 1)


def generate() -> tuple[str, int, int, list[str]]:
    result = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--manifest-path", str(ROOT / "Cargo.toml")],
        check=True,
        capture_output=True,
        text=True,
    )
    metadata = json.loads(result.stdout)
    externals = sorted(
        (pkg for pkg in metadata["packages"] if pkg.get("source") is not None),
        key=lambda p: (p["name"].lower(), p["version"]),
    )

    # digest -> {"id": str, "text": str, "refs": list[str]}
    notices: dict[str, dict] = {}
    rows: list[tuple[str, str, str, list[str], str]] = []
    missing_texts: list[str] = []

    for pkg in externals:
        name = pkg["name"]
        version = pkg["version"]
        spdx = pkg.get("license") or pkg.get("license_file") or "See crate source"
        source = pkg.get("repository") or pkg.get("homepage") or f"https://crates.io/crates/{name}/{version}"
        crate_dir = Path(pkg["manifest_path"]).parent
        files = collect_license_files(crate_dir, pkg.get("license_file"))

        ref_ids: list[str] = []
        if not files:
            missing_texts.append(f"{name} {version} ({spdx})")
        for path in files:
            rel = path.relative_to(crate_dir.resolve()).as_posix()
            text = normalize_text(path.read_bytes())
            digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
            entry = notices.get(digest)
            if entry is None:
                notice_id = f"notice-{len(notices) + 1:03d}"
                entry = {"id": notice_id, "text": text, "refs": []}
                notices[digest] = entry
            entry["refs"].append(f"`{name} {version}` ({rel})")
            if entry["id"] not in ref_ids:
                ref_ids.append(entry["id"])

        rows.append((name, version, spdx, ref_ids, source))

    out: list[str] = [
        "# Third-party notices for the Maple Python SDK",
        "",
        "This file covers every external Rust crate in `sdk/python/Cargo.lock`,",
        "including build-time and platform-specific crates, excluding the first-party",
        "`maple-sdk` crate. Identical license and notice texts are deduplicated below",
        "while preserving per-crate attribution.",
        "",
        "Regenerate from `sdk/python/` inside the repository's pinned Nix shell:",
        "",
        "```sh",
        "python3 scripts/generate-third-party-notices.py",
        "```",
        "",
        "## Crate inventory",
        "",
        "| Crate | Version | License | Notices | Source |",
        "| --- | --- | --- | --- | --- |",
    ]
    for name, version, spdx, ref_ids, source in rows:
        links = ", ".join(f"[{rid}](#{rid})" for rid in ref_ids) if ref_ids else "See SPDX / crate source"
        out.append(f"| `{name}` | {version} | {spdx} | {links} | {source} |")

    out.extend(["", "## Notice texts", ""])
    for entry in notices.values():
        out.append(f"### {entry['id']}")
        out.append("")
        out.append("Applies to: " + ", ".join(entry["refs"]))
        out.append("")
        fence = fence_for(entry["text"])
        out.append(f"{fence}text")
        out.append(entry["text"].rstrip("\n"))
        out.append(fence)
        out.append("")

    return "\n".join(out), len(rows), len(notices), missing_texts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Fail if THIRD_PARTY_NOTICES.md is out of date.")
    args = parser.parse_args()

    rendered, crate_count, notice_count, missing = generate()
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_text(encoding="utf-8") != rendered:
            print("THIRD_PARTY_NOTICES.md is out of date; run scripts/generate-third-party-notices.py", file=sys.stderr)
            return 1
        print(f"THIRD_PARTY_NOTICES.md is up to date ({crate_count} crates, {notice_count} unique notices).")
        return 0

    OUTPUT.write_text(rendered, encoding="utf-8")
    size_kb = len(rendered.encode("utf-8")) / 1024
    print(f"Wrote {OUTPUT} ({crate_count} crates, {notice_count} unique notices, {size_kb:.1f} KiB).")
    if missing:
        print(f"Crates without bundled license files ({len(missing)}): {', '.join(missing)}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
