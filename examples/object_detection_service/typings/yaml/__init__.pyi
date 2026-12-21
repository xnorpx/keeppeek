# SPDX-License-Identifier: AGPL-3.0-only

from typing import IO

def safe_load(stream: str | bytes | IO[str] | IO[bytes]) -> object: ...
