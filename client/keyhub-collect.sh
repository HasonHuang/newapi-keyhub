#!/bin/sh
# KeyHub collect agent.
#
# The agent runs once per cron invocation. It polls the server, runs local
# subscription scripts, and sends one result. It uses POSIX sh only.
set -eu

# Use byte-wise ASCII matching for names and shell case ranges.
LC_ALL=C
export LC_ALL

AGENT_VERSION=0.4.0
PROGRAM=keyhub-collect

# Capture environment values before the optional config file.
env_url_set=${KEYHUB_URL+x}
env_url=${KEYHUB_URL:-}
env_token_set=${KEYHUB_TOKEN+x}
env_token=${KEYHUB_TOKEN:-}
env_token_file_set=${KEYHUB_TOKEN_FILE+x}
env_token_file=${KEYHUB_TOKEN_FILE:-}
env_subs_set=${KEYHUB_SUBSCRIPTIONS+x}
env_subs=${KEYHUB_SUBSCRIPTIONS:-}
env_subs_file_set=${KEYHUB_SUBSCRIPTIONS_FILE+x}
env_subs_file=${KEYHUB_SUBSCRIPTIONS_FILE:-}
env_sub_key_set=${KEYHUB_SUBSCRIPTION_KEY+x}
env_sub_key=${KEYHUB_SUBSCRIPTION_KEY:-}
env_home_set=${KEYHUB_HOME+x}
env_home=${KEYHUB_HOME:-}
env_loop_set=${LOOP_INTERVAL_SECS+x}
env_loop=${LOOP_INTERVAL_SECS:-}
env_poll_set=${POLL_TIMEOUT_MS+x}
env_poll=${POLL_TIMEOUT_MS:-}
env_http_set=${HTTP_TIMEOUT_SECS+x}
env_http=${HTTP_TIMEOUT_SECS:-}
env_lock_set=${LOCK_DIR+x}
env_lock=${LOCK_DIR:-}
env_budget_set=${RUN_BUDGET_SECS+x}
env_budget=${RUN_BUDGET_SECS:-}

KEYHUB_URL=
KEYHUB_TOKEN=
KEYHUB_TOKEN_FILE=
KEYHUB_SUBSCRIPTIONS=
KEYHUB_SUBSCRIPTIONS_FILE=
KEYHUB_SUBSCRIPTION_KEY=
KEYHUB_HOME=
LOOP_INTERVAL_SECS=1
POLL_TIMEOUT_MS=25000
HTTP_TIMEOUT_SECS=35
MAX_SUBSCRIPTIONS_PER_POLL=32
REPORT_TIMEOUT_MS=15000
LOCK_DIR=
SUBSCRIPTIONS_FILE=
RUN_BUDGET_SECS=120

LOCK_OWNED=0
WORK_DIR=
CURL_CONFIG=
TOKEN_SOURCE=
TOKEN=
DEFAULT_KEY=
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

normalize_uint() { # value
    normalized_uint=$(printf '%s' "$1" | sed 's/^0*//')
    printf '%s' "${normalized_uint:-0}"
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

check_dependencies() {
    for dependency in \
        cat chmod curl cut date find grep head id kill ls mkdir mktemp \
        printenv rm rmdir sed sh sleep sort stat touch tr wc; do
        command -v "$dependency" >/dev/null 2>&1 || config_error "missing dependency: $dependency"
    done
}

owned_by_me() { # path
    owner_uid=$(stat -L -c '%u' "$1" 2>/dev/null || stat -L -f '%u' "$1" 2>/dev/null || true)
    case "$owner_uid" in
        '' | *[!0-9]*) return 1 ;;
    esac
    [ "$owner_uid" = "$(id -u)" ]
}

