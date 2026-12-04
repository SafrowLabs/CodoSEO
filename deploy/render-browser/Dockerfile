# The rendered sample's browser: chromedp/headless-shell (Chromium's headless shell, Debian
# trixie), pinned by digest, under a small supervisor that restarts the browser when its DevTools
# endpoint stops answering, or when the worker asks for a fresh one (see watchdog.sh). Built and
# run by deploy/compose.render.yml, with the seccomp profile chrome-sandbox.json so Chromium's own
# sandbox works.
#
# Pinned: chromedp/headless-shell:latest as of 2026-12-03, Chromium 159.0.8154.34 (the
# multi-platform index digest, amd64 and arm64). Update it on every Chromium stable release, at
# least every two weeks: resolve the new digest with
# `docker buildx imagetools inspect chromedp/headless-shell:latest`, replace it here and in
# RENDER_BROWSER_PINNED below, rebuild, and run the real-browser tests (docs/rendering.md).
FROM chromedp/headless-shell@sha256:5bb2432d550896f4cb4266c367c48d82e6e2ed61f71ced68687bb175d62ce312

# The day the digest above was taken: the watchdog warns once the browser is older than 21 days.
ENV RENDER_BROWSER_PINNED=2026-12-03

COPY --chmod=0755 watchdog.sh /watchdog.sh
COPY --chmod=0755 render-isolation-check /usr/local/bin/render-isolation-check
RUN date -u +%Y-%m-%d > /etc/render-browser-built

# Starts as root with only CAP_SETUID, CAP_SETGID and CAP_KILL (compose.render.yml): the
# entrypoint drops at once to the supervisor's user (10001) and runs the browser as another
# (10002) with no capabilities at all. Neither has an account; their homes are on the tmpfs.
USER 0:0
ENV HOME=/tmp

# DevTools and the recycle control port, for the gateway only (the browser listens on loopback;
# socat forwards these to the gateway's address alone).
EXPOSE 9222 9224

ENTRYPOINT ["/watchdog.sh"]

HEALTHCHECK --interval=10s --timeout=8s --start-period=20s --retries=3 \
    CMD ["/watchdog.sh", "probe"]
