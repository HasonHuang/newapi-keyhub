#!/bin/sh
# KeyHub collect agent.
#
# The agent runs once per cron invocation. It polls the server, runs local
# subscription scripts, and sends one result. It uses POSIX sh only.
set -eu

# Use byte-wise ASCII matching for names and shell case ranges.
LC_ALL=C
export LC_ALL

AGENT_VERSION=0.2.0
PROGRAM=keyhub-collect
CONFIG_FILE=${KEYHUB_AGENT_ENV:-/etc/keyhub/agent.env}

KEYHUB_URL=
KEYHUB_TOKEN_FILE=
POLL_TIMEOUT_MS=25000
HTTP_TIMEOUT_SECS=35
SUBSCRIPTION_TIMEOUT_SECS=5
MAX_SUBSCRIPTIONS_PER_JOB=8
LOCK_DIR="${XDG_RUNTIME_DIR:-/tmp}/keyhub-agent-$(id -u).lock"
SUBSCRIPTIONS_FILE=/etc/keyhub/subscriptions.conf
RUN_BUDGET_SECS=120

LOCK_OWNED=0
WORK_DIR=
CR=$(printf '\r')

warn() {
    printf '%s: %s\n' "$PROGRAM" "$1" >&2
}

config_error() {
    warn "$1"
    exit 2
}

is_uint() {
    case "$1" in
        '' | *[!0-9]*) return 1 ;;
        *) return 0 ;;
    esac
}

check_range() { # name value min max
    range_name=$1
    range_value=$2
    range_min=$3
    range_max=$4
    is_uint "$range_value" || config_error "$range_name must be an integer"
    if [ "$range_value" -lt "$range_min" ] || [ "$range_value" -gt "$range_max" ]; then
        config_error "$range_name must be in $range_min..=$range_max"
    fi
}

valid_key() {
    case "$1" in
        '' | *[!A-Za-z0-9._-]*) return 1 ;;
    esac
    case "$1" in
        *..*) return 1 ;;
    esac
    if [ "${#1}" -gt 64 ]; then
        return 1
    fi
    return 0
}

script_is_runnable() {
    script_path=$1
    script_stat=$(stat -c '%a %u' "$script_path" 2>/dev/null || stat -f '%Lp %u' "$script_path" 2>/dev/null || true)
    if [ -z "$script_stat" ]; then
        return 1
    fi
    set -- $script_stat
    if [ "$#" -ne 2 ]; then
        return 1
    fi
    script_mode=$1
    script_uid=$2
    if [ "$script_uid" != "$(id -u)" ]; then
        return 1
    fi
    case "$script_mode" in
        '' | *[!0-7]*) return 1 ;;
    esac
    case "$script_mode" in
        *00) ;;
        *) return 1 ;;
    esac
    while :; do
        case "$script_mode" in
            0?*) script_mode=${script_mode#0} ;;
            *) break ;;
        esac
    done
    if [ "$script_mode" -eq 0 ]; then
        return 1
    fi
    script_owner_digit=$(((script_mode / 100) % 10))
    if [ $((script_owner_digit % 2)) -eq 0 ]; then
        return 1
    fi
    return 0
}

valid_subscription_name() {
    case "$1" in
        '' | */*/*) return 1 ;;
        */*) ;;
        *) return 1 ;;
    esac
    case "$1" in
        *[!A-Za-z0-9._/-]*) return 1 ;;
    esac
    prefix=${1%%/*}
    suffix=${1#*/}
    case "$prefix" in
        '' | *[!a-z0-9_-]*) return 1 ;;
    esac
    case "$prefix" in
        [a-z0-9]*) ;;
        *) return 1 ;;
    esac
    if [ "${#prefix}" -gt 32 ]; then
        return 1
    fi
    valid_key "$suffix" || return 1
    if [ "${#1}" -gt 97 ]; then
        return 1
    fi
    return 0
}

