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

assert_stdout_contains() { # name text
    if grep -Fq "$2" "$CASE_DIR/stdout"; then
        ok "$1"
    else
        not_ok "$1" "missing '$2' in stdout"
    fi
}

CASE_DIR=
CAPTURE_DIR=
SOURCES_DIR=
LOCK_DIR=
TOKEN_FILE=
CONFIG=
SOURCE_TIMEOUT=2
ENV_SOURCES_VALUE=
ENV_KEY_VALUE=
FAKE_POLL_RESPONSE_VALUE=
FAKE_SEND_RESPONSE_VALUE=
FAKE_HTTP_CODE_VALUE=200
FAKE_POLL_HTTP_CODE_VALUE=
FAKE_SEND_HTTP_CODE_VALUE=
FAKE_CURL_EXIT_VALUE=0

write_config() {
    {
        printf 'KEYHUB_URL=http://127.0.0.1:9\n'
        printf 'KEYHUB_TOKEN_FILE=%s\n' "$TOKEN_FILE"
        printf 'LOCK_DIR=%s\n' "$LOCK_DIR"
        printf 'SOURCES_DIR=%s\n' "$SOURCES_DIR"
        printf 'ENV_SOURCES="%s"\n' "$ENV_SOURCES_VALUE"
        printf 'POLL_TIMEOUT_MS=10\n'
        printf 'HTTP_TIMEOUT_SECS=1\n'
        printf 'SOURCE_TIMEOUT_SECS=%s\n' "$SOURCE_TIMEOUT"
        printf 'MAX_SOURCES_PER_JOB=8\n'
        printf 'RUN_BUDGET_SECS=120\n'
    } > "$CONFIG"
}

start_case() {
    CASE_DIR=$(mktemp -d "$TMP_ROOT/case.XXXXXX")
    CAPTURE_DIR="$CASE_DIR/capture"
    SOURCES_DIR="$CASE_DIR/sources.d"
    LOCK_DIR="$CASE_DIR/lock"
    TOKEN_FILE="$CASE_DIR/agent.token"
    CONFIG="$CASE_DIR/agent.env"
    mkdir -p "$CAPTURE_DIR" "$SOURCES_DIR"
    printf 'test-token\n' > "$TOKEN_FILE"
    chmod 600 "$TOKEN_FILE"
    SOURCE_TIMEOUT=2
    ENV_SOURCES_VALUE=
    ENV_KEY_VALUE=
    FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
IDLE
END
'
    FAKE_SEND_RESPONSE_VALUE='PROTOCOL 1
OK
END
'
    FAKE_HTTP_CODE_VALUE=200
    FAKE_POLL_HTTP_CODE_VALUE=
    FAKE_SEND_HTTP_CODE_VALUE=
    FAKE_CURL_EXIT_VALUE=0
    write_config
}

run_agent() {
    set +e
    env PATH="$FAKE_BIN:$PATH" \
        KEYHUB_AGENT_ENV="$CONFIG" \
        FAKE_POLL_RESPONSE="$FAKE_POLL_RESPONSE_VALUE" \
        FAKE_SEND_RESPONSE="$FAKE_SEND_RESPONSE_VALUE" \
        FAKE_HTTP_CODE="$FAKE_HTTP_CODE_VALUE" \
        FAKE_POLL_HTTP_CODE="$FAKE_POLL_HTTP_CODE_VALUE" \
        FAKE_SEND_HTTP_CODE="$FAKE_SEND_HTTP_CODE_VALUE" \
        FAKE_CURL_EXIT="$FAKE_CURL_EXIT_VALUE" \
        FAKE_CAPTURE_DIR="$CAPTURE_DIR" \
        OPENAI_API_KEY="$ENV_KEY_VALUE" \
        sh "$AGENT" "$@" > "$CASE_DIR/stdout" 2> "$CASE_DIR/stderr"
    RC=$?
    set -e
}

# 1. IDLE -> exit 0, no send.
start_case
run_agent
assert_rc "1 IDLE" 0 "$RC"
assert_file_missing "1 IDLE sends no result" "$CAPTURE_DIR/send.body"
assert_file_contains "1 IDLE sends POLL" "$CAPTURE_DIR/events.body" "POLL 10"

# 2. COLLECT success -> send has ITEM and KEY.
start_case
cat > "$SOURCES_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-test-key\n'
printf 'model-a,model-b\n'
EOF
chmod +x "$SOURCES_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 7 job_test 5000 9999999999999
SOURCE claude 5000
END
'
run_agent run
assert_rc "2 COLLECT success" 0 "$RC"
assert_file_contains "2 poll reports source" "$CAPTURE_DIR/events.body" "SOURCES claude"
assert_file_contains "2 send has RESULT" "$CAPTURE_DIR/send.body" "RESULT job_test"
assert_file_contains "2 send has ITEM" "$CAPTURE_DIR/send.body" "ITEM claude OK"
assert_file_contains "2 send has KEY" "$CAPTURE_DIR/send.body" "$(printf 'KEY\tsk-test-key')"
assert_file_contains "2 send has MODELS" "$CAPTURE_DIR/send.body" "$(printf 'MODELS\tmodel-a,model-b')"

