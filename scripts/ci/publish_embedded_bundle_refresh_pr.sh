#!/usr/bin/env bash
# Refresh stale embedded release bundles in CI and open or update a PR per environment.
#
# Runs from a master checkout in .github/workflows/embedded-release-bundles-refresh.yml.
# Refreshes each changed environment via refresh_embedded_release_bundles.sh, commits
# only that environment's six embedded files to a rolling branch, pushes with
# --force-with-lease, and opens or updates a PR against master.
set -euo pipefail

if [[ "${DEBUG:-0}" == "1" ]]; then
	set -x
fi

readonly BOT_NAME='github-actions[bot]'
readonly BOT_EMAIL='41898282+github-actions[bot]@users.noreply.github.com'
readonly ZERO_SHA='0000000000000000000000000000000000000000'

AUTH_HEADER=""

git_auth() { git -c "http.https://github.com/.extraheader=${AUTH_HEADER}" "$@"; }
git_bot() { git -c "user.name=${BOT_NAME}" -c "user.email=${BOT_EMAIL}" -c commit.gpgsign=false "$@"; }
append_summary() {
	if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
		printf '%s\n' "$@" "" >>"${GITHUB_STEP_SUMMARY}"
	fi
}

expected_paths() {
	local e=$1
	printf '%s\n' \
		"sdk/src/lib/releaseEvidence/published/${e}.sigstore.json" \
		"sdk/src/lib/releaseEvidence/published/${e}.sigstore.json.sha256" \
		"sdk/src/lib/releaseEvidence/published/${e}.pcr0" \
		"sdk/rust/assets/release/${e}/${e}.sigstore.json" \
		"sdk/rust/assets/release/${e}/${e}.sigstore.json.sha256" \
		"sdk/rust/assets/release/${e}/${e}.pcr0"
}

is_allowed_path() {
	local path=$1 e=$2
	case "${path}" in
	"sdk/src/lib/releaseEvidence/published/${e}.sigstore.json" | \
		"sdk/src/lib/releaseEvidence/published/${e}.sigstore.json.sha256" | \
		"sdk/src/lib/releaseEvidence/published/${e}.pcr0" | \
		"sdk/rust/assets/release/${e}/${e}.sigstore.json" | \
		"sdk/rust/assets/release/${e}/${e}.sigstore.json.sha256" | \
		"sdk/rust/assets/release/${e}/${e}.pcr0")
		return 0
		;;
	*) return 1 ;;
	esac
}

select_environments() {
	case "${GITHUB_EVENT_NAME:-}" in
	workflow_dispatch)
		case "${INPUT_ENVIRONMENT:-both}" in
		both | "") printf '%s\n' development production ;;
		dev | development) printf '%s\n' development ;;
		prod | production) printf '%s\n' production ;;
		*)
			printf 'error: unsupported INPUT_ENVIRONMENT %q\n' "${INPUT_ENVIRONMENT}" >&2
			return 1
			;;
		esac
		;;
	push)
		local before="" after=${GITHUB_SHA:-}
		if [[ -n "${GITHUB_EVENT_PATH:-}" && -f "${GITHUB_EVENT_PATH}" ]]; then
			before=$(jq -r '.before // ""' "${GITHUB_EVENT_PATH}")
			after=$(jq -r --arg fallback "${after}" '.after // $fallback' "${GITHUB_EVENT_PATH}")
		fi
		if [[ "${before}" =~ ^[0-9a-f]{40}$ && "${after}" =~ ^[0-9a-f]{40}$ && "${before}" != "${ZERO_SHA}" ]] &&
			git cat-file -e "${before}^{commit}" 2>/dev/null &&
			git cat-file -e "${after}^{commit}" 2>/dev/null; then
			local changed
			changed=$(git diff --name-only --no-renames "${before}..${after}" -- \
				services/opensecret/pcrDev.json services/opensecret/pcrProd.json)
			grep -qx 'services/opensecret/pcrDev.json' <<<"${changed}" && printf '%s\n' development
			grep -qx 'services/opensecret/pcrProd.json' <<<"${changed}" && printf '%s\n' production
			return 0
		fi
		printf '%s\n' development production
		;;
	*)
		printf 'error: unsupported GITHUB_EVENT_NAME %q\n' "${GITHUB_EVENT_NAME:-}" >&2
		return 1
		;;
	esac
}

