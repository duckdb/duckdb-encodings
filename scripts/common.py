"""Repository paths and Makefile settings shared by the helper scripts."""

from __future__ import annotations

import re
from pathlib import Path

REPO_ROOT: Path = Path(__file__).resolve().parent.parent
BUILD_DIR: Path = REPO_ROOT / "build"
MAKEFILE: Path = REPO_ROOT / "Makefile"


def makefile_variable(name: str) -> str:
    """Returns the value of a single-word `NAME = value` assignment in the top-level Makefile."""
    pattern = rf"^\s*{re.escape(name)}\s*(?::=|\?=|\+=|=)\s*([^\s#]+)"
    match = re.search(pattern, MAKEFILE.read_text(), re.MULTILINE)
    if match is None:
        raise RuntimeError(f"{name} is not set in {MAKEFILE}")
    return match.group(1)


EXTENSION_NAME: str = makefile_variable("EXTENSION_NAME")
