#!/usr/bin/env python3
"""Bump Plakkard's package version, commit it, tag it, and push the release.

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


def git_output(*args: str) -> str:
    result = subprocess.run(
        ["git", *args],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
    )
    if result.returncode:
        detail = result.stderr.strip()
        sys.exit(f"error: git {' '.join(args)} failed{': ' + detail if detail else ''}")
    return result.stdout.strip()


def release_target(tag: str) -> tuple[str, str, str]:
    branch = git_output("symbolic-ref", "--quiet", "--short", "HEAD")
    remote = git_output("config", "--get", f"branch.{branch}.remote")
    merge_ref = git_output("config", "--get", f"branch.{branch}.merge")
    if remote == "." or not merge_ref.startswith("refs/heads/"):
        sys.exit("error: the current branch must track a pushable remote branch")

    identity = subprocess.run(
        ["git", "var", "GIT_COMMITTER_IDENT"],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
    )
    if identity.returncode:
        sys.exit("error: configure git user.name and user.email before releasing")

    local_tag = subprocess.run(
        ["git", "show-ref", "--verify", "--quiet", f"refs/tags/{tag}"],
        cwd=ROOT,
        check=False,
    )
    if local_tag.returncode == 0:
        sys.exit(f"error: local tag {tag} already exists")
    if local_tag.returncode != 1:
        sys.exit(f"error: couldn't check whether local tag {tag} exists")

    remote_tag = subprocess.run(
        ["git", "ls-remote", "--refs", remote, f"refs/tags/{tag}"],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
    )
    if remote_tag.returncode:
        detail = remote_tag.stderr.strip()
        sys.exit(f"error: couldn't check remote tag availability{': ' + detail if detail else ''}")
    if remote_tag.stdout:
        sys.exit(f"error: remote tag {tag} already exists")
    return branch, remote, merge_ref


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


def restore_version(
    manifest_path: Path,
    old_manifest: str,
    lock_path: Path,
    old_lock: str,
) -> None:
    atomic_write(manifest_path, old_manifest)
    atomic_write(lock_path, old_lock)


def main() -> None:
    parser = argparse.ArgumentParser(description="Bump Plakkard's X.Y.Z version and publish a release.")
    parser.add_argument("kind", choices=("major", "minor", "bug"))
    args = parser.parse_args()

    ensure_clean_worktree()
    current = read_versions()
    old_version = ".".join(current)
    new_version = bumped(current, args.kind)
    tag = f"v{new_version}"
    _, remote, merge_ref = release_target(tag)

    print("Running the full test suite before the version bump…", flush=True)
    if run(["cargo", "test"]).returncode:
        sys.exit("error: tests failed; version was not changed")
    ensure_clean_worktree()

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
        restore_version(manifest_path, old_manifest, lock_path, old_lock)
        sys.exit(f"error: {error}; restored version {old_version}")

    if run(["git", "add", "--", "Cargo.toml", "Cargo.lock"]).returncode:
        run(["git", "reset", "--", "Cargo.toml", "Cargo.lock"])
        restore_version(manifest_path, old_manifest, lock_path, old_lock)
        sys.exit("error: git add failed; restored the previous version")
    if run(["git", "commit", "-m", f"Bump version to {tag}"]).returncode:
        run(["git", "reset", "--", "Cargo.toml", "Cargo.lock"])
        restore_version(manifest_path, old_manifest, lock_path, old_lock)
        sys.exit("error: git commit failed; restored the previous version")
    if run(["git", "tag", "-a", tag, "-m", f"Release {tag}"]).returncode:
        sys.exit(f"error: commit created but tag creation failed; create {tag} manually")

    print(f"Pushing commit and tag {tag} to {remote}…", flush=True)
    if run([
        "git", "push", "--atomic", remote,
        f"HEAD:{merge_ref}", f"refs/tags/{tag}",
    ]).returncode:
        sys.exit(
            f"error: local commit and tag {tag} were created but not pushed; "
            f"retry with git push --atomic {remote} HEAD:{merge_ref} refs/tags/{tag}"
        )

    print(f"Released Plakkard {old_version} -> {new_version}: committed, tagged {tag}, and pushed.")


if __name__ == "__main__":
    main()
