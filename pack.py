#!/usr/bin/env python3
"""Build the ShinkiEMU v2 local core package from a release build."""
from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
TARGET = "x86_64-pc-windows-msvc"
LIBRARY = "shinki_emu_flyingshine.dll"
PLUGIN = "shinki.emu.flyingshine-dsf"
VERSION = "0.1.0"
ABI = "shinki.emu.native.c.v4"
OUT = ROOT / "dist" / f"shinki-emu-core-{PLUGIN.replace('.', '-')}-{VERSION}-windows-x86_64.zip"


def digest(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()

def git_commit() -> str:
    commit = subprocess.check_output(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True
    ).strip()
    if len(commit) != 40 or any(c not in "0123456789abcdef" for c in commit):
        raise SystemExit("git HEAD is not a 40-character lowercase commit")
    dirty = subprocess.check_output(
        ["git", "-C", str(ROOT), "status", "--porcelain"], text=True
    ).strip()
    if dirty:
        raise SystemExit("refusing to build a local package from a dirty checkout")
    return commit

def main() -> None:
    binary = ROOT / "target" / "release" / LIBRARY
    if not binary.is_file():
        raise SystemExit(f"missing release library: {binary}")
    runtime_file = json.loads((ROOT / ".shinki" / "runtime.json").read_text("utf-8"))
    runtime = {
        "display_name": runtime_file["display_name"],
        "target": TARGET,
        "android_context": runtime_file["android_context"],
        "implementations": runtime_file["implementations"],
    }
    files: list[Path] = []
    with tempfile.TemporaryDirectory(prefix="flyingshine-pack-") as temp:
        stage = Path(temp) / "package"
        stage.mkdir()
        shutil.copy2(binary, stage / LIBRARY)
        files.append(Path(LIBRARY))

        commit = git_commit()
        (stage / "source-commit.txt").write_text(commit, encoding="ascii")
        files.append(Path("source-commit.txt"))

        licenses = stage / "licenses"
        licenses.mkdir()
        for src, dst in [
            (ROOT / "LICENSE", "licenses/GPL-3.0.txt"),
            (ROOT / "THIRD_PARTY_NOTICES.md", "licenses/THIRD_PARTY_NOTICES.md"),
            (ROOT / "Resources" / "OFL-NotoSansSC.txt", "licenses/NotoSansSC-OFL.txt"),
        ]:
            if src.is_file():
                shutil.copy2(src, stage / dst)
                files.append(Path(dst))
        pinned = (
            "CoreKit: https://github.com/Project-Shinkirou/ShinkiEMU-CoreKit "
            "e1de471b7ae6c54a6c1e7fe1b9f1f27cec92d922\n"
            "RoukakuEngine: https://github.com/Project-Shinkirou/RoukakuEngine "
            "4dcf89ad63e3fe5d851d56c9e072863fefc8def4\n"
            "Font: Noto Sans SC (OFL-1.1), ShinkiEMU Assets/Fonts/NotoSansSC-Variable.ttf\n"
        )
        (stage / "licenses" / "pinned-sources.txt").write_text(pinned, encoding="utf-8")
        files.append(Path("licenses/pinned-sources.txt"))

        manifest = {
            "schema": "shinki.emu.core_package.v2",
            "plugin_id": PLUGIN,
            "library": LIBRARY,
            "version": VERSION,
            "abi": ABI,
            "files": [
                {"path": path.as_posix(), "sha256": digest(stage / path)}
                for path in sorted(files, key=lambda p: p.as_posix())
            ],
            "runtime": runtime,
        }
        manifest_bytes = json.dumps(manifest, indent=2).encode("utf-8")
        (stage / "core.json").write_bytes(manifest_bytes)

        OUT.parent.mkdir(exist_ok=True)
        if OUT.exists():
            OUT.unlink()
        with zipfile.ZipFile(OUT, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("core.json", manifest_bytes)
            for path in sorted(files, key=lambda p: p.as_posix()):
                archive.write(stage / path, path.as_posix())
    print(OUT)


if __name__ == "__main__":
    main()
