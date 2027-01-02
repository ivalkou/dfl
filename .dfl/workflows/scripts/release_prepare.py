"""Prepare and check the release files from the repository root."""

import re
import subprocess
from datetime import date
from pathlib import Path


_VERSION = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}"
# Match only the quoted field in each bundled file, preserving all other bytes.
_FIELDS = {
    "Cargo.toml": r'^\[package\]\nname = "dfl"\nversion = "',
    "Cargo.lock": r'^\[\[package\]\]\nname = "dfl"\nversion = "',
    ".agents/skills/dfl/SKILL.md": r'^metadata:\n  version: "',
    "editors/vscode/package.json": r'^  "version": "',
}


def _run(*args):
    result = subprocess.run(args, capture_output=True)
    if result.returncode:
        raise ValueError(f"{' '.join(args)} failed: {result.stderr.decode(errors='replace').strip()}")
    return result.stdout.decode()


def _original(base, name):
    return _run("git", "show", "--no-textconv", "--end-of-options", f"{base}:{name}")


def _read(name):
    path = Path(name)
    if path.resolve() != path.absolute() or not path.is_file():
        raise ValueError(f"Expected a regular file without symlinks: {name}")
    return path.read_bytes().decode()


def _check_changelog(version, base):
    original = _original(base, "CHANGELOG.md")
    current = _read("CHANGELOG.md")
    sections = re.split(r"(?m)^## ", original, maxsplit=2)
    if len(sections) != 3 or not sections[1].startswith("Unreleased\n"):
        raise ValueError("Expected Unreleased and prior history in the base changelog")
    intro, unreleased, history = sections
    heading = f"## {version} — {date.today().isoformat()}"
    prefix = intro + "## Unreleased\n"
    suffix = "## " + history
    if not current.startswith(prefix) or not current.endswith("\n" + suffix):
        raise ValueError("Preserve the changelog introduction, Unreleased heading and prior history")
    release = re.sub(r"\A(?:[ \t]*\n)*", "", current[len(prefix):-len(suffix)])
    title, _, notes = release.partition("\n")
    if title != heading or re.search(r"(?m)^##\s", notes):
        raise ValueError(f"Expected empty Unreleased followed by exactly one release: {heading}")
    if not any(line.strip() and not line.lstrip().startswith("#") for line in notes.splitlines()):
        raise ValueError(f"Missing release notes under {heading}")
    if re.search(r"\bBreaking CLI changes?\b", unreleased + notes, re.I):
        if "### Breaking changes" not in notes.splitlines():
            raise ValueError("The breaking CLI change requires a ### Breaking changes heading")


def _check(version, base, *, update):
    if not re.fullmatch(_VERSION, version):
        raise ValueError("Expected a MAJOR.MINOR.PATCH version")
    _check_changelog(version, base)
    pending = {}
    for name, prefix in _FIELDS.items():
        original = _original(base, name)
        matches = list(re.finditer(prefix + f'({_VERSION})"', original, re.M))
        if len(matches) != 1:
            raise ValueError(f"Expected a single version field in {base}:{name}")
        match = matches[0]
        if tuple(map(int, version.split("."))) <= tuple(map(int, match[1].split("."))):
            raise ValueError(f"Release version must exceed {match[1]} in {name}")
        expected = original[:match.start(1)] + version + original[match.end(1):]
        current = _read(name)
        if current == expected:
            continue
        if not update or current != original:
            raise ValueError(f"Expected only the version change to {version} in {name} vs {base}")
        pending[name] = expected
    return pending


def prepare(version: str, base: str) -> None:
    """Accept unchanged or already bumped files; let Cargo alone write the lockfile."""
    try:
        pending = _check(version, base, update=True)
        for name, text in pending.items():
            if name != "Cargo.lock":
                Path(name).write_bytes(text.encode())
        if "Cargo.lock" in pending:
            _run("cargo", "metadata", "--offline", "--format-version", "1")
        validate(version, base)
    except OSError as error:
        raise ValueError(str(error)) from error


def validate(version: str, base: str) -> None:
    """Check release notes and exact version-only edits without invoking Cargo."""
    try:
        _check(version, base, update=False)
    except OSError as error:
        raise ValueError(str(error)) from error
