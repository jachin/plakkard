#!/usr/bin/env python3
"""Bump Plakkard's package version and keep Cargo.lock in sync.

Run through Devbox: devbox run version-bump -- major|minor|bug
"""

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent


def run(command: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(command, cwd=ROOT, text=True, check=False)


def ensure_clean_worktree() -> None:
    result = subprocess.run(
        ["git", "status", "--porcelain", "--untracked-files=all"],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
    )
    if result.returncode:
        sys.exit("error: couldn't check git status; run this from a Git checkout")
    if result.stdout:
        print("error: version bumps require a clean git worktree", file=sys.stderr)
        print(result.stdout, end="", file=sys.stderr)
        sys.exit("commit or stash all changes, then try again")


def read_versions() -> tuple[str, str, str]:
    manifest_path = ROOT / "Cargo.toml"
    manifest = manifest_path.read_text(encoding="utf-8")
    matches = list(re.finditer(r'(?m)^version = "(\d+)\.(\d+)\.(\d+)"$', manifest))
    if len(matches) != 1:
        sys.exit('error: expected one numeric package version in Cargo.toml (X.Y.Z)')
    current = matches[0].group(1, 2, 3)

    lock_path = ROOT / "Cargo.lock"
    lock = lock_path.read_text(encoding="utf-8")
    blocks = re.split(r'(?m)(?=^\[\[package\]\]$)', lock)
    package_blocks = [
        block for block in blocks
        if re.search(r'(?m)^name = "plakkard"$', block)
    ]
    if len(package_blocks) != 1:
        sys.exit('error: expected one "plakkard" package entry in Cargo.lock')
    lock_version = re.search(r'(?m)^version = "([^"]+)"$', package_blocks[0])
    if not lock_version:
        sys.exit('error: the plakkard entry in Cargo.lock has no version')
    if lock_version.group(1) != ".".join(current):
        sys.exit("error: Cargo.toml and Cargo.lock versions don't match")
    return current


def bumped(current: tuple[str, str, str], kind: str) -> str:
    major, minor, bug = map(int, current)
    if kind == "major":
        major, minor, bug = major + 1, 0, 0
    elif kind == "minor":
        minor, bug = minor + 1, 0
    else:
        bug += 1
    return f"{major}.{minor}.{bug}"


def updated_contents(new_version: str) -> tuple[Path, str, Path, str]:
    manifest_path = ROOT / "Cargo.toml"
    old_manifest = manifest_path.read_text(encoding="utf-8")
    new_manifest, count = re.subn(
        r'(?m)^version = "\d+\.\d+\.\d+"$',
        f'version = "{new_version}"',
        old_manifest,
        count=1,
    )
    if count != 1:
        sys.exit("error: couldn't update Cargo.toml package version")

    lock_path = ROOT / "Cargo.lock"
    old_lock = lock_path.read_text(encoding="utf-8")
    blocks = re.split(r'(?m)(?=^\[\[package\]\]$)', old_lock)
    updated = 0
    new_blocks = []
    for block in blocks:
        if re.search(r'(?m)^name = "plakkard"$', block):
            block, count = re.subn(
                r'(?m)^version = "\d+\.\d+\.\d+"$',
                f'version = "{new_version}"',
                block,
                count=1,
            )
            updated += count
        new_blocks.append(block)
    if updated != 1:
        sys.exit('error: could not update the "plakkard" entry in Cargo.lock')
    return manifest_path, new_manifest, lock_path, "".join(new_blocks)


def atomic_write(path: Path, content: str) -> None:
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as output:
            output.write(content)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
    except BaseException:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass
        raise


def main() -> None:
    parser = argparse.ArgumentParser(description="Bump Plakkard's X.Y.Z version.")
    parser.add_argument("kind", choices=("major", "minor", "bug"))
    args = parser.parse_args()

    ensure_clean_worktree()
    print("Running the full test suite before the version bump…", flush=True)
    if run(["cargo", "test"]).returncode:
        sys.exit("error: tests failed; version was not changed")

    current = read_versions()
    old_version = ".".join(current)
    new_version = bumped(current, args.kind)
    manifest_path, new_manifest, lock_path, new_lock = updated_contents(new_version)
    old_manifest = manifest_path.read_text(encoding="utf-8")
    old_lock = lock_path.read_text(encoding="utf-8")

    try:
        atomic_write(manifest_path, new_manifest)
        atomic_write(lock_path, new_lock)
        print(f"Checking the updated package metadata ({new_version})…", flush=True)
        if run(["cargo", "check", "--locked"]).returncode:
            raise RuntimeError("cargo check --locked failed")
    except BaseException as error:
        atomic_write(manifest_path, old_manifest)
        atomic_write(lock_path, old_lock)
        sys.exit(f"error: {error}; restored version {old_version}")

    print(f"Bumped Plakkard {old_version} -> {new_version} ({args.kind}).")


if __name__ == "__main__":
    main()
