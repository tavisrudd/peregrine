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
# committed main branch (git+file:///home/tavis/src/org-view, ref main).
# Uncommitted work and other branches are not deployed. The build takes the
# same lock as guarded-cargo, so it never overlaps a cargo build.
deploy:
	mkdir -p $(dir $(BUILD_LOCK))
	flock -w 3600 $(BUILD_LOCK) choom -n 1000 -- nix profile upgrade org-view
