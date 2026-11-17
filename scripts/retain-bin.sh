#!/usr/bin/env bash
# Retain an peregrine executable as a performance control.
#
# Usage: scripts/retain-bin.sh [REV] [--tree] [--tests] [--profile P] [--fast-arm control|candidate [--independent]] [--baseline | --target-cpu CPU] [--force]
#
#   REV        revision to build (default HEAD). Built in a detached worktree,
#              so the executable is reproducible from REV.
#   --tree     build the current working tree in place instead, including
#              uncommitted changes. The manifest row is marked dirty and names
#              the foreign files; the name carries a hash of the diff.
#   --tests    also retain the test executable of the peregrine package, so
#              the ignored source_scroll_harness can be run from the control.
#   --profile  cargo profile (default release).
#   --fast-arm ARM  use the no-clean bench-fast profile and a persistent private
#              worktree/target for control or candidate. Takes a committed REV.
#   --independent  with --fast-arm: build this arm fresh and name it by arm, so
#              an A/A calibration measures two independent builds. Without it
#              a fast arm is named by the input tree key (scripts/test-ledger)
#              and the fast profile key, and any retained executable with the
#              same name is reused whichever checkout, arm or commit built it.
#   --baseline build for baseline x86-64 instead of this host's CPU. Builds
#              use -C target-cpu=native by default, like the deployed
#              package, and native executables carry a -native suffix; the
#              plain names, like every executable retained before this
#              change, are baseline builds.
#   --target-cpu CPU  native, x86-64, x86-64-v3 or x86-64-v4; explicit level.
#   --force    replace an executable already retained under the same name.
#
# Executables go to ~/.cache/peregrine/bin/peregrine-<rev>[-dirty-<hash>][-CPU] (and
# peregrine-tests-<...>). Each retained file appends a row to
# ~/.cache/peregrine/bin/MANIFEST.tsv. Builds share ~/.cache/peregrine/target.
# Cargo runs under `choom -n 1000` with CARGO_BUILD_JOBS defaulting to 6,
# because several agents share this machine.
# Runs for one revision serialize on ~/.cache/peregrine/worktrees/retain-<sha>.lock;
# the second finds the executable already retained. The host build lock remains
# held across the shared-target build-and-copy transaction.
set -euo pipefail
guarded_cargo="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/guarded-cargo"

cache="${PERE_PERF_CACHE:-$HOME/.cache/peregrine}"
bin_dir="$cache/bin"
manifest="$bin_dir/MANIFEST.tsv"
export CARGO_TARGET_DIR="$cache/target"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}"

rev=HEAD
binary_name=pere
tree=0
tests=0
profile=release
force=0
target_cpu=native
target_set=0
fast_arm=""
independent=0
while (($#)); do
  case "$1" in
    --tree) tree=1 ;;
    --tests) tests=1 ;;
    --profile) profile="$2"; shift ;;
    --fast-arm)
      [[ $# -ge 2 ]] || { echo "--fast-arm requires control or candidate" >&2; exit 2; }
      fast_arm="$2"; shift
      case "$fast_arm" in
        control|candidate) ;;
        *) echo "--fast-arm requires control or candidate" >&2; exit 2 ;;
      esac
      ;;
    --force) force=1 ;;
    --independent) independent=1 ;;
    --baseline|--target-cpu)
      if ((target_set)); then
        echo "choose only one of --baseline or --target-cpu" >&2
        exit 2
      fi
      target_set=1
      if [[ "$1" == --baseline ]]; then
        target_cpu=x86-64
      else
        [[ $# -ge 2 ]] || { echo "--target-cpu requires a CPU level" >&2; exit 2; }
        target_cpu="$2"; shift
      fi
      case "$target_cpu" in
        native|x86-64|x86-64-v3|x86-64-v4) ;;
        *) echo "unsupported target CPU: $target_cpu" >&2; exit 2 ;;
      esac
      ;;
    -h|--help) sed -n '2,27p' "$0"; exit 0 ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) rev="$1" ;;
  esac
  shift
done

if ((independent)) && [[ -z "$fast_arm" ]]; then
  echo "--independent requires --fast-arm" >&2
  exit 2