# 3. Source exit 1 -> ITEM ERROR command_failed.
start_case
cat > "$SOURCES_DIR/bad.sh" <<'EOF'
#!/bin/sh
exit 1
EOF
chmod +x "$SOURCES_DIR/bad.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 8 job_bad 5000 9999999999999
SOURCE bad 5000
END
'
run_agent
assert_rc "3 source exit 1" 4 "$RC"
assert_file_contains "3 command_failed" "$CAPTURE_DIR/send.body" "ITEM bad ERROR command_failed"

# 4. Source timeout -> ITEM ERROR timeout.
start_case
SOURCE_TIMEOUT=1
write_config
cat > "$SOURCES_DIR/slow.sh" <<'EOF'
#!/bin/sh
exec sleep 5
EOF
chmod +x "$SOURCES_DIR/slow.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 9 job_slow 5000 9999999999999
SOURCE slow 5000
END
'
run_agent
assert_rc "4 source timeout" 4 "$RC"
assert_file_contains "4 timeout item" "$CAPTURE_DIR/send.body" "ITEM slow ERROR timeout"

# 5. HTTP 401 -> exit 3.
start_case
FAKE_HTTP_CODE_VALUE=401
run_agent
assert_rc "5 HTTP 401" 3 "$RC"
assert_file_missing "5 HTTP 401 sends no result" "$CAPTURE_DIR/send.body"

# 6. Live lock -> exit 6.
start_case
mkdir "$LOCK_DIR"
sleep 30 &
live_pid=$!
printf '%s\n' "$live_pid" > "$LOCK_DIR/pid"
run_agent
assert_rc "6 live lock" 6 "$RC"
assert_file_missing "6 live lock does not call server" "$CAPTURE_DIR/events.body"
kill "$live_pid" 2>/dev/null || true
wait "$live_pid" 2>/dev/null || true

# 7. Stale lock with a dead PID -> run normally.
start_case
mkdir "$LOCK_DIR"
sh -c 'exit 0' &
dead_pid=$!
wait "$dead_pid" 2>/dev/null || true
printf '%s\n' "$dead_pid" > "$LOCK_DIR/pid"
run_agent
assert_rc "7 stale lock" 0 "$RC"
assert_file_contains "7 stale lock polls" "$CAPTURE_DIR/events.body" "POLL 10"

# 8. Non-executable script -> permission_denied.
start_case
cat > "$SOURCES_DIR/noexec.sh" <<'EOF'
#!/bin/sh
printf 'sk-noexec\n'
EOF
chmod 644 "$SOURCES_DIR/noexec.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 10 job_noexec 5000 9999999999999
SOURCE noexec 5000
END
'
run_agent
assert_rc "8 permission denied" 4 "$RC"
assert_file_contains "8 permission_denied" "$CAPTURE_DIR/send.body" "ITEM noexec ERROR permission_denied"

# 9. 401 on send -> exit 3.
start_case
cat > "$SOURCES_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-send-401\n'
EOF
chmod +x "$SOURCES_DIR/claude.sh"
FAKE_SEND_HTTP_CODE_VALUE=401
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 11 job_send 5000 9999999999999
SOURCE claude 5000
END
'
run_agent
assert_rc "9 send 401" 3 "$RC"
assert_file_contains "9 send body exists" "$CAPTURE_DIR/send.body" "ITEM claude OK"

# 10. curl exit 28 -> exit 5.
start_case
FAKE_CURL_EXIT_VALUE=28
FAKE_HTTP_CODE_VALUE=000
run_agent
assert_rc "10 curl timeout" 5 "$RC"

# 11. check success -> exit 0 and prints sources.
start_case
cat > "$SOURCES_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-check\n'
EOF
chmod +x "$SOURCES_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
OK cli_test active
SOURCE claude available
SOURCE ghost missing
END
'
run_agent check
assert_rc "11 check success" 0 "$RC"
assert_stdout_contains "11 check client line" "client: cli_test active"
assert_stdout_contains "11 check script source" "source claude: available (local: script)"
assert_stdout_contains "11 check missing source" "source ghost: missing (local: missing)"
assert_stdout_contains "11 check token line" "token file: ok"
assert_stdout_contains "11 check config line" "config: ok"
assert_file_missing "11 check sends no result" "$CAPTURE_DIR/send.body"
assert_file_contains "11 check request" "$CAPTURE_DIR/events.body" "CHECK"

# 12. Env source -> ITEM OK with the env value.
start_case
ENV_SOURCES_VALUE="OPENAI_API_KEY"
ENV_KEY_VALUE="sk-env-key"
write_config
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 12 job_env 5000 9999999999999
SOURCE OPENAI_API_KEY 5000
END
'
run_agent
assert_rc "12 env source" 0 "$RC"
assert_file_contains "12 env item" "$CAPTURE_DIR/send.body" "ITEM OPENAI_API_KEY OK"
assert_file_contains "12 env key" "$CAPTURE_DIR/send.body" "$(printf 'KEY\tsk-env-key')"

# 13. Loose token file mode -> exit 2.
start_case
chmod 644 "$TOKEN_FILE"
run_agent
assert_rc "13 token mode" 2 "$RC"
assert_file_missing "13 token mode does not call server" "$CAPTURE_DIR/events.body"

printf '%s passed, %s failed\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
    exit 1
fi
exit 0
