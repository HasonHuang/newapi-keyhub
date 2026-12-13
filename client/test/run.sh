#!/bin/sh
# Test the KeyHub collect client with a fake curl.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
AGENT="$ROOT/client/keyhub-collect.sh"
FAKE_BIN="$ROOT/client/test/fake-bin"

TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/keyhub-client-test.XXXXXX")
PASS=0
FAIL=0

cleanup() {
    rm -rf "$TMP_ROOT"
}
trap cleanup EXIT INT TERM HUP

ok() {
    PASS=$((PASS + 1))
    printf 'ok - %s\n' "$1"
}

not_ok() {
    FAIL=$((FAIL + 1))
    printf 'not ok - %s: %s\n' "$1" "$2"
}

assert_rc() { # name expected actual
    if [ "$2" -eq "$3" ]; then
        ok "$1"
    else
        not_ok "$1" "expected exit $2, got $3"
    fi
}

assert_file_contains() { # name file text
    if [ -f "$2" ] && grep -Fq "$3" "$2"; then
        ok "$1"
    else
        not_ok "$1" "missing '$3' in $2"
    fi
}

assert_file_missing() { # name file
    if [ -e "$2" ]; then
        not_ok "$1" "unexpected file $2"
    else
        ok "$1"
    fi
}

assert_dir_exists() { # name dir
    if [ -d "$2" ]; then
        ok "$1"
    else
        not_ok "$1" "missing directory $2"
    fi
}

assert_stdout_contains() { # name text
    if grep -Fq "$2" "$CASE_DIR/stdout"; then
        ok "$1"
    else
        not_ok "$1" "missing '$2' in stdout"
    fi
}

assert_stderr_contains() { # name text
    if grep -Fq "$2" "$CASE_DIR/stderr"; then
        ok "$1"
    else
        not_ok "$1" "missing '$2' in stderr"
    fi
}

assert_rc_not() { # name unexpected actual
    if [ "$2" -ne "$3" ]; then
        ok "$1"
    else
        not_ok "$1" "unexpected exit $2"
    fi
}

assert_file_equals() { # name file expected
    actual=$(cat "$2" 2>/dev/null || true)
    if [ "$actual" = "$3" ]; then
        ok "$1"
    else
        not_ok "$1" "body mismatch"
    fi
}

assert_file_not_contains() { # name file text
    if grep -Fq "$3" "$2" 2>/dev/null; then
        not_ok "$1" "unexpected '$3' in $2"
    else
        ok "$1"
    fi
}

assert_first_line() { # name file text
    actual=$(head -n 1 "$2" 2>/dev/null || true)
    if [ "$actual" = "$3" ]; then
        ok "$1"
    else
        not_ok "$1" "expected first line '$3', got '$actual'"
    fi
}

assert_last_line() { # name file text
    actual=$(tail -n 1 "$2" 2>/dev/null || true)
    if [ "$actual" = "$3" ]; then
        ok "$1"
    else
        not_ok "$1" "expected last line '$3', got '$actual'"
    fi
}

CASE_DIR=
CAPTURE_DIR=
SCRIPTS_DIR=
SUBSCRIPTIONS_FILE=
LOCK_DIR=
TOKEN_FILE=
CONFIG=
ENV_KEY_VALUE=
FAKE_POLL_RESPONSE_VALUE=
FAKE_SEND_RESPONSE_VALUE=
FAKE_REPORT_RESPONSE_VALUE=
FAKE_HTTP_CODE_VALUE=200
FAKE_POLL_HTTP_CODE_VALUE=
FAKE_SEND_HTTP_CODE_VALUE=
FAKE_REPORT_HTTP_CODE_VALUE=
FAKE_CURL_EXIT_VALUE=0
KEYHUB_URL_VALUE=
ENV_URL_VALUE=
ENV_TOKEN_VALUE=
ENV_SUBSCRIPTIONS_VALUE=
ENV_SUBSCRIPTIONS_FILE_VALUE=
KEYHUB_SUB_KEY_VALUE=
ENV_HOME_VALUE=
EMPTY_CONFIG=

write_config() {
    {
        printf 'KEYHUB_URL=%s\n' "${KEYHUB_URL_VALUE:-http://127.0.0.1:9}"
        printf 'KEYHUB_TOKEN_FILE="%s"\n' "$TOKEN_FILE"
        printf 'KEYHUB_HOME="%s"\n' "$CASE_DIR/home"
        printf 'LOCK_DIR="%s"\n' "$LOCK_DIR"
        printf 'KEYHUB_SUBSCRIPTIONS_FILE="%s"\n' "$SUBSCRIPTIONS_FILE"
        printf 'POLL_TIMEOUT_MS=10\n'
        printf 'HTTP_TIMEOUT_SECS=1\n'
        printf 'RUN_BUDGET_SECS=120\n'
    } > "$CONFIG"
}

start_case() {
    CASE_DIR=$(mktemp -d "$TMP_ROOT/case.XXXXXX")
    CAPTURE_DIR="$CASE_DIR/capture"
    SCRIPTS_DIR="$CASE_DIR/scripts"
    SUBSCRIPTIONS_FILE="$CASE_DIR/subscriptions.conf"
    LOCK_DIR="$CASE_DIR/lock"
    TOKEN_FILE="$CASE_DIR/agent.token"
    CONFIG="$CASE_DIR/agent.env"
    mkdir -p "$CAPTURE_DIR" "$SCRIPTS_DIR"
    : > "$SUBSCRIPTIONS_FILE"
    printf 'test-token\n' > "$TOKEN_FILE"
    chmod 600 "$TOKEN_FILE"
    ENV_KEY_VALUE=
    AGENT_XTRACE=
    FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"idle"}'
    FAKE_SEND_RESPONSE_VALUE='{"protocol":2,"action":"ok"}'
    FAKE_REPORT_RESPONSE_VALUE='{"protocol":2,"action":"ok"}'
    FAKE_HTTP_CODE_VALUE=200
    FAKE_POLL_HTTP_CODE_VALUE=
    FAKE_SEND_HTTP_CODE_VALUE=
    FAKE_REPORT_HTTP_CODE_VALUE=
    FAKE_CURL_EXIT_VALUE=0
    KEYHUB_URL_VALUE=
    ENV_URL_VALUE=
    ENV_TOKEN_VALUE=
    ENV_SUBSCRIPTIONS_VALUE=
    ENV_SUBSCRIPTIONS_FILE_VALUE=
    KEYHUB_SUB_KEY_VALUE=
    ENV_HOME_VALUE="$CASE_DIR/home"
    EMPTY_CONFIG="$CASE_DIR/empty.env"
    : > "$EMPTY_CONFIG"
    write_config
}

sync_subscriptions() {
    for path in "$SCRIPTS_DIR"/*.sh; do
        if [ ! -f "$path" ]; then
            continue
        fi
        name=${path##*/}
        name=${name%.sh}
        full="cli_a/$name"
        if ! grep -Fq "$full=" "$SUBSCRIPTIONS_FILE" 2>/dev/null; then
            printf '%s=%s\n' "$full" "$path" >> "$SUBSCRIPTIONS_FILE"
        fi
    done
}

