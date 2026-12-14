#!/usr/bin/env sh

set -eu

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

exec "$python_cmd" scripts/check_fast.py "$@"
