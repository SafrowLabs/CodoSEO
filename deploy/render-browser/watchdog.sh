#!/bin/bash
# Runs headless Chromium for the rendered sample and keeps it answering.
#
# A page can lock the whole browser up (one that changes its title as fast as it can keeps the
# browser process too busy to answer anything, for every client). The gateway can't fix that and
# the worker can only give up on the page, so this script watches the browser from inside its own
# container: every WATCHDOG_INTERVAL seconds it asks the DevTools endpoint for /json/version,
# and after WATCHDOG_FAILURES answers in a row that don't come within WATCHDOG_TIMEOUT seconds it
# kills the browser and starts a fresh one with an empty profile. No Docker socket and no restart
# policy are involved, so it works the same under plain Docker Compose and Coolify.
#
# A restart kills every process in the container except this script, PID 1 and the two socat
# listeners (with their own children), not only the browser's process group, so nothing a page
# started can outlive the browser it came from. The worker also asks for a fresh browser (through
# the gateway, on the control port) before a page of another account and after a page that
# carried a site's credentials.
#
#   watchdog.sh            run the browser under the watchdog (the image's entrypoint)
#   watchdog.sh probe      one probe, exit 0 when the browser answered (the image's healthcheck)
#   watchdog.sh recycle    ask the running watchdog for a fresh browser and wait until it
#                          answers (what the control port runs for each connection; prints "ok"
#                          or "failed")
#
# Settings (environment):
#   RENDER_PROXY         the gateway's proxy the browser sends everything through, as
#                        http://host:port (required)
#   RENDER_GATEWAY_HOST  the gateway's name on this network (default render-proxy): only its
#                        address may connect to DevTools and the control port
#   RENDER_SANDBOX       on (default): Chromium's own sandbox, which needs the container's
#                        seccomp profile to allow user namespaces (chrome-sandbox.json); off:
#                        --no-sandbox (see docs/rendering.md)
#   WATCHDOG_INTERVAL    seconds between probes (default 5)
#   WATCHDOG_TIMEOUT     seconds a probe may take (default 5)
#   WATCHDOG_FAILURES    failed probes in a row before a restart (default 3)
#   RENDER_BROWSER_FLAGS extra Chromium flags, split on spaces (no quoting or globbing)
#   RENDER_BROWSER_MAX_AGE_DAYS  warn when the pinned browser is older than this (default 21)

set -u

DEVTOOLS_PORT=9223   # the browser's own, on loopback only
PUBLIC_PORT=9222     # DevTools, forwarded by socat for the gateway
CONTROL_PORT=9224    # recycle requests, from the gateway
PROFILE=/tmp/profile
REQUESTS=/tmp/recycle

log() { echo "render-browser: $*" >&2; }