check_private_dir() { # path label
    private_path=$1
    private_label=$2
    [ -d "$private_path" ] || config_error "$private_label is not a directory"
    [ ! -L "$private_path" ] || config_error "$private_label must not be a symbolic link"
    owned_by_me "$private_path" || config_error "$private_label must be owned by the current user"
    private_mode=$(stat -L -c '%a' "$private_path" 2>/dev/null || stat -L -f '%Lp' "$private_path" 2>/dev/null || true)
    [ -n "$private_mode" ] || config_error "cannot read mode of $private_label"
    case "$private_mode" in
        [0-7][0-7][0-7]) ;;
        [0-7][0-7][0-7][0-7])
            private_special=${private_mode%???}
            [ "$private_special" = "0" ] || config_error "cannot read mode of $private_label"
            private_mode=${private_mode#?}
            ;;
        *) config_error "cannot read mode of $private_label" ;;
    esac
    private_group=$(((private_mode / 10) % 10))
    private_other=$((private_mode % 10))
    if [ $((private_group / 2 % 2)) -ne 0 ] || [ $((private_other / 2 % 2)) -ne 0 ]; then
        config_error "$private_label must not be writable by group or others"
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
    [ -f "$script_path" ] || return 1
    [ -x "$script_path" ] || return 1
    script_stat=$(stat -L -c '%a %u' "$script_path" 2>/dev/null || stat -L -f '%Lp %u' "$script_path" 2>/dev/null || true)
    if [ -z "$script_stat" ]; then
        return 1
    fi
    set -- $script_stat
    if [ "$#" -ne 2 ]; then
        return 1
    fi
    script_mode=$1
    script_uid=$2
    case "$script_uid" in
        '' | *[!0-9]*) return 1 ;;
    esac
    if [ "$script_uid" != "$(id -u)" ] && [ "$script_uid" != "0" ]; then
        return 1
    fi
    case "$script_mode" in
        [0-7][0-7][0-7]) ;;
        [0-7][0-7][0-7][0-7])
            script_special=${script_mode%???}
            [ "$script_special" = "0" ] || return 1
            script_mode=${script_mode#?}
            ;;
        *) return 1 ;;
    esac
    script_owner=$((script_mode / 100))
    script_group=$(((script_mode / 10) % 10))
    script_other=$((script_mode % 10))
    [ $((script_owner % 2)) -eq 1 ] || return 1
    [ $((script_group / 2 % 2)) -eq 0 ] || return 1
    [ $((script_other / 2 % 2)) -eq 0 ] || return 1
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
            *)
                if [ "$target_line" = "$target_name" ]; then
                    printf '%s' 'env:KEYHUB_SUBSCRIPTION_KEY'
                    return 0
                fi
                continue
                ;;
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

# Escape one string for a JSON request body. Keys cannot contain control
# characters, so backslash and quote are the only escapes that are necessary.
json_escape() {
    printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

# Read one string field from a compact JSON object.
#
# The server response strings contain only safe characters. A subscription
# name cannot contain a quote or a backslash.
json_string_field() { # json field
    printf '%s' "$1" | sed -n "s/.*\"$2\":\"\([^\"]*\)\".*/\1/p" | head -n 1
}

# Read one unsigned number field from a compact JSON object.
json_uint_field() { # json field
    printf '%s' "$1" | sed -n "s/.*\"$2\":\([0-9][0-9]*\).*/\1/p" | head -n 1
}

# Read one flat array field as text. The array items are objects.
json_array_field() { # json field
    printf '%s' "$1" | sed -n "s/.*\"$2\":\[\([^]]*\)\].*/\1/p" | head -n 1
}

json_has_field() { # json field
    case "$1" in
        *\"$2\":*) return 0 ;;
        *) return 1 ;;
    esac
}

# Read the error code from a response body. Print nothing if there is none.
response_error_code() { # response_file
    [ -n "${1:-}" ] && [ -f "$1" ] || return 0
    tr -d '\n\r' < "$1" | sed -n 's/.*"error":"\([^"]*\)".*/\1/p' | head -n 1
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
    owned_by_me "$LOCK_DIR" || return 1
    if [ ! -f "$LOCK_DIR/.keyhub-agent-lock" ] && [ ! -f "$LOCK_DIR/pid" ]; then
        # A crash can leave an empty directory between mkdir and own_lock.
        # An empty directory is safe to remove. A directory with unknown
        # files stays in place.
        if rmdir "$LOCK_DIR" 2>/dev/null; then
            return 0
        fi
        return 1
    fi

    rm -f "$LOCK_DIR/pid" "$LOCK_DIR/.keyhub-agent-lock" 2>/dev/null || true
    if rmdir "$LOCK_DIR" 2>/dev/null; then
        return 0
    fi
    rm -rf "$LOCK_DIR" 2>/dev/null || return 1
}