run_agent() {
    sync_subscriptions
    key_env=
    if [ -n "${KEYHUB_SUB_KEY_VALUE:-}" ]; then
        key_env="KEYHUB_SUBSCRIPTION_KEY=$KEYHUB_SUB_KEY_VALUE"
    fi
    set +e
    env PATH="$FAKE_BIN:$PATH" \
        KEYHUB_AGENT_ENV="$CONFIG" \
        $key_env \
        FAKE_POLL_RESPONSE="$FAKE_POLL_RESPONSE_VALUE" \
        FAKE_SEND_RESPONSE="$FAKE_SEND_RESPONSE_VALUE" \
        FAKE_REPORT_RESPONSE="$FAKE_REPORT_RESPONSE_VALUE" \
        FAKE_HTTP_CODE="$FAKE_HTTP_CODE_VALUE" \
        FAKE_POLL_HTTP_CODE="$FAKE_POLL_HTTP_CODE_VALUE" \
        FAKE_SEND_HTTP_CODE="$FAKE_SEND_HTTP_CODE_VALUE" \
        FAKE_REPORT_HTTP_CODE="$FAKE_REPORT_HTTP_CODE_VALUE" \
        FAKE_CURL_EXIT="$FAKE_CURL_EXIT_VALUE" \
        FAKE_CAPTURE_DIR="$CAPTURE_DIR" \
        OPENAI_API_KEY="$ENV_KEY_VALUE" \
        sh ${AGENT_XTRACE:+-x} "$AGENT" "$@" > "$CASE_DIR/stdout" 2> "$CASE_DIR/stderr"
    RC=$?
    set -e
}

run_agent_env() {
    key_env=
    if [ -n "${KEYHUB_SUB_KEY_VALUE:-}" ]; then
        key_env="KEYHUB_SUBSCRIPTION_KEY=$KEYHUB_SUB_KEY_VALUE"
    fi
    set +e
    env PATH="$FAKE_BIN:$PATH" \
        KEYHUB_AGENT_ENV="$EMPTY_CONFIG" \
        KEYHUB_URL="$ENV_URL_VALUE" \
        KEYHUB_TOKEN="$ENV_TOKEN_VALUE" \
        KEYHUB_TOKEN_FILE= \
        KEYHUB_SUBSCRIPTIONS="$ENV_SUBSCRIPTIONS_VALUE" \
        KEYHUB_SUBSCRIPTIONS_FILE="$ENV_SUBSCRIPTIONS_FILE_VALUE" \
        $key_env \
        KEYHUB_HOME="$ENV_HOME_VALUE" \
        POLL_TIMEOUT_MS=10 \
        HTTP_TIMEOUT_SECS=1 \
        RUN_BUDGET_SECS=120 \
        FAKE_POLL_RESPONSE="$FAKE_POLL_RESPONSE_VALUE" \
        FAKE_SEND_RESPONSE="$FAKE_SEND_RESPONSE_VALUE" \
        FAKE_REPORT_RESPONSE="$FAKE_REPORT_RESPONSE_VALUE" \
        FAKE_HTTP_CODE="$FAKE_HTTP_CODE_VALUE" \
        FAKE_POLL_HTTP_CODE="$FAKE_POLL_HTTP_CODE_VALUE" \
        FAKE_SEND_HTTP_CODE="$FAKE_SEND_HTTP_CODE_VALUE" \
        FAKE_REPORT_HTTP_CODE="$FAKE_REPORT_HTTP_CODE_VALUE" \
        FAKE_CURL_EXIT="$FAKE_CURL_EXIT_VALUE" \
        FAKE_CAPTURE_DIR="$CAPTURE_DIR" \
        OPENAI_API_KEY="$ENV_KEY_VALUE" \
        sh ${AGENT_XTRACE:+-x} "$AGENT" "$@" > "$CASE_DIR/stdout" 2> "$CASE_DIR/stderr"
    RC=$?
    set -e
}

# 1. IDLE -> exit 0, no send.
start_case
run_agent
assert_rc "1 IDLE" 0 "$RC"
assert_file_missing "1 IDLE sends no result" "$CAPTURE_DIR/send.body"
assert_file_contains "1 IDLE sends POLL" "$CAPTURE_DIR/events.body" "\"action\":\"poll\""

# 2. COLLECT success -> send has ITEM and KEY.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-test-key\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":7,"job_uid":"job_test","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/claude","timeout_ms":5000}]}'
run_agent run
assert_rc "2 COLLECT success" 0 "$RC"
assert_file_contains "2 poll reports subscription" "$CAPTURE_DIR/events.body" "\"subscriptions\":[\"cli_a/claude\"]"
assert_file_contains "2 send has RESULT" "$CAPTURE_DIR/send.body" "\"job_uid\":\"job_test\""
assert_file_contains "2 send has ITEM" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/claude\",\"status\":\"ok\""
assert_file_contains "2 send has KEY" "$CAPTURE_DIR/send.body" "\"key\":\"sk-test-key\""

# 2b. Script file name is independent from the subscription name.
start_case
cat > "$SCRIPTS_DIR/get-key.sh" <<'EOF'
#!/bin/sh
printf 'sk-free-name\n'
EOF
chmod 700 "$SCRIPTS_DIR/get-key.sh"
printf 'cli_a/console=%s\n' "$SCRIPTS_DIR/get-key.sh" >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":7,"job_uid":"job_free","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/console","timeout_ms":5000}]}'
run_agent run
assert_rc "2b free script name" 0 "$RC"
assert_file_contains "2b free name item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/console\",\"status\":\"ok\""
assert_file_contains "2b free name key" "$CAPTURE_DIR/send.body" "\"key\":\"sk-free-name\""

# 2c. Invalid mapping name stops before the server call.
start_case
printf 'bad name=/tmp/script.sh\n' >> "$SUBSCRIPTIONS_FILE"
run_agent
assert_rc "2c invalid subscription name" 2 "$RC"
assert_file_missing "2c invalid name does not call server" "$CAPTURE_DIR/events.body"

# 2d. Uppercase or non-ASCII prefixes are rejected.
start_case
printf 'CLI_A/x=/tmp/x.sh\n' >> "$SUBSCRIPTIONS_FILE"
run_agent
assert_rc "2d uppercase prefix" 2 "$RC"
assert_file_missing "2d uppercase prefix does not call server" "$CAPTURE_DIR/events.body"
start_case
printf 'café/x=/tmp/x.sh\n' >> "$SUBSCRIPTIONS_FILE"
run_agent
assert_rc "2e non-ascii prefix" 2 "$RC"
assert_file_missing "2e non-ascii prefix does not call server" "$CAPTURE_DIR/events.body"

# 3. Subscription exit 1 -> ITEM ERROR command_failed.
start_case
cat > "$SCRIPTS_DIR/bad.sh" <<'EOF'
#!/bin/sh
exit 1
EOF
chmod 700 "$SCRIPTS_DIR/bad.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":8,"job_uid":"job_bad","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/bad","timeout_ms":5000}]}'
run_agent
assert_rc "3 subscription exit 1" 4 "$RC"
assert_stderr_contains "3 subscription failure message" "subscription cli_a/bad failed: command_failed"
assert_file_contains "3 command_failed" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/bad\",\"status\":\"error\",\"error\":\"command_failed\""

