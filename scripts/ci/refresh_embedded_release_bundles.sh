#!/usr/bin/env bash
# Refresh or check the release bundles the TypeScript and Rust SDKs embed.
#
# Usage:
#   refresh_embedded_release_bundles.sh --check [--env dev|prod] [--root DIR]
#   refresh_embedded_release_bundles.sh --refresh [--env dev|prod] [--root DIR]
#
# --check (offline, read-only) verifies both SDKs embed identical bytes matching
# their .sha256 pins, .pcr0 sidecars, and services/opensecret/pcr{Dev,Prod}.json.
# CI does not gate on it; EIF approval PRs must not wait on SDK updates.
#
# --refresh fetches over HTTPS (no redirects, 256 KiB cap), cryptographically
# verifies every requested bundle via scripts/ci/verify_release_bundle.ts (bun)
# against the committed approval keys and Sigstore trusted root, and only then
# stages and replaces the embedded files in both SDKs.
set -euo pipefail

if [[ "${DEBUG:-0}" == "1" ]]; then
	set -x
fi

readonly MAX_BUNDLE_BYTES=262144
readonly FETCH_TIMEOUT_SECONDS=30

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
WORK_DIR=""
STAGED_TMPS=()

cleanup() {
	local tmp
	for tmp in "${STAGED_TMPS[@]:-}"; do
		[[ -n "${tmp}" ]] && rm -f -- "${tmp}"
	done
	if [[ -n "${WORK_DIR}" && -d "${WORK_DIR}" ]]; then
		rm -rf -- "${WORK_DIR}"
	fi
}
trap cleanup EXIT

sha256_file() {
	local path=$1
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum -- "${path}" | awk '{print $1}'
	else
		shasum -a 256 -- "${path}" | awk '{print $1}'
	fi
}

pcr_file_rel() {
	case "$1" in
	development) printf 'services/opensecret/pcrDev.json' ;;
	production) printf 'services/opensecret/pcrProd.json' ;;
	*) return 1 ;;
	esac
}

attestation_base_url() {
	case "$1" in
	development) printf 'https://attestations-dev.maple.ai' ;;
	production) printf 'https://attestations.maple.ai' ;;
	*) return 1 ;;
	esac
}

approval_key_rel() {
	case "$1" in
	development) printf 'scripts/ci/opensecret-release/dev-signing-key.pem' ;;
	production) printf 'scripts/ci/opensecret-release/prod-signing-key.pem' ;;
	*) return 1 ;;
	esac
}

is_pcr_hex() {
	[[ "$1" =~ ^[0-9a-f]{96}$ ]]
}

read_measurements() {
	local env_name=$1 rel path pcr0 pcr1 pcr2
	rel=$(pcr_file_rel "${env_name}")
	path="${ROOT}/${rel}"
	if [[ ! -f "${path}" ]]; then
		printf 'missing %s\n' "${rel}" >&2
		return 1
	fi
	if ! pcr0=$(jq -er '.PCR0' "${path}" 2>/dev/null) ||
		! pcr1=$(jq -er '.PCR1' "${path}" 2>/dev/null) ||
		! pcr2=$(jq -er '.PCR2' "${path}" 2>/dev/null); then
		printf '%s is not valid PCR JSON\n' "${rel}" >&2
		return 1
	fi
	if ! is_pcr_hex "${pcr0}" || ! is_pcr_hex "${pcr1}" || ! is_pcr_hex "${pcr2}"; then
		printf '%s has an invalid PCR measurement\n' "${rel}" >&2
		return 1
	fi
	printf '%s %s %s\n' "${pcr0}" "${pcr1}" "${pcr2}"
}

embedded_pcr0_from_bundle() {
	local bundle=$1 payload_b64 pcr0
	if ! payload_b64=$(jq -er '.dsseEnvelope.payload' "${bundle}" 2>/dev/null); then
		return 1
	fi
	if ! pcr0=$(printf '%s' "${payload_b64}" | base64 -d 2>/dev/null | jq -er '.predicate.measurements.PCR0' 2>/dev/null); then
		return 1
	fi
	is_pcr_hex "${pcr0}" || return 1
	printf '%s\n' "${pcr0}"
}

