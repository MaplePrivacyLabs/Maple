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
127.0.0.23 kagi.com
EOF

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

# Injection, scheme downgrade, localhost, and hardcoded domain collisions must fail.
for bad_url in \
    "postgres://user:pass@db.example.internal api.openai.com/app" \
    $'postgres://user:pass@db.example.internal\n127.0.0.1 api.openai.com/app' \
    "postgres://user:pass@api.openai.com:5432/app" \
    "postgres://user:pass@billing.opensecret.cloud/app" \
    "postgres://user:pass@localhost:5432/app" \
    "http://user:pass@db.example.internal/app" \
    "postgres://user:pass@bad..host.internal/app" \
    "postgres://user:pass@-bad.internal/app"
do
    if extract_and_validate_db_hostname "$bad_url" "$hosts_fixture" >/dev/null 2>&1; then
        echo "expected invalid DB URL to be rejected: $bad_url" >&2
        exit 1
    fi
done

echo "entrypoint DB hostname extraction tests passed"