valid_subscription_target() {
    case "$1" in
        env:*)
            var=${1#env:}
            case "$var" in
                '' | [0-9]* | *[!A-Za-z0-9_]*) return 1 ;;
            esac
            ;;
        /*)
            case "$1" in
                *" "*) return 1 ;;
            esac
            ;;
        *) return 1 ;;
    esac
    return 0
}

subscription_target() { # subscription_name
    target_name=$1
    [ -r "$SUBSCRIPTIONS_FILE" ] || return 1
    while IFS= read -r target_line || [ -n "$target_line" ]; do
        target_line=$(printf '%s' "$target_line" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
        case "$target_line" in
            '' | '#'*) continue ;;
        esac
        case "$target_line" in
            *=*) ;;
            *) continue ;;
        esac
        target_key=${target_line%%=*}
        target_value=${target_line#*=}
        target_key=$(printf '%s' "$target_key" | sed 's/[[:space:]]*$//')
        target_value=$(printf '%s' "$target_value" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
        if [ "$target_key" = "$target_name" ]; then
            printf '%s' "$target_value"
            return 0
        fi
    done < "$SUBSCRIPTIONS_FILE"
    return 1
}

drop_cr() {
    case "$1" in
        *"$CR") printf '%s' "${1%?}" ;;
        *) printf '%s' "$1" ;;
    esac
}

cleanup() {
    if [ "${LOCK_OWNED:-0}" -eq 1 ]; then
        owner=$(cat "$LOCK_DIR/.keyhub-agent-lock" 2>/dev/null || true)
        if [ "$owner" = "$$" ]; then
            remove_lock_dir || true
        fi
    fi
    if [ -n "${WORK_DIR:-}" ]; then
        rm -rf "$WORK_DIR" 2>/dev/null || true
    fi
}

remove_lock_dir() {
    case "$LOCK_DIR" in
        '' | '/' | '.' | '..' | */) return 1 ;;
    esac
    [ -O "$LOCK_DIR" ] || return 1

    rm -f "$LOCK_DIR/pid" "$LOCK_DIR/started" "$LOCK_DIR/.keyhub-agent-lock" 2>/dev/null || true
    if rmdir "$LOCK_DIR" 2>/dev/null; then
        return 0
    fi
    rm -rf "$LOCK_DIR" 2>/dev/null || return 1
}

load_config() {
    if [ ! -f "$CONFIG_FILE" ] || [ ! -r "$CONFIG_FILE" ]; then
        config_error "cannot read config $CONFIG_FILE"
    fi
    . "$CONFIG_FILE"

    if [ -z "${KEYHUB_URL:-}" ] || [ -z "${KEYHUB_TOKEN_FILE:-}" ]; then
        config_error "KEYHUB_URL and KEYHUB_TOKEN_FILE are required"
    fi
    case "$KEYHUB_URL" in
        https://*) ;;
        http://*)
            url_rest=${KEYHUB_URL#http://}
            url_authority=${url_rest%%[/?#]*}
            case "$url_authority" in
                *@*)
                    config_error "KEYHUB_URL must not contain user info with http://; use https://"
                    ;;
            esac
            case "$url_authority" in
                localhost | localhost:* | 127.0.0.1 | 127.0.0.1:* | \
                    \[::1\] | \[::1\]:* | ::1 | ::1:*) ;;
                *)
                    config_error "KEYHUB_URL must use https:// for non-loopback hosts"
                    ;;
            esac
            ;;
        *) config_error "KEYHUB_URL must start with http:// or https://" ;;
    esac
    case "$KEYHUB_URL" in
        */) KEYHUB_URL=${KEYHUB_URL%/} ;;
    esac

    if [ -z "${SUBSCRIPTIONS_FILE:-}" ]; then
        SUBSCRIPTIONS_FILE=/etc/keyhub/subscriptions.conf
    fi
    if [ ! -f "$SUBSCRIPTIONS_FILE" ] || [ ! -r "$SUBSCRIPTIONS_FILE" ]; then
        config_error "cannot read subscriptions file $SUBSCRIPTIONS_FILE"
    fi

    check_range POLL_TIMEOUT_MS "$POLL_TIMEOUT_MS" 0 25000
    check_range HTTP_TIMEOUT_SECS "$HTTP_TIMEOUT_SECS" 1 120
    check_range SUBSCRIPTION_TIMEOUT_SECS "$SUBSCRIPTION_TIMEOUT_SECS" 1 30
    check_range MAX_SUBSCRIPTIONS_PER_JOB "$MAX_SUBSCRIPTIONS_PER_JOB" 1 8
    check_range RUN_BUDGET_SECS "$RUN_BUDGET_SECS" 1 3600
}

