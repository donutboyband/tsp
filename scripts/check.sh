#!/usr/bin/env bash
# The checks to run before committing (there is no CI), in order, stopping at the first
# failure: format, clippy with warnings as errors, the test suite, the TS typecheck and the
# lowering corpus.
#
#   scripts/check.sh            # everything
#   scripts/check.sh --fast     # skip the TS typecheck and the lowering corpus
#   scripts/check.sh --fix      # apply `cargo fmt` instead of checking it
#
# JOBS (default 4) caps parallel compile and test jobs. The suite runs model checks on
# several threads, so don't run two of these at once on a small machine.
set -euo pipefail

cd "$(dirname "$0")/.."
JOBS="${JOBS:-4}"
FAST=0
FIX=0
for arg in "$@"; do
  case "$arg" in
    --fast) FAST=1 ;;
    --fix) FIX=1 ;;
    -h | --help)
      sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "unknown option: $arg (try --help)" >&2
      exit 2
      ;;
  esac
done

step() { printf '\n==> %s\n' "$*"; }

if ((FIX)); then
  step "cargo fmt"
  cargo fmt --all
else
  step "cargo fmt --check"
  cargo fmt --all --check
fi

step "cargo clippy (warnings are errors)"
cargo clippy --all-targets --locked -j "$JOBS" -- -D warnings

step "cargo test"
cargo test --locked -j "$JOBS"

if ((!FAST)); then
  if [ -d packages/tsp/node_modules ]; then
    step "TS typecheck (library, examples, test models)"
    npm run --silent --prefix packages/tsp typecheck
  else
    echo "skipping the TS typecheck: run scripts/setup.sh (or npm ci --prefix packages/tsp) first"
  fi
  step "Lowering corpus: arbitrary TS must not crash the compiler"
  summary="$(find . -path ./target -prune -o -name '*.ts' -print |
    cargo run --release --locked -q -j "$JOBS" --example corpus | tail -1)"
  echo "$summary"
  case "$summary" in
    *", 0 panics, 0 unlocated"*) ;;
    *)
      echo "the lowering corpus found panics or unlocated diagnostics" >&2
      exit 1
      ;;
  esac
fi

printf '\nAll checks passed.\n'