validate_remote_branch() {
	local base_sha=$1 remote_tip=$2 env_name=$3 branch=$4 merge_base path
	if ! merge_base=$(git merge-base "${base_sha}" "${remote_tip}" 2>/dev/null) || [[ ! "${merge_base}" =~ ^[0-9a-f]{40}$ ]]; then
		printf 'error: remote branch %s shares no history with master; refusing to overwrite\n' "${branch}" >&2
		return 1
	fi
	while IFS= read -r path; do
		[[ -n "${path}" ]] || continue
		if ! is_allowed_path "${path}" "${env_name}"; then
			printf 'error: remote branch %s modifies files outside the %s embedded bundle set: %s\n' \
				"${branch}" "${env_name}" "${path}" >&2
			return 1
		fi
	done < <(git diff --name-only --no-renames "${merge_base}" "${remote_tip}")
}

same_embedded_blobs() {
	local rev_a=$1 rev_b=$2 env_name=$3 path blob_a blob_b
	while IFS= read -r path; do
		blob_a=$(git rev-parse "${rev_a}:${path}" 2>/dev/null || true)
		blob_b=$(git rev-parse "${rev_b}:${path}" 2>/dev/null || true)
		[[ -n "${blob_a}" && "${blob_a}" == "${blob_b}" ]] || return 1
	done < <(expected_paths "${env_name}")
}

restore_base() {
	local base_sha=$1 env_name=$2 path
	git checkout --detach --force --quiet "${base_sha}"
	while IFS= read -r path; do
		if [[ -e "${path}" ]] && ! git ls-files --error-unmatch -- "${path}" >/dev/null 2>&1; then
			rm -f -- "${path}"
		fi
	done < <(expected_paths "${env_name}")
}