# 4. Subscription timeout -> ITEM ERROR timeout.
start_case
cat > "$SCRIPTS_DIR/slow.sh" <<'EOF'
#!/bin/sh
exec sleep 5
EOF
chmod 700 "$SCRIPTS_DIR/slow.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":9,"job_uid":"job_slow","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/slow","timeout_ms":1000}]}'
run_agent
assert_rc "4 subscription timeout" 4 "$RC"
assert_file_contains "4 timeout item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/slow\",\"status\":\"error\",\"error\":\"timeout\""

# 4b. The server timeout is honored, not a client default.
start_case
cat > "$SCRIPTS_DIR/slow.sh" <<'EOF'
#!/bin/sh
sleep 3
printf 'sk-slow-ok\n'
EOF
chmod 700 "$SCRIPTS_DIR/slow.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":9,"job_uid":"job_slow_server","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/slow","timeout_ms":4000}]}'
run_agent
assert_rc "4b server timeout wins" 0 "$RC"
assert_file_contains "4b server timeout item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/slow\",\"status\":\"ok\""

# 5. HTTP 401 -> exit 3.
start_case
FAKE_HTTP_CODE_VALUE=401
run_agent
assert_rc "5 HTTP 401" 3 "$RC"
assert_stderr_contains "5 HTTP 401 message" "authentication failed"
assert_file_missing "5 HTTP 401 sends no result" "$CAPTURE_DIR/send.body"

# 6. Live lock -> exit 6.
start_case
mkdir "$LOCK_DIR"
sleep 30 &
live_pid=$!
printf '%s\n' "$live_pid" > "$LOCK_DIR/pid"
run_agent
assert_rc "6 live lock" 6 "$RC"
assert_stderr_contains "6 live lock message" "another instance is running"
assert_file_missing "6 live lock does not call server" "$CAPTURE_DIR/events.body"
kill "$live_pid" 2>/dev/null || true
wait "$live_pid" 2>/dev/null || true

# 6b. Live lock with an old start time -> exit 6, not stolen.
start_case
mkdir "$LOCK_DIR"
sleep 30 &
live_pid=$!
printf '%s\n' "$live_pid" > "$LOCK_DIR/pid"
printf '0\n' > "$LOCK_DIR/started"
run_agent
assert_rc "6b live old lock" 6 "$RC"
assert_file_missing "6b live old lock does not call server" "$CAPTURE_DIR/events.body"
kill "$live_pid" 2>/dev/null || true
wait "$live_pid" 2>/dev/null || true

# 7. Stale lock with a dead PID and the owner marker -> run normally.
start_case
mkdir "$LOCK_DIR"
sh -c 'exit 0' &
dead_pid=$!
wait "$dead_pid" 2>/dev/null || true
printf '%s\n' "$dead_pid" > "$LOCK_DIR/pid"
printf '%s\n' "$dead_pid" > "$LOCK_DIR/.keyhub-agent-lock"
run_agent
assert_rc "7 stale lock" 0 "$RC"
assert_file_contains "7 stale lock polls" "$CAPTURE_DIR/events.body" "\"action\":\"poll\""
assert_file_missing "7 stale lock is removed" "$LOCK_DIR"

# 7b. Stale directory with a dead PID and no owner marker -> recover.
# A directory with a dead PID and no owner marker must not block forever.
start_case
mkdir "$LOCK_DIR"
sh -c 'exit 0' &
dead_pid=$!
wait "$dead_pid" 2>/dev/null || true
printf '%s\n' "$dead_pid" > "$LOCK_DIR/pid"
run_agent
assert_rc "7b stale lock without marker" 0 "$RC"
assert_file_contains "7b stale lock without marker polls" "$CAPTURE_DIR/events.body" "\"action\":\"poll\""
assert_file_missing "7b stale lock without marker is removed" "$LOCK_DIR"

# 7c. Old directory with no agent files -> exit 6, directory kept.
start_case
mkdir "$LOCK_DIR"
printf 'keep\n' > "$LOCK_DIR/unrelated"
touch -t 200001010000 "$LOCK_DIR"
run_agent
assert_rc "7c foreign directory" 6 "$RC"
assert_stderr_contains "7c foreign directory message" "cannot remove stale lock"
assert_file_contains "7c foreign directory kept" "$LOCK_DIR/unrelated" "keep"

# 7d. Empty stale directory from a crash between mkdir and own_lock is removed.
start_case
mkdir "$LOCK_DIR"
touch -t 200001010000 "$LOCK_DIR"
run_agent
assert_rc "7d empty stale lock" 0 "$RC"
assert_file_missing "7d empty stale lock is removed" "$LOCK_DIR"

# 8. Non-executable script -> permission_denied.
start_case
cat > "$SCRIPTS_DIR/noexec.sh" <<'EOF'
#!/bin/sh
printf 'sk-noexec\n'
EOF
chmod 644 "$SCRIPTS_DIR/noexec.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":10,"job_uid":"job_noexec","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/noexec","timeout_ms":5000}]}'
run_agent
assert_rc "8 permission denied" 4 "$RC"
assert_file_contains "8 permission_denied" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/noexec\",\"status\":\"error\",\"error\":\"permission_denied\""

# 9. 401 on send -> exit 3.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-send-401\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_SEND_HTTP_CODE_VALUE=401
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":11,"job_uid":"job_send","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/claude","timeout_ms":5000}]}'
run_agent
assert_rc "9 send 401" 3 "$RC"
assert_stderr_contains "9 send 401 message" "authentication failed"
assert_file_contains "9 send body exists" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/claude\",\"status\":\"ok\""

# 9b. 400 on send -> exit 4 with the server reason. The loop keeps running.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-send-400\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_SEND_HTTP_CODE_VALUE=400
FAKE_SEND_RESPONSE_VALUE='{"protocol":2,"error":"job_expired"}'
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":11,"job_uid":"job_send_400","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/claude","timeout_ms":5000}]}'
run_agent
assert_rc "9b send 400" 4 "$RC"
assert_stderr_contains "9b send 400 reason" "server rejected the request: job_expired"

# 9c. 413 on send -> exit 4.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-send-413\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_SEND_HTTP_CODE_VALUE=413
FAKE_SEND_RESPONSE_VALUE='{"protocol":2,"error":"bad_request"}'
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":11,"job_uid":"job_send_413","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/claude","timeout_ms":5000}]}'
run_agent
assert_rc "9c send 413" 4 "$RC"
assert_stderr_contains "9c send 413 reason" "server rejected the request: bad_request"

# 10. curl exit 28 -> exit 5.
start_case
FAKE_CURL_EXIT_VALUE=28
FAKE_HTTP_CODE_VALUE=000
run_agent
assert_rc "10 curl timeout" 5 "$RC"
assert_stderr_contains "10 curl timeout message" "cannot reach the server"