load_config() {
    config_file=
    if [ -n "${KEYHUB_AGENT_ENV:-}" ]; then
        config_file=$KEYHUB_AGENT_ENV
    fi
    if [ -n "$config_file" ]; then
        if [ ! -f "$config_file" ] || [ ! -r "$config_file" ]; then
            config_error "cannot read config $config_file"
        fi
        case $- in
            *a*) config_allexport=1 ;;
            *) config_allexport=0 ;;
        esac
        case $- in
            *x*) config_xtrace=1 ;;
            *) config_xtrace=0 ;;
        esac
        . "$config_file"
        # The file is shell, but it must not change how the client runs after
        # it returns. Restore the options that were active before the file.
        if [ "$config_xtrace" -eq 1 ]; then
            set -x
        else
            set +x
        fi
        if [ "$config_allexport" -eq 1 ]; then
            set -a
        else
            set +a
        fi
        set -eu
    fi

    # The mapping file comes from KEYHUB_SUBSCRIPTIONS_FILE.
    SUBSCRIPTIONS_FILE=

    # The environment wins over the file. Ignore a file value for the other
    # form of the same setting. A file must not set both forms.
    if [ "$env_token_set" = x ]; then
        KEYHUB_TOKEN_FILE=
    fi
    if [ "$env_token_file_set" = x ]; then
        KEYHUB_TOKEN=
    fi
    if [ "$env_subs_set" = x ]; then
        KEYHUB_SUBSCRIPTIONS_FILE=
    fi
    if [ "$env_subs_file_set" = x ]; then
        KEYHUB_SUBSCRIPTIONS=
    fi

    # Environment values win over the optional config file.
    [ "$env_url_set" = x ] && KEYHUB_URL=$env_url
    [ "$env_token_set" = x ] && KEYHUB_TOKEN=$env_token
    [ "$env_token_file_set" = x ] && KEYHUB_TOKEN_FILE=$env_token_file
    [ "$env_subs_set" = x ] && KEYHUB_SUBSCRIPTIONS=$env_subs
    [ "$env_subs_file_set" = x ] && KEYHUB_SUBSCRIPTIONS_FILE=$env_subs_file
    [ "$env_sub_key_set" = x ] && KEYHUB_SUBSCRIPTION_KEY=$env_sub_key
    [ "$env_home_set" = x ] && KEYHUB_HOME=$env_home
    [ "$env_loop_set" = x ] && LOOP_INTERVAL_SECS=$env_loop
    [ "$env_poll_set" = x ] && POLL_TIMEOUT_MS=$env_poll
    [ "$env_http_set" = x ] && HTTP_TIMEOUT_SECS=$env_http
    [ "$env_lock_set" = x ] && LOCK_DIR=$env_lock
    [ "$env_budget_set" = x ] && RUN_BUDGET_SECS=$env_budget

    if [ -z "${KEYHUB_URL:-}" ]; then
        config_error "KEYHUB_URL is required"
    fi
    if [ -n "${KEYHUB_TOKEN:-}" ] && [ -n "${KEYHUB_TOKEN_FILE:-}" ]; then
        config_error "KEYHUB_TOKEN and KEYHUB_TOKEN_FILE must not both be set"
    fi
    if [ -z "${KEYHUB_TOKEN:-}" ] && [ -z "${KEYHUB_TOKEN_FILE:-}" ]; then
        config_error "KEYHUB_TOKEN or KEYHUB_TOKEN_FILE is required"
    fi
    if [ -n "${KEYHUB_SUBSCRIPTIONS:-}" ] && [ -n "${KEYHUB_SUBSCRIPTIONS_FILE:-}" ]; then
        config_error "KEYHUB_SUBSCRIPTIONS and KEYHUB_SUBSCRIPTIONS_FILE must not both be set"
    fi
    if [ -n "${KEYHUB_SUBSCRIPTIONS_FILE:-}" ]; then
        SUBSCRIPTIONS_FILE=$KEYHUB_SUBSCRIPTIONS_FILE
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

    check_range POLL_TIMEOUT_MS "$POLL_TIMEOUT_MS" 0 25000
    POLL_TIMEOUT_MS=$(normalize_uint "$POLL_TIMEOUT_MS")
    check_range HTTP_TIMEOUT_SECS "$HTTP_TIMEOUT_SECS" 1 120
    HTTP_TIMEOUT_SECS=$(normalize_uint "$HTTP_TIMEOUT_SECS")
    check_range RUN_BUDGET_SECS "$RUN_BUDGET_SECS" 1 3600
    RUN_BUDGET_SECS=$(normalize_uint "$RUN_BUDGET_SECS")
    check_range LOOP_INTERVAL_SECS "$LOOP_INTERVAL_SECS" 1 3600
    LOOP_INTERVAL_SECS=$(normalize_uint "$LOOP_INTERVAL_SECS")
    if [ $((HTTP_TIMEOUT_SECS * 1000)) -le "$POLL_TIMEOUT_MS" ]; then
        config_error "HTTP_TIMEOUT_SECS must be greater than POLL_TIMEOUT_MS"
    fi

    if [ -z "${KEYHUB_HOME:-}" ]; then
        KEYHUB_HOME=${TMPDIR:-/tmp}/keyhub-agent-$(id -u)
    fi
    if [ -z "${LOCK_DIR:-}" ]; then
        LOCK_DIR=$KEYHUB_HOME/lock
    fi
    if [ -L "$LOCK_DIR" ]; then
        config_error "LOCK_DIR must not be a symbolic link"
    fi
    unset env_token env_token_file env_subs env_subs_file env_home env_sub_key
}

