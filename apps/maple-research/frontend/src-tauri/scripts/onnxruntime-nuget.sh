#!/usr/bin/env bash

# Extracts native libraries from Microsoft's official ONNX Runtime NuGet
# package: one download, then an entry and a destination per library. The
# package is checked against its pin before anything is read from it. The
# caller must still check each extracted library against that library's own
# pin.
#
# The sourcing script provides onnxruntime-pins.sh and verify_sha256.
onnxruntime_nuget_python3() {
  local candidate

  for candidate in python3 python py; do
    if command -v "${candidate}" >/dev/null 2>&1 \
      && "${candidate}" -I -c 'import sys, zipfile; raise SystemExit(0 if sys.version_info[0] >= 3 else 1)' >/dev/null 2>&1; then
      printf '%s\n' "${candidate}"
      return 0
    fi
  done

  return 1
}

onnxruntime_nuget_extract_entry() {
  local package="$1"
  local entry="$2"
  local staged="$3"
  local entries entry_count python_cmd package_arg staged_arg

  if command -v unzip >/dev/null 2>&1; then
    entries="$(unzip -Z1 "${package}")" || return 1
    if [ -n "${entries}" ]; then
      entry_count="$(printf '%s\n' "${entries}" | grep -Fxc -- "${entry}" || true)"
    else
      entry_count="0"
    fi
    if [ "${entry_count}" != "1" ]; then
      echo "Expected exactly one ${entry} in the ONNX Runtime NuGet package; found ${entry_count}." >&2
      return 1
    fi

    unzip -p "${package}" "${entry}" > "${staged}"
    return $?
  fi

  if python_cmd="$(onnxruntime_nuget_python3)"; then
    package_arg="${package}"
    staged_arg="${staged}"
    if command -v cygpath >/dev/null 2>&1 \
      && "${python_cmd}" -I -c 'import sys; raise SystemExit(0 if sys.platform == "win32" else 1)' >/dev/null 2>&1; then
      package_arg="$(cygpath -w "${package}")" || return 1
      staged_arg="$(cygpath -w "${staged}")" || return 1
    fi

    "${python_cmd}" -I - "${package_arg}" "${entry}" "${staged_arg}" <<'PY'
import shutil
import sys
import zipfile

package_path, entry, destination = sys.argv[1:4]
with zipfile.ZipFile(package_path) as archive:
    matches = [info for info in archive.infolist() if info.filename == entry]
    if len(matches) != 1:
        sys.stderr.write(
            f"Expected exactly one {entry} in the ONNX Runtime NuGet package; found {len(matches)}.\n"
        )
        raise SystemExit(1)
    with archive.open(matches[0]) as source, open(destination, "wb") as target:
        shutil.copyfileobj(source, target)
PY
    return $?
  fi

  echo "Neither unzip nor Python 3 is available to extract the ONNX Runtime NuGet package." >&2
  return 1
}

onnxruntime_nuget_extract_libraries() (
  set -euo pipefail

  version="$1"
  shift

  url="$(onnxruntime_nuget_package_url_for_version "${version}")"
  expected="$(onnxruntime_nuget_package_sha256_for_version "${version}")"
  package="$(mktemp "${TMPDIR:-/tmp}/onnxruntime-nuget.XXXXXX")"
  staged=""
  trap 'rm -f "${package}" "${staged}"' EXIT

  curl -fL --retry 5 --retry-delay 2 --retry-all-errors \
    "${url}" \
    --output "${package}"
  verify_sha256 "ONNX Runtime NuGet package" "${package}" "${expected}" || exit 1

  while [ "$#" -ge 2 ]; do
    entry="$1"
    destination="$2"
    shift 2

    mkdir -p "$(dirname "${destination}")"
    staged="$(mktemp "${destination}.XXXXXX")"
    onnxruntime_nuget_extract_entry "${package}" "${entry}" "${staged}" || exit 1
    chmod 0755 "${staged}"
    mv "${staged}" "${destination}"
    staged=""
  done
)
