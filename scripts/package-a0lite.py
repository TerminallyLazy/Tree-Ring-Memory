#!/usr/bin/env python3
"""Build an offline plugin for this host, without installing into any A0 Lite home."""

import hashlib
import json
import os
import platform
import subprocess
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

ROOT = Path(__file__).resolve().parents[1]
FILES = {
    "plugin.json": "plugin.json",
    "extensions/tree_ring.py": "extensions/tree_ring.py",
    "skills/tree-ring-memory/SKILL.md": "skills/tree-ring-memory/SKILL.md",
    "README.md": "docs/integrations/a0lite.md",
    "LICENSE": "LICENSE",
}


def build() -> Path:
    target = ROOT / "target/a0lite"
    home = Path.home()
    flags = [f"--remap-path-prefix={home}=/build", f"--remap-path-prefix={ROOT}=/tree-ring"]
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags))
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "tree-ring-memory-cli"],
                   cwd=ROOT, env=env, check=True)
    binary = target / "release/tree-ring"
    meta = json.loads((ROOT / "plugin.json").read_text())
    host = f"{platform.system()}-{platform.machine()}".lower()
    archive = ROOT / "dist" / f"tree-ring-memory-a0lite-{meta['version']}-{host}.zip"
    archive.parent.mkdir(exist_ok=True)
    files = {name: (ROOT / source).read_bytes() for name, source in FILES.items()}
    files["bin/tree-ring"] = binary.read_bytes()
    with ZipFile(archive, "w") as output:
        for name, data in sorted(files.items()):
            if os.fsencode(ROOT) in data or os.fsencode(home) + b"/" in data:
                raise ValueError(f"local build path in {name}")
            info = ZipInfo(f"{meta['name']}/{name}")
            info.create_system = 3
            info.external_attr = (0o100755 if name == "bin/tree-ring" else 0o100644) << 16
            output.writestr(info, data, compress_type=ZIP_DEFLATED)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    archive.with_suffix(".zip.sha256").write_text(f"{digest}  {archive.name}\n")
    return archive


if __name__ == "__main__":
    print(build())
