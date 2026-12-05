#!/bin/sh
# Fails when deploy/compose.cloud-render.yml no longer resolves to the same stack as
# compose.cloud.yml layered with compose.render.yml. Needs Docker Compose; changes nothing.
#
#   sh deploy/check-compose-merge.sh
set -eu
cd "$(dirname "$0")"
export BASE_URL=https://example.com SECRET_KEY=check SMTP_URL=smtp://example.com
export DATABASE_URL=postgres://codoseo:check@example.com:5432/codoseo
export CODOSEO_RENDER_TOKEN=0000000000000000000000000000000000000000000000000000000000000000
export CODOSEO_RENDER_DENY=203.0.113.10
one="$(docker compose -f compose.cloud-render.yml config)"
two="$(docker compose -f compose.cloud.yml -f compose.render.yml config)"
if [ "$one" = "$two" ]; then
    echo "compose.cloud-render.yml matches compose.cloud.yml + compose.render.yml"
else
    echo "compose.cloud-render.yml has drifted from compose.cloud.yml + compose.render.yml" >&2
    exit 1
fi