fi
((independent)) && force=1
if [[ -n "$fast_arm" ]]; then
  if ((tree)) || [[ "$profile" != release ]]; then
    echo "--fast-arm selects bench-fast and requires a committed revision" >&2
    exit 2
  fi
  profile=bench-fast
fi

# A retained test executable must work after its build checkout is removed.
# Ordinary test builds use their live checkout instead of a stale Org snapshot.
if ((tests)); then
  export PERE_EMBED_TEST_CORPUS=1
fi

repo="$(git rev-parse --show-toplevel)"
sha="$(git -C "$repo" rev-parse --short=12 "$rev^{commit}")"
fast_config="$(dirname "$guarded_cargo")/../.cargo/bench-fast.toml"
if [[ -n "$fast_arm" ]]; then
  caller_rustc="$(rustc -V)"
  root_key="$(printf '%s' "$repo" | sha256sum | cut -c1-12)"
  # The profile key covers the compiler, the fast profile and the target CPU.
  # The checkout root keys only the private worktree and target directories:
  # each arm keeps its own target, never one shared by two checkouts.
  fast_key="$( { rustc -Vv; cat "$fast_config"; printf '%s\n' "$target_cpu"; } | sha256sum | cut -c1-12)"
  export CARGO_TARGET_DIR="$cache/fast-target/$root_key/$fast_arm"
fi
recipe="scripts/retain-bin.sh"
((tree)) && recipe+=" --tree"
((tests)) && recipe+=" --tests"
[[ "$profile" != release ]] && recipe+=" --profile $profile"
[[ -n "$fast_arm" ]] && recipe="${recipe% --profile bench-fast} --fast-arm $fast_arm"
((independent)) && recipe+=" --independent"
if [[ "$target_cpu" == x86-64 ]]; then
  recipe+=" --baseline"
elif ((target_set)); then
  recipe+=" --target-cpu $target_cpu"
fi
((tree)) || recipe+=" $sha"

if ((tree)); then
  if [[ "$rev" != HEAD ]]; then
    echo "--tree builds the working tree; do not also name a revision" >&2
    exit 2
  fi
  # -z keeps names with spaces intact; a rename or copy entry is followed by
  # its source path, which is skipped. Tabs and newlines in names would break
  # the TSV row, so they are shown as '?'.
  files=()
  while IFS= read -r -d '' entry; do
    files+=("${entry:3}")
    [[ "${entry:0:1}" == [RC] ]] && IFS= read -r -d '' _
  done < <(git -C "$repo" status --porcelain=v1 -z --untracked-files=all)
  foreign="$(IFS=,; printf '%s' "${files[*]}" | tr '\t\n' '??')"
  if [[ -n "$foreign" ]]; then
    diff_hash="$( { git -C "$repo" diff HEAD --binary
                    # A symlink (such as a lane's card link to a directory)
                    # is hashed by its target path, not followed.
                    git -C "$repo" ls-files --others --exclude-standard -z |
                      while IFS= read -r -d '' path; do
                        if [[ -L "$repo/$path" ]]; then
                          printf 'link %s -> %s\n' "$path" "$(readlink "$repo/$path")"
                        else
                          (cd "$repo" && sha256sum -- "$path")
                        fi
                      done; } | sha256sum | cut -c1-8)"
    suffix="$sha-dirty-$diff_hash"
    dirty="dirty:$foreign"
  else
    suffix="$sha"
    dirty="clean"
  fi
  build_dir="$repo"
else
  suffix="$sha"
  dirty="clean"
  build_dir="$cache/worktrees/retain-$sha"
  [[ -n "$fast_arm" ]] && build_dir="$cache/worktrees/fast-$root_key-$fast_arm"
fi

mkdir -p "$bin_dir" "$cache/worktrees" "$CARGO_TARGET_DIR"
if ((tree == 0)); then
  # Serialize runs for one revision: they share the retain-<sha> worktree,
  # and one run must not remove it while another is building there.
  exec 8>"$build_dir.lock"
  flock 8
fi