read_token() {
    if [ ! -f "$KEYHUB_TOKEN_FILE" ]; then
        config_error "token file is not a regular file"
    fi

    token_mode=$(stat -c '%a' "$KEYHUB_TOKEN_FILE" 2>/dev/null || stat -f '%Lp' "$KEYHUB_TOKEN_FILE" 2>/dev/null || true)
    if [ -z "$token_mode" ]; then
        token_scope=$(LC_ALL=C ls -ld "$KEYHUB_TOKEN_FILE" 2>/dev/null | cut -c5-10)
        if [ "$token_scope" != "------" ]; then
            config_error "token file must have mode 0600 or stricter"
        fi
    else
        case "$token_mode" in
            *00) ;;
            *) config_error "token file must have mode 0600 or stricter" ;;
        esac
    fi

    TOKEN=$(cat "$KEYHUB_TOKEN_FILE" 2>/dev/null) || config_error "cannot read token file"
    if [ -z "$TOKEN" ]; then
        config_error "token file is empty"
    fi
}

discover_subscriptions() {
    raw="$WORK_DIR/subscriptions.raw"
    : > "$raw"
    while IFS= read -r line || [ -n "$line" ]; do
        line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
        case "$line" in
            '' | '#'*) continue ;;
        esac
        case "$line" in
            *=*) ;;
            *)
                config_error "invalid subscription line: $line"
                ;;
        esac
        name=${line%%=*}
        target=${line#*=}
        name=$(printf '%s' "$name" | sed 's/[[:space:]]*$//')
        target=$(printf '%s' "$target" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
        if ! valid_subscription_name "$name"; then
            config_error "invalid subscription name: $name"
        fi
        if ! valid_subscription_target "$target"; then
            config_error "invalid subscription target for $name"
        fi
        printf '%s\n' "$name" >> "$raw"
    done < "$SUBSCRIPTIONS_FILE"
    LC_ALL=C sort -u "$raw" | head -n "$MAX_SUBSCRIPTIONS_PER_JOB" > "$WORK_DIR/subscriptions"
}

acquire_lock() {
    if mkdir "$LOCK_DIR" 2>/dev/null; then
        own_lock
        return 0
    fi

    stale=0
    if [ -f "$LOCK_DIR/pid" ]; then
        lock_pid=$(cat "$LOCK_DIR/pid" 2>/dev/null || true)
        if is_uint "$lock_pid" && [ "$lock_pid" -gt 0 ] && kill -0 "$lock_pid" 2>/dev/null; then
            exit 6
        fi
        stale=1
    elif [ -d "$LOCK_DIR" ]; then
        lock_minutes=$(((RUN_BUDGET_SECS + 60 + 59) / 60))
        if [ "$lock_minutes" -lt 1 ]; then
            lock_minutes=1
        fi
        stale_lock=$(find "$LOCK_DIR" -maxdepth 0 -mmin +"$lock_minutes" 2>/dev/null || true)
        if [ -n "$stale_lock" ]; then
            stale=1
        fi
    fi

    if [ "$stale" -eq 1 ]; then
        remove_lock_dir || exit 6
        if mkdir "$LOCK_DIR" 2>/dev/null; then
            own_lock
            return 0
        fi
    fi
    exit 6
}

own_lock() {
    printf '%s\n' "$$" > "$LOCK_DIR/pid"
    printf '%s\n' "$$" > "$LOCK_DIR/.keyhub-agent-lock"
    date +%s > "$LOCK_DIR/started"
    LOCK_OWNED=1
}

build_request() {
    subscriptions_line="SUBSCRIPTIONS"
    while IFS= read -r key; do
        subscriptions_line="$subscriptions_line $key"
    done < "$WORK_DIR/subscriptions"

    {
        printf 'PROTOCOL 1\n'
        if [ "$MODE" = "check" ]; then
            printf 'CHECK\n'
        else
            printf 'POLL %s\n' "$POLL_TIMEOUT_MS"
        fi
        printf 'AGENT_VERSION %s\n' "$AGENT_VERSION"
        printf '%s\n' "$subscriptions_line"
        printf 'END\n'
    } > "$WORK_DIR/request.body"
}

http_post() { # request_file url body_file
    set +e
    http_code=$(curl -sS -o "$3" -w '%{http_code}' \
        --max-time "$HTTP_TIMEOUT_SECS" \
        -H "Authorization: Bearer $TOKEN" \
        -H "Content-Type: text/plain" \
        --data-binary @"$1" \
        "$2")
    curl_rc=$?
    set -e
    HTTP_CODE=$http_code
    CURL_RC=$curl_rc
}

classify_http() { # response_file
    response_file=${1:-}
    if [ "$CURL_RC" -ne 0 ] || [ "$HTTP_CODE" = "000" ]; then
        return 5
    fi
    case "$HTTP_CODE" in
        200) return 0 ;;
        400)
            reason=
            if [ -n "$response_file" ] && [ -f "$response_file" ]; then
                reason=$(sed -n 's/^ERROR //p' "$response_file" 2>/dev/null | head -n 1)
            fi
            if [ -n "$reason" ]; then
                warn "server rejected the request: $reason"
            else
                warn "server rejected the request: check subscription names and prefixes"
            fi
            return 5
            ;;
        401 | 403) return 3 ;;
        404) return 2 ;;
        409) return 6 ;;
        426) return 2 ;;
        429) return 5 ;;
        5[0-9][0-9]) return 5 ;;
        *) return 5 ;;
    esac
}