process_environment() {
	local env_name=$1 base_sha=$2 repo=$3 label branch pcr_file
	case "${env_name}" in
	development)
		label=Dev
		branch=sdk/embedded-release-bundle-dev
		pcr_file=services/opensecret/pcrDev.json
		;;
	production)
		label=Production
		branch=sdk/embedded-release-bundle-prod
		pcr_file=services/opensecret/pcrProd.json
		;;
	*)
		printf 'error: unknown environment %q\n' "${env_name}" >&2
		return 1
		;;
	esac

	if bash scripts/ci/refresh_embedded_release_bundles.sh --check --env "${env_name}" >/dev/null 2>&1; then
		printf '%s: embedded bundle is already up to date on master; skipping\n' "${env_name}"
		return 0
	fi
	bash scripts/ci/refresh_embedded_release_bundles.sh --refresh --env "${env_name}" || return 1

	local -a changed=()
	local entry path
	while IFS= read -r -d '' entry; do
		path=${entry:3}
		if ! is_allowed_path "${path}" "${env_name}"; then
			printf 'error: %s: refusing to commit unexpected path: %s\n' "${env_name}" "${path}" >&2
			return 1
		fi
		changed+=("${path}")
	done < <(git status --porcelain=v1 -z --untracked-files=all)
	if ((${#changed[@]} == 0)); then
		printf '%s: refresh produced no file changes; skipping\n' "${env_name}"
		return 0
	fi

	local pcr0 digest new_commit
	pcr0=$(jq -r '.PCR0' "${pcr_file}")
	digest=$(awk '{print $1}' "sdk/src/lib/releaseEvidence/published/${env_name}.sigstore.json.sha256")
	git add -- "${changed[@]}"
	git_bot commit --quiet \
		-m "Refresh embedded ${label} release bundle (${pcr0:0:12})" \
		-m "PCR0: ${pcr0}" -m "Bundle SHA-256: ${digest}" -m "Source commit: ${base_sha}"
	new_commit=$(git rev-parse HEAD)

	local remote_ref="refs/remotes/origin/${branch}" remote_tip=""
	if git_auth fetch --quiet --no-tags origin "refs/heads/${branch}:${remote_ref}" 2>/dev/null; then
		remote_tip=$(git rev-parse "${remote_ref}")
		validate_remote_branch "${base_sha}" "${remote_tip}" "${env_name}" "${branch}" || return 1
	fi

	local pr_json pr_number pr_url
	pr_json=$(gh pr list --repo "${repo}" --base master --head "${branch}" --state open --json number,url) || return 1
	pr_number=$(jq -r '.[0].number // ""' <<<"${pr_json}")
	pr_url=$(jq -r '.[0].url // ""' <<<"${pr_json}")

	if [[ -n "${remote_tip}" && -n "${pr_number}" ]] && same_embedded_blobs "${remote_tip}" "${new_commit}" "${env_name}"; then
		printf '%s: open PR #%s already has these exact bundle files (%s)\n' "${env_name}" "${pr_number}" "${pr_url}"
		append_summary "### Embedded ${label} release bundle" "Open PR already up to date: ${pr_url} (PCR0 \`${pcr0:0:12}\`)"
		return 0
	fi

	git_auth push --quiet "--force-with-lease=refs/heads/${branch}:${remote_tip}" origin "${new_commit}:refs/heads/${branch}" || return 1

	local title body
	title="Refresh embedded ${label} release bundle (${pcr0:0:12})"
	body=$(
		cat <<EOF
Updates the embedded ${label} Sigstore release bundle in both the TypeScript and Rust SDKs to match \`${pcr_file}\` at \`${base_sha:0:12}\`.

- **Environment:** \`${env_name}\`
- **PCR0:** \`${pcr0}\`
- **Bundle SHA-256:** \`${digest}\`
- **Source commit:** \`${base_sha}\`
- **Workflow run:** \`${GITHUB_RUN_ID:-local}\`

The downloaded bundle was verified offline against the committed approval public key, Sigstore trusted root, and \`PCR0\`/\`PCR1\`/\`PCR2\` measurements before updating any file.

> Note: PRs opened or updated by \`GITHUB_TOKEN\` do not trigger \`pull_request\` workflows automatically. Close and reopen this PR (or push a commit) if \`ci-ok\` has not started.
EOF
	)

	if [[ -n "${pr_number}" ]]; then
		gh pr edit "${pr_number}" --repo "${repo}" --title "${title}" --body "${body}" >/dev/null || return 1
		printf '%s: updated PR #%s: %s\n' "${env_name}" "${pr_number}" "${pr_url}"
		append_summary "### Embedded ${label} release bundle" "Updated PR: ${pr_url} (PCR0 \`${pcr0:0:12}\`, sha256 \`${digest:0:12}\`)"
		return 0
	fi

	local create_out=""
	if create_out=$(gh pr create --repo "${repo}" --base master --head "${branch}" --title "${title}" --body "${body}" 2>&1); then
		pr_url=$(tail -n 1 <<<"${create_out}")
		printf '%s: opened PR: %s\n' "${env_name}" "${pr_url}"
		append_summary "### Embedded ${label} release bundle" "Opened PR: ${pr_url} (PCR0 \`${pcr0:0:12}\`, sha256 \`${digest:0:12}\`)"
		return 0
	fi

	local compare_url="https://github.com/${repo}/compare/master...${branch}?expand=1"
	printf 'error: %s: pushed %s (%s), but gh pr create failed: %s\n' \
		"${env_name}" "${branch}" "${compare_url}" "${create_out}" >&2
	append_summary "### Embedded ${label} release bundle" \
		"Pushed branch \`${branch}\`, but \`gh pr create\` failed: \`${create_out}\`" \
		"Open the PR manually: ${compare_url}"
	return 1
}

main() {
	local token=${GITHUB_TOKEN:-${GH_TOKEN:-}} repo=${GITHUB_REPOSITORY:-}
	[[ -n "${token}" ]] || {
		printf 'error: GITHUB_TOKEN is required\n' >&2
		return 2
	}
	[[ -n "${repo}" ]] || {
		printf 'error: GITHUB_REPOSITORY is required\n' >&2
		return 2
	}
	export GH_TOKEN="${token}"

	local encoded
	encoded=$(printf 'x-access-token:%s' "${token}" | base64 | tr -d '\n')
	AUTH_HEADER="AUTHORIZATION: basic ${encoded}"

	cd "$(git rev-parse --show-toplevel)"

	local selected env_name
	selected=$(select_environments)
	local -a environments=()
	while IFS= read -r env_name; do
		[[ -n "${env_name}" ]] && environments+=("${env_name}")
	done <<<"${selected}"
	if ((${#environments[@]} == 0)); then
		printf 'No PCR snapshot files changed; nothing to refresh.\n'
		return 0
	fi

	local base_sha dirty
	base_sha=$(git rev-parse HEAD)
	dirty=$(git status --porcelain --untracked-files=all)
	if [[ -n "${dirty}" ]]; then
		printf 'error: refusing to run on a dirty checkout\n' >&2
		return 1
	fi

	local failed=0
	for env_name in "${environments[@]}"; do
		if ! process_environment "${env_name}" "${base_sha}" "${repo}"; then
			failed=1
		fi
		restore_base "${base_sha}" "${env_name}"
	done
	return "${failed}"
}

main "$@"
