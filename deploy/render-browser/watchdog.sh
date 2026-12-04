#!/bin/bash
# Runs headless Chromium for the rendered sample and keeps it answering.
#
# Two users. The container starts as root with only CAP_SETUID, CAP_SETGID and CAP_KILL; this
# script at once drops to the supervisor's user (SUPERVISOR_UID), keeping just those three, and
# runs the browser as another user (BROWSER_UID) with no capabilities at all. So code that
# escapes the browser can't signal, trace or replace the supervisor or its socat listeners,
# can't write the supervisor's state, and can't take over their ports.
#
# A page can lock the whole browser up (one that changes its title as fast as it can keeps the
# browser process too busy to answer anything, for every client). The gateway can't fix that and
# the worker can only give up on the page, so the supervisor watches the browser from inside its
# own container: every WATCHDOG_INTERVAL seconds it asks the DevTools endpoint for
# /json/version, and after WATCHDOG_FAILURES answers in a row that don't come within
# WATCHDOG_TIMEOUT seconds it kills every process of the browser's user (freezing them first, so
# none can fork its way out) and starts a fresh browser with an empty profile. The worker also
# asks for a fresh browser (through the gateway, on the control port) before every page. No Docker
# socket and no restart policy are involved, so it works the same under plain Docker Compose and
# Coolify.
#
#   watchdog.sh            the image's entrypoint (as root: drops to the two users)
#   watchdog.sh probe      one probe, exit 0 when the browser answered (the image's healthcheck)
#   watchdog.sh recycle    one request from the control port: wait for a fresh browser and print
#                          "ok" once it answered, or "failed"
#
# Settings (environment):
#   RENDER_PROXY         the gateway's proxy the browser sends everything through, as
#                        http://host:port (required)
#   RENDER_GATEWAY_HOST  the gateway's name on this network (default render-proxy): only its
#                        address may connect to DevTools and the control port
#   RENDER_SANDBOX       on (default): Chromium's own sandbox, which needs the container's
#                        seccomp profile to allow user namespaces (chrome-sandbox.json); off:
#                        --no-sandbox, with no isolation between accounts if a page exploits the
#                        browser (not for a hosted multi-customer deployment)
#   WATCHDOG_INTERVAL    seconds between probes (default 5)
#   WATCHDOG_TIMEOUT     seconds a probe may take (default 5)
#   WATCHDOG_FAILURES    failed probes in a row before a restart (default 3)
#   RENDER_BROWSER_FLAGS extra Chromium flags, split on spaces (no quoting or globbing)
#   RENDER_BROWSER_MAX_AGE_DAYS  warn when the pinned browser is older than this (default 21)

set -u

SUPERVISOR_UID=10001
BROWSER_UID=10002
DEVTOOLS_PORT=9223   # the browser's own, on loopback only
PUBLIC_PORT=9222     # DevTools, forwarded by socat for the gateway
CONTROL_PORT=9224    # recycle requests, from the gateway
STATE=/tmp/supervisor        # the supervisor's own (mode 0700): recycle requests and answers
BROWSER_HOME=/tmp/browser    # the browser's own (mode 0700): its profile
PROFILE=$BROWSER_HOME/profile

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

# Runs a command as the browser's user with no capabilities at all.
as_browser() {
    setpriv --reuid="$BROWSER_UID" --regid="$BROWSER_UID" --clear-groups \
        --inh-caps=-all --ambient-caps=-all "$@"
}
# Runs a command as the supervisor's user (unchanged) without its capabilities.
uncapped() {
    setpriv --inh-caps=-all --ambient-caps=-all "$@"
}

# One probe: GET /json/version on the browser's own port, answered 200 within TIMEOUT. Run
# without the supervisor's capabilities (as the healthcheck, it has none to drop).
probe() {
    local run=()
    [[ $(id -u) == "$SUPERVISOR_UID" ]] && run=(setpriv --inh-caps=-all --ambient-caps=-all)
    "${run[@]}" timeout "$((TIMEOUT + 1))" bash -c '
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
    # One request from the control port (run by socat as the supervisor's user, without its
    # capabilities): leave it in the supervisor's own directory, where the browser's user can't
    # write, and print the supervisor's answer once it has one (at most 60 s).
    IFS= read -r -t 5 _line || true
    req="$STATE/req.$$"
    : > "$req" || { echo failed; exit 1; }
    for _ in $(seq 1 240); do
        if [[ -e $req.answer ]]; then
            cat "$req.answer"
            rm -f "$req.answer"
            exit 0
        fi
        sleep 0.25
    done
    rm -f "$req"
    echo failed
    exit 1
    ;;
supervise)
    ;;
