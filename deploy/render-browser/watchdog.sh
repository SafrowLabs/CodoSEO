#!/bin/bash
# Runs headless Chromium for the rendered sample and keeps it answering.
#
# A page can lock the whole browser up (one that changes its title as fast as it can keeps the
# browser process too busy to answer anything, for every client). The gateway can't fix that and
# the worker can only give up on the page, so this script watches the browser from inside its own
# container: every WATCHDOG_INTERVAL seconds it asks the DevTools endpoint for /json/version,
# and after WATCHDOG_FAILURES answers in a row that don't come within WATCHDOG_TIMEOUT seconds it
# kills the browser (its whole process group) and starts a fresh one with an empty profile. No
# Docker socket and no restart policy are involved, so it works the same under plain Docker
# Compose and Coolify. The browser exiting on its own is restarted the same way.
#
#   watchdog.sh          run the browser under the watchdog (the image's entrypoint)
#   watchdog.sh probe    one probe, exit 0 when the browser answered (the image's healthcheck)
#
# Settings (environment):
#   RENDER_PROXY         the gateway's proxy the browser sends everything through, as
#                        http://host:port (required)
#   WATCHDOG_INTERVAL    seconds between probes (default 5)
#   WATCHDOG_TIMEOUT     seconds a probe may take (default 5)
#   WATCHDOG_FAILURES    failed probes in a row before a restart (default 3)
#   RENDER_BROWSER_FLAGS extra Chromium flags, appended (default empty)

set -u

DEVTOOLS_PORT=9223   # the browser's own, on loopback only
PUBLIC_PORT=9222     # forwarded by socat, for the gateway
INTERVAL=${WATCHDOG_INTERVAL:-5}
TIMEOUT=${WATCHDOG_TIMEOUT:-5}
FAILURES=${WATCHDOG_FAILURES:-3}
PROFILE=/tmp/profile

log() { echo "render-browser: $*" >&2; }

# One probe: GET /json/version on the browser's own port, answered 200 within TIMEOUT.
probe() {
    timeout "$((TIMEOUT + 1))" bash -c '
        exec 3<>"/dev/tcp/127.0.0.1/'"$DEVTOOLS_PORT"'" || exit 1
        printf "GET /json/version HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n" >&3
        IFS= read -r -t '"$TIMEOUT"' line <&3 || exit 1
        [[ $line == "HTTP/1.1 200"* ]]
    ' 2>/dev/null
}

if [[ ${1:-} == probe ]]; then
    probe
    exit $?
fi

if [[ -z ${RENDER_PROXY:-} ]]; then
    log "RENDER_PROXY is not set (http://host:port of the render gateway's proxy)"
    exit 1
fi

# Everything the browser fetches goes through the gateway's proxy (each render's context sets
# its own credential on top); nothing goes direct, not even DNS (the proxy resolves names), and
# WebRTC may not send UDP outside the proxy. QUIC is off (it would bypass an HTTP proxy), as are
# DNS prefetching, background networking and component updates. /dev/shm is small in a
# container, so the browser uses /tmp instead. The popup blocker stays on (no flag turns it
# off).
#
# --no-sandbox: Chromium's sandbox needs user namespaces, which Docker's default seccomp profile
# refuses to an unprivileged container; the alternatives are a custom seccomp profile or
# SYS_ADMIN, neither of which a plain Compose or Coolify deploy should carry. The container is
# the sandbox instead: no root, no capabilities, no new privileges, a read-only root, a tmpfs
# /tmp, a process and memory limit, and a network with no way out except the gateway.
FLAGS=(
    --headless
    --no-sandbox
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

child=0
stop() {
    log "stopping"
    if (( child > 0 )); then
        kill -TERM -- "-$child" 2>/dev/null
        sleep 2
        kill -KILL -- "-$child" 2>/dev/null
    fi
    kill -TERM "$socat_pid" 2>/dev/null
    exit 0
}
trap stop TERM INT

socat "TCP4-LISTEN:$PUBLIC_PORT,fork,reuseaddr" "TCP4:127.0.0.1:$DEVTOOLS_PORT" &
socat_pid=$!

restarts=0
while true; do
    rm -rf "$PROFILE"
    # Its own process group, so a restart takes every renderer and helper process with it.
    # shellcheck disable=SC2086
    setsid /headless-shell/headless-shell "${FLAGS[@]}" ${RENDER_BROWSER_FLAGS:-} about:blank &
    child=$!
    log "browser started (pid $child, restarts so far $restarts)"
    # Up to 30 s to come up.
    for _ in $(seq 1 30); do
        probe && break
        kill -0 "$child" 2>/dev/null || break
        sleep 1
    done
    failed=0
    while kill -0 "$child" 2>/dev/null; do
        sleep "$INTERVAL" &
        wait $!
        if probe; then
            failed=0
        else
            failed=$((failed + 1))
            log "DevTools did not answer ($failed of $FAILURES)"
            if (( failed >= FAILURES )); then
                log "the browser stopped answering: restarting it"
                kill -KILL -- "-$child" 2>/dev/null
                break
            fi
        fi
    done
    wait "$child" 2>/dev/null
    kill -KILL -- "-$child" 2>/dev/null
    child=0
    restarts=$((restarts + 1))
    sleep 1
done
