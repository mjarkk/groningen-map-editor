#!/usr/bin/env bash
# Gets the latest commit, builds the server and starts it again; also starts it the first time.
# Until the build is done the running server is left alone.
set -euo pipefail

# In a function, because the pull may change this file while it runs.
main() {
    cd "$(dirname "$(readlink -f "$0")")"
    if [ ! -f .env ]; then
        echo "server/.env is missing: copy .env.example to .env and fill it in" >&2
        exit 1
    fi

    git pull --ff-only
    docker compose build --pull
    if ! docker compose up --detach --wait; then
        docker compose logs --tail 40 server
        echo "the server did not start; the lines above say why" >&2
        exit 1
    fi
    # What this build replaced.
    docker image prune --force --filter label=app=groningen-map
    echo "running: $(git log -1 --format='%h %s')"
    exit
}

main
