#!/usr/bin/env sh

set -eu

if ! command -v bun >/dev/null 2>&1; then
        printf '%s\n' 'Bun is required: https://bun.sh/' >&2
        exit 1
fi

if ! command -v cargo-machete >/dev/null 2>&1; then
        printf '%s\n' 'cargo-machete is required: cargo install cargo-machete' >&2
        exit 1
fi

if ! command -v cargo-nextest >/dev/null 2>&1; then
        printf '%s\n' 'cargo-nextest is required: cargo install cargo-nextest' >&2
        exit 1
fi

repo_dir=$(
        unset CDPATH
        cd -- "$(dirname -- "$0")/.."
        pwd
)

cd "$repo_dir"

if [ -n "${KEEPPEEK_PYTHON:-}" ]; then
        python_cmd=$KEEPPEEK_PYTHON
elif command -v python3.12 >/dev/null 2>&1; then
        python_cmd=python3.12
elif command -v python3 >/dev/null 2>&1; then
        python_cmd=python3
else
        printf '%s\n' 'Python 3.12 is required.' >&2
        exit 1
fi

if ! "$python_cmd" -c 'import black' >/dev/null 2>&1; then
        printf '%s\n' 'Black is required: python -m pip install -r examples/object_detection_service/requirements.txt' >&2
        exit 1
fi

echo "Running Godzilla async/tokio gate..."
"$python_cmd" scripts/godzilla.py

echo "Building and Testing Rust..."
if [ "$(uname -s)" = "Darwin" ] && [ -z "${CARGO_PROFILE_DEV_OPT_LEVEL:-}" ]; then
        export CARGO_PROFILE_DEV_OPT_LEVEL=1
fi
cargo build --locked --all
if [ "$(uname -s)" = "Darwin" ]; then
        cargo nextest run --locked --all --features macos-test-aws-crypto
else
        cargo nextest run --locked --all
fi

echo "Running Rust Clippy..."
cargo clippy --locked --all --all-targets -- -D warnings

echo "Checking for unused Rust dependencies..."
cargo machete

echo "Formatting checks..."
cargo fmt --all -- --check
bunx @taplo/cli fmt --check
"$python_cmd" -m black --check --config examples/object_detection_service/pyproject.toml .

cd "$repo_dir/ui"
echo "Running UI Quality checks..."
bun run quality:check
bun run test:e2e
bun run perf:playback:run
