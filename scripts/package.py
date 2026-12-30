"""Package the FloodLens RustGIS plugin.

    python scripts/package.py            # dist/floodlens-<version>.rgplugin
    python scripts/package.py --dev      # copy the binary into plugin/bin/ for a folder install

Build first: `cargo build --release -p floodlens-rustgis`. Binaries for other platforms can be
passed with --binary PLATFORM=PATH (as a CI matrix collects them). Only platforms whose binary
is packaged keep their `run` entry, so the manifest never names a missing file (Phase 8A F10).
"""

import argparse
import json
import platform
import shutil
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = ROOT / "plugin"


def host_platform() -> str:
    return {"Windows": "windows", "Darwin": "macos", "Linux": "linux"}[platform.system()]


def binary_name(target: str) -> str:
    return "floodlens.exe" if target == "windows" else "floodlens"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dev", action="store_true", help="install the host binary into plugin/bin/ only")
    parser.add_argument("--binary", action="append", default=[], metavar="PLATFORM=PATH")
    args = parser.parse_args()

    manifest = json.loads((PLUGIN / "plugin.json").read_text(encoding="utf-8"))
    binaries = {}
    host = host_platform()
    built = ROOT / "target" / "release" / binary_name(host)
    if built.is_file():
        binaries[host] = built
    for item in args.binary:
        target, _, path = item.partition("=")
        if target not in manifest["run"] or not Path(path).is_file():
            parser.error(f"--binary {item}: unknown platform or missing file")
        binaries[target] = Path(path)
    if not binaries:
        parser.error(f"no binary: run `cargo build --release -p floodlens-rustgis` first ({built} is missing)")

    if args.dev:
        for target, source in binaries.items():
            destination = PLUGIN / manifest["run"][target][0]
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
            print(f"copied {source} -> {destination}")
        return 0

    manifest["run"] = {target: entry for target, entry in manifest["run"].items() if target in binaries}
    dist = ROOT / "dist"
    dist.mkdir(exist_ok=True)
    package = dist / f"{manifest['id']}-{manifest['version']}.rgplugin"
    with zipfile.ZipFile(package, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("plugin.json", json.dumps(manifest, indent=2, ensure_ascii=False) + "\n")
        for target, source in binaries.items():
            info = zipfile.ZipInfo(manifest["run"][target][0])
            info.external_attr = 0o100755 << 16  # keep the execute bit for Linux and macOS
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, source.read_bytes())
    print(f"wrote {package} with run entries for: {', '.join(sorted(manifest['run']))}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