"")
    # The entrypoint, as root: make each user's directory, then become the supervisor.
    if [[ $(id -u) != 0 ]]; then
        log "start the container as root with cap_add SETUID, SETGID and KILL (and every other capability dropped): this script drops to two unprivileged users at once"
        exit 1
    fi
    uncapped_dir() {
        setpriv --reuid="$1" --regid="$1" --clear-groups --inh-caps=-all --ambient-caps=-all \
            mkdir -p -m 0700 "$2"
    }
    uncapped_dir "$SUPERVISOR_UID" "$STATE" || exit 1
    uncapped_dir "$BROWSER_UID" "$BROWSER_HOME" || exit 1
    # The three capabilities are made ambient, so the supervisor (a script) keeps them across the
    # change of user. Everything it starts drops them (as_browser, uncapped). The bounding set
    # is already just these three (cap_drop ALL, cap_add the three): changing it would need
    # CAP_SETPCAP.
    exec setpriv --reuid="$SUPERVISOR_UID" --regid="$SUPERVISOR_UID" --clear-groups \
        --inh-caps=-all,+setuid,+setgid,+kill --ambient-caps=-all,+setuid,+setgid,+kill \
        /watchdog.sh supervise
    ;;
*)
    log "unknown command $1"
    exit 1
    ;;
esac

# The supervisor, as SUPERVISOR_UID with CAP_SETUID, CAP_SETGID and CAP_KILL.
if [[ $(id -u) != "$SUPERVISOR_UID" ]]; then
    log "the supervisor must run as $SUPERVISOR_UID"
    exit 1
fi
if [[ -z ${RENDER_PROXY:-} ]]; then
    log "RENDER_PROXY is not set (http://host:port of the render gateway's proxy)"
    exit 1
fi

# The gateway's address: the only peer DevTools and the control port accept. Fail closed.
gateway_ip() {
    uncapped getent ahostsv4 "${RENDER_GATEWAY_HOST:-render-proxy}" 2>/dev/null | awk 'NR == 1 { print $1 }'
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
VERSION=$(as_browser /headless-shell/headless-shell --version 2>/dev/null | head -1)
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
    FLAGS+=(--no-sandbox)
    ;;
*)
    log "RENDER_SANDBOX must be on or off"
    exit 1
    ;;
esac
sandbox_warning() {
    if [[ ${RENDER_SANDBOX:-on} == off ]]; then
        log "WARNING: RENDER_SANDBOX=off: Chromium runs without its sandbox. A page that exploits the browser is not kept from the next account's pages. Not for a hosted multi-customer deployment."
    fi
}
EXTRA=()
if [[ -n ${RENDER_BROWSER_FLAGS:-} ]]; then
    read -r -a EXTRA <<< "$RENDER_BROWSER_FLAGS"
fi

