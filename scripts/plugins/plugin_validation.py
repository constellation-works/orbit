"""Shared input validation helpers for the Agent Plugins and Codex package validators."""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

SEMVER_RE = re.compile(
    r"^(0|[1-9]\d*)\."
    r"(0|[1-9]\d*)\."
    r"(0|[1-9]\d*)"
    r"(?:-(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\."
    r"(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*)?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$"
)


def load_json(path: Path, label: str, errors: list[str]) -> dict[str, Any] | None:
    """Load a JSON object from *path*, recording any diagnostic under *label*."""
    if not path.is_file():
        errors.append(f"{label} is missing")
        return None
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        errors.append(f"{label} is not valid JSON: {exc}")
        return None
    except UnicodeDecodeError as exc:
        errors.append(f"{label} is not valid JSON: {exc}")
        return None
    except OSError as exc:
        errors.append(f"{label} cannot be read: {exc}")
        return None
    if not isinstance(payload, dict):
        errors.append(f"{label} must contain a JSON object")
        return None
    return payload


def reject_todos(value: Any, path: str, errors: list[str]) -> None:
    """Recursively reject ``[TODO: ...]`` placeholders inside *value*."""
    if isinstance(value, str):
        if "[TODO:" in value:
            errors.append(f"{path} still contains a [TODO: ...] placeholder")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            reject_todos(item, f"{path}[{index}]", errors)
    elif isinstance(value, dict):
        for key, item in value.items():
            reject_todos(item, f"{path}.{key}", errors)


def require_string(
    payload: dict[str, Any],
    key: str,
    label: str,
    errors: list[str],
) -> str | None:
    """Return ``payload[key]`` when it is a non-empty string, else record an error."""
    value = payload.get(key)
    if not isinstance(value, str) or not value.strip():
        errors.append(f"{label}.{key} must be a non-empty string")
        return None
    return value


def validate_skill_frontmatter(skill_dir: Path, errors: list[str]) -> None:
    """Validate that ``skill_dir/SKILL.md`` has closed YAML frontmatter with name and description."""
    skill_path = skill_dir / "SKILL.md"
    if not skill_path.is_file():
        errors.append(f"skill {skill_dir.name} is missing SKILL.md")
        return
    try:
        text = skill_path.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError) as exc:
        errors.append(f"skill {skill_dir.name} SKILL.md cannot be read: {exc}")
        return
    if not text.startswith("---\n"):
        errors.append(f"skill {skill_dir.name} must start with YAML frontmatter")
        return
    end = text.find("\n---", 4)
    if end == -1:
        errors.append(f"skill {skill_dir.name} frontmatter is not closed")
        return
    frontmatter = text[4:end]
    fields: dict[str, str] = {}
    for line in frontmatter.splitlines():
        if ":" not in line:
            continue
        key, value = line.split(":", 1)
        fields[key.strip()] = value.strip().strip('"').strip("'")
    for key in ("name", "description"):
        if not fields.get(key):
            errors.append(f"skill {skill_dir.name} frontmatter field {key} must be non-empty")