check_environment() {
	local env_name=$1
	local name="${env_name}.sigstore.json"
	local ts_dir="${ROOT}/sdk/src/lib/releaseEvidence/published"
	local rust_dir="${ROOT}/sdk/rust/assets/release/${env_name}"
	local ts_bundle="${ts_dir}/${name}"
	local ts_pin="${ts_dir}/${name}.sha256"
	local ts_pcr0_file="${ts_dir}/${env_name}.pcr0"
	local rust_bundle="${rust_dir}/${name}"
	local rust_pin="${rust_dir}/${name}.sha256"
	local rust_pcr0_file="${rust_dir}/${env_name}.pcr0"

	local -a problems=()
	local f
	for f in "${ts_bundle}" "${ts_pin}" "${ts_pcr0_file}" "${rust_bundle}" "${rust_pin}" "${rust_pcr0_file}"; do
		if [[ ! -f "${f}" ]]; then
			problems+=("missing ${f#"${ROOT}/"}")
		fi
	done
	if ((${#problems[@]} > 0)); then
		printf '%s: inconsistent or stale\n' "${env_name}"
		printf '  - %s\n' "${problems[@]}"
		return 1
	fi

	if ! cmp -s -- "${ts_bundle}" "${rust_bundle}"; then
		problems+=("the TypeScript and Rust embedded bundles differ")
	fi

	local ts_digest rust_digest ts_pin_digest ts_pin_name rust_pin_digest rust_pin_name
	ts_digest=$(sha256_file "${ts_bundle}")
	rust_digest=$(sha256_file "${rust_bundle}")
	read -r ts_pin_digest ts_pin_name _ <"${ts_pin}" || true
	read -r rust_pin_digest rust_pin_name _ <"${rust_pin}" || true

	if [[ -z "${ts_pin_digest}" || "${ts_pin_digest}" != "${ts_digest}" ]]; then
		problems+=("the TypeScript bundle does not match its .sha256 pin")
	elif [[ -n "${ts_pin_name}" && "${ts_pin_name}" != "${name}" ]]; then
		problems+=("the TypeScript .sha256 pin names ${ts_pin_name}, not ${name}")
	fi
	if [[ -z "${rust_pin_digest}" || "${rust_pin_digest}" != "${rust_digest}" ]]; then
		problems+=("the Rust bundle does not match its .sha256 pin")
	elif [[ -n "${rust_pin_name}" && "${rust_pin_name}" != "${name}" ]]; then
		problems+=("the Rust .sha256 pin names ${rust_pin_name}, not ${name}")
	fi
	if ! cmp -s -- "${ts_pin}" "${rust_pin}"; then
		problems+=("the .sha256 pins differ between the SDKs")
	fi

	local embedded=""
	if ! embedded=$(embedded_pcr0_from_bundle "${ts_bundle}"); then
		problems+=("bundle is not a readable release statement")
		embedded=""
	fi

	local ts_pcr0 rust_pcr0
	ts_pcr0=$(tr -d '[:space:]' <"${ts_pcr0_file}")
	rust_pcr0=$(tr -d '[:space:]' <"${rust_pcr0_file}")
	if [[ "${ts_pcr0}" != "${rust_pcr0}" ]]; then
		problems+=("the .pcr0 sidecars differ between the SDKs")
	fi
	if [[ -n "${embedded}" ]]; then
		if [[ "${ts_pcr0}" != "${embedded}" ]]; then
			problems+=("the TypeScript .pcr0 sidecar does not match the bundle statement")
		fi
		if [[ "${rust_pcr0}" != "${embedded}" ]]; then
			problems+=("the Rust .pcr0 sidecar does not match the bundle statement")
		fi
	fi

	local pcr_rel triple current=""
	pcr_rel=$(pcr_file_rel "${env_name}")
	if ! triple=$(read_measurements "${env_name}" 2>&1); then
		problems+=("${triple}")
	else
		read -r current _ _ <<<"${triple}"
		if [[ -n "${embedded}" && "${embedded}" != "${current}" ]]; then
			problems+=("stale: embedded PCR0 ${embedded} but ${pcr_rel} lists ${current} (run \`just refresh-embedded-release-bundles\`)")
		fi
		local sidecar=${ts_pcr0:-${rust_pcr0}}
		if [[ -n "${sidecar}" && "${sidecar}" != "${current}" ]]; then
			problems+=("the .pcr0 sidecar does not match ${pcr_rel}")
		fi
	fi

	if ((${#problems[@]} > 0)); then
		printf '%s: inconsistent or stale\n' "${env_name}"
		printf '  - %s\n' "${problems[@]}"
		return 1
	fi
	printf '%s: up to date (PCR0 %s)\n' "${env_name}" "${current}"
}

run_check() {
	local stale=0 env_name
	for env_name in "$@"; do
		if ! check_environment "${env_name}"; then
			stale=1
		fi
	done
	if ((stale != 0)); then
		printf '\nEmbedded bundles are not current. Run: just refresh-embedded-release-bundles\n'
		return 1
	fi
}

fetch_bundle() {
	local url=$1 out=$2
	if [[ "${url}" != https://* ]]; then
		printf 'error: refusing non-HTTPS bundle URL %q\n' "${url}" >&2
		return 1
	fi

	local http_code="" err_file="${WORK_DIR}/curl.err"
	if ! http_code=$(curl --silent --show-error \
		--proto '=https' \
		--max-filesize "${MAX_BUNDLE_BYTES}" \
		--max-time "${FETCH_TIMEOUT_SECONDS}" \
		-H 'Accept: application/vnd.dev.sigstore.bundle.v0.3+json' \
		-A 'maple-embedded-bundles-refresh/1.0' \
		-w '%{http_code}' \
		-o "${out}" \
		"${url}" 2>"${err_file}"); then
		printf 'error: could not fetch %s: %s\n' "${url}" "$(tr '\n' ' ' <"${err_file}")" >&2
		return 1
	fi
	if [[ "${http_code}" =~ ^3[0-9][0-9]$ ]]; then
		printf 'error: bundle host redirected %s (HTTP %s); redirects are not allowed\n' "${url}" "${http_code}" >&2
		return 1
	fi
	if [[ "${http_code}" != "200" ]]; then
		printf 'error: bundle host returned HTTP %s for %s\n' "${http_code}" "${url}" >&2
		return 1
	fi

	local size bom
	size=$(wc -c <"${out}")
	if ((size == 0)); then
		printf 'error: bundle host returned an empty body\n' >&2
		return 1
	fi
	if ((size > MAX_BUNDLE_BYTES)); then
		printf 'error: bundle exceeds %d bytes\n' "${MAX_BUNDLE_BYTES}" >&2
		return 1
	fi
	bom=$(head -c 3 "${out}" | od -An -tx1 | tr -d ' \n')
	if [[ "${bom}" == "efbbbf" ]]; then
		printf 'error: bundle starts with a byte order mark; the bytes served are not the signed bytes\n' >&2
		return 1
	fi
	if command -v iconv >/dev/null 2>&1 && ! iconv -f UTF-8 -t UTF-8 "${out}" >/dev/null 2>&1; then
		printf 'error: bundle is not valid UTF-8\n' >&2
		return 1
	fi
}

verify_bundle() {
	local bundle_path=$1 env_name=$2 pcr0=$3 pcr1=$4 pcr2=$5
	local key_path trusted_root verifier_path
	key_path="${ROOT}/$(approval_key_rel "${env_name}")"
	trusted_root="${ROOT}/scripts/ci/opensecret-release/trusted_root.json"
	verifier_path="${ROOT}/scripts/ci/verify_release_bundle.ts"

	if ! command -v bun >/dev/null 2>&1; then
		printf 'error: could not run bun; refresh needs bun on PATH (for example via nix develop --no-update-lock-file .#ci or ./sdk)\n' >&2
		return 1
	fi
	local out
	if ! out=$(cd "${ROOT}" && bun "${verifier_path}" \
		--bundle "${bundle_path}" \
		--environment "${env_name}" \
		--key "${key_path}" \
		--trusted-root "${trusted_root}" \
		--pcr0 "${pcr0}" \
		--pcr1 "${pcr1}" \
		--pcr2 "${pcr2}" 2>&1); then
		printf 'error: %s bundle failed verification: %s\n' "${env_name}" "${out}" >&2
		return 1
	fi
	local commit run_id run_attempt log_index
	if ! commit=$(jq -r '.commit // "unknown"' <<<"${out}" 2>/dev/null); then
		printf 'error: verifier printed no JSON: %s\n' "${out}" >&2
		return 1
	fi
	run_id=$(jq -r '.buildRunId // "unknown"' <<<"${out}")
	run_attempt=$(jq -r '.buildRunAttempt // "unknown"' <<<"${out}")
	log_index=$(jq -r '.logIndex // "unknown"' <<<"${out}")
	printf 'verified %s: commit %s run %s/%s logIndex %s\n' \
		"${env_name}" "${commit}" "${run_id}" "${run_attempt}" "${log_index}"
}

stage_file() {
	local src=$1 dest=$2 tmp
	mkdir -p -- "$(dirname -- "${dest}")"
	tmp=$(mktemp "${dest}.XXXXXX.tmp")
	if ! cp -- "${src}" "${tmp}" || ! chmod 0644 "${tmp}"; then
		rm -f -- "${tmp}"
		return 1
	fi
	printf '%s\n' "${tmp}"
}

run_refresh() {
	WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/maple-embedded-refresh.XXXXXX")

	local -a envs=("$@")
	local -A pcr0_by_env=() digest_by_env=() bundle_by_env=()
	local env_name triple pcr0 pcr1 pcr2 url tmp_bundle

	# Fetch and verify every requested environment before touching any repo file.
	for env_name in "${envs[@]}"; do
		if ! triple=$(read_measurements "${env_name}"); then
			return 2
		fi
		read -r pcr0 pcr1 pcr2 <<<"${triple}"
		url="$(attestation_base_url "${env_name}")/${pcr0}.json"
		printf 'fetching %s bundle: %s\n' "${env_name}" "${url}"
		tmp_bundle="${WORK_DIR}/${env_name}.sigstore.json"
		if ! fetch_bundle "${url}" "${tmp_bundle}"; then
			printf 'no files were changed\n' >&2
			return 1
		fi
		if ! verify_bundle "${tmp_bundle}" "${env_name}" "${pcr0}" "${pcr1}" "${pcr2}"; then
			printf 'no files were changed\n' >&2
			return 1
		fi
		pcr0_by_env["${env_name}"]=${pcr0}
		digest_by_env["${env_name}"]=$(sha256_file "${tmp_bundle}")
		bundle_by_env["${env_name}"]=${tmp_bundle}
	done

	# Stage every destination file first, then rename them into place.
	local -a stage_srcs=() stage_dests=()
	local name pin_file pcr0_file ts_dir rust_dir dir staged
	for env_name in "${envs[@]}"; do
		name="${env_name}.sigstore.json"
		pin_file="${WORK_DIR}/${name}.sha256"
		pcr0_file="${WORK_DIR}/${env_name}.pcr0"
		printf '%s  %s\n' "${digest_by_env[${env_name}]}" "${name}" >"${pin_file}"
		printf '%s\n' "${pcr0_by_env[${env_name}]}" >"${pcr0_file}"
		ts_dir="${ROOT}/sdk/src/lib/releaseEvidence/published"
		rust_dir="${ROOT}/sdk/rust/assets/release/${env_name}"
		for dir in "${ts_dir}" "${rust_dir}"; do
			for pair in \
				"${bundle_by_env[${env_name}]}|${dir}/${name}" \
				"${pin_file}|${dir}/${name}.sha256" \
				"${pcr0_file}|${dir}/${env_name}.pcr0"; do
				staged=$(stage_file "${pair%%|*}" "${pair#*|}")
				STAGED_TMPS+=("${staged}")
				stage_srcs+=("${staged}")
				stage_dests+=("${pair#*|}")
			done
		done
	done

	local i
	for i in "${!stage_srcs[@]}"; do
		if ! mv -f -- "${stage_srcs[${i}]}" "${stage_dests[${i}]}"; then
			printf 'error: could not publish the refreshed bundles\n' >&2
			printf 'some embedded files may already be updated; re-run: just refresh-embedded-release-bundles\n' >&2
			return 1
		fi
	done

	for env_name in "${envs[@]}"; do
		printf '%s: embedded bundle updated (sha256 %s)\n' "${env_name}" "${digest_by_env[${env_name}]}"
	done
	printf '\n'
	run_check "${envs[@]}"
}

main() {
	local mode="" env_arg=""
	while (($# > 0)); do
		case "$1" in
		--check) mode=check ;;
		--refresh) mode=refresh ;;
		--env)
			(($# >= 2)) || {
				printf 'error: --env requires a value\n' >&2
				return 2
			}
			env_arg=$2
			shift
			;;
		--root)
			(($# >= 2)) || {
				printf 'error: --root requires a directory\n' >&2
				return 2
			}
			ROOT=$2
			shift
			;;
		-h | --help)
			printf 'Usage: %s (--check|--refresh) [--env dev|prod] [--root DIR]\n' "$0"
			return 0
			;;
		*)
			printf 'error: unknown argument %q\n' "$1" >&2
			return 2
			;;
		esac
		shift
	done

	if [[ -z "${mode}" ]]; then
		printf 'error: pass --check or --refresh\n' >&2
		return 2
	fi

	local -a environments=()
	case "${env_arg}" in
	"") environments=(development production) ;;
	dev | development) environments=(development) ;;
	prod | production) environments=(production) ;;
	*)
		printf 'error: unknown --env %q (expected dev or prod)\n' "${env_arg}" >&2
		return 2
		;;
	esac

	if [[ "${mode}" == "check" ]]; then
		run_check "${environments[@]}"
	else
		run_refresh "${environments[@]}"
	fi
}

main "$@"