parse_poll_response() { # response_file mode
    response_file=$1
    want_mode=$2
    first=1
    action=
    saw_end=0
    error_code=
    client_slug=
    client_status=
    job_uid=
    budget_ms=
    deadline_ms=
    subscription_count=0
    : > "$WORK_DIR/job_subscriptions"
    : > "$WORK_DIR/check_subscriptions"

    while IFS= read -r raw_line || [ -n "$raw_line" ]; do
        line=$(drop_cr "$raw_line")
        if [ "$first" -eq 1 ]; then
            first=0
            if [ "$line" != "PROTOCOL 1" ]; then
                exit 5
            fi
            continue
        fi
        if [ "$saw_end" -eq 1 ]; then
            exit 5
        fi
        if [ -z "$line" ]; then
            exit 5
        fi

        case "$line" in
            END)
                saw_end=1
                ;;
            IDLE)
                if [ -n "$action" ]; then
                    exit 5
                fi
                action=idle
                ;;
            ERROR\ *)
                if [ -n "$action" ]; then
                    exit 5
                fi
                rest=${line#ERROR }
                set -- $rest
                if [ "$#" -ne 1 ]; then
                    exit 5
                fi
                action=error
                error_code=$1
                ;;
            OK\ *)
                if [ -n "$action" ]; then
                    exit 5
                fi
                rest=${line#OK }
                set -- $rest
                if [ "$#" -ne 2 ]; then
                    exit 5
                fi
                action=check
                client_slug=$1
                client_status=$2
                ;;
            COLLECT\ *)
                if [ -n "$action" ]; then
                    exit 5
                fi
                rest=${line#COLLECT }
                set -- $rest
                if [ "$#" -ne 4 ]; then
                    exit 5
                fi
                if ! is_uint "$3" || ! is_uint "$4"; then
                    exit 5
                fi
                action=collect
                job_uid=$2
                budget_ms=$3
                deadline_ms=$4
                ;;
            SUBSCRIPTION\ *)
                rest=${line#SUBSCRIPTION }
                set -- $rest
                if [ "$#" -ne 2 ]; then
                    exit 5
                fi
                if ! valid_subscription_name "$1"; then
                    exit 5
                fi
                if [ "$action" = "collect" ]; then
                    if ! is_uint "$2"; then
                        exit 5
                    fi
                    printf '%s %s\n' "$1" "$2" >> "$WORK_DIR/job_subscriptions"
                    subscription_count=$((subscription_count + 1))
                elif [ "$action" = "check" ]; then
                    case "$2" in
                        available | missing) ;;
                        *) exit 5 ;;
                    esac
                    printf '%s %s\n' "$1" "$2" >> "$WORK_DIR/check_subscriptions"
                else
                    exit 5
                fi
                ;;
            *)
                exit 5
                ;;
        esac
    done < "$response_file"

    if [ "$first" -eq 1 ] || [ "$saw_end" -ne 1 ] || [ -z "$action" ]; then
        exit 5
    fi

    case "$action" in
        idle)
            if [ "$want_mode" != "run" ]; then
                exit 5
            fi
            ;;
        collect)
            if [ "$want_mode" != "run" ] || [ "$subscription_count" -eq 0 ]; then
                exit 5
            fi
            ;;
        check)
            if [ "$want_mode" != "check" ]; then
                exit 5
            fi
            ;;
    esac
}

