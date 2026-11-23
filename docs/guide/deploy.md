# Building, deploying, and benchmarking

Maintainer reference for host build locks, Nix crane deploys, temporary preview
installs, test checks, and performance benchmarks.

## Build and deploy

From a checkout, `make build` (debug), `make release`, `make test` (format
check, workspace tests and clippy with warnings denied) and `make deploy` run
the same steps under the host build lock. `make deploy` runs
`nix profile upgrade --cores 6 --max-jobs 1 peregrine` under that lock (override
with `DEPLOY_CORES` and `DEPLOY_MAX_JOBS`); it builds the committed `main`
branch of the flake, so uncommitted work is not deployed. It refuses unless the
installed `peregrine` entry's original URL is this repository with `ref=main`.
Third-party crates build in a separate `peregrine-deps` derivation and the binary
in `peregrine-bin`, which carries no commit ID; later deploys reuse each until its
inputs change, so a commit that touches only the shell files, the README or notes
installs without compiling. `make deploy` keeps GC roots on them at
`~/.cache/peregrine/deploy-deps` and `~/.cache/peregrine/deploy-bin`. The Nix package builds for the host's CPU (`-C target-cpu=native`), so a
deployed binary may not run on an older machine.

For a temporary preview, `make fast-deploy REV=<commit-or-branch>` reuses a
clean native release from `scripts/retain-bin.sh`, building it when absent.
The default revision is `main`. It refuses a dirty checkout or invalid revision
and installs only `peregrine-preview` at priority 3; `pere --version` identifies
the preview revision. This shadows `pere` and `p` without upgrading the
`peregrine` flake entry. `make undeploy-preview` removes the preview and restores
the main entry's commands. The preview uses runtime tools from your `PATH`.
The preview helper targets Nix/Linux and requires Python 3.11+, `readelf`, and `ldd`.


## Develop

```sh
cargo fmt --check
scripts/guarded-cargo test  # workspace crates; one build at a time, under choom
scripts/guarded-cargo clippy --all-targets -- -D warnings
scripts/guarded-cargo build --profile profiling  # release code with line tables
nix flake check --no-build --all-systems  # evaluates every exposed system
nix build .#peregrine --no-link
```

`python3 bench.py --control PATH/TO/RETAINED/BINARY --perf --cache` generates
an Org fixture under `target/bench`, checks output parity, and alternates
control and candidate measurements after a discarded warm-up round
(`--warmup`). CPU and cache counters require a working Linux `perf`; omit
those flags elsewhere. A counter perf cannot read is reported as `null`, and
hybrid CPUs' per-core-type counts are summed. The scripts run from any
directory. The benchmark reads no personal Org
files. `bench_tui.py`, `bench_scroll.py` and `bench_bursts.py` drive the TUI in
a pseudo terminal; `python3 -m unittest bench_test` checks that they still
detect its frames and parse `perf stat` output. peregrine requires Rust 1.100
or newer (`rust-version` in `Cargo.toml`).

The [standing performance rules](../../performance.org) define the interaction budget,
worker and cache requirements, and the control/candidate comparison recipe.

The [performance review](../performance-review-2026-09-26.md) records the
retained-control comparison and the remaining memory tradeoff.
