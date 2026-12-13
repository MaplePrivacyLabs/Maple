#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
entrypoint_path="${ENTRYPOINT_UNDER_TEST:-$repo_root/entrypoint.sh}"
work_dir="$(mktemp -d)"
trap 'rm -rf "$work_dir"' EXIT

sed -n \
    '/^# BEGIN DB_HOSTNAME_EXTRACTION$/,/^# END DB_HOSTNAME_EXTRACTION$/p' \
    "$entrypoint_path" > "$work_dir/db_hosts.sh"

# shellcheck source=/dev/null
source "$work_dir/db_hosts.sh"

# Verify entrypoint.sh appends DB_HOSTNAME after all hardcoded enclave hosts.
prev_line=0
for pattern in \
    'echo "127.0.0.1 api.openai.com" >> /etc/hosts' \
    'echo "127.0.0.14 billing.opensecret.cloud" >> /etc/hosts' \
    'echo "127.0.0.18 flags.opensecret.cloud" >> /etc/hosts' \
    'echo "127.0.0.23 kagi.com" >> /etc/hosts' \
    'extract_and_validate_db_hostname "$decoded_db_url" /etc/hosts' \
    'echo "127.0.0.1 $DB_HOSTNAME" >> /etc/hosts'
do
    line="$(grep -nF "$pattern" "$entrypoint_path" | head -n 1 | cut -d: -f1)"
    if [ -z "$line" ] || [ "$line" -le "$prev_line" ]; then
        echo "expected entrypoint.sh pattern in order: $pattern" >&2
        exit 1
    fi
    prev_line="$line"
done

hosts_fixture="$work_dir/hosts"
cat > "$hosts_fixture" <<'EOF'
127.0.0.1 localhost
127.0.0.1 api.openai.com
127.0.0.14 billing.opensecret.cloud
127.0.0.18 flags.opensecret.cloud
127.0.0.23 kagi.com
EOF

dev_hosts_fixture="$work_dir/hosts.dev"
cat > "$dev_hosts_fixture" <<'EOF'
127.0.0.1 localhost
127.0.0.1 api.openai.com
127.0.0.14 billing-dev.opensecret.cloud
127.0.0.18 flags-dev.opensecret.cloud
127.0.0.23 kagi.com
EOF

assert_rejected_silent() {
    local bad_url="$1"
    local fixture="$2"
    local forbidden_substring="${3:-}"
    local stdout_file="$work_dir/rejected.stdout"
    local stderr_file="$work_dir/rejected.stderr"
    local status=0

    set +e
    extract_and_validate_db_hostname "$bad_url" "$fixture" >"$stdout_file" 2>"$stderr_file"
    status=$?
    set -e

    if [ "$status" -eq 0 ]; then
        echo "expected invalid DB URL to be rejected: $bad_url" >&2
        exit 1
    fi
    if [ -n "$forbidden_substring" ] && grep -Fq "$forbidden_substring" "$stdout_file" "$stderr_file"; then
        echo "rejected DB URL leaked sensitive substring to output" >&2
        exit 1
    fi
    if [ -s "$stdout_file" ] || [ -s "$stderr_file" ]; then
        echo "expected empty stdout/stderr for rejected DB URL, got stdout='$(cat "$stdout_file")' stderr='$(cat "$stderr_file")'" >&2
        exit 1
    fi
}

# Valid PostgreSQL URLs with and without explicit ports.
host="$(extract_and_validate_db_hostname "postgres://user:pass@rds-prod.abc123.us-east-2.rds.amazonaws.com:5432/opensecret?sslmode=require" "$hosts_fixture")"
if [ "$host" != "rds-prod.abc123.us-east-2.rds.amazonaws.com" ]; then
    echo "unexpected extracted host with port: $host" >&2
    exit 1
fi

host="$(extract_and_validate_db_hostname "postgresql://user:pass@DB.EXAMPLE.INTERNAL/app" "$hosts_fixture")"
if [ "$host" != "db.example.internal" ]; then
    echo "unexpected extracted host without port: $host" >&2
    exit 1
fi

# Injection, scheme downgrade, localhost, and hardcoded domain collisions (exact & mixed-case) must fail silently.
for bad_url in \
    "postgres://user:pass@db.example.internal api.openai.com/app" \
    $'postgres://user:pass@db.example.internal\n127.0.0.1 api.openai.com/app' \
    "postgres://user:pass@api.openai.com:5432/app" \
    "postgres://user:pass@billing.opensecret.cloud/app" \
    "postgres://user:pass@Billing.OpenSecret.Cloud/app" \
    "postgres://user:pass@flags.opensecret.cloud/app" \
    "postgres://user:pass@kagi.com/app" \
    "postgres://user:pass@KAGI.COM/app" \
    "postgres://user:pass@localhost:5432/app" \
    "http://user:pass@db.example.internal/app" \
    "postgres://user:pass@bad..host.internal/app" \
    "postgres://user:pass@-bad.internal/app"
do
    assert_rejected_silent "$bad_url" "$hosts_fixture"
done

# Dev mode host collisions must fail silently.
for dev_bad_url in \
    "postgres://user:pass@billing-dev.opensecret.cloud/app" \
    "postgres://user:pass@Billing-Dev.OpenSecret.Cloud/app" \
    "postgres://user:pass@flags-dev.opensecret.cloud/app" \
    "postgres://user:pass@kagi.com/app"
do
    assert_rejected_silent "$dev_bad_url" "$dev_hosts_fixture"
done

# Malformed credentials/authorities must fail silently without leaking plaintext passwords to stderr.
synthetic_pass="SYNTHETIC_DB_PASS_9f3a2c"
unicode_nfkc_userinfo_url="$(python3 -c 'import sys; sys.stdout.write(f"postgres://user:{sys.argv[1]}\u2100@db.example.internal:5432/app")' "$synthetic_pass")"
unicode_nfkc_host_url="$(python3 -c 'import sys; sys.stdout.write(f"postgres://user:{sys.argv[1]}@db\u2100.example.internal:5432/app")' "$synthetic_pass")"
for malformed_cred_url in \
    "postgres://user:${synthetic_pass}[@db.example.internal:5432/app" \
    "$unicode_nfkc_userinfo_url" \
    "$unicode_nfkc_host_url"
do
    assert_rejected_silent "$malformed_cred_url" "$hosts_fixture" "$synthetic_pass"
done

echo "entrypoint DB hostname extraction tests passed"
