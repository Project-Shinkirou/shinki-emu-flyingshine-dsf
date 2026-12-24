#!/usr/bin/env python3
"""Prepare, test, and build the standalone FlyingShine DSF core."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
TARGETS = {"x86_64-pc-windows-msvc"}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True)
    parser.add_argument("--mode", required=True, choices=("standalone",))
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    if args.target not in TARGETS:
        parser.error(f"unsupported target: {args.target}")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    subprocess.run(
        ["cargo", "test", "--locked", "--lib", "--target", args.target],
        cwd=ROOT,
        env=env,
        check=True,
    )
    with (out / "cargo.jsonl").open("wb") as log:
        subprocess.run(
            [
                "cargo",
                "build",
                "--locked",
                "--release",
                "--lib",
                "--target",
                args.target,
                "--message-format=json",
            ],
            cwd=ROOT,
            env=env,
            stdout=log,
            check=True,
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
