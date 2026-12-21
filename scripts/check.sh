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

if ! "$python_cmd" -c 'import black, ruff, mypy' >/dev/null 2>&1; then
        printf '%s\n' 'Black, ruff, and mypy are required: python -m pip install -r examples/object_detection_service/requirements.txt' >&2
        exit 1
fi

echo "Running Godzilla async/tokio gate..."
"$python_cmd" scripts/godzilla.py

echo "Building and Testing Rust..."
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

echo "Formatting and Python lint/type checks..."
cargo fmt --all -- --check
bunx @taplo/cli fmt --check
if [ ! -f examples/object_detection_service/generated/webrtc_pb2.py ]; then
        (cd examples/object_detection_service && "$python_cmd" generate_protos.py)
fi
"$python_cmd" -m black --check --config pyproject.toml .
"$python_cmd" -m ruff check --config pyproject.toml .
"$python_cmd" -m ruff format --check --config pyproject.toml .
"$python_cmd" -m mypy --config-file pyproject.toml .

cd "$repo_dir/ui"
echo "Running UI Quality checks..."
bun run quality:check
bun run test:e2e
bun run perf:playback:run