read_token() {
    if [ "${env_token_set:-}" = x ]; then
        TOKEN=$KEYHUB_TOKEN
        TOKEN_SOURCE='env'
        unset KEYHUB_TOKEN
    elif [ -n "${KEYHUB_TOKEN:-}" ]; then
        TOKEN=$KEYHUB_TOKEN
        TOKEN_SOURCE='file'
        unset KEYHUB_TOKEN
    else
        if [ -z "${KEYHUB_TOKEN_FILE:-}" ]; then
            config_error "KEYHUB_TOKEN or KEYHUB_TOKEN_FILE is required"
        fi
        if [ ! -f "$KEYHUB_TOKEN_FILE" ]; then
            config_error "token file is not a regular file"
        fi

        token_mode=$(stat -L -c '%a' "$KEYHUB_TOKEN_FILE" 2>/dev/null || stat -L -f '%Lp' "$KEYHUB_TOKEN_FILE" 2>/dev/null || true)
        if [ -z "$token_mode" ]; then
            token_scope=$(LC_ALL=C ls -ldL "$KEYHUB_TOKEN_FILE" 2>/dev/null | cut -c5-10)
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
        TOKEN_SOURCE='file'
    fi

    if [ -z "$TOKEN" ]; then
        config_error "token is empty"
    fi
    case "$TOKEN" in
        *[!A-Za-z0-9._~+/=-]*)
            config_error "token contains unsupported characters"
            ;;
    esac

    CURL_CONFIG=$WORK_DIR/curl.conf
    {
        printf 'header = "Authorization: Bearer %s"\n' "$TOKEN"
        printf 'header = "Content-Type: application/json"\n'
    } > "$CURL_CONFIG"
    chmod 600 "$CURL_CONFIG"
    unset TOKEN
}

read_subscription_key() {
    DEFAULT_KEY=${KEYHUB_SUBSCRIPTION_KEY:-}
    unset KEYHUB_SUBSCRIPTION_KEY
}

prepare_subscriptions() {
    if [ -n "${KEYHUB_SUBSCRIPTIONS:-}" ]; then
        SUBSCRIPTIONS_FILE=$WORK_DIR/subscriptions.conf
        printf '%s\n' "$KEYHUB_SUBSCRIPTIONS" > "$SUBSCRIPTIONS_FILE"
        chmod 600 "$SUBSCRIPTIONS_FILE"
        unset KEYHUB_SUBSCRIPTIONS
    elif [ -z "${SUBSCRIPTIONS_FILE:-}" ]; then
        SUBSCRIPTIONS_FILE=$WORK_DIR/subscriptions.conf
        : > "$SUBSCRIPTIONS_FILE"
    fi
    if [ ! -f "$SUBSCRIPTIONS_FILE" ] || [ ! -r "$SUBSCRIPTIONS_FILE" ]; then
        config_error "cannot read subscriptions file $SUBSCRIPTIONS_FILE"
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
            *=*)
                name=${line%%=*}
                target=${line#*=}
                ;;
            *)
                name=$line
                target=env:KEYHUB_SUBSCRIPTION_KEY
                ;;
        esac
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
    LC_ALL=C sort -u "$raw" > "$WORK_DIR/subscriptions"
    raw_count=$(wc -l < "$raw" | tr -d '[:space:]')
    subscription_count=$(wc -l < "$WORK_DIR/subscriptions" | tr -d '[:space:]')
    if [ "$subscription_count" -gt "$MAX_SUBSCRIPTIONS_PER_POLL" ]; then
        config_error "at most $MAX_SUBSCRIPTIONS_PER_POLL subscriptions are allowed"
    fi
    case "$MODE" in
        check | report)
            if [ "$raw_count" -gt "$subscription_count" ]; then
                warn "duplicate subscription names are ignored"
            fi
            ;;
    esac
    if [ "$subscription_count" -eq 0 ]; then
        case "$MODE" in
            run | check)
                warn "subscription mapping is empty; the server will mark all subscriptions unavailable"
                ;;
        esac
    fi
}

setup_home() {
    if [ ! -d "$KEYHUB_HOME" ]; then
        mkdir -p "$KEYHUB_HOME" || config_error "cannot create KEYHUB_HOME"
        chmod 700 "$KEYHUB_HOME"
    fi
    check_private_dir "$KEYHUB_HOME" "KEYHUB_HOME"
    stale_minutes=$((RUN_BUDGET_SECS / 60 + 10))
    if [ "$MODE" = "report" ]; then
        stale_minutes=80
    fi
    find "$KEYHUB_HOME" -maxdepth 1 -type d -name 'work.*' \
        -mmin +"$stale_minutes" -exec rm -rf {} \; 2>/dev/null || true
    WORK_DIR=$(mktemp -d "$KEYHUB_HOME/work.XXXXXX") || config_error "cannot create work directory"
    trap cleanup EXIT
    trap 'cleanup; exit 5' INT TERM HUP
}

