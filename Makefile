# Entry points for the common chores. Cargo always runs through
# scripts/guarded-cargo (host-wide build lock, choom, job cap); see AGENTS.md
# "Builds and memory".

BUILD_LOCK ?= $(or $(PERE_BUILD_LOCK),$(HOME)/.cache/peregrine/build.lock)

.PHONY: build release test check fmt deny unit focused clippy deploy browser-check

build:
	scripts/guarded-cargo build -p pere-bin

release:
	scripts/guarded-cargo build -p pere-bin --release

# The full gate before ready; individual commits use focused test coverage.
test: fmt deny unit clippy

check: test

fmt:
	cargo fmt --check

# Supply-chain checks from deny.toml (advisories, sources, build-script
# allowlist). Reads metadata only, so no build lock.
deny:
	cargo deny check advisories bans sources

# Skips when this exact tree already passed; see scripts/test-ledger.
unit:
	scripts/test-ledger

# Iteration aid for the application's unit tests, with an explicit filter.
focused:
	$(if $(strip $(TEST)),,$(error Usage: make focused TEST=module-or-test))
	scripts/guarded-cargo test -p peregrine --lib "$(TEST)"

clippy:
	scripts/guarded-cargo clippy --workspace --all-targets -- -D warnings

# The WebAssembly extension host with Wasmtime and Cranelift, which the
# default gate above never compiles (docs/context/extensions.org). A large
# build: it runs through guarded-cargo like every other.
.PHONY: test-ext
test-ext: fmt
	scripts/guarded-cargo clippy -p pere-ext --all-targets --features cranelift -- -D warnings
	scripts/guarded-cargo clippy -p peregrine --all-targets --features ext -- -D warnings
	scripts/guarded-cargo test -p pere-ext --features cranelift
	scripts/guarded-cargo test -p peregrine --lib --features ext ext::

# Type-checks the WASIX browser build against browser-demo/viewer.lock. Code
# behind the browser cfg and lockfile drift break it without failing the
# native gate. Downloads the pinned cross toolchain on first use.
browser-check:
	python3 browser-demo/build.py --mode check

# Upgrades the installed profile entry, which the flake builds from the
# committed main branch (git+file://<this repository>?ref=main). Uncommitted
# work and other branches are not deployed: scripts/deploy.sh refuses unless
# the entry's original URL is exactly that. It takes the same lock as
# guarded-cargo, so it never overlaps a cargo build, and passes
# --cores/--max-jobs to Nix. Override with DEPLOY_CORES, DEPLOY_MAX_JOBS,
# DEPLOY_URL.
DEPLOY_CORES ?= 6
DEPLOY_MAX_JOBS ?= 1
deploy:
	BUILD_LOCK=$(BUILD_LOCK) DEPLOY_CORES=$(DEPLOY_CORES) DEPLOY_MAX_JOBS=$(DEPLOY_MAX_JOBS) DEPLOY_URL=$(DEPLOY_URL) scripts/deploy.sh

.PHONY: fast-deploy undeploy-preview
fast-deploy undeploy-preview: export BUILD_LOCK := $(BUILD_LOCK)
fast-deploy: export REV ?= main
fast-deploy:
	scripts/fast-deploy.sh

undeploy-preview:
	scripts/fast-deploy.sh --remove
