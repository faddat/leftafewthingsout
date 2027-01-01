"""Persistent dumbpipe/Iroh identity handling with private file permissions."""

from __future__ import annotations

import os
from pathlib import Path
import re
import secrets

_HEX_SECRET = re.compile(r"^[0-9a-fA-F]{64}$")
_Z32_SECRET = re.compile(r"^[ybndrfg8ejkmcpqxot1uwisza345h769]{52}$")


def default_secret_path() -> Path:
    config = os.environ.get("XDG_CONFIG_HOME", "").strip()
    base = Path(config) if config else Path.home() / ".config"
    return base / "leftafewthingsout" / "hub_iroh_secret.key"


def _check_secret(value: str) -> str:
    value = value.strip()
    if not (_HEX_SECRET.fullmatch(value) or _Z32_SECRET.fullmatch(value)):
        raise ValueError("Iroh secret must be 32 bytes encoded as 64 hex or 52 z-base-32 characters")
    return value


def secret_from_env_or_file(env_var: str = "IROH_SECRET", path: Path | None = None) -> str | None:
    value = os.environ.get(env_var, "").strip()
    if value:
        return _check_secret(value)
    if path is not None and path.exists():
        value = path.read_text(encoding="ascii").strip()
        return _check_secret(value) if value else None
    return None


def load_or_create_secret(path: Path | None = None) -> str:
    if path is None:
        return secrets.token_hex(32)
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    try:
        os.chmod(path.parent, 0o700)
    except OSError:
        pass
    if path.exists():
        return _check_secret(path.read_text(encoding="ascii"))

    value = secrets.token_hex(32) + "\n"
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    try:
        fd = os.open(path, flags, 0o600)
    except FileExistsError:
        return _check_secret(path.read_text(encoding="ascii"))
    try:
        with os.fdopen(fd, "w", encoding="ascii") as stream:
            stream.write(value)
        os.chmod(path, 0o600)
    except BaseException:
        try:
            path.unlink()
        except OSError:
            pass
        raise
    return value.strip()