run_with_timeout() {
    limit=$1
    shift
    "$@" < /dev/null &
    pid=$!
    (sleep "$limit"; touch "$WATCHDOG_FIRED"; kill "$pid" 2>/dev/null) &
    watchdog=$!
    if wait "$pid"; then
        rc=0
    else
        rc=$?
    fi
    kill "$watchdog" 2>/dev/null || true
    if [ -f "$WATCHDOG_FIRED" ]; then
        return 124
    fi
    return "$rc"
}

parse_subscription_output() { # output_file
    out_file=$1
    ITEM_OK=0
    ITEM_KEY=
    ITEM_ERROR=

    out_size=$(wc -c < "$out_file" | tr -d '[:space:]')
    out_size=${out_size:-0}
    if [ "$out_size" -eq 0 ]; then
        ITEM_ERROR=not_found
        return 0
    fi
    if [ "$out_size" -gt 4096 ]; then
        ITEM_ERROR=too_large
        return 0
    fi

    out_line_no=0
    out_key=
    out_extra=0
    while IFS= read -r out_raw || [ -n "$out_raw" ]; do
        out_line=$(drop_cr "$out_raw")
        out_line_no=$((out_line_no + 1))
        out_trimmed=$(printf '%s' "$out_line" | sed 's/[[:space:]]*$//')
        if [ "$out_line_no" -eq 1 ]; then
            out_key=$out_trimmed
            continue
        fi
        if [ -z "$out_trimmed" ]; then
            continue
        fi
        out_extra=1
        break
    done < "$out_file"

    if [ "$out_extra" -eq 1 ]; then
        ITEM_ERROR=multiple_keys
        return 0
    fi
    if [ -z "$out_key" ]; then
        ITEM_ERROR=not_found
        return 0
    fi
    if [ "${#out_key}" -gt 4096 ]; then
        ITEM_ERROR=too_large
        return 0
    fi
    if printf '%s' "$out_key" | LC_ALL=C grep -q '[[:cntrl:]]'; then
        ITEM_ERROR=bad_format
        return 0
    fi
    ITEM_KEY=$out_key
    ITEM_OK=1
    return 0
}