# 11. check success -> exit 0 and prints subscriptions.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-check\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[{"name":"cli_a/claude","state":"available"},{"name":"cli_a/ghost","state":"missing"}]}'
run_agent check
assert_rc "11 check success" 0 "$RC"
assert_stdout_contains "11 check client line" "client: cli_test active"
assert_stdout_contains "11 check script subscription" "subscription cli_a/claude: available (local: script)"
assert_stdout_contains "11 check missing subscription" "subscription cli_a/ghost: missing (local: missing)"
assert_stdout_contains "11 check token line" "token: file"
assert_stdout_contains "11 check config line" "config: ok"
assert_file_missing "11 check sends no result" "$CAPTURE_DIR/send.body"
assert_file_contains "11 check request" "$CAPTURE_DIR/events.body" "\"action\":\"check\""

# 12. Env subscription -> ITEM OK with the env value.
start_case
ENV_KEY_VALUE="sk-env-key"
printf 'cli_a/envkey=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":12,"job_uid":"job_env","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/envkey","timeout_ms":5000}]}'
run_agent
assert_rc "12 env subscription" 0 "$RC"
assert_file_contains "12 env item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/envkey\",\"status\":\"ok\""
assert_file_contains "12 env key" "$CAPTURE_DIR/send.body" "\"key\":\"sk-env-key\""

# 13. Loose token file mode -> exit 2.
start_case
chmod 644 "$TOKEN_FILE"
run_agent
assert_rc "13 token mode" 2 "$RC"
assert_file_missing "13 token mode does not call server" "$CAPTURE_DIR/events.body"

# 14. HTTP 409 already_polling -> exit 6.
start_case
FAKE_POLL_HTTP_CODE_VALUE=409
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"error":"already_polling"}'
run_agent
assert_rc "14 already_polling 409" 6 "$RC"
assert_stderr_contains "14 already_polling message" "another poll is in progress"

# 14b. HTTP 400 prints the server reason.
start_case
FAKE_POLL_HTTP_CODE_VALUE=400
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"error":"bad_request"}'
run_agent
assert_rc "14b bad request" 2 "$RC"
assert_file_contains "14b reason" "$CASE_DIR/stderr" "server rejected the request: bad_request"

# 15. check ignores a live lock and still calls the server.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-check-lock\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_lock","status":"active"},"subscriptions":[{"name":"cli_a/claude","state":"available"}]}'
mkdir "$LOCK_DIR"
sleep 30 &
live_pid=$!
printf '%s\n' "$live_pid" > "$LOCK_DIR/pid"
run_agent check
assert_rc "15 check with live lock" 0 "$RC"
assert_rc_not "15 check exit is not 6" 6 "$RC"
assert_file_contains "15 check still polls" "$CAPTURE_DIR/events.body" "\"action\":\"check\""
assert_stdout_contains "15 check prints client" "client: cli_lock active"
kill "$live_pid" 2>/dev/null || true
wait "$live_pid" 2>/dev/null || true

# 16. Script mode 755 -> allowed. 775 -> permission_denied.
start_case
cat > "$SCRIPTS_DIR/wide.sh" <<'EOF'
#!/bin/sh
printf 'sk-wide\n'
EOF
chmod 755 "$SCRIPTS_DIR/wide.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":20,"job_uid":"job_wide","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/wide","timeout_ms":5000}]}'
run_agent
assert_rc "16 mode 755" 0 "$RC"
assert_file_contains "16 mode 755 item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/wide\",\"status\":\"ok\""
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_wide","status":"active"},"subscriptions":[{"name":"cli_a/wide","state":"available"}]}'
run_agent check
assert_rc "16 check mode 755" 0 "$RC"
assert_stdout_contains "16 check mode 755 script" "subscription cli_a/wide: available (local: script)"

# 16b. Group-writable script -> permission_denied.
start_case
cat > "$SCRIPTS_DIR/group.sh" <<'EOF'
#!/bin/sh
printf 'sk-group\n'
EOF
chmod 775 "$SCRIPTS_DIR/group.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":20,"job_uid":"job_group","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/group","timeout_ms":5000}]}'
run_agent
assert_rc "16b mode 775" 4 "$RC"
assert_file_contains "16b mode 775 permission" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/group\",\"status\":\"error\",\"error\":\"permission_denied\""
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_group","status":"active"},"subscriptions":[{"name":"cli_a/group","state":"available"}]}'
run_agent check
assert_rc "16b check mode 775" 0 "$RC"
assert_stdout_contains "16b check permission error" "subscription cli_a/group: available (local: script (permission error))"

# 17. Output larger than 4096 bytes -> too_large.
start_case
cat > "$SCRIPTS_DIR/big.sh" <<'EOF'
#!/bin/sh
printf '%5000s\n' '' | tr ' ' 'x'
EOF
chmod 700 "$SCRIPTS_DIR/big.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":21,"job_uid":"job_big","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/big","timeout_ms":5000}]}'
run_agent
assert_rc "17 too_large" 4 "$RC"
assert_file_contains "17 too_large item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/big\",\"status\":\"error\",\"error\":\"too_large\""

# 18. Three non-empty output lines -> multiple_keys.
start_case
cat > "$SCRIPTS_DIR/multi.sh" <<'EOF'
#!/bin/sh
printf 'sk-multi\n'
printf 'model-a\n'
printf 'sk-second\n'
EOF
chmod 700 "$SCRIPTS_DIR/multi.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":22,"job_uid":"job_multi","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/multi","timeout_ms":5000}]}'
run_agent
assert_rc "18 multiple_keys" 4 "$RC"
assert_file_contains "18 multiple_keys item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/multi\",\"status\":\"error\",\"error\":\"multiple_keys\""

# 19. Script exit 126 -> permission_denied.
start_case
cat > "$SCRIPTS_DIR/e126.sh" <<'EOF'
#!/bin/sh
exit 126
EOF
chmod 700 "$SCRIPTS_DIR/e126.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":23,"job_uid":"job_126","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/e126","timeout_ms":5000}]}'
run_agent
assert_rc "19 exit 126" 4 "$RC"
assert_file_contains "19 exit 126 item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/e126\",\"status\":\"error\",\"error\":\"permission_denied\""

# 20. Script exit 127 -> not_found.
start_case
cat > "$SCRIPTS_DIR/e127.sh" <<'EOF'
#!/bin/sh
exit 127
EOF
chmod 700 "$SCRIPTS_DIR/e127.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":24,"job_uid":"job_127","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/e127","timeout_ms":5000}]}'
run_agent
assert_rc "20 exit 127" 4 "$RC"
assert_file_contains "20 exit 127 item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/e127\",\"status\":\"error\",\"error\":\"not_found\""

# 21. Full result body keeps SUBSCRIPTION order.
start_case
cat > "$SCRIPTS_DIR/alpha.sh" <<'EOF'
#!/bin/sh
printf 'sk-alpha\n'
EOF
chmod 700 "$SCRIPTS_DIR/alpha.sh"
cat > "$SCRIPTS_DIR/beta.sh" <<'EOF'
#!/bin/sh
printf 'sk-beta\n'
EOF
chmod 700 "$SCRIPTS_DIR/beta.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":30,"job_uid":"job_order","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/beta","timeout_ms":5000},{"name":"cli_a/alpha","timeout_ms":5000}]}'
run_agent
assert_rc "21 subscription order" 0 "$RC"
expected_body='{"protocol":2,"job_uid":"job_order","items":[{"subscription":"cli_a/beta","status":"ok","key":"sk-beta"},{"subscription":"cli_a/alpha","status":"ok","key":"sk-alpha"}]}'
assert_file_equals "21 full body" "$CAPTURE_DIR/send.body" "$expected_body"