# Hold the host-wide Cargo lock for the complete shared-target transaction.
# guarded-cargo reuses this inherited descriptor while still applying its
# memory, job-count and OOM-priority checks to each Cargo command.
build_lock="${PERE_BUILD_LOCK:-$HOME/.cache/peregrine/build.lock}"
mkdir -p "$(dirname "$build_lock")"
exec 7>"$build_lock"
wait_s="${PERE_LOCK_WAIT_S:-3600}"
if ! flock -n 7; then
  echo "retain-bin: waiting for the build lock ($build_lock)" >&2
  flock -w "$wait_s" 7 || {
    echo "retain-bin: build lock wait timed out" >&2
    exit 75
  }
fi
export PERE_BUILD_LOCK_FD=7

if [[ -n "$fast_arm" ]]; then
  if [[ -d "$build_dir" ]]; then
    if [[ -n "$(git -C "$build_dir" status --porcelain --untracked-files=all)" ]]; then
      echo "fast benchmark worktree has changes: $build_dir" >&2
      exit 1
    fi
    git -C "$build_dir" switch --quiet --detach "$sha"
  else
    git -C "$repo" worktree add --quiet --detach "$build_dir" "$sha"
  fi
  # Name the arm by its input tree, computed with the ledger's own key function
  # in the arm's clean worktree, so identical inputs reuse one retained build.
  tree_key="$(python3 - "$(dirname "$guarded_cargo")/test-ledger" "$build_dir" <<'PY'
import importlib.machinery, importlib.util, sys
loader = importlib.machinery.SourceFileLoader("test_ledger", sys.argv[1])
spec = importlib.util.spec_from_loader("test_ledger", loader)
module = importlib.util.module_from_spec(spec)
loader.exec_module(module)
from pathlib import Path
print(module.compute_keys(Path(sys.argv[2]))[0][:12])
PY
)"
  [[ -n "$tree_key" ]] || { echo "could not compute the input tree key" >&2; exit 1; }
  suffix="tree$tree_key"
fi

# Non-release profiles get their own names, so a debug build is never reused
# as a release control.
[[ "$profile" != release ]] && suffix="$suffix-$profile"
if [[ -z "$fast_arm" ]]; then
  # The release and profiling profiles come from the built revision's
  # Cargo.toml, so the name carries a key of its profile sections: an
  # executable built under other codegen or LTO settings is never reused or
  # paired with this one.
  if ((tree)); then
    profile_text="$(cat "$repo/Cargo.toml")"
  else
    profile_text="$(git -C "$repo" show "$sha:Cargo.toml")"
  fi
  profile_key="$(printf '%s\n' "$profile_text" |
    awk '/^\[/ { on = ($0 ~ /^\[profile\./) } on && !/^#/ && NF' |
    sha256sum | cut -c1-8)"
  suffix="$suffix-p$profile_key"
fi
if [[ -n "$fast_arm" ]]; then
  suffix="$suffix-$fast_key"
  ((independent)) && suffix="$suffix-$fast_arm"
fi
# Target levels of one revision are different executables.
[[ "$target_cpu" == x86-64 ]] || suffix="$suffix-$target_cpu"
name="peregrine-$suffix"
tests_name="peregrine-tests-$suffix"
need_binary=1
need_tests="$tests"
[[ -e "$bin_dir/$name" && $force == 0 ]] && need_binary=0
[[ -e "$bin_dir/$tests_name" && $force == 0 ]] && need_tests=0
if ((need_binary == 0 && need_tests == 0)); then
  echo "already retained: $bin_dir/$name"
  ((tests)) && echo "already retained: $bin_dir/$tests_name"
  exit 0
fi

cleanup() {
  if ((tree == 0)) && [[ -d "$build_dir" ]]; then
    git -C "$repo" worktree remove --force "$build_dir"
  fi
}
if [[ -z "$fast_arm" ]] && ((tree == 0)); then
  [[ -d "$build_dir" ]] && git -C "$repo" worktree remove --force "$build_dir"
  git -C "$repo" worktree add --quiet --detach "$build_dir" "$sha"
  trap cleanup EXIT
fi

