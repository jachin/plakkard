#!/usr/bin/env python3
"""Writes assets/licenses.json: every open-source crate the app is built from,
with its license and the license files it ships, for the About pane.

Run it (`devbox run licenses`) after changing dependencies; a test fails
while the list is out of date with Cargo.lock.

Covers the crates linked into the app on macOS and Windows (not dev-only
ones). License texts are read from each crate's downloaded source; texts
that are word-for-word the same are stored once.
"""

import json
import os
import re
import subprocess
import sys
import tomllib

TARGETS = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
]
LICENSE_FILE = re.compile(r"^(LICEN[SC]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)", re.I)
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "assets", "licenses.json")
# Standard texts, for crates that ship no license file of their own.
STANDARD = os.path.join(ROOT, "scripts", "license-texts")
# Which one to show for a license expression, in order of preference: one
# is enough where the crate offers a choice ("MIT OR Apache-2.0").
PREFERRED = ["MIT", "Apache-2.0", "BSL-1.0"]


def metadata(target):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked",
         "--filter-platform", target],
        cwd=ROOT, check=True, capture_output=True,
    ).stdout
    return json.loads(out)


def shipped(meta):
    """Ids of the packages linked into the app: reached from the root by
    normal or build dependencies, never by dev ones alone."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]
    seen, todo = set(), [root]
    while todo:
        node = nodes[todo.pop()]
        for dep in node["deps"]:
            kinds = {k["kind"] for k in dep["dep_kinds"]}
            if kinds == {"dev"} or dep["pkg"] in seen:
                continue
            seen.add(dep["pkg"])
            todo.append(dep["pkg"])
    return seen


def license_texts(pkg):
    folder = os.path.dirname(pkg["manifest_path"])
    files = set()
    if pkg.get("license_file"):
        files.add(os.path.normpath(os.path.join(folder, pkg["license_file"])))
    for name in os.listdir(folder):
        path = os.path.join(folder, name)
        if LICENSE_FILE.match(name) and os.path.isfile(path):
            files.add(path)
    texts = []
    for path in sorted(files):
        if not os.path.isfile(path):
            continue
        with open(path, encoding="utf-8", errors="replace") as f:
            text = f.read().strip()
        if text:
            texts.append((os.path.basename(path), text))
    return texts


def standard_text(pkg):
    """The standard text of the license `pkg` declares, when it ships none."""
    expression = pkg.get("license") or ""
    ids = set(re.findall(r"[A-Za-z0-9.\-]+", expression.replace("/", " OR ")))
    if "CC0-1.0" in ids and not ids & set(PREFERRED):
        return ("CC0-1.0 (public domain dedication)",
                "This package is dedicated to the public domain under CC0 1.0: "
                "https://creativecommons.org/publicdomain/zero/1.0/")
    # Licenses no package is chosen for, but some ship without their text.
    for spdx in PREFERRED + ["BSD-3-Clause"]:
        if spdx in ids:
            with open(os.path.join(STANDARD, f"{spdx}.txt"), encoding="utf-8") as f:
                body = f.read().strip()
            if spdx in ("MIT", "BSD-3-Clause"):
                authors = ", ".join(a.split(" <")[0] for a in pkg.get("authors") or [])
                body = f"Copyright (c) {authors or 'the ' + pkg['name'] + ' authors'}\n\n{body}"
            return (f"{spdx} (standard text; the package has no license file)", body)
    sys.exit(f"{pkg['name']}: no license file, and no standard text for {expression!r}")


def main():
    packages = {}
    for target in TARGETS:
        meta = metadata(target)
        by_id = {p["id"]: p for p in meta["packages"]}
        for pid in shipped(meta):
            packages[pid] = by_id[pid]
    with open(os.path.join(ROOT, "Cargo.lock"), "rb") as f:
        all_lock = {(p["name"], p["version"]) for p in tomllib.load(f)["package"]}

    texts, text_index, entries = [], {}, []
    for pkg in sorted(packages.values(), key=lambda p: (p["name"].lower(), p["version"])):
        files = []
        for name, text in license_texts(pkg) or [standard_text(pkg)]:
            if text not in text_index:
                text_index[text] = len(texts)
                texts.append(text)
            files.append({"name": name, "text": text_index[text]})
        entries.append({
            "name": pkg["name"],
            "version": pkg["version"],
            "license": pkg.get("license") or "see its license file",
            "repository": pkg.get("repository") or pkg.get("homepage") or "",
            "files": files,
        })

    listed = {(e["name"], e["version"]) for e in entries}
    root = "plakkard"
    # Everything else in Cargo.lock: dev-only, or for other platforms. Kept
    # so the test can tell a new dependency from one that's left out.
    excluded = sorted(f"{n} {v}" for n, v in all_lock - listed if n != root)
    with open(OUT, "w", encoding="utf-8") as f:
        json.dump({"packages": entries, "texts": texts, "excluded": excluded},
                  f, ensure_ascii=False, indent=0)
        f.write("\n")
    print(f"{len(entries)} crates ({len(excluded)} more in Cargo.lock aren't in the "
          f"app), {len(texts)} distinct license texts, "
          f"{os.path.getsize(OUT) // 1024} KiB -> {os.path.relpath(OUT, ROOT)}")


if __name__ == "__main__":
    main()