# 23. HTTP 426 protocol version error -> exit 2.
start_case
FAKE_POLL_HTTP_CODE_VALUE=426
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"error":"protocol_unsupported"}'
run_agent
assert_rc "23 HTTP 426 protocol" 2 "$RC"
assert_stderr_contains "23 HTTP 426 message" "protocol version is not supported"

# 23b. Protocol mismatch on send exits 2.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-send-426\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_SEND_HTTP_CODE_VALUE=426
FAKE_SEND_RESPONSE_VALUE='{"protocol":2,"error":"protocol_unsupported"}'
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":23,"job_uid":"job_send_426","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/claude","timeout_ms":5000}]}'
run_agent
assert_rc "23b send 426" 2 "$RC"
assert_stderr_contains "23b send 426 message" "protocol version is not supported"

# 24. Remote http:// URL -> exit 2 and no server call.
start_case
KEYHUB_URL_VALUE=http://example.com
write_config
run_agent
assert_rc "24 remote http" 2 "$RC"
assert_file_missing "24 remote http does not call server" "$CAPTURE_DIR/events.body"

# 25. Loopback http:// URL -> run normally.
start_case
KEYHUB_URL_VALUE=http://127.0.0.1:9
write_config
run_agent
assert_rc "25 loopback http" 0 "$RC"
assert_file_contains "25 loopback http polls" "$CAPTURE_DIR/events.body" "\"action\":\"poll\""

# 26. https:// URL -> run normally.
start_case
KEYHUB_URL_VALUE=https://example.com
write_config
run_agent
assert_rc "26 https" 0 "$RC"
assert_file_contains "26 https polls" "$CAPTURE_DIR/events.body" "\"action\":\"poll\""

# 28. Environment-only config collects without reading a token file.
start_case
cat > "$SCRIPTS_DIR/env.sh" <<'EOF'
#!/bin/sh
printf 'sk-env-key\n'
EOF
chmod 700 "$SCRIPTS_DIR/env.sh"
printf 'unused-token\n' > "$TOKEN_FILE"
chmod 644 "$TOKEN_FILE"
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=env-token
ENV_SUBSCRIPTIONS_VALUE="cli_a/env=$SCRIPTS_DIR/env.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":28,"job_uid":"job_env","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/env","timeout_ms":5000}]}'
run_agent_env run
assert_rc "28 env config collects" 0 "$RC"
assert_file_contains "28 env config reports subscription" "$CAPTURE_DIR/events.body" "\"subscriptions\":[\"cli_a/env\"]"
assert_file_contains "28 env config sends item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/env\",\"status\":\"ok\""
assert_file_contains "28 token in curl config" "$CAPTURE_DIR/curl.conf" "Authorization: Bearer env-token"

# 29. Environment check prints token source and dependencies.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-check\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=check-token
ENV_SUBSCRIPTIONS_VALUE="cli_a/claude=$SCRIPTS_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[{"name":"cli_a/claude","state":"available"}]}'
run_agent_env check
assert_rc "29 env check" 0 "$RC"
assert_stdout_contains "29 check token env" "token: env"
assert_stdout_contains "29 check dependencies" "dependencies: ok"
assert_stdout_contains "29 check script" "subscription cli_a/claude: available (local: script)"
assert_file_contains "29 check request" "$CAPTURE_DIR/events.body" "\"action\":\"check\""

# 30. More than 32 reported subscriptions -> exit 2 before network.
start_case
: > "$SUBSCRIPTIONS_FILE"
subscription_index=1
while [ "$subscription_index" -le 33 ]; do
    printf 'cli_a/s%s=env:VAR%s\n' "$subscription_index" "$subscription_index" >> "$SUBSCRIPTIONS_FILE"
    subscription_index=$((subscription_index + 1))
done
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=env-token
ENV_SUBSCRIPTIONS_FILE_VALUE="$SUBSCRIPTIONS_FILE"
run_agent_env check
assert_rc "30 subscription limit" 2 "$RC"
assert_file_contains "30 subscription limit message" "$CASE_DIR/stderr" "at most 32 subscriptions"
assert_file_missing "30 limit does not call server" "$CAPTURE_DIR/events.body"

# 31. Insecure KEYHUB_HOME -> exit 2 before network.
start_case
mkdir -p "$CASE_DIR/insecure-home"
chmod 777 "$CASE_DIR/insecure-home"
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=env-token
ENV_HOME_VALUE="$CASE_DIR/insecure-home"
run_agent_env check
assert_rc "31 insecure home" 2 "$RC"
assert_file_contains "31 insecure home message" "$CASE_DIR/stderr" "must not be writable by group or others"
assert_file_missing "31 insecure home does not call server" "$CAPTURE_DIR/events.body"

# 31b. Symlinked KEYHUB_HOME -> exit 2 before network.
start_case
mkdir -p "$CASE_DIR/real-home"
chmod 700 "$CASE_DIR/real-home"
ln -s "$CASE_DIR/real-home" "$CASE_DIR/link-home"
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=env-token
ENV_HOME_VALUE="$CASE_DIR/link-home"
run_agent_env check
assert_rc "31b symlink home" 2 "$RC"
assert_file_contains "31b symlink home message" "$CASE_DIR/stderr" "must not be a symbolic link"
assert_file_missing "31b symlink home does not call server" "$CAPTURE_DIR/events.body"

# 31c. Symlinked LOCK_DIR -> exit 2 before network.
start_case
mkdir -p "$CASE_DIR/keep"
ln -s "$CASE_DIR/keep" "$LOCK_DIR"
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=env-token
export LOCK_DIR
run_agent_env
unset LOCK_DIR
assert_rc "31c symlink lock" 2 "$RC"
assert_file_contains "31c symlink lock message" "$CASE_DIR/stderr" "LOCK_DIR must not be a symbolic link"
assert_file_missing "31c symlink lock does not call server" "$CAPTURE_DIR/events.body"

# 32. Check with no subscriptions reports none.
start_case
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=env-token
ENV_SUBSCRIPTIONS_FILE_VALUE="$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[]}'
run_agent_env check
assert_rc "32 empty mapping check" 0 "$RC"
assert_stdout_contains "32 empty mapping none" "subscriptions: none"
assert_file_contains "32 empty mapping request" "$CAPTURE_DIR/events.body" "\"action\":\"check\""

# 33. Environment token overrides a file token file.
start_case
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[]}'
export KEYHUB_TOKEN='env-token'
run_agent check
unset KEYHUB_TOKEN
assert_rc "33 env token wins" 0 "$RC"
assert_stdout_contains "33 env token source" "token: env"

