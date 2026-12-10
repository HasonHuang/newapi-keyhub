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
SUBSCRIPTIONS_DIR=
SUBSCRIPTIONS_FILE=
LOCK_DIR=
TOKEN_FILE=
CONFIG=
SUBSCRIPTION_TIMEOUT=2
ENV_KEY_VALUE=
FAKE_POLL_RESPONSE_VALUE=
FAKE_SEND_RESPONSE_VALUE=
FAKE_HTTP_CODE_VALUE=200
FAKE_POLL_HTTP_CODE_VALUE=
FAKE_SEND_HTTP_CODE_VALUE=
FAKE_CURL_EXIT_VALUE=0
KEYHUB_URL_VALUE=
MAX_SUBSCRIPTIONS_VALUE=8

write_config() {
    {
        printf 'KEYHUB_URL=%s\n' "${KEYHUB_URL_VALUE:-http://127.0.0.1:9}"
        printf 'KEYHUB_TOKEN_FILE="%s"\n' "$TOKEN_FILE"
        printf 'LOCK_DIR="%s"\n' "$LOCK_DIR"
        printf 'SUBSCRIPTIONS_FILE="%s"\n' "$SUBSCRIPTIONS_FILE"
        printf 'POLL_TIMEOUT_MS=10\n'
        printf 'HTTP_TIMEOUT_SECS=1\n'
        printf 'SUBSCRIPTION_TIMEOUT_SECS=%s\n' "$SUBSCRIPTION_TIMEOUT"
        printf 'MAX_SUBSCRIPTIONS_PER_JOB=%s\n' "$MAX_SUBSCRIPTIONS_VALUE"
        printf 'RUN_BUDGET_SECS=120\n'
    } > "$CONFIG"
}

start_case() {
    CASE_DIR=$(mktemp -d "$TMP_ROOT/case.XXXXXX")
    CAPTURE_DIR="$CASE_DIR/capture"
    SUBSCRIPTIONS_DIR="$CASE_DIR/scripts"
    SUBSCRIPTIONS_FILE="$CASE_DIR/subscriptions.conf"
    LOCK_DIR="$CASE_DIR/lock"
    TOKEN_FILE="$CASE_DIR/agent.token"
    CONFIG="$CASE_DIR/agent.env"
    mkdir -p "$CAPTURE_DIR" "$SUBSCRIPTIONS_DIR"
    : > "$SUBSCRIPTIONS_FILE"
    printf 'test-token\n' > "$TOKEN_FILE"
    chmod 600 "$TOKEN_FILE"
    SUBSCRIPTION_TIMEOUT=2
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
    KEYHUB_URL_VALUE=
    MAX_SUBSCRIPTIONS_VALUE=8
    write_config
}

