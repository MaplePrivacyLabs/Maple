#!/usr/bin/env python3
"""Compare Xcode's extracted SwiftUI keys with all four iPhone catalogs."""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
APP = ROOT / "ios/MapleWork"
LANGUAGES = ("en", "es", "de", "ko")
ENTRY = re.compile(r'("(?:[^"\\]|\\.)*")\s*=\s*("(?:[^"\\]|\\.)*");')
SLOT = re.compile(r"%(?:@|(?:ll|l)?[diu]|(?:\d+\.)?\d*[fg]|%)")


def table(lang, name):
    # Each entry is a single pair of quoted UTF-8 strings. Catch duplicates
    # before plutil or the bundle loader silently chooses one translation.
    path = APP / f"{lang}.lproj/{name}.strings"
    result = {}
    for index, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = line.strip()
        if not line or line.startswith("//"):
            continue
        match = ENTRY.fullmatch(line)
        if not match:
            raise SystemExit(f"{path}:{index}: expected one string per line")
        key, value = map(json.loads, match.groups())
        if key in result or not value.strip():
            raise SystemExit(f"{path}:{index}: duplicate key or missing translation")
        result[key] = value
    return result


def source_keys(objects):
    keys = set()
    for file in APP.glob("*.swift"):
        path = objects / f"{file.stem}.stringsdata"
        data = json.loads(path.read_text(encoding="utf-8"))
        entries = data.get("tables", {}).get("Localizable", [])
        keys.update(item["key"] for item in entries)
    # Swift cannot extract voice labels delivered over the Rust boundary.
    voices = (ROOT / "crates/maple-work-voice/src/lib.rs").read_text(encoding="utf-8")
    labels = re.findall(r'^\s*\("[a-z_]+", "([^"]+)"\),', voices, re.MULTILINE)
    if not labels:
        raise SystemExit("No voice labels found")
    return keys.union(labels)


def validate(name, keys):
    original = table("en", name)
    for lang in LANGUAGES:
        strings = table(lang, name)
        missing = keys - strings.keys()
        extra = strings.keys() - keys
        if missing or extra:
            raise SystemExit(f"{lang}/{name} missing {sorted(missing)} or stale {sorted(extra)}")
        for key, value in strings.items():
            if name == "Localizable" and original[key] != key:
                raise SystemExit(f"English key changed: {key}")
            if (SLOT.findall(value) != SLOT.findall(original[key])
                    or value.count("%") != original[key].count("%")):
                raise SystemExit(f"{lang}/{name} format arguments changed: {key}")
    print(f"Checked {len(keys)} {name} keys in {len(LANGUAGES)} languages")


if __name__ == "__main__":
    validate("Localizable", source_keys(Path(sys.argv[1])))
    validate("InfoPlist", {"NSMicrophoneUsageDescription"})