digits() {
    if [[ ! $2 =~ ^[0-9]{1,4}$ ]] || (( 10#$2 == 0 )); then
        log "$1 must be a whole number from 1 to 9999 (got '$2')"
        exit 1
    fi
}

INTERVAL=${WATCHDOG_INTERVAL:-5}
TIMEOUT=${WATCHDOG_TIMEOUT:-5}
FAILURES=${WATCHDOG_FAILURES:-3}
MAX_AGE=${RENDER_BROWSER_MAX_AGE_DAYS:-21}
digits WATCHDOG_INTERVAL "$INTERVAL"
digits WATCHDOG_TIMEOUT "$TIMEOUT"
digits WATCHDOG_FAILURES "$FAILURES"
digits RENDER_BROWSER_MAX_AGE_DAYS "$MAX_AGE"
INTERVAL=$((10#$INTERVAL)) TIMEOUT=$((10#$TIMEOUT)) FAILURES=$((10#$FAILURES)) MAX_AGE=$((10#$MAX_AGE))

# One probe: GET /json/version on the browser's own port, answered 200 within TIMEOUT.
probe() {
    timeout "$((TIMEOUT + 1))" bash -c '
        exec 3<>"/dev/tcp/127.0.0.1/'"$DEVTOOLS_PORT"'" || exit 1
        printf "GET /json/version HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n" >&3
        IFS= read -r -t '"$TIMEOUT"' line <&3 || exit 1
        [[ $line == "HTTP/1.1 200"* ]]
    ' 2>/dev/null
}

case ${1:-} in
probe)
    probe
    exit $?
    ;;
recycle)
    # One request from the control port: leave it for the supervisor and wait until a fresh
    # browser answers (the supervisor removes the request then), at most 60 s.
    IFS= read -r -t 5 _line || true
    req="$REQUESTS/req.$$"
    : > "$req" || { echo failed; exit 1; }
    for _ in $(seq 1 240); do
        if [[ ! -e $req ]]; then
            echo ok
            exit 0
        fi
        sleep 0.25
    done
    rm -f "$req"
    echo failed
    exit 1
    ;;
esac

if [[ -z ${RENDER_PROXY:-} ]]; then
    log "RENDER_PROXY is not set (http://host:port of the render gateway's proxy)"
    exit 1
fi

# The gateway's address: the only peer DevTools and the control port accept. Fail closed.
gateway_ip() {
    getent ahostsv4 "${RENDER_GATEWAY_HOST:-render-proxy}" 2>/dev/null | awk 'NR == 1 { print $1 }'
}
GATEWAY_IP=""
for _ in $(seq 1 30); do
    GATEWAY_IP=$(gateway_ip)
    [[ -n $GATEWAY_IP ]] && break
    sleep 2
done
if [[ -z $GATEWAY_IP ]]; then
    log "the gateway's name ${RENDER_GATEWAY_HOST:-render-proxy} did not resolve: listening for no one, exiting"
    exit 1
fi

# The browser's version and age, at start and once a day.
PINNED=${RENDER_BROWSER_PINNED:-}
BUILT=$(cat /etc/render-browser-built 2>/dev/null || echo unknown)
VERSION=$(/headless-shell/headless-shell --version 2>/dev/null | head -1)
age_check() {
    local days=""
    if [[ $PINNED =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
        days=$(( ($(date -u +%s) - $(date -u -d "$PINNED" +%s)) / 86400 ))
    fi
    log "browser ${VERSION:-unknown}, pinned ${PINNED:-unknown}, image built $BUILT"
    if [[ -z $days ]]; then
        log "WARNING: the browser's pinned date is unknown: update the digest and rebuild (docs/rendering.md)"
    elif (( days > MAX_AGE )); then
        log "WARNING: the browser was pinned $days days ago (more than $MAX_AGE): update the digest and rebuild (docs/rendering.md)"
    fi
}
age_check
last_age_check=$(date +%s)

# Everything the browser fetches goes through the gateway's proxy (each render's context sets
# its own credential on top); nothing goes direct, not even DNS (the proxy resolves names), and
# WebRTC may not send UDP outside the proxy. QUIC is off (it would bypass an HTTP proxy), as are
# DNS prefetching, background networking and component updates. /dev/shm is small in a
# container, so the browser uses /tmp instead. The popup blocker stays on (no flag turns it
# off).
FLAGS=(
    --remote-debugging-address=127.0.0.1
    --remote-debugging-port="$DEVTOOLS_PORT"
    --user-data-dir="$PROFILE"
    --proxy-server="$RENDER_PROXY"
    "--proxy-bypass-list=<-loopback>"
    --force-webrtc-ip-handling-policy=disable_non_proxied_udp
    --disable-quic
    --dns-prefetch-disable
    --disable-background-networking
    --disable-component-update
    --disable-domain-reliability
    --disable-sync
    --disable-dev-shm-usage
    --disable-gpu
    --no-first-run
    --no-default-browser-check
    --js-flags=--max-old-space-size=256
)
case ${RENDER_SANDBOX:-on} in
on) ;;
off)
    log "RENDER_SANDBOX=off: running without Chromium's sandbox"
    FLAGS+=(--no-sandbox)
    ;;
*)
    log "RENDER_SANDBOX must be on or off"
    exit 1
    ;;
esac
EXTRA=()
if [[ -n ${RENDER_BROWSER_FLAGS:-} ]]; then
    read -r -a EXTRA <<< "$RENDER_BROWSER_FLAGS"
fi

SOCAT_PIDS=()
start_listeners() {
    local range="range=$GATEWAY_IP/32"
    socat "TCP4-LISTEN:$PUBLIC_PORT,fork,reuseaddr,$range" "TCP4:127.0.0.1:$DEVTOOLS_PORT" &
    SOCAT_PIDS=($!)
    socat "TCP4-LISTEN:$CONTROL_PORT,fork,reuseaddr,$range" "EXEC:/watchdog.sh recycle" &
    SOCAT_PIDS+=($!)
    log "DevTools (:$PUBLIC_PORT) and control (:$CONTROL_PORT) open to $GATEWAY_IP only"
}
stop_listeners() {
    kill -TERM "${SOCAT_PIDS[@]}" 2>/dev/null
    wait "${SOCAT_PIDS[@]}" 2>/dev/null
    SOCAT_PIDS=()
}

# The parent of a process, from /proc (the image has no ps).
parent_of() {
    local stat
    stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
    stat=${stat##*) }
    read -r _state ppid _rest <<< "$stat"
    echo "$ppid"
}

# Kills every process but this script, PID 1 (the init Docker adds) and the socat listeners
# with their descendants (a DevTools forward or a recycle request in progress). A process that
# left the browser's process group, or became a child of PID 1, goes too.
kill_others() {
    local keep=" 1 $$ $BASHPID ${SOCAT_PIDS[*]} " roots=" ${SOCAT_PIDS[*]} " changed=1 p pp
    while (( changed )); do
        changed=0
        for p in /proc/[0-9]*; do
            p=${p#/proc/}
            [[ $keep == *" $p "* ]] && continue
            pp=$(parent_of "$p") || continue
            if [[ $roots == *" $pp "* ]]; then
                keep+="$p "
                roots+="$p "
                changed=1
            fi
        done
    done
    for p in /proc/[0-9]*; do
        p=${p#/proc/}
        [[ $keep == *" $p "* ]] || kill -KILL "$p" 2>/dev/null
    done
}

stop() {
    log "stopping"
    stop_listeners
    kill_others
    exit 0
}
trap stop TERM INT

child=0
start_browser() {
    rm -rf "$PROFILE"
    started=$(date +%s)
    setsid /headless-shell/headless-shell "${FLAGS[@]}" "${EXTRA[@]}" about:blank &
    child=$!
    log "browser started (pid $child, restarts so far $restarts)"
    # Up to 30 s to come up.
    for _ in $(seq 1 120); do
        probe && return 0
        kill -0 "$child" 2>/dev/null || return 1
        sleep 0.25
    done
    return 1
}

mkdir -p "$REQUESTS"
rm -f "$REQUESTS"/req.*
start_listeners

restarts=0
quick_exits=0
start_browser
while true; do
    failed=0
    pending=()
    next_probe=$(( $(date +%s) + INTERVAL ))
    while kill -0 "$child" 2>/dev/null; do
        sleep 0.25
        shopt -s nullglob
        pending=("$REQUESTS"/req.*)
        shopt -u nullglob
        if (( ${#pending[@]} > 0 )); then
            log "fresh browser requested"
            break
        fi
        now=$(date +%s)
        (( now < next_probe )) && continue
        next_probe=$(( now + INTERVAL ))
        if probe; then
            failed=0
        else
            failed=$((failed + 1))
            log "DevTools did not answer ($failed of $FAILURES)"
            if (( failed >= FAILURES )); then
                log "the browser stopped answering: restarting it"
                break
            fi
        fi
        # The gateway's address can change when it restarts: listen for its new one.
        ip=$(gateway_ip)
        if [[ -n $ip && $ip != "$GATEWAY_IP" ]]; then
            GATEWAY_IP=$ip
            stop_listeners
            start_listeners
        fi
        if (( now - last_age_check >= 86400 )); then
            age_check
            last_age_check=$now
        fi
    done
    if (( ${#pending[@]} == 0 )) && (( $(date +%s) - started < 5 )); then
        quick_exits=$((quick_exits + 1))
        if (( quick_exits >= 2 )); then
            log "the browser keeps exiting at start. If its log says \"No usable sandbox\", the container is missing the seccomp profile chrome-sandbox.json; see docs/rendering.md (RENDER_SANDBOX)"
            sleep 5
        fi
    else
        quick_exits=0
    fi
    kill_others
    wait "$child" 2>/dev/null
    restarts=$((restarts + 1))
    start_browser
    # A recycle is answered once the fresh browser answers.
    if (( ${#pending[@]} > 0 )); then
        rm -f "${pending[@]}"
    fi
done