process_subscription() { # subscription_name timeout_ms
    src_name=$1
    src_timeout_ms=$2
    ITEM_OK=0
    ITEM_KEY=
    ITEM_ERROR=

    if ! valid_subscription_name "$src_name"; then
        ITEM_ERROR=bad_format
        return 0
    fi
    src_target=$(subscription_target "$src_name") || {
        ITEM_ERROR=not_found
        return 0
    }

    now=$(date +%s)
    elapsed=$((now - start))
    remaining=$((budget_secs - elapsed))
    if [ "$remaining" -le 0 ]; then
        ITEM_ERROR=unavailable
        return 0
    fi

    src_secs=$((src_timeout_ms / 1000))
    if [ "$src_secs" -lt 1 ]; then
        src_secs=1
    fi
    if [ "$src_secs" -gt "$remaining" ]; then
        src_secs=$remaining
    fi
    if [ "$src_secs" -gt "$SUBSCRIPTION_TIMEOUT_SECS" ]; then
        src_secs=$SUBSCRIPTION_TIMEOUT_SECS
    fi
    if [ "$src_secs" -le 0 ]; then
        ITEM_ERROR=unavailable
        return 0
    fi

    src_out="$WORK_DIR/subscription.out"
    src_err="$WORK_DIR/subscription.err"
    : > "$src_out"
    : > "$src_err"
    case "$src_target" in
        env:*)
            src_var=${src_target#env:}
            if printenv "$src_var" > "$src_out" 2>/dev/null; then
                rc=0
            else
                rc=1
            fi
            if [ "$rc" -ne 0 ]; then
                ITEM_ERROR=not_found
                return 0
            fi
            ;;
        *)
            src_script=$src_target
            if [ ! -f "$src_script" ]; then
                ITEM_ERROR=not_found
                return 0
            fi
            if ! script_is_runnable "$src_script"; then
                ITEM_ERROR=permission_denied
                return 0
            fi
            WATCHDOG_FIRED="$WORK_DIR/watchdog-fired"
            rm -f "$WATCHDOG_FIRED"
            if run_with_timeout "$src_secs" "$src_script" > "$src_out" 2> "$src_err"; then
                rc=0
            else
                rc=$?
            fi
            ;;
    esac

    case "$rc" in
        0) parse_subscription_output "$src_out" ;;
        1) ITEM_ERROR=command_failed ;;
        2) ITEM_ERROR=bad_format ;;
        124) ITEM_ERROR=timeout ;;
        126) ITEM_ERROR=permission_denied ;;
        127) ITEM_ERROR=not_found ;;
        *) ITEM_ERROR=command_failed ;;
    esac
    return 0
}

parse_send_response() { # response_file
    response_file=$1
    first=1
    action=
    saw_end=0

    while IFS= read -r raw_line || [ -n "$raw_line" ]; do
        line=$(drop_cr "$raw_line")
        if [ "$first" -eq 1 ]; then
            first=0
            if [ "$line" != "PROTOCOL 1" ]; then
                return 5
            fi
            continue
        fi
        if [ "$saw_end" -eq 1 ]; then
            return 5
        fi
        case "$line" in
            END)
                saw_end=1
                ;;
            OK)
                if [ -n "$action" ]; then
                    return 5
                fi
                action=ok
                ;;
            ERROR\ *)
                if [ -n "$action" ]; then
                    return 5
                fi
                action=error
                ;;
            *)
                return 5
                ;;
        esac
    done < "$response_file"

    if [ "$first" -eq 1 ] || [ "$saw_end" -ne 1 ]; then
        return 5
    fi
    if [ "$action" != "ok" ]; then
        return 5
    fi
    return 0
}