# Match the deployed package (flake.nix): build for this host's CPU unless
# --baseline asks for the portable target; explicit levels are comparison arms.
if [[ "$target_cpu" == x86-64 ]]; then
  unset RUSTFLAGS
else
  export RUSTFLAGS="-C target-cpu=$target_cpu"
fi

# guarded-cargo takes the host-wide build lock and applies choom and the job cap.
nice_cmd=("$guarded_cargo")

cd "$build_dir"
rustc_version="$(rustc -V)"
if [[ -n "$fast_arm" && "$rustc_version" != "$caller_rustc" ]]; then
  echo "fast comparison requires the same pinned compiler: $caller_rustc; control has $rustc_version" >&2
  exit 1
fi
# The shared target directory can treat a different tree's sources as fresh,
# which silently retains a stale binary. Discover this revision's workspace
# packages first; older revisions lack some crates. Dependencies stay cached,
# so clean every workspace member of this tree, whatever crates it has.
metadata_json="$("${nice_cmd[@]}" metadata --no-deps --format-version 1 --locked)"
package_names="$(python3 -c 'import json, sys
for package in sorted(item["name"] for item in json.load(sys.stdin)["packages"]):
    print(package)' <<<"$metadata_json")"
# The application's unit tests live in its library target since the thin
# binary split; older revisions keep them in the `pere` binary target.
test_target="$(python3 -c 'import json, sys
packages = json.load(sys.stdin)["packages"]
kinds = [kind for package in packages if package["name"] == "peregrine"
         for target in package.get("targets", []) for kind in target.get("kind", [])]
print("lib" if "lib" in kinds else "bin")' <<<"$metadata_json")"
if [[ "$test_target" == lib ]]; then
  test_args=(-p peregrine --lib)
  test_name=peregrine
else
  test_args=(-p peregrine --bin "$binary_name")
  test_name="$binary_name"
fi
if ! grep -Fxq peregrine <<<"$package_names"; then
  echo "workspace package peregrine not found in $build_dir" >&2
  exit 1
fi
clean_args=(clean --profile "$profile")
while IFS= read -r package; do
  clean_args+=(-p "$package")
done <<<"$package_names"
if [[ -z "$fast_arm" ]]; then
  "${nice_cmd[@]}" "${clean_args[@]}"
fi
profile_args=(--locked --profile "$profile")
[[ -n "$fast_arm" ]] && profile_args+=(--config "$fast_config")
if ((need_binary)); then
  "${nice_cmd[@]}" build "${profile_args[@]}" --bin "$binary_name"
fi
profile_dir="$profile"
[[ "$profile" == dev ]] && profile_dir=debug
built="$CARGO_TARGET_DIR/$profile_dir/$binary_name"

tests_built=""
if ((need_tests)); then
  tests_built="$("${nice_cmd[@]}" test "${profile_args[@]}" "${test_args[@]}" \
    --no-run --message-format=json |
    python3 -c 'import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable") \
            and message["target"]["name"] == sys.argv[1] and message["profile"]["test"]:
        print(message["executable"])' "$test_name")"
  [[ -x "$tests_built" ]] || { echo "test executable not found" >&2; exit 1; }
fi

retain() {
  local source="$1" target="$bin_dir/$2"
  cp -f "$source" "$target.tmp"
  mv -f "$target.tmp" "$target"
  local digest
  digest="$(sha256sum "$target" | cut -d' ' -f1)"
  {
    flock 9
    [[ -s "$manifest" ]] ||
      printf 'retained\tname\trev\tdirty\trustc\tprofile\tsha256\trecipe\n' >&9
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$(date -Iseconds)" "$2" "$sha" "$dirty" \
      "$rustc_version" "$profile" "$digest" "$recipe" >&9
  } 9>>"$manifest"
  echo "retained: $target"
  echo "  rev=$sha $dirty profile=$profile sha256=$digest"
  echo "  $rustc_version"
}

if ((need_binary)); then
  retain "$built" "$name"
else
  echo "already retained: $bin_dir/$name"
fi
[[ -n "$tests_built" ]] && retain "$tests_built" "$tests_name"
exit 0
