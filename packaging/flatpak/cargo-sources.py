#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 pippin contributors.
"""Writes cargo-sources.json from Cargo.lock, so flatpak-builder can build
offline. Run it after every change to Cargo.lock. With --check it writes
nothing and fails if the file is out of date, for CI.

Uses only the standard library and no network: every crate's URL and
SHA-256 come from Cargo.lock, and flatpak-builder checks each download
against them. The output follows flatpak-cargo-generator's from
flatpak-builder-tools, for crates.io packages only; a git dependency or
another registry is an error.
"""

import argparse
import json
import sys
import tomllib
from pathlib import Path

CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
VENDOR = "cargo/vendor"


def sources(lock: dict) -> list:
    out = []
    for pkg in lock["package"]:
        name, version, source = pkg["name"], pkg["version"], pkg.get("source")
        if source is None:
            continue  # A crate of this workspace.
        if source != CRATES_IO:
            sys.exit(f"{name} {version} comes from {source}; only crates.io is supported")
        checksum = pkg["checksum"]
        dest = f"{VENDOR}/{name}-{version}"
        out += [
            {
                "type": "archive",
                "archive-type": "tar-gzip",
                "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
                "sha256": checksum,
                "dest": dest,
            },
            {
                "type": "inline",
                "contents": json.dumps({"package": checksum, "files": {}}),
                "dest": dest,
                "dest-filename": ".cargo-checksum.json",
            },
        ]
    out.append(
        {
            "type": "inline",
            "contents": (
                "[source.vendored-sources]\n"
                f'directory = "{VENDOR}"\n'
                "\n"
                "[source.crates-io]\n"
                'replace-with = "vendored-sources"\n'
            ),
            "dest": "cargo",
            "dest-filename": "config.toml",
        }
    )
    return out


def main() -> None:
    parser = argparse.ArgumentParser(description="Writes cargo-sources.json from Cargo.lock.")
    parser.add_argument("--check", action="store_true", help="only check that the file is up to date")
    args = parser.parse_args()
    here = Path(__file__).resolve().parent
    with open(here.parent.parent / "Cargo.lock", "rb") as f:
        lock = tomllib.load(f)
    out = here / "cargo-sources.json"
    text = json.dumps(sources(lock), indent=4)
    if args.check:
        if not out.exists() or out.read_text() != text:
            sys.exit(f"{out.name} doesn't match Cargo.lock; run packaging/flatpak/cargo-sources.py")
        print(f"{out.name} matches Cargo.lock")
        return
    out.write_text(text)
    print(f"Wrote {out}")


if __name__ == "__main__":
    main()
