#!/bin/sh
# Run from sdk/python with a Python version or executable and one built wheel.
set -eu
test "$#" -eq 2
venv=$(mktemp -d)
trap 'rm -rf -- "$venv"' EXIT
uv venv --python "$1" "$venv"
python="$venv/bin/python"
if [ -f "$venv/Scripts/python.exe" ]; then python="$venv/Scripts/python.exe"; fi

# Exercise the installed package before adding any test dependencies.
uv pip install --python "$python" --no-deps "$2"
"$python" -I - <<'PY'
import tomllib
from importlib.metadata import distribution
from pathlib import Path

import maple_sdk

project = tomllib.loads(Path("pyproject.toml").read_text())["project"]
dist = distribution("maple-sdk")
assert dist.name == project["name"] == "maple-sdk"
assert maple_sdk.__version__ == dist.version == project["version"]
assert not dist.requires
pkg_dir = Path(maple_sdk.__file__).resolve().parent
assert (pkg_dir / "py.typed").is_file()
assert (pkg_dir / "_native.pyi").is_file()
assert maple_sdk.MapleClient()
PY

# Resolve a binary with ML-KEM support, including universal2 on Intel macOS.
uv pip install --python "$python" --only-binary :all: pytest==9.2.0 'cryptography>=47,<52'
"$python" -IB -m pytest -q tests
