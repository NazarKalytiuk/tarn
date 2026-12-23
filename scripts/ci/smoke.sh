#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TMP_DIR="$(mktemp -d)"
SERVER_LOG="${TMP_DIR}/demo-server.log"
SERVER_PORT=38080

cleanup() {
  if [[ -n "${SERVER_PID:-}" ]]; then
    kill "${SERVER_PID}" >/dev/null 2>&1 || true
    wait "${SERVER_PID}" >/dev/null 2>&1 || true
  fi
  rm -rf "${TMP_DIR}"
}

trap cleanup EXIT

cd "${ROOT_DIR}"
cargo build --release -p tarn -p demo-server

DEMO_BIN="${ROOT_DIR}/target/release/demo-server"
PORT="${SERVER_PORT}" "${DEMO_BIN}" >"${SERVER_LOG}" 2>&1 &
SERVER_PID=$!

for _ in $(seq 1 50); do
  if curl -fsS "http://127.0.0.1:${SERVER_PORT}/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done

if ! curl -fsS "http://127.0.0.1:${SERVER_PORT}/health" >/dev/null; then
  echo "demo-server did not start"
  cat "${SERVER_LOG}"
  exit 1
fi

PROJECT_DIR="${TMP_DIR}/project"
mkdir -p "${PROJECT_DIR}"
(
  cd "${PROJECT_DIR}"
  "${ROOT_DIR}/target/release/tarn" init
  cat <<EOF > "${PROJECT_DIR}/tarn.env.yaml"
base_url: "http://127.0.0.1:${SERVER_PORT}"
EOF
  "${ROOT_DIR}/target/release/tarn" run >/dev/null
)

# Every example meant for the demo server must pass against it.
set +e
EXAMPLES_OUTPUT="$("${ROOT_DIR}/target/release/tarn" run \
  "${ROOT_DIR}/examples/demo-server" "${ROOT_DIR}"/examples/*.tarn.yaml \
  --allow-exec --no-last-run-json --no-fixtures --format llm \
  --var "base_url=http://127.0.0.1:${SERVER_PORT}" 2>&1)"
EXAMPLES_EXIT=$?
set -e
if [[ "${EXAMPLES_EXIT}" -ne 0 ]]; then
  echo "examples failed against the demo server (exit ${EXAMPLES_EXIT})"
  echo "${EXAMPLES_OUTPUT}"
  exit 1
fi

# The benchmark example: every step, then its mix against that result.
BENCH=("${ROOT_DIR}/target/release/tarn" bench
  "${ROOT_DIR}/examples/demo-server/benchmark.tarn.yaml"
  --var "base_url=http://127.0.0.1:${SERVER_PORT}")
"${BENCH[@]}" --all --export "json=${TMP_DIR}/bench.json" >/dev/null
"${BENCH[@]}" --mix --baseline "${TMP_DIR}/bench.json" --export "html=${TMP_DIR}/bench.html" >/dev/null
grep -q 'id="report"' "${TMP_DIR}/bench.html"

# Examples are written the way `tarn fmt` writes them (files with
# comments are skipped by fmt, so it leaves those as they are).
"${ROOT_DIR}/target/release/tarn" fmt --check "${ROOT_DIR}/examples"

FAIL_DIR="${TMP_DIR}/assertion-failure"
mkdir -p "${FAIL_DIR}/tests"
cat <<EOF > "${FAIL_DIR}/tarn.env.yaml"
base_url: "http://127.0.0.1:${SERVER_PORT}"
EOF
cat <<'EOF' > "${FAIL_DIR}/tests/failing.tarn.yaml"
name: Assertion failure
steps:
  - name: Wrong status
    request:
      method: GET
      url: "{{ env.base_url }}/health"
    assert:
      status: 201
EOF

set +e
ASSERTION_OUTPUT="$("${ROOT_DIR}/target/release/tarn" run --format json "${FAIL_DIR}/tests/failing.tarn.yaml" 2>&1)"
ASSERTION_EXIT=$?
set -e

if [[ "${ASSERTION_EXIT}" -ne 1 ]]; then
  echo "Expected assertion failure exit code 1, got ${ASSERTION_EXIT}"
  echo "${ASSERTION_OUTPUT}"
  exit 1
fi

grep -q '"failure_category": "assertion_failed"' <<<"${ASSERTION_OUTPUT}"

set +e
RUNTIME_OUTPUT="$("${ROOT_DIR}/target/release/tarn" run --format json --var base_url=http://127.0.0.1:1 "${PROJECT_DIR}/tests/health.tarn.yaml" 2>&1)"
RUNTIME_EXIT=$?
set -e

if [[ "${RUNTIME_EXIT}" -ne 3 ]]; then
  echo "Expected runtime failure exit code 3, got ${RUNTIME_EXIT}"
  echo "${RUNTIME_OUTPUT}"
  exit 1
fi

grep -q '"failure_category": "connection_error"' <<<"${RUNTIME_OUTPUT}"