# 33b. Environment token file overrides a file token.
start_case
printf 'env-token\n' > "$CASE_DIR/env.token"
chmod 600 "$CASE_DIR/env.token"
printf "KEYHUB_TOKEN='file-token'\n" >> "$CONFIG"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[]}'
export KEYHUB_TOKEN_FILE="$CASE_DIR/env.token"
run_agent check
unset KEYHUB_TOKEN_FILE
assert_rc "33b env token file wins" 0 "$RC"
assert_file_contains "33b env token file used" "$CAPTURE_DIR/curl.conf" "Authorization: Bearer env-token"

# 34. Environment mapping overrides a file mapping.
start_case
printf 'cli_a/fileonly=env:HOME\n' >> "$SUBSCRIPTIONS_FILE"
export KEYHUB_SUBSCRIPTIONS='cli_a/envonly=env:HOME'
run_agent
unset KEYHUB_SUBSCRIPTIONS
assert_rc "34 env mapping wins" 0 "$RC"
assert_file_contains "34 env mapping reported" "$CAPTURE_DIR/events.body" "\"subscriptions\":[\"cli_a/envonly\"]"
assert_file_not_contains "34 file mapping ignored" "$CAPTURE_DIR/events.body" "cli_a/fileonly"

# 35. Environment mapping file overrides a file inline mapping.
start_case
ENV_SIDE_FILE="$CASE_DIR/env-subs.conf"
printf 'cli_a/envfile=env:HOME\n' > "$ENV_SIDE_FILE"
printf "KEYHUB_SUBSCRIPTIONS='cli_a/inline=env:HOME'\n" >> "$CONFIG"
export KEYHUB_SUBSCRIPTIONS_FILE="$ENV_SIDE_FILE"
run_agent
unset KEYHUB_SUBSCRIPTIONS_FILE
assert_rc "35 env mapping file wins" 0 "$RC"
assert_file_contains "35 env mapping file reported" "$CAPTURE_DIR/events.body" "\"subscriptions\":[\"cli_a/envfile\"]"
assert_file_not_contains "35 file inline mapping ignored" "$CAPTURE_DIR/events.body" "cli_a/inline"

# 36. A token in the config file is reported as file.
start_case
{
    printf 'KEYHUB_URL=http://127.0.0.1:9\n'
    printf "KEYHUB_TOKEN='file-token'\n"
    printf 'KEYHUB_SUBSCRIPTIONS_FILE="%s"\n' "$SUBSCRIPTIONS_FILE"
    printf 'LOCK_DIR="%s"\n' "$LOCK_DIR"
    printf 'POLL_TIMEOUT_MS=10\nHTTP_TIMEOUT_SECS=1\nRUN_BUDGET_SECS=120\n'
} > "$CONFIG"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[]}'
run_agent check
assert_rc "36 file token check" 0 "$RC"
assert_stdout_contains "36 file token source" "token: file"

# 37. A name-only mapping reads KEYHUB_SUBSCRIPTION_KEY.
start_case
KEYHUB_SUB_KEY_VALUE=sk-default-key
printf 'cli_a/default\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":37,"job_uid":"job_default","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/default","timeout_ms":5000}]}'
run_agent run
assert_rc "37 default key" 0 "$RC"
assert_file_contains "37 default key reported" "$CAPTURE_DIR/events.body" "\"subscriptions\":[\"cli_a/default\"]"
assert_file_contains "37 default key item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/default\",\"status\":\"ok\""
assert_file_contains "37 default key value" "$CAPTURE_DIR/send.body" "\"key\":\"sk-default-key\""

# 38. A name-only mapping without KEYHUB_SUBSCRIPTION_KEY reports not_found.
start_case
printf 'cli_a/nokey\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":38,"job_uid":"job_nokey","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/nokey","timeout_ms":5000}]}'
run_agent run
assert_rc "38 missing default key" 4 "$RC"
assert_file_contains "38 missing default key item" "$CAPTURE_DIR/send.body" "\"subscription\":\"cli_a/nokey\",\"status\":\"error\",\"error\":\"not_found\""

# 39. check shows a name-only mapping as a local environment value.
start_case
KEYHUB_SUB_KEY_VALUE=sk-check-key
printf 'cli_a/default\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[{"name":"cli_a/default","state":"available"}]}'
run_agent check
assert_rc "39 check default key" 0 "$RC"
assert_stdout_contains "39 check default key set" "subscription cli_a/default: available (local: env)"

# 39b. check shows a missing default key as not set.
start_case
printf 'cli_a/nokey\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[{"name":"cli_a/nokey","state":"missing"}]}'
run_agent check
assert_rc "39b check missing default key" 0 "$RC"
assert_stdout_contains "39b check missing default key" "subscription cli_a/nokey: missing (local: env (not set))"

# 40. agent.env can read KEYHUB_SUBSCRIPTION_KEY from another env var.
start_case
ENV_KEY_VALUE=sk-from-env-file
printf 'KEYHUB_SUBSCRIPTION_KEY=$OPENAI_API_KEY\n' >> "$CONFIG"
printf 'cli_a/default\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":40,"job_uid":"job_filekey","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/default","timeout_ms":5000}]}'
run_agent run
assert_rc "40 file default key" 0 "$RC"
assert_file_contains "40 file default key value" "$CAPTURE_DIR/send.body" "\"key\":\"sk-from-env-file\""

# 41. Subscription scripts do not inherit KEYHUB_SUBSCRIPTION_KEY.
start_case
KEYHUB_SUB_KEY_VALUE=sk-secret-default
cat > "$SCRIPTS_DIR/inherit.sh" <<'EOF'
#!/bin/sh
if printenv KEYHUB_SUBSCRIPTION_KEY >/dev/null 2>&1; then
    printf 'leaked\n'
else
    printf 'sk-clean\n'
fi
EOF
chmod 700 "$SCRIPTS_DIR/inherit.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":41,"job_uid":"job_inherit","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/inherit","timeout_ms":5000}]}'
run_agent run
assert_rc "41 default key not inherited" 0 "$RC"
assert_file_contains "41 default key not inherited value" "$CAPTURE_DIR/send.body" "\"key\":\"sk-clean\""

# 42. An explicit env:KEYHUB_SUBSCRIPTION_KEY uses the captured value.
start_case
KEYHUB_SUB_KEY_VALUE=sk-explicit
printf 'cli_a/explicit=env:KEYHUB_SUBSCRIPTION_KEY\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":42,"job_uid":"job_explicit","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/explicit","timeout_ms":5000}]}'
run_agent run
assert_rc "42 explicit default key" 0 "$RC"
assert_file_contains "42 explicit default key value" "$CAPTURE_DIR/send.body" "\"key\":\"sk-explicit\""

# 43. An invalid name-only line stops before the server call.
start_case
printf 'badname\n' >> "$SUBSCRIPTIONS_FILE"
run_agent
assert_rc "43 invalid name-only line" 2 "$RC"
assert_file_missing "43 invalid name-only does not call server" "$CAPTURE_DIR/events.body"

