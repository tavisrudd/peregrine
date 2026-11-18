#!/usr/bin/env bash
# Deploys committed main: upgrades the peregrine profile entry under the shared
# host build lock, with OOM priority and a Nix resource cap. Refuses unless the
# installed entry's original URL is this repository with ref=main (an
# unqualified git+file URL would build dirty tracked files).
#
# Environment (set through the Makefile variables of the same names):
#   BUILD_LOCK       lock file shared with scripts/guarded-cargo
#   DEPLOY_CORES     nix --cores            (default 6)
#   DEPLOY_MAX_JOBS  nix --max-jobs         (default 1)
#   DEPLOY_URL       expected original URL  (default: git+file://<main checkout>?ref=main)
set -euo pipefail

lock=${BUILD_LOCK:-${PERE_BUILD_LOCK:-$HOME/.cache/peregrine/build.lock}}
cores=${DEPLOY_CORES:-6}
max_jobs=${DEPLOY_MAX_JOBS:-1}
expected=${DEPLOY_URL:-}
if [ -z "$expected" ]; then
    common=$(git -C "$(dirname "$0")" rev-parse --path-format=absolute --git-common-dir)
    expected="git+file://$(dirname "$common")?ref=main"
fi

mkdir -p "$(dirname "$lock")"
exec flock -w 3600 "$lock" bash -c '
set -euo pipefail
expected=$1 cores=$2 max_jobs=$3
actual=$(nix profile list --json | python3 -c "
import json, sys
e = json.load(sys.stdin)[\"elements\"].get(\"peregrine\", {})
print(e.get(\"originalUrl\", \"\"))")
if [ "$actual" != "$expected" ]; then
    echo "deploy: refusing; the peregrine profile entry comes from \"$actual\", expected \"$expected\" (committed main only)" >&2
    exit 1
fi
choom -n 1000 -- nix profile upgrade --cores "$cores" --max-jobs "$max_jobs" peregrine
# Root the compiled dependencies and the compiled binary (both built by the
# upgrade above) so a garbage collection does not force the next deploy to
# recompile: a commit that leaves the Rust sources alone reuses the binary.
for part in deps bin; do
    choom -n 1000 -- nix build --cores "$cores" --max-jobs "$max_jobs" \
        --out-link "$HOME/.cache/peregrine/deploy-$part" "$expected#peregrine-$part"
done
' deploy "$expected" "$cores" "$max_jobs"