loop_mode() {
    trap 'exit 0' INT TERM HUP
    case "$self" in
        */*) ;;
        *) self=$(command -v "$self" 2>/dev/null || printf '%s' "$self") ;;
    esac
    backoff=1
    while :; do
        if sh "$self" run; then
            backoff=1
            sleep "$LOOP_INTERVAL_SECS"
        else
            loop_rc=$?
            case "$loop_rc" in
                2 | 3) exit "$loop_rc" ;;
                5)
                    sleep "$backoff"
                    backoff=$((backoff * 2))
                    if [ "$backoff" -gt 60 ]; then
                        backoff=60
                    fi
                    ;;
                6) sleep 5 ;;
                *)
                    warn "run failed: exit $loop_rc"
                    sleep "$LOOP_INTERVAL_SECS"
                    ;;
            esac
        fi
    done
}

acquire_lock() {
    if mkdir "$LOCK_DIR" 2>/dev/null; then
        own_lock
        return 0
    fi

    if [ -L "$LOCK_DIR" ]; then
        warn "lock directory is a symbolic link: $LOCK_DIR"
        exit 6
    fi

    stale=0
    if [ -f "$LOCK_DIR/pid" ]; then
        lock_pid=$(cat "$LOCK_DIR/pid" 2>/dev/null || true)
        if is_uint "$lock_pid" && [ "$lock_pid" -gt 0 ] && kill -0 "$lock_pid" 2>/dev/null; then
            warn "another instance is running: pid $lock_pid"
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
        if ! remove_lock_dir; then
            warn "cannot remove stale lock: $LOCK_DIR"
            exit 6
        fi
        if mkdir "$LOCK_DIR" 2>/dev/null; then
            own_lock
            return 0
        fi
        warn "cannot acquire lock: $LOCK_DIR"
        exit 6
    fi
    warn "cannot acquire lock: $LOCK_DIR"
    exit 6
}

own_lock() {
    printf '%s\n' "$$" > "$LOCK_DIR/.keyhub-agent-lock"
    printf '%s\n' "$$" > "$LOCK_DIR/pid"
    LOCK_OWNED=1
}

build_request() {
    subscriptions_json=
    while IFS= read -r key; do
        escaped_key=$(json_escape "$key")
        if [ -z "$subscriptions_json" ]; then
            subscriptions_json="\"$escaped_key\""
        else
            subscriptions_json="$subscriptions_json,\"$escaped_key\""
        fi
    done < "$WORK_DIR/subscriptions"

    if [ "$MODE" = "check" ]; then
        printf '{"protocol":2,"action":"check","agent_version":"%s","subscriptions":[%s]}' \
            "$(json_escape "$AGENT_VERSION")" "$subscriptions_json" > "$WORK_DIR/request.body"
    else
        printf '{"protocol":2,"action":"poll","agent_version":"%s","timeout_ms":%s,"subscriptions":[%s]}' \
            "$(json_escape "$AGENT_VERSION")" "$POLL_TIMEOUT_MS" "$subscriptions_json" \
            > "$WORK_DIR/request.body"
    fi
}

http_post() { # request_file url body_file
    set +e
    http_code=$(curl -sS --config "$CURL_CONFIG" -o "$3" -w '%{http_code}' \
        --max-time "$HTTP_TIMEOUT_SECS" \
        --data-binary @"$1" \
        "$2")
    curl_rc=$?
    set -e
    HTTP_CODE=$http_code
    CURL_RC=$curl_rc
}

warn_server_rejection() { # response_file fallback
    rejection_reason=$(response_error_code "${1:-}")
    if [ -n "$rejection_reason" ]; then
        warn "server rejected the request: $rejection_reason"
    elif [ -n "${2:-}" ]; then
        warn "server rejected the request: $2"
    else
        warn "server rejected the request"
    fi
}

warn_auth_failure() { # response_file
    auth_reason=$(response_error_code "${1:-}")
    if [ -n "$auth_reason" ]; then
        warn "authentication failed: $auth_reason; token: ${TOKEN_SOURCE:-unknown}"
    else
        warn "authentication failed; token: ${TOKEN_SOURCE:-unknown}; check KEYHUB_TOKEN and the client status"
    fi
}

response_error() { # detail
    warn "invalid server response: $1"
    exit 5
}

classify_http() { # response_file
    response_file=${1:-}
    if [ "$CURL_RC" -ne 0 ] || [ "$HTTP_CODE" = "000" ]; then
        warn "cannot reach the server"
        return 5
    fi
    case "$HTTP_CODE" in
        200) return 0 ;;
        400)
            warn_server_rejection "$response_file" "check subscription names and prefixes"
            return 2
            ;;
        401 | 403)
            warn_auth_failure "$response_file"
            return 3
            ;;
        404)
            warn "collect is not enabled or KEYHUB_URL is wrong"
            return 2
            ;;
        409)
            warn "another poll is in progress"
            return 6
            ;;
        426)
            warn "protocol version is not supported"
            return 2
            ;;
        429)
            warn "server is busy; retry later"
            return 5
            ;;
        5[0-9][0-9])
            warn "server error: HTTP $HTTP_CODE"
            return 5
            ;;
        *)
            warn "unexpected HTTP status: $HTTP_CODE"
            return 5
            ;;
    esac
}

parse_poll_response() { # response_file mode
    response_file=$1
    want_mode=$2
    response_json=$(tr -d '\n\r' < "$response_file")
    case "$response_json" in
        \{*\}) ;;
        *) response_error "response is not a JSON object" ;;
    esac
    case "$response_json" in
        *'"protocol":2'*) ;;
        *) response_error "unsupported protocol" ;;
    esac

    action=
    error_code=
    client_slug=
    client_status=
    job_uid=
    budget_ms=
    deadline_ms=
    subscription_count=0
    : > "$WORK_DIR/job_subscriptions"
    : > "$WORK_DIR/check_subscriptions"

    error_code=$(json_string_field "$response_json" error)
    if [ -n "$error_code" ]; then
        case "$error_code" in
            *[!a-z0-9_]*) response_error "invalid error code" ;;
        esac
        if json_has_field "$response_json" action; then
            response_error "response has both error and action"
        fi
        action=error
        return 0
    fi

    action=$(json_string_field "$response_json" action)
    case "$action" in
        idle)
            if [ "$want_mode" != "run" ]; then
                response_error "idle in check mode"
            fi
            ;;
        collect)
            if [ "$want_mode" != "run" ]; then
                response_error "collect in check mode"
            fi
            job_uid=$(json_string_field "$response_json" job_uid)
            case "$job_uid" in
                '' | *[!A-Za-z0-9_.:-]*) response_error "invalid job_uid" ;;
            esac
            if [ "${#job_uid}" -gt 128 ]; then
                response_error "job_uid is too long"
            fi
            budget_ms=$(json_uint_field "$response_json" budget_ms)
            deadline_ms=$(json_uint_field "$response_json" deadline_ms)
            if ! is_uint "$budget_ms" || ! is_uint "$deadline_ms"; then
                response_error "invalid collect fields"
            fi
            subscriptions=$(json_array_field "$response_json" subscriptions)
            if [ -z "$subscriptions" ]; then
                response_error "collect has no subscriptions"
            fi
            printf '%s' "$subscriptions" | tr '}' '\n' > "$WORK_DIR/subscriptions.objects"
            while IFS= read -r object; do
                case "$object" in
                    *'"name"'*) ;;
                    *) continue ;;
                esac
                name=$(json_string_field "$object" name)
                timeout_ms=$(json_uint_field "$object" timeout_ms)
                if ! valid_subscription_name "$name"; then
                    response_error "invalid subscription name"
                fi
                if ! is_uint "$timeout_ms"; then
                    response_error "invalid subscription timeout"
                fi
                printf '%s %s\n' "$name" "$timeout_ms" >> "$WORK_DIR/job_subscriptions"
                subscription_count=$((subscription_count + 1))
            done < "$WORK_DIR/subscriptions.objects"
            if [ "$subscription_count" -eq 0 ]; then
                response_error "collect has no subscriptions"
            fi
            ;;
        check)
            if [ "$want_mode" != "check" ]; then
                response_error "check in run mode"
            fi
            client_slug=$(json_string_field "$response_json" slug)
            client_status=$(json_string_field "$response_json" status)
            case "$client_slug" in
                '' | *[!a-z0-9_-]*) response_error "invalid client slug" ;;
            esac
            if [ "${#client_slug}" -gt 32 ]; then
                response_error "client slug is too long"
            fi
            case "$client_status" in
                active | disabled | revoked) ;;
                *) response_error "invalid client status" ;;
            esac
            subscriptions=$(json_array_field "$response_json" subscriptions)
            if [ -n "$subscriptions" ]; then
                printf '%s' "$subscriptions" | tr '}' '\n' > "$WORK_DIR/subscriptions.objects"
                while IFS= read -r object; do
                    case "$object" in
                        *'"name"'*) ;;
                        *) continue ;;
                    esac
                    name=$(json_string_field "$object" name)
                    state=$(json_string_field "$object" state)
                    if ! valid_subscription_name "$name"; then
                        response_error "invalid subscription name"
                    fi
                    case "$state" in
                        available | missing) ;;
                        *) response_error "invalid subscription state" ;;
                    esac
                    printf '%s %s\n' "$name" "$state" >> "$WORK_DIR/check_subscriptions"
                done < "$WORK_DIR/subscriptions.objects"
            fi
            ;;
        *)
            response_error "invalid action"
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
        out_trimmed=$(printf '%s' "$out_line" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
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
            if [ "$src_var" = "KEYHUB_SUBSCRIPTION_KEY" ]; then
                if [ -n "${DEFAULT_KEY:-}" ]; then
                    printf '%s\n' "$DEFAULT_KEY" > "$src_out"
                    rc=0
                else
                    rc=1
                fi
            elif printenv "$src_var" > "$src_out" 2>/dev/null; then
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
    response_json=$(tr -d '\n\r' < "$response_file")
    case "$response_json" in
        \{*\}) ;;
        *) return 5 ;;
    esac
    case "$response_json" in
        *'"protocol":2'*) ;;
        *) return 5 ;;
    esac
    error_code=$(json_string_field "$response_json" error)
    if [ -n "$error_code" ]; then
        return 5
    fi
    action=$(json_string_field "$response_json" action)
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
                warn "cannot reach the server"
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
                warn_auth_failure "$WORK_DIR/send.response"
                exit 3
                ;;
            404)
                warn "collect is not enabled or KEYHUB_URL is wrong"
                exit 2
                ;;
            400 | 413)
                warn_server_rejection "$WORK_DIR/send.response"
                exit 4
                ;;
            426)
                warn "protocol version is not supported"
                exit 2
                ;;
            429)
                warn "server is busy; retry later"
                exit 5
                ;;
            5[0-9][0-9])
                if [ "$retries" -ge 2 ]; then
                    warn "server error: HTTP $HTTP_CODE"
                    exit 5
                fi
                retries=$((retries + 1))
                sleep "$retries"
                continue
                ;;
            *)
                warn "unexpected HTTP status: $HTTP_CODE"
                exit 5
                ;;
        esac
    done

    if ! parse_send_response "$WORK_DIR/send.response"; then
        warn "invalid send response"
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
    printf '{"protocol":2,"job_uid":"%s","items":[' "$(json_escape "$job_uid")" > "$result_file"

    budget_secs=$((budget_ms / 1000))
    if [ "$budget_secs" -lt 1 ]; then
        budget_secs=1
    fi
    start=$(date +%s)
    failed=0
    item_count=0

    while IFS= read -r subscription_line; do
        key=${subscription_line%% *}
        subscription_timeout=${subscription_line#* }
        process_subscription "$key" "$subscription_timeout"
        if [ "$item_count" -gt 0 ]; then
            printf ',' >> "$result_file"
        fi
        item_count=$((item_count + 1))
        if [ "$ITEM_OK" -eq 1 ]; then
            printf '{"subscription":"%s","status":"ok","key":"%s"}' \
                "$(json_escape "$key")" "$(json_escape "$ITEM_KEY")" >> "$result_file"
        else
            printf '{"subscription":"%s","status":"error","error":"%s"}' \
                "$(json_escape "$key")" "$ITEM_ERROR" >> "$result_file"
            warn "subscription $key failed: $ITEM_ERROR"
            failed=$((failed + 1))
        fi
    done < "$WORK_DIR/job_subscriptions"
    printf ']}' >> "$result_file"

    send_result
}

report_body() { # subscription key
    printf '{"protocol":2,"subscription":"%s","key":"%s"}' \
        "$(json_escape "$1")" "$(json_escape "$2")" > "$WORK_DIR/report.body"
}

report_one() { # subscription
    retries=0
    while :; do
        http_post "$WORK_DIR/report.body" "$KEYHUB_URL/api/agent/v1/report" "$WORK_DIR/report.response"
        if [ "$CURL_RC" -ne 0 ] || [ "$HTTP_CODE" = "000" ]; then
            if [ "$retries" -ge 2 ]; then
                warn "cannot reach the server"
                return 5
            fi
            retries=$((retries + 1))
            sleep "$retries"
            continue
        fi
        case "$HTTP_CODE" in
            200)
                if ! parse_send_response "$WORK_DIR/report.response"; then
                    warn "invalid report response"
                    return 5
                fi
                return 0
                ;;
            401 | 403)
                warn_auth_failure "$WORK_DIR/report.response"
                return 3
                ;;
            404)
                warn "collect is not enabled or KEYHUB_URL is wrong"
                return 2
                ;;
            400 | 413)
                warn_server_rejection "$WORK_DIR/report.response"
                if [ "$rejection_reason" = "bad_request" ]; then
                    return 2
                fi
                return 4
                ;;
            426)
                warn "protocol version is not supported"
                return 2
                ;;
            429)
                warn "server is busy; retry later"
                return 5
                ;;
            5[0-9][0-9])
                if [ "$retries" -ge 2 ]; then
                    warn "server error: HTTP $HTTP_CODE"
                    return 5
                fi
                retries=$((retries + 1))
                sleep "$retries"
                continue
                ;;
            *)
                warn "unexpected HTTP status: $HTTP_CODE"
                return 5
                ;;
        esac
    done
}

report_all() {
    if [ ! -s "$WORK_DIR/subscriptions" ]; then
        config_error "no subscriptions to report"
    fi
    start=$(date +%s)
    report_count=$(wc -l < "$WORK_DIR/subscriptions" | tr -d '[:space:]')
    budget_secs=$((report_count * (REPORT_TIMEOUT_MS / 1000 + HTTP_TIMEOUT_SECS) + 30))
    if [ "$budget_secs" -gt 3600 ]; then
        budget_secs=3600
    fi
    failed=0
    reported=0
    while IFS= read -r report_name; do
        process_subscription "$report_name" "$REPORT_TIMEOUT_MS"
        if [ "$ITEM_OK" -ne 1 ]; then
            warn "subscription $report_name failed: $ITEM_ERROR"
            failed=$((failed + 1))
            continue
        fi
        report_body "$report_name" "$ITEM_KEY"
        report_rc=0
        report_one "$report_name" || report_rc=$?
        case "$report_rc" in
            0) reported=$((reported + 1)) ;;
            4) failed=$((failed + 1)) ;;
            *) exit "$report_rc" ;;
        esac
    done < "$WORK_DIR/subscriptions"

    printf 'report: %s ok, %s failed\n' "$reported" "$failed"
    if [ "$failed" -gt 0 ]; then
        exit 4
    fi
    exit 0
}

subscription_local_kind() {
    target=$(subscription_target "$1") || {
        printf 'missing'
        return 0
    }
    case "$target" in
        env:*)
            local_env=${target#env:}
            if [ "$local_env" = "KEYHUB_SUBSCRIPTION_KEY" ]; then
                if [ -n "${DEFAULT_KEY:-}" ]; then
                    printf 'env'
                else
                    printf 'env (not set)'
                fi
            elif printenv "$local_env" > /dev/null 2>&1; then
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
    if [ ! -s "$WORK_DIR/check_subscriptions" ]; then
        printf 'subscriptions: none\n'
    fi
    while IFS= read -r check_line; do
        key=${check_line%% *}
        state=${check_line#* }
        printf 'subscription %s: %s (local: %s)\n' "$key" "$state" "$(subscription_local_kind "$key")"
    done < "$WORK_DIR/check_subscriptions"
    if [ "$TOKEN_SOURCE" = "env" ]; then
        printf 'token: env\n'
    else
        printf 'token: file\n'
    fi
    printf 'dependencies: ok\n'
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
                unauthorized)
                    warn "authentication failed: unauthorized"
                    exit 3
                    ;;
                disabled)
                    warn "client is disabled or revoked"
                    exit 3
                    ;;
                already_polling)
                    warn "another poll is in progress"
                    exit 6
                    ;;
                *)
                    warn "server error: $error_code"
                    exit 5
                    ;;
            esac
            ;;
        check)
            print_check_result
            ;;
        collect)
            collect_and_send
            ;;
    esac
    warn "internal error: unknown action"
    exit 5
}

# Main.
MODE=run
self=$0
check_dependencies
case "${1:-}" in
    '') ;;
    run) ;;
    check) MODE=check ;;
    report) MODE=report ;;
    loop)
        if [ "$#" -ne 1 ]; then
            warn "usage: $PROGRAM loop"
            exit 2
        fi
        load_config
        loop_mode
        exit 0
        ;;
    *)
        warn "usage: $PROGRAM [run|check|report|loop]"
        exit 2
        ;;
esac
if [ "$#" -gt 1 ]; then
    warn "usage: $PROGRAM [run|check|report|loop]"
    exit 2
fi

umask 077
load_config
if [ "$MODE" = "report" ]; then
    LOCK_DIR=$KEYHUB_HOME/report.lock
fi
setup_home
read_token
read_subscription_key
prepare_subscriptions
discover_subscriptions
case "$MODE" in
    run | report) acquire_lock ;;
esac
if [ "$MODE" = "report" ]; then
    report_all
fi
build_request

http_post "$WORK_DIR/request.body" "$KEYHUB_URL/api/agent/v1/events" "$WORK_DIR/events.response"
classify_http "$WORK_DIR/events.response" || exit $?

parse_poll_response "$WORK_DIR/events.response" "$MODE"
handle_action
