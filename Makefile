# Entry points for the common chores. Cargo always runs through
# scripts/guarded-cargo (host-wide build lock, choom, job cap); see AGENTS.md
# "Builds and memory".

BUILD_LOCK ?= $(or $(OV_BUILD_LOCK),$(HOME)/.cache/org-view/build.lock)

.PHONY: build release test check fmt unit clippy deploy

build:
	scripts/guarded-cargo build

release:
	scripts/guarded-cargo build --release

# The three checks every commit must pass.
test: fmt unit clippy

check: test

fmt:
	cargo fmt --check

unit:
	scripts/guarded-cargo test --workspace

clippy:
	scripts/guarded-cargo clippy --workspace --all-targets -- -D warnings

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
