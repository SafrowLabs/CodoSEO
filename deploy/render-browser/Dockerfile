# The rendered sample's browser: chromedp/headless-shell (Chromium's headless shell, Debian
# trixie), pinned by digest, under a small supervisor that restarts the browser when its DevTools
# endpoint stops answering (see watchdog.sh). Built and run by deploy/compose.render.yml.
#
# Pinned: chromedp/headless-shell:latest as of 2026-12-03, Chromium 159.0.8154.34 (the
# multi-platform index digest, amd64 and arm64). To update, resolve the new digest with
# `docker buildx imagetools inspect chromedp/headless-shell:latest`, replace it here, rebuild,
# and run the real-browser tests (docs/rendering.md).
FROM chromedp/headless-shell@sha256:5bb2432d550896f4cb4266c367c48d82e6e2ed61f71ced68687bb175d62ce312

COPY --chmod=0755 watchdog.sh /watchdog.sh

# No account of its own: the browser runs as nobody, with HOME on the tmpfs at /tmp.
USER 65534:65534
ENV HOME=/tmp

# DevTools for the gateway only (the browser listens on loopback; socat forwards this port).
EXPOSE 9222

ENTRYPOINT ["/watchdog.sh"]

HEALTHCHECK --interval=10s --timeout=8s --start-period=20s --retries=3 \
    CMD ["/watchdog.sh", "probe"]
