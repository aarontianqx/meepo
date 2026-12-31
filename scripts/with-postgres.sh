#!/usr/bin/env bash
# Keep the test cluster private and disposable. CI and local developers may supply their own.
set -euo pipefail
if [[ -n ${MEEPO_TEST_DATABASE_URL:-} ]]; then
    exec "$@"
fi
export POSTGRES_PASSWORD
POSTGRES_PASSWORD=$(openssl rand -hex 24)
container=$(docker run --rm -d -p 127.0.0.1::5432 -e POSTGRES_PASSWORD \
    -e POSTGRES_DB=meepo_test postgres:17-alpine -c max_connections=240)
trap 'docker rm -f "$container" >/dev/null' EXIT
port=$(docker port "$container" 5432/tcp)
export MEEPO_TEST_DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@${port}/meepo_test"
unset POSTGRES_PASSWORD
for _ in {1..60}; do
    if docker exec "$container" pg_isready -q -h 127.0.0.1 -U postgres -d meepo_test; then
        "$@"
        exit
    fi
    sleep 1
done
echo 'Test database did not start within 60 seconds' >&2
exit 1