# 44. Environment KEYHUB_SUBSCRIPTION_KEY overrides the file value.
start_case
printf "KEYHUB_SUBSCRIPTION_KEY='file-key'\n" >> "$CONFIG"
printf 'cli_a/default\n' >> "$SUBSCRIPTIONS_FILE"
KEYHUB_SUB_KEY_VALUE=env-key
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":44,"job_uid":"job_precedence","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/default","timeout_ms":5000}]}'
run_agent run
assert_rc "44 key precedence" 0 "$RC"
assert_file_contains "44 env key wins" "$CAPTURE_DIR/send.body" "\"key\":\"env-key\""

# 45. Environment-only config supports a name-only mapping.
start_case
ENV_URL_VALUE=http://127.0.0.1:9
ENV_TOKEN_VALUE=env-token
ENV_SUBSCRIPTIONS_VALUE='cli_a/default'
KEYHUB_SUB_KEY_VALUE=sk-env-only
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":45,"job_uid":"job_env_only","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/default","timeout_ms":5000}]}'
run_agent_env run
assert_rc "45 env-only default key" 0 "$RC"
assert_file_contains "45 env-only default key value" "$CAPTURE_DIR/send.body" "\"key\":\"sk-env-only\""

# 46. agent.env holds the four-value minimal configuration.
start_case
{
    printf 'KEYHUB_URL=http://127.0.0.1:9\n'
    printf 'KEYHUB_TOKEN=file-token\n'
    printf 'KEYHUB_SUBSCRIPTIONS=cli_a/default\n'
    printf 'KEYHUB_SUBSCRIPTION_KEY=sk-file-config\n'
    printf 'POLL_TIMEOUT_MS=10\n'
    printf 'HTTP_TIMEOUT_SECS=1\n'
    printf 'RUN_BUDGET_SECS=120\n'
    printf 'LOCK_DIR="%s"\n' "$LOCK_DIR"
} > "$CONFIG"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":46,"job_uid":"job_four","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/default","timeout_ms":5000}]}'
run_agent run
assert_rc "46 four-value config" 0 "$RC"
assert_file_contains "46 four-value key" "$CAPTURE_DIR/send.body" "\"key\":\"sk-file-config\""
assert_file_contains "46 four-value token" "$CAPTURE_DIR/curl.conf" "Authorization: Bearer file-token"

# 47. set -a in agent.env does not export the client key to scripts.
start_case
KEYHUB_SUB_KEY_VALUE=sk-secret-default
cat > "$SCRIPTS_DIR/defaultkey.sh" <<'EOF'
#!/bin/sh
if printenv DEFAULT_KEY >/dev/null 2>&1; then
    printf 'leaked\n'
else
    printf 'sk-clean\n'
fi
EOF
chmod 700 "$SCRIPTS_DIR/defaultkey.sh"
printf 'set -a\n' >> "$CONFIG"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":47,"job_uid":"job_seta","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/defaultkey","timeout_ms":5000}]}'
run_agent run
assert_rc "47 set -a" 0 "$RC"
assert_file_contains "47 set -a hides key" "$CAPTURE_DIR/send.body" "\"key\":\"sk-clean\""

# 48. set -x in agent.env does not trace the token.
start_case
printf 'set -x\n' >> "$CONFIG"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[]}'
run_agent check
assert_rc "48 set -x" 0 "$RC"
assert_file_not_contains "48 set -x hides token" "$CASE_DIR/stderr" "test-token"

# 49. A raw SUBSCRIPTIONS_FILE setting is ignored.
start_case
{
    printf 'SUBSCRIPTIONS_FILE="%s"\n' "$SUBSCRIPTIONS_FILE"
    printf 'KEYHUB_SUBSCRIPTIONS_FILE=\n'
} >> "$CONFIG"
printf 'cli_a/old=env:HOME\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[]}'
run_agent check
assert_rc "49 old mapping variable" 0 "$RC"
assert_stdout_contains "49 old mapping variable ignored" "subscriptions: none"
assert_file_not_contains "49 old mapping not reported" "$CAPTURE_DIR/events.body" "cli_a/old"

# 50. A 200 response with ERROR unauthorized prints a message.
start_case
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"error":"unauthorized"}'
run_agent run
assert_rc "50 unauthorized event" 3 "$RC"
assert_stderr_contains "50 unauthorized message" "authentication failed: unauthorized"

# 51. A 200 response with ERROR disabled prints a message.
start_case
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"error":"disabled"}'
run_agent run
assert_rc "51 disabled event" 3 "$RC"
assert_stderr_contains "51 disabled message" "client is disabled or revoked"

# 52. HTTP 404 prints the collect-disabled message.
start_case
FAKE_HTTP_CODE_VALUE=404
run_agent
assert_rc "52 HTTP 404" 2 "$RC"
assert_stderr_contains "52 HTTP 404 message" "collect is not enabled"

# 53. HTTP 500 prints the server error message.
start_case
FAKE_HTTP_CODE_VALUE=500
run_agent
assert_rc "53 HTTP 500" 5 "$RC"
assert_stderr_contains "53 HTTP 500 message" "server error: HTTP 500"

# 54. An invalid protocol line prints a message.
start_case
FAKE_POLL_RESPONSE_VALUE='NOT PROTOCOL
END
'
run_agent
assert_rc "54 invalid protocol" 5 "$RC"
assert_stderr_contains "54 invalid protocol message" "invalid server response: response is not a JSON object"

# 55. An unknown command prints usage.
start_case
run_agent unknown
assert_rc "55 usage" 2 "$RC"
assert_stderr_contains "55 usage message" "usage: keyhub-collect"

# 56. An invalid send response prints a message.
start_case
cat > "$SCRIPTS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-send-invalid\n'
EOF
chmod 700 "$SCRIPTS_DIR/claude.sh"
FAKE_SEND_RESPONSE_VALUE='NOT PROTOCOL
'
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":56,"job_uid":"job_send_invalid","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/claude","timeout_ms":5000}]}'
run_agent run
assert_rc "56 invalid send response" 5 "$RC"
assert_stderr_contains "56 invalid send response message" "invalid send response"

# 57. JSON requests carry the protocol and agent version.
start_case
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"check","client":{"slug":"cli_test","status":"active"},"subscriptions":[]}'
run_agent check
assert_rc "57 JSON check" 0 "$RC"
assert_file_contains "57 JSON protocol" "$CAPTURE_DIR/events.body" '"protocol":2'
assert_file_contains "57 JSON agent version" "$CAPTURE_DIR/events.body" '"agent_version":"0.4.0"'
assert_file_contains "57 JSON content type" "$CAPTURE_DIR/curl.conf" "Content-Type: application/json"

# 58. Result keys are escaped for JSON.
start_case
cat > "$SCRIPTS_DIR/quoted.sh" <<'EOF'
#!/bin/sh
printf 'sk-"quoted"\\slash\n'
EOF
chmod 700 "$SCRIPTS_DIR/quoted.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":58,"job_uid":"job_quoted","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/quoted","timeout_ms":5000}]}'
run_agent run
assert_rc "58 JSON escaping" 0 "$RC"
assert_file_contains "58 escaped key" "$CAPTURE_DIR/send.body" '"key":"sk-\"quoted\"\\slash"'