sync_subscriptions() {
    for path in "$SUBSCRIPTIONS_DIR"/*.sh; do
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
cat > "$SUBSCRIPTIONS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-test-key\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 7 job_test 5000 9999999999999
SUBSCRIPTION cli_a/claude 5000
END
'
run_agent run
assert_rc "2 COLLECT success" 0 "$RC"
assert_file_contains "2 poll reports subscription" "$CAPTURE_DIR/events.body" "SUBSCRIPTIONS cli_a/claude"
assert_file_contains "2 send has RESULT" "$CAPTURE_DIR/send.body" "RESULT job_test"
assert_file_contains "2 send has ITEM" "$CAPTURE_DIR/send.body" "ITEM cli_a/claude OK"
assert_file_contains "2 send has KEY" "$CAPTURE_DIR/send.body" "$(printf 'KEY\tsk-test-key')"

# 2b. Script file name is independent from the subscription name.
start_case
cat > "$SUBSCRIPTIONS_DIR/get-key.sh" <<'EOF'
#!/bin/sh
printf 'sk-free-name\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/get-key.sh"
printf 'cli_a/console=%s\n' "$SUBSCRIPTIONS_DIR/get-key.sh" >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 7b job_free 5000 9999999999999
SUBSCRIPTION cli_a/console 5000
END
'
run_agent run
assert_rc "2b free script name" 0 "$RC"
assert_file_contains "2b free name item" "$CAPTURE_DIR/send.body" "ITEM cli_a/console OK"
assert_file_contains "2b free name key" "$CAPTURE_DIR/send.body" "$(printf 'KEY\tsk-free-name')"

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
cat > "$SUBSCRIPTIONS_DIR/bad.sh" <<'EOF'
#!/bin/sh
exit 1
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/bad.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 8 job_bad 5000 9999999999999
SUBSCRIPTION cli_a/bad 5000
END
'
run_agent
assert_rc "3 subscription exit 1" 4 "$RC"
assert_file_contains "3 command_failed" "$CAPTURE_DIR/send.body" "ITEM cli_a/bad ERROR command_failed"

# 4. Subscription timeout -> ITEM ERROR timeout.
start_case
SUBSCRIPTION_TIMEOUT=1
write_config
cat > "$SUBSCRIPTIONS_DIR/slow.sh" <<'EOF'
#!/bin/sh
exec sleep 5
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/slow.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 9 job_slow 5000 9999999999999
SUBSCRIPTION cli_a/slow 5000
END
'
run_agent
assert_rc "4 subscription timeout" 4 "$RC"
assert_file_contains "4 timeout item" "$CAPTURE_DIR/send.body" "ITEM cli_a/slow ERROR timeout"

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
assert_file_contains "7 stale lock polls" "$CAPTURE_DIR/events.body" "POLL 10"
assert_file_missing "7 stale lock is removed" "$LOCK_DIR"

# 7b. Stale directory with a dead PID and no owner marker -> recover.
# A crash between the PID write and the marker write must not block forever.
start_case
mkdir "$LOCK_DIR"
sh -c 'exit 0' &
dead_pid=$!
wait "$dead_pid" 2>/dev/null || true
printf '%s\n' "$dead_pid" > "$LOCK_DIR/pid"
run_agent
assert_rc "7b stale lock without marker" 0 "$RC"
assert_file_contains "7b stale lock without marker polls" "$CAPTURE_DIR/events.body" "POLL 10"
assert_file_missing "7b stale lock without marker is removed" "$LOCK_DIR"

# 8. Non-executable script -> permission_denied.
start_case
cat > "$SUBSCRIPTIONS_DIR/noexec.sh" <<'EOF'
#!/bin/sh
printf 'sk-noexec\n'
EOF
chmod 644 "$SUBSCRIPTIONS_DIR/noexec.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 10 job_noexec 5000 9999999999999
SUBSCRIPTION cli_a/noexec 5000
END
'
run_agent
assert_rc "8 permission denied" 4 "$RC"
assert_file_contains "8 permission_denied" "$CAPTURE_DIR/send.body" "ITEM cli_a/noexec ERROR permission_denied"

# 9. 401 on send -> exit 3.
start_case
cat > "$SUBSCRIPTIONS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-send-401\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/claude.sh"
FAKE_SEND_HTTP_CODE_VALUE=401
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 11 job_send 5000 9999999999999
SUBSCRIPTION cli_a/claude 5000
END
'
run_agent
assert_rc "9 send 401" 3 "$RC"
assert_file_contains "9 send body exists" "$CAPTURE_DIR/send.body" "ITEM cli_a/claude OK"

# 10. curl exit 28 -> exit 5.
start_case
FAKE_CURL_EXIT_VALUE=28
FAKE_HTTP_CODE_VALUE=000
run_agent
assert_rc "10 curl timeout" 5 "$RC"

# 11. check success -> exit 0 and prints subscriptions.
start_case
cat > "$SUBSCRIPTIONS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-check\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
OK cli_test active
SUBSCRIPTION cli_a/claude available
SUBSCRIPTION cli_a/ghost missing
END
'
run_agent check
assert_rc "11 check success" 0 "$RC"
assert_stdout_contains "11 check client line" "client: cli_test active"
assert_stdout_contains "11 check script subscription" "subscription cli_a/claude: available (local: script)"
assert_stdout_contains "11 check missing subscription" "subscription cli_a/ghost: missing (local: missing)"
assert_stdout_contains "11 check token line" "token file: ok"
assert_stdout_contains "11 check config line" "config: ok"
assert_file_missing "11 check sends no result" "$CAPTURE_DIR/send.body"
assert_file_contains "11 check request" "$CAPTURE_DIR/events.body" "CHECK"

# 12. Env subscription -> ITEM OK with the env value.
start_case
ENV_KEY_VALUE="sk-env-key"
printf 'cli_a/envkey=env:OPENAI_API_KEY\n' >> "$SUBSCRIPTIONS_FILE"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 12 job_env 5000 9999999999999
SUBSCRIPTION cli_a/envkey 5000
END
'
run_agent
assert_rc "12 env subscription" 0 "$RC"
assert_file_contains "12 env item" "$CAPTURE_DIR/send.body" "ITEM cli_a/envkey OK"
assert_file_contains "12 env key" "$CAPTURE_DIR/send.body" "$(printf 'KEY\tsk-env-key')"

# 13. Loose token file mode -> exit 2.
start_case
chmod 644 "$TOKEN_FILE"
run_agent
assert_rc "13 token mode" 2 "$RC"
assert_file_missing "13 token mode does not call server" "$CAPTURE_DIR/events.body"

# 14. HTTP 409 already_polling -> exit 6.
start_case
FAKE_POLL_HTTP_CODE_VALUE=409
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
ERROR already_polling
END
'
run_agent
assert_rc "14 already_polling 409" 6 "$RC"

# 14b. HTTP 400 prints the server reason.
start_case
FAKE_POLL_HTTP_CODE_VALUE=400
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
ERROR bad_request
END
'
run_agent
assert_rc "14b bad request" 5 "$RC"
assert_file_contains "14b reason" "$CASE_DIR/stderr" "server rejected the request: bad_request"

# 15. check ignores a live lock and still calls the server.
start_case
cat > "$SUBSCRIPTIONS_DIR/claude.sh" <<'EOF'
#!/bin/sh
printf 'sk-check-lock\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/claude.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
OK cli_lock active
SUBSCRIPTION cli_a/claude available
END
'
mkdir "$LOCK_DIR"
sleep 30 &
live_pid=$!
printf '%s\n' "$live_pid" > "$LOCK_DIR/pid"
run_agent check
assert_rc "15 check with live lock" 0 "$RC"
assert_rc_not "15 check exit is not 6" 6 "$RC"
assert_file_contains "15 check still polls" "$CAPTURE_DIR/events.body" "CHECK"
assert_stdout_contains "15 check prints client" "client: cli_lock active"
kill "$live_pid" 2>/dev/null || true
wait "$live_pid" 2>/dev/null || true

# 16. Script mode 755 -> permission_denied, and check reports the error.
start_case
cat > "$SUBSCRIPTIONS_DIR/wide.sh" <<'EOF'
#!/bin/sh
printf 'sk-wide\n'
EOF
chmod 755 "$SUBSCRIPTIONS_DIR/wide.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 20 job_wide 5000 9999999999999
SUBSCRIPTION cli_a/wide 5000
END
'
run_agent
assert_rc "16 mode 755" 4 "$RC"
assert_file_contains "16 mode 755 permission" "$CAPTURE_DIR/send.body" "ITEM cli_a/wide ERROR permission_denied"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
OK cli_wide active
SUBSCRIPTION cli_a/wide available
END
'
run_agent check
assert_rc "16 check mode 755" 0 "$RC"
assert_stdout_contains "16 check permission error" "subscription cli_a/wide: available (local: script (permission error))"

# 17. Output larger than 4096 bytes -> too_large.
start_case
cat > "$SUBSCRIPTIONS_DIR/big.sh" <<'EOF'
#!/bin/sh
printf '%5000s\n' '' | tr ' ' 'x'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/big.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 21 job_big 5000 9999999999999
SUBSCRIPTION cli_a/big 5000
END
'
run_agent
assert_rc "17 too_large" 4 "$RC"
assert_file_contains "17 too_large item" "$CAPTURE_DIR/send.body" "ITEM cli_a/big ERROR too_large"

# 18. Three non-empty output lines -> multiple_keys.
start_case
cat > "$SUBSCRIPTIONS_DIR/multi.sh" <<'EOF'
#!/bin/sh
printf 'sk-multi\n'
printf 'model-a\n'
printf 'sk-second\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/multi.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 22 job_multi 5000 9999999999999
SUBSCRIPTION cli_a/multi 5000
END
'
run_agent
assert_rc "18 multiple_keys" 4 "$RC"
assert_file_contains "18 multiple_keys item" "$CAPTURE_DIR/send.body" "ITEM cli_a/multi ERROR multiple_keys"

# 19. Script exit 126 -> permission_denied.
start_case
cat > "$SUBSCRIPTIONS_DIR/e126.sh" <<'EOF'
#!/bin/sh
exit 126
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/e126.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 23 job_126 5000 9999999999999
SUBSCRIPTION cli_a/e126 5000
END
'
run_agent
assert_rc "19 exit 126" 4 "$RC"
assert_file_contains "19 exit 126 item" "$CAPTURE_DIR/send.body" "ITEM cli_a/e126 ERROR permission_denied"

# 20. Script exit 127 -> not_found.
start_case
cat > "$SUBSCRIPTIONS_DIR/e127.sh" <<'EOF'
#!/bin/sh
exit 127
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/e127.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 24 job_127 5000 9999999999999
SUBSCRIPTION cli_a/e127 5000
END
'
run_agent
assert_rc "20 exit 127" 4 "$RC"
assert_file_contains "20 exit 127 item" "$CAPTURE_DIR/send.body" "ITEM cli_a/e127 ERROR not_found"

# 21. Full result body keeps SUBSCRIPTION order.
start_case
cat > "$SUBSCRIPTIONS_DIR/alpha.sh" <<'EOF'
#!/bin/sh
printf 'sk-alpha\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/alpha.sh"
cat > "$SUBSCRIPTIONS_DIR/beta.sh" <<'EOF'
#!/bin/sh
printf 'sk-beta\n'
EOF
chmod 700 "$SUBSCRIPTIONS_DIR/beta.sh"
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
COLLECT 30 job_order 5000 9999999999999
SUBSCRIPTION cli_a/beta 5000
SUBSCRIPTION cli_a/alpha 5000
END
'
run_agent
assert_rc "21 subscription order" 0 "$RC"
expected_body=$(printf 'PROTOCOL 1\nRESULT job_order\nITEM cli_a/beta OK\nKEY\tsk-beta\nITEM cli_a/alpha OK\nKEY\tsk-alpha\nEND')
assert_file_equals "21 full body" "$CAPTURE_DIR/send.body" "$expected_body"
assert_first_line "21 body first line" "$CAPTURE_DIR/send.body" "PROTOCOL 1"
assert_last_line "21 body last line" "$CAPTURE_DIR/send.body" "END"

# 23. HTTP 426 protocol version error -> exit 2.
start_case
FAKE_POLL_HTTP_CODE_VALUE=426
FAKE_POLL_RESPONSE_VALUE='PROTOCOL 1
ERROR protocol_unsupported
END
'
run_agent
assert_rc "23 HTTP 426 protocol" 2 "$RC"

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
assert_file_contains "25 loopback http polls" "$CAPTURE_DIR/events.body" "POLL 10"

# 26. https:// URL -> run normally.
start_case
KEYHUB_URL_VALUE=https://example.com
write_config
run_agent
assert_rc "26 https" 0 "$RC"
assert_file_contains "26 https polls" "$CAPTURE_DIR/events.body" "POLL 10"

# 27. MAX_SUBSCRIPTIONS_PER_JOB outside 1..=8 -> exit 2.
start_case
MAX_SUBSCRIPTIONS_VALUE=9
write_config
run_agent
assert_rc "27 max subscriptions range" 2 "$RC"
assert_file_missing "27 max subscriptions range does not call server" "$CAPTURE_DIR/events.body"

printf '%s passed, %s failed\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
    exit 1
fi
exit 0