send_result() {
    result_file=$WORK_DIR/result.body
    retries=0
    while :; do
        http_post "$result_file" "$KEYHUB_URL/api/agent/v1/send" "$WORK_DIR/send.response"
        if [ "$CURL_RC" -ne 0 ] || [ "$HTTP_CODE" = "000" ]; then
            if [ "$retries" -ge 2 ]; then
                exit 5
            fi
            retries=$((retries + 1))
            sleep "$retries"
            continue
        fi
        case "$HTTP_CODE" in
            200)
                break
                ;;
            401 | 403)
                exit 3
                ;;
            404)
                exit 2
                ;;
            5[0-9][0-9])
                if [ "$retries" -ge 2 ]; then
                    exit 5
                fi
                retries=$((retries + 1))
                sleep "$retries"
                continue
                ;;
            *)
                exit 5
                ;;
        esac
    done

    if ! parse_send_response "$WORK_DIR/send.response"; then
        exit 5
    fi
    if [ "$failed" -gt 0 ]; then
        exit 4
    fi
    exit 0
}

collect_and_send() {
    result_file="$WORK_DIR/result.body"
    : > "$result_file"
    chmod 600 "$result_file" 2>/dev/null || true
    {
        printf 'PROTOCOL 1\n'
        printf 'RESULT %s\n' "$job_uid"
    } > "$result_file"

    budget_secs=$((budget_ms / 1000))
    if [ "$budget_secs" -lt 1 ]; then
        budget_secs=1
    fi
    start=$(date +%s)
    failed=0

    while IFS= read -r subscription_line; do
        key=${subscription_line%% *}
        subscription_timeout=${subscription_line#* }
        process_subscription "$key" "$subscription_timeout"
        if [ "$ITEM_OK" -eq 1 ]; then
            printf 'ITEM %s OK\nKEY\t%s\n' "$key" "$ITEM_KEY" >> "$result_file"
        else
            printf 'ITEM %s ERROR %s\n' "$key" "$ITEM_ERROR" >> "$result_file"
            failed=$((failed + 1))
        fi
    done < "$WORK_DIR/job_subscriptions"
    printf 'END\n' >> "$result_file"

    send_result
}

subscription_local_kind() {
    target=$(subscription_target "$1") || {
        printf 'missing'
        return 0
    }
    case "$target" in
        env:*)
            if printenv "${target#env:}" > /dev/null 2>&1; then
                printf 'env'
            else
                printf 'env (not set)'
            fi
            ;;
        *)
            if [ -f "$target" ]; then
                if script_is_runnable "$target"; then
                    printf 'script'
                else
                    printf 'script (permission error)'
                fi
            else
                printf 'missing'
            fi
            ;;
    esac
}

print_check_result() {
    printf 'client: %s %s\n' "$client_slug" "$client_status"
    while IFS= read -r check_line; do
        key=${check_line%% *}
        state=${check_line#* }
        printf 'subscription %s: %s (local: %s)\n' "$key" "$state" "$(subscription_local_kind "$key")"
    done < "$WORK_DIR/check_subscriptions"
    printf 'token file: ok\n'
    printf 'config: ok\n'
    exit 0
}

handle_action() {
    case "$action" in
        idle)
            exit 0
            ;;
        error)
            case "$error_code" in
                unauthorized | disabled) exit 3 ;;
                already_polling) exit 6 ;;
                *) exit 5 ;;
            esac
            ;;
        check)
            print_check_result
            ;;
        collect)
            collect_and_send
            ;;
    esac
    exit 5
}

# Main.
MODE=run
case "${1:-}" in
    '') ;;
    run) ;;
    check) MODE=check ;;
    *) exit 2 ;;
esac
if [ "$#" -gt 1 ]; then
    exit 2
fi

umask 077
WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/keyhub-agent.XXXXXX") || exit 2
trap cleanup EXIT
trap 'cleanup; exit 5' INT TERM HUP

load_config
read_token
discover_subscriptions
if [ "$MODE" = "run" ]; then
    acquire_lock
fi
build_request

http_post "$WORK_DIR/request.body" "$KEYHUB_URL/api/agent/v1/events" "$WORK_DIR/events.response"
classify_http "$WORK_DIR/events.response" || exit $?

parse_poll_response "$WORK_DIR/events.response" "$MODE"
handle_action
