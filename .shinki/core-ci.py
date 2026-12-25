#!/usr/bin/env python3
"""Prepare, test, and build the standalone FlyingShine DSF core."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
TARGETS = {
    "standalone": {
        "x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu",
        "aarch64-apple-darwin", "x86_64-apple-darwin",
        "aarch64-linux-android", "x86_64-linux-android",
    },
    "signed-input": {"aarch64-apple-ios", "aarch64-unknown-linux-ohos"},
}


def msvc_redist() -> Path | None:
    if existing := os.environ.get("VCToolsRedistDir"):
        return Path(existing)
    program_files = os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")
    vswhere = Path(program_files) / "Microsoft Visual Studio/Installer/vswhere.exe"
    if not vswhere.is_file():
        return None
    install = subprocess.check_output(
        [
            str(vswhere),
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ],
        text=True,
    ).strip()
    if not install:
        return None
    root = Path(install) / "VC" / "Redist" / "MSVC"
    if not root.is_dir():
        return None
    candidates = [path for path in root.iterdir() if (path / "x64").is_dir()]
    return max(candidates, key=lambda path: tuple(
        int(part) if part.isdigit() else -1 for part in path.name.split(".")
    )) if candidates else None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True)
    parser.add_argument("--mode", required=True, choices=TARGETS)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    if args.target not in TARGETS[args.mode]:
        parser.error(f"unsupported target: {args.target}")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    if args.target.endswith("-windows-msvc") and (redist := msvc_redist()):
        env["VCToolsRedistDir"] = str(redist)
        if github_env := os.environ.get("GITHUB_ENV"):
            with Path(github_env).open("a", encoding="utf-8") as output:
                output.write(f"VCToolsRedistDir={redist}\n")
    # Never try to execute cross-built tests on the build host.
    host = subprocess.check_output(["rustc", "-vV"], text=True, env=env)
    if f"host: {args.target}" in host.splitlines():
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
