@echo off
setlocal

cd /d "%~dp0.." || exit /b 1

where bun >nul 2>&1
if errorlevel 1 (
        echo Bun is required: https://bun.sh/ 1>&2
        exit /b 1
)

where cargo-machete >nul 2>&1
if errorlevel 1 (
        echo cargo-machete is required: cargo install cargo-machete 1>&2
        exit /b 1
)

where cargo-nextest >nul 2>&1
if errorlevel 1 (
        echo cargo-nextest is required: cargo install cargo-nextest 1>&2
        exit /b 1
)

if defined KEEPPEEK_PYTHON (
        set "PYTHON_CMD=%KEEPPEEK_PYTHON%"
) else (
        where python >nul 2>&1
        if errorlevel 1 (
                echo Python 3.12 is required. 1>&2
                exit /b 1
        )
        set "PYTHON_CMD=python"
)

"%PYTHON_CMD%" -c "import black, ruff, mypy" >nul 2>&1
if errorlevel 1 (
        echo Black, ruff, and mypy are required: python -m pip install -r examples\object_detection_service\requirements.txt 1>&2
        exit /b 1
)

echo Running Godzilla async/tokio gate...
"%PYTHON_CMD%" scripts\godzilla.py || exit /b 1

echo Building and Testing Rust...
cargo build --all || exit /b 1
cargo nextest run --all || exit /b 1

echo Running Rust Clippy...
cargo clippy --all --all-targets -- -D warnings || exit /b 1

echo Checking for unused Rust dependencies...
cargo machete || exit /b 1

echo Formatting and Python lint/type checks...
cargo fmt --all -- --check || exit /b 1
call bunx @taplo/cli fmt --check || exit /b 1
if not exist examples\object_detection_service\generated\webrtc_pb2.py (
        pushd examples\object_detection_service && "%PYTHON_CMD%" generate_protos.py && popd || exit /b 1
)
"%PYTHON_CMD%" -m black --check --config pyproject.toml . || exit /b 1
"%PYTHON_CMD%" -m ruff check --config pyproject.toml . || exit /b 1
"%PYTHON_CMD%" -m ruff format --check --config pyproject.toml . || exit /b 1
"%PYTHON_CMD%" -m mypy --config-file pyproject.toml . || exit /b 1

cd /d "%~dp0..\ui" || exit /b 1

echo Running UI Quality checks...
call bun run quality:check || exit /b 1
call bun run test:e2e || exit /b 1
call bun run perf:playback:run || exit /b 1
