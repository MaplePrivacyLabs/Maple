#!/usr/bin/env bash
# ci.yml's os-sdk-e2e lane: both in-tree SDKs against the in-tree OpenSecret
# backend and a disposable PostgreSQL on 127.0.0.1:5432 (a ci.yml service; the
# backend's dev shell uses the same database URL). The EXIT trap stops the
# backend and, on failure, prints its log.
set -euo pipefail
cd "$(dirname "$0")/../.."

export APP_MODE=local
export BILLING_API_KEY=sdk-ci-billing-key
export DATABASE_URL=postgres://opensecret_user:password@127.0.0.1:5432/opensecret
export ENCLAVE_SECRET_MOCK=1111111111111111111111111111111111111111111111111111111111111111
export JWT_SECRET=2222222222222222222222222222222222222222222222222222222222222222
export OPENAI_API_BASE=http://127.0.0.1:9
export OPENSECRET_BIND_ADDR=127.0.0.1:3000
export OPENSECRET_DEV_CONTAINERS=0
export OPENSECRET_DEV_DATABASE_URL=postgres://opensecret_user:password@127.0.0.1:5432/opensecret
export OPENSECRET_DEV_ENV=0
export OPENSECRET_DEV_POSTGRES=0
export RUST_LOG=opensecret=info
export TINFOIL_API_KEY=sdk-integration-placeholder
export VITE_OPEN_SECRET_API_URL=http://127.0.0.1:3000
export VITE_OPEN_SECRET_PCR_ENVIRONMENT=development
export VITE_TEST_CLIENT_ID=ba5a14b5-d915-47b1-b7b1-afda52bc5fc6
export VITE_TEST_DEVELOPER_EMAIL=sdk-ci-developer@local.test
export VITE_TEST_DEVELOPER_INVITE_CODE=11111111-1111-4111-8111-111111111111
export VITE_TEST_DEVELOPER_NAME='SDK CI Developer'
export VITE_TEST_DEVELOPER_PASSWORD=Maple-sdk-ci-test-1234
export VITE_TEST_EMAIL=sdk-ci-user@local.test
export VITE_TEST_NAME='SDK CI User'
export VITE_TEST_PASSWORD=Maple-sdk-ci-test-1234
RUNNER_TEMP="${RUNNER_TEMP:-$(mktemp -d)}"

finish() {
  status=$?
  # Show OpenSecret log on failure
  if [[ $status -ne 0 ]]; then
    tail -n 300 "${RUNNER_TEMP}/opensecret.log" || true
  fi
  # Stop OpenSecret and the local CI billing stub
  if [[ -f "${RUNNER_TEMP}/opensecret.pid" ]]; then
    kill "$(cat "${RUNNER_TEMP}/opensecret.pid")" 2>/dev/null || true
  fi
  if [[ -f "${RUNNER_TEMP}/billing_stub.pid" ]]; then
    kill "$(cat "${RUNNER_TEMP}/billing_stub.pid")" 2>/dev/null || true
  fi
}
trap finish EXIT

# Migrate the disposable database and build OpenSecret
nix develop --no-update-lock-file './services/opensecret?submodules=1#ci' -c bash -c '
  set -euo pipefail
  cd services/opensecret
  diesel migration run
  cargo build --locked
'
nix develop --no-update-lock-file './services/opensecret?submodules=1#ci' -c \
  psql "${DATABASE_URL}" -X -v ON_ERROR_STOP=1 \
  -f sdk/test/integration/bootstrap.sql

# Verify OAuth persistence and encrypted callback flows
nix develop --no-update-lock-file './services/opensecret?submodules=1#ci' -c bash -c '
  set -euo pipefail
  cd services/opensecret
  bash ../../.agents/skills/validate-opensecret/scripts/disposable_db_tests.sh
'

# Loopback paid-plan stub (can_use=false keeps providerless CI inference on 403).
python3 - "${RUNNER_TEMP}/billing_stub.port" <<'PY' &
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        body = b'{"api_can_use":false,"frontend_can_use":false,"is_free":false}' if self.path.startswith("/v2/") else b'{"can_use":false,"is_free":false}'
        self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
open(sys.argv[1], "w").write(str(s.server_address[1]))
s.serve_forever()
PY
echo "$!" > "${RUNNER_TEMP}/billing_stub.pid"
until [[ -s "${RUNNER_TEMP}/billing_stub.port" ]]; do sleep 0.1; done
export BILLING_SERVER_URL="http://127.0.0.1:$(cat "${RUNNER_TEMP}/billing_stub.port")"

# Start and verify OpenSecret
(
  nix develop --no-update-lock-file './services/opensecret?submodules=1#ci' -c \
    services/opensecret/target/debug/opensecret \
    > "${RUNNER_TEMP}/opensecret.log" 2>&1 &
  echo "$!" > "${RUNNER_TEMP}/opensecret.pid"

  for _ in $(seq 1 60); do
    if curl --fail --silent --show-error --max-time 2 \
      "${VITE_OPEN_SECRET_API_URL}/health-check" >/dev/null; then
      echo "OpenSecret is ready."
      exit 0
    fi
    if ! kill -0 "$(cat "${RUNNER_TEMP}/opensecret.pid")" 2>/dev/null; then
      echo "OpenSecret exited before becoming ready." >&2
      tail -n 200 "${RUNNER_TEMP}/opensecret.log" >&2
      exit 1
    fi
    sleep 2
  done

  echo "OpenSecret did not become ready." >&2
  tail -n 200 "${RUNNER_TEMP}/opensecret.log" >&2
  exit 1
)

# Run TypeScript SDK integration tests
nix develop --no-update-lock-file ./sdk -c bash -c '
  set -euo pipefail
  cd sdk
  bun install --frozen-lockfile --ignore-scripts
  bun test src/lib/test/integration/api.test.ts --timeout 30000
'

# api.test.ts signs up the disposable email fixture. The inference and API-key
# tests need a verified account, matching the production authorization rule.
verification_count="$(
  nix develop --no-update-lock-file './services/opensecret?submodules=1#ci' -c \
    psql "$DATABASE_URL" -X -A -t -q -v ON_ERROR_STOP=1 \
    -v test_email="$VITE_TEST_EMAIL" <<'SQL'
WITH marked AS (
  UPDATE email_verifications AS ev
  SET is_verified = TRUE, updated_at = NOW()
  FROM users AS u
  WHERE u.uuid = ev.user_id AND u.email = :'test_email'
  RETURNING ev.user_id
)
SELECT COUNT(*) FROM marked;
SQL
)"
if [[ "$verification_count" != 1 ]]; then
  echo "Expected exactly one disposable SDK test account to become verified" >&2
  exit 1
fi

nix develop --no-update-lock-file ./sdk -c bash -c '
  set -euo pipefail
  cd sdk
  bun test src/lib/test/integration/ai.test.ts --timeout 30000
  bun test src/lib/test/integration/apiKeys.test.ts --timeout 30000
  bun test src/lib/test/integration/developer.test.ts --timeout 30000
  bun test src/lib/test/integration/oauthRedirect.test.ts --timeout 30000
'

# Run Rust SDK integration tests
nix develop --no-update-lock-file ./sdk -c bash -c '
  set -euo pipefail
  cd sdk/rust
  cargo test --locked --all-features --tests
  cargo test --locked --all-features --lib \
    client::tests::native_handoff_full_stack_round_trip \
    -- --ignored --exact --nocapture
  cargo test --locked --all-features --test managed_host_integration \
    live_managed_host_handoff_pop_refresh_revocation_and_logout \
    -- --ignored --exact --nocapture
'