# 58b. Leading and trailing spaces are removed from the key.
start_case
cat > "$SCRIPTS_DIR/indented.sh" <<'EOF'
#!/bin/sh
printf '  sk-indented  \n'
EOF
chmod 700 "$SCRIPTS_DIR/indented.sh"
FAKE_POLL_RESPONSE_VALUE='{"protocol":2,"action":"collect","batch_id":58,"job_uid":"job_indented","budget_ms":5000,"deadline_ms":9999999999999,"subscriptions":[{"name":"cli_a/indented","timeout_ms":5000}]}'
run_agent run
assert_rc "58b key trim" 0 "$RC"
assert_file_contains "58b trimmed key" "$CAPTURE_DIR/send.body" '"key":"sk-indented"'

# 59. report sends one JSON request without polling.
start_case
ENV_KEY_VALUE=sk-report
printf 'cli_a/report=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
run_agent report
assert_rc "59 report success" 0 "$RC"
assert_file_missing "59 report does not poll" "$CAPTURE_DIR/events.body"
assert_file_contains "59 report body" "$CAPTURE_DIR/report.body" '{"protocol":2,"subscription":"cli_a/report","key":"sk-report"}'
assert_stdout_contains "59 report summary" "report: 1 ok, 0 failed"

# 59b. report uses KEYHUB_SUBSCRIPTION_KEY for a name-only mapping.
start_case
KEYHUB_SUB_KEY_VALUE=sk-report-default
printf 'cli_a/report\n' >> "$SUBSCRIPTIONS_FILE"
run_agent report
assert_rc "59b report default key" 0 "$RC"
assert_file_contains "59b report default key body" "$CAPTURE_DIR/report.body" '"key":"sk-report-default"'

# 60. report runs a subscription script.
start_case
cat > "$SCRIPTS_DIR/report-script.sh" <<'EOF'
#!/bin/sh
printf 'sk-report-script\n'
EOF
chmod 700 "$SCRIPTS_DIR/report-script.sh"
printf 'cli_a/report-script=%s\n' "$SCRIPTS_DIR/report-script.sh" >> "$SUBSCRIPTIONS_FILE"
run_agent report
assert_rc "60 report script" 0 "$RC"
assert_file_contains "60 report script key" "$CAPTURE_DIR/report.body" '"key":"sk-report-script"'

# 61. report sends every subscription and fails the run on a local error.
start_case
ENV_KEY_VALUE=sk-report-many
printf 'cli_a/a=env:OPENAI_API_KEY\ncli_a/b=env:OPENAI_API_KEY\ncli_a/nokey\n' >> "$SUBSCRIPTIONS_FILE"
run_agent report
assert_rc "61 report partial" 4 "$RC"
assert_file_contains "61 report first" "$CAPTURE_DIR/report.bodies" '"subscription":"cli_a/a"'
assert_file_contains "61 report second" "$CAPTURE_DIR/report.bodies" '"subscription":"cli_a/b"'
assert_file_not_contains "61 report skips missing key" "$CAPTURE_DIR/report.bodies" '"subscription":"cli_a/nokey"'
assert_stderr_contains "61 report local error" "subscription cli_a/nokey failed: not_found"
assert_stdout_contains "61 report summary" "report: 2 ok, 1 failed"

# 62. report prints a server rejection and exits 4.
start_case
ENV_KEY_VALUE=sk-report-reject
printf 'cli_a/report=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_REPORT_HTTP_CODE_VALUE=400
FAKE_REPORT_RESPONSE_VALUE='{"protocol":2,"error":"subscription_not_configured"}'
run_agent report
assert_rc "62 report rejection" 4 "$RC"
assert_stderr_contains "62 report rejection reason" "server rejected the request: subscription_not_configured"
assert_stdout_contains "62 report rejection summary" "report: 0 ok, 1 failed"

# 62b. report protocol mismatch exits 2.
start_case
ENV_KEY_VALUE=sk-report-426
printf 'cli_a/report=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_REPORT_HTTP_CODE_VALUE=426
FAKE_REPORT_RESPONSE_VALUE='{"protocol":2,"error":"protocol_unsupported"}'
run_agent report
assert_rc "62b report 426" 2 "$RC"
assert_stderr_contains "62b report 426 message" "protocol version is not supported"

# 62c. A request-level bad_request is a configuration error.
start_case
ENV_KEY_VALUE=sk-report-bad-request
printf 'cli_a/report=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_REPORT_HTTP_CODE_VALUE=400
FAKE_REPORT_RESPONSE_VALUE='{"protocol":2,"error":"bad_request"}'
run_agent report
assert_rc "62c report bad_request" 2 "$RC"
assert_stderr_contains "62c report bad_request message" "server rejected the request: bad_request"

# 63. report authentication failure exits 3.
start_case
ENV_KEY_VALUE=sk-report-401
printf 'cli_a/report=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_REPORT_HTTP_CODE_VALUE=401
run_agent report
assert_rc "63 report 401" 3 "$RC"
assert_stderr_contains "63 report 401 message" "authentication failed"

# 64. report with an empty mapping exits 2.
start_case
run_agent report
assert_rc "64 report empty mapping" 2 "$RC"
assert_stderr_contains "64 report empty mapping message" "no subscriptions to report"
assert_file_missing "64 report empty mapping does not call server" "$CAPTURE_DIR/report.body"

# 65. report ignores the run lock and uses its own report lock.
start_case
ENV_KEY_VALUE=sk-report-lock
printf 'cli_a/report=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
mkdir "$LOCK_DIR"
sleep 30 &
live_pid=$!
printf '%s\n' "$live_pid" > "$LOCK_DIR/pid"
run_agent report
kill "$live_pid" 2>/dev/null || true
wait "$live_pid" 2>/dev/null || true
assert_rc "65 report ignores run lock" 0 "$RC"

start_case
ENV_KEY_VALUE=sk-report-lock
printf 'cli_a/report=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
mkdir -p "$CASE_DIR/home/report.lock"
sleep 30 &
live_pid=$!
printf '%s\n' "$live_pid" > "$CASE_DIR/home/report.lock/pid"
run_agent report
kill "$live_pid" 2>/dev/null || true
wait "$live_pid" 2>/dev/null || true
assert_rc "65 report lock" 6 "$RC"
assert_stderr_contains "65 report lock message" "another instance is running"

# 66. An empty mapping warns before the server marks subscriptions missing.
start_case
run_agent
assert_rc "66 empty mapping" 0 "$RC"
assert_stderr_contains "66 empty mapping warning" "subscription mapping is empty"

# 67. Numeric configuration with leading zeros produces valid JSON.
start_case
printf 'POLL_TIMEOUT_MS=010\n' >> "$CONFIG"
run_agent
assert_rc "67 leading zero timeout" 0 "$RC"
assert_file_contains "67 leading zero normalized" "$CAPTURE_DIR/events.body" '"timeout_ms":10'

# 68. A config file cannot turn off xtrace that was active at startup.
start_case
printf 'set +x\n' >> "$CONFIG"
AGENT_XTRACE=1
run_agent
assert_rc "68 xtrace restored" 0 "$RC"
assert_stderr_contains "68 xtrace after config" "+ read_token"

printf '%s passed, %s failed\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
    exit 1
fi
exit 0