SOCAT_PIDS=()
start_listeners() {
    local range="range=$GATEWAY_IP/32"
    uncapped socat "TCP4-LISTEN:$PUBLIC_PORT,fork,reuseaddr,$range" "TCP4:127.0.0.1:$DEVTOOLS_PORT" &
    SOCAT_PIDS=($!)
    uncapped socat "TCP4-LISTEN:$CONTROL_PORT,fork,reuseaddr,$range" "EXEC:/watchdog.sh recycle" &
    SOCAT_PIDS+=($!)
    log "DevTools (:$PUBLIC_PORT) and control (:$CONTROL_PORT) open to $GATEWAY_IP only"
}
stop_listeners() {
    kill -TERM "${SOCAT_PIDS[@]}" 2>/dev/null
    wait "${SOCAT_PIDS[@]}" 2>/dev/null
    SOCAT_PIDS=()
}
# Both listeners alive, the supervisor's own children, running as the supervisor's user.
listeners_ok() {
    local p ppid uid
    (( ${#SOCAT_PIDS[@]} == 2 )) || return 1
    for p in "${SOCAT_PIDS[@]}"; do
        ppid=$(awk '/^PPid:/ { print $2 }' "/proc/$p/status" 2>/dev/null) || return 1
        uid=$(awk '/^Uid:/ { print $2 }' "/proc/$p/status" 2>/dev/null) || return 1
        [[ $ppid == "$$" && $uid == "$SUPERVISOR_UID" ]] || return 1
    done
}

# Whether the sockets listening on DevTools' and the control port belong to the supervisor's
# user, and nothing else listens there (from /proc/net/tcp: the ports in hex, LISTEN is 0A).
listening_ours() {
    uncapped awk -v a="$(printf '%04X' "$PUBLIC_PORT")" -v b="$(printf '%04X' "$CONTROL_PORT")" \
        -v u="$SUPERVISOR_UID" '
        NR > 1 && $4 == "0A" {
            split($2, local, ":")
            if (local[2] == a || local[2] == b) {
                seen[local[2]] = 1
                if ($8 != u) bad = 1
            }
        }
        END { exit (bad || !seen[a] || !seen[b]) }' /proc/net/tcp /proc/net/tcp6 2>/dev/null
}

# Deletes everything the browser's user left: its home (profile, NSS database, font cache,
# config) and every file it owns under /tmp and /dev/shm, then makes its home again, empty and
# 0700. Run only once none of its processes is left.
clean_browser_files() {
    as_browser bash -c '
        rm -rf "$1"
        find /tmp /dev/shm -xdev -user "$2" -depth -exec rm -rf {} + 2>/dev/null
        mkdir -m 0700 "$1"' _ "$BROWSER_HOME" "$BROWSER_UID"
}

# The processes of the browser's user (any of their real, effective or saved ids).
browser_pids() {
    local f
    for f in /proc/[0-9]*/status; do
        awk -v u="$BROWSER_UID" '/^Uid:/ { if ($2 == u || $3 == u || $4 == u) found = 1 } END { exit !found }' "$f" 2>/dev/null &&
            { f=${f#/proc/}; echo "${f%/status}"; }
    done
}

# Kills every process of the browser's user: freezes them all, again and again until a pass
# finds none still running (so none can fork its way out between passes), then kills them.
kill_browser_user() {
    local pass p found stopped=()
    for pass in $(seq 1 50); do
        found=0
        for p in $(browser_pids); do
            if [[ $(awk '/^State:/ { print $2 }' "/proc/$p/status" 2>/dev/null) != T ]]; then
                kill -STOP "$p" 2>/dev/null && found=1
            fi
            stopped+=("$p")
        done
        (( found == 0 )) && break
    done
    for p in $(browser_pids) "${stopped[@]}"; do
        kill -KILL "$p" 2>/dev/null
    done
}

stop() {
    log "stopping"
    stop_listeners
    kill_browser_user
    exit 0
}

# Listens again (for the gateway's current address): with none of the browser user's processes
# left, so none can take a port while the listeners are down.
relisten() {
    kill_browser_user
    stop_listeners
    start_listeners
}
trap stop TERM INT

child=0
started=0
# Starts a fresh browser (as the browser's user, with an empty profile) and waits up to 30 s
# for it to answer: 0 once it answers.
start_browser() {
    sandbox_warning
    started=$(date +%s)
    setsid setpriv --reuid="$BROWSER_UID" --regid="$BROWSER_UID" --clear-groups \
        --inh-caps=-all --ambient-caps=-all \
        env HOME="$BROWSER_HOME" /headless-shell/headless-shell "${FLAGS[@]}" "${EXTRA[@]}" \
        about:blank &
    child=$!
    log "browser started (pid $child, restarts so far $restarts)"
    for _ in $(seq 1 120); do
        probe && return 0
        kill -0 "$child" 2>/dev/null || return 1
        sleep 0.25
    done
    return 1
}

rm -f "$STATE"/req.*
kill_browser_user
clean_browser_files
start_listeners

restarts=0
quick_exits=0
start_browser
while true; do
    failed=0
    pending=()
    relisten_now=0
    next_probe=$(( $(date +%s) + INTERVAL ))
    while kill -0 "$child" 2>/dev/null; do
        sleep 0.25
        shopt -s nullglob
        pending=()
        for f in "$STATE"/req.*; do
            [[ $f == *.answer* ]] || pending+=("$f")
        done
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
        # The gateway's address can change when it restarts, a listener can die, and something
        # else can be listening on its port: kill the browser's user, listen again (for the
        # gateway's current address), and start a fresh browser.
        ip=$(gateway_ip)
        if [[ -n $ip && $ip != "$GATEWAY_IP" ]] || ! listeners_ok || ! listening_ours; then
            [[ -n $ip ]] && GATEWAY_IP=$ip
            log "the listeners are not the supervisor's alone (or the gateway moved): listening again with a fresh browser"
            relisten_now=1
            break
        fi
        if (( now - last_age_check >= 86400 )); then
            age_check
            last_age_check=$now
        fi
    done
    if (( ${#pending[@]} == 0 && ! relisten_now )) && (( $(date +%s) - started < 5 )); then
        quick_exits=$((quick_exits + 1))
        if (( quick_exits >= 2 )); then
            log "the browser keeps exiting at start. If its log says \"No usable sandbox\", the container is missing the seccomp profile chrome-sandbox.json; see docs/rendering.md (RENDER_SANDBOX)"
            sleep 5
        fi
    else
        quick_exits=0
    fi
    kill_browser_user
    wait "$child" 2>/dev/null
    clean_browser_files
    if (( relisten_now )); then
        relisten
    fi
    restarts=$((restarts + 1))
    if start_browser; then answer=ok; else answer=failed; fi
    # Each request gets the answer: "ok" only when the fresh browser answered.
    for f in "${pending[@]}"; do
        if [[ -e $f ]]; then
            echo "$answer" > "$f.answer.tmp" && mv "$f.answer.tmp" "$f.answer"
            rm -f "$f"
        fi
    done
done
