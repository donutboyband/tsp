#!/usr/bin/env bash
# Sets up a fresh clone of TSP: checks the toolchain, builds the `tsp` CLI, installs the
# authoring package's dev dependencies, and checks the example model.
#
#   scripts/setup.sh              # build and smoke-test
#   scripts/setup.sh --install    # also `cargo install` tsp onto your PATH
#   scripts/setup.sh --no-node    # skip the npm step (only needed for editor typechecking)
#
# JOBS (default 4) caps parallel compile jobs; the release build uses fat LTO and is
# memory-hungry, so keep it modest on small machines.
set -euo pipefail

cd "$(dirname "$0")/.."
JOBS="${JOBS:-4}"
INSTALL=0
NODE=1
for arg in "$@"; do
  case "$arg" in
    --install) INSTALL=1 ;;
    --no-node) NODE=0 ;;
    -h | --help)
      sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "unknown option: $arg (try --help)" >&2
      exit 2
      ;;
  esac
done

say() { printf '\n==> %s\n' "$*"; }
fail() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

say "Checking the toolchain"
command -v cargo >/dev/null || fail "cargo not found. Install Rust (https://rustup.rs), 1.87 or newer."
rust_version="$(rustc --version | awk '{print $2}')"
IFS=. read -r major minor _ <<<"$rust_version"
if ((major < 1 || (major == 1 && minor < 87))); then
  fail "Rust $rust_version is too old; TSP needs 1.87 or newer (rustup update)."
fi
echo "rustc $rust_version"
if ((NODE)); then
  if command -v npm >/dev/null; then
    echo "node $(node --version), npm $(npm --version)"
  else
    echo "npm not found: skipping the authoring package (pass --no-node to silence this)."
    NODE=0
  fi
fi

say "Building tsp (release, -j $JOBS)"
cargo build --release --locked -j "$JOBS"

if ((NODE)); then
  say "Installing the authoring package's dev dependencies (packages/tsp)"
  npm ci --prefix packages/tsp --no-audit --no-fund
  say "Typechecking the library, examples and test models"
  npm run --silent --prefix packages/tsp typecheck
fi

say "Smoke test: checking examples/kyc/kyc.ts"
./target/release/tsp check examples/kyc/kyc.ts --schedules 1000

if ((INSTALL)); then
  say "Installing tsp onto your PATH (cargo install)"
  cargo install --path crates/tsp-compiler --locked -j "$JOBS"
fi

cat <<'EOF'

TSP is ready.
  ./target/release/tsp check examples/kyc/kyc.ts     check a model
  ./target/release/tsp --help                        CLI usage (docs/CLI.md has the reference)
  scripts/check.sh                                   format, lint and test before committing
Start with AGENTS.md (orientation) and docs/MODELING.md (writing models).
EOF
