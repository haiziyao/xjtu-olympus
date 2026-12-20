"""Build a Tauri update manifest from signed GitHub release assets."""
import datetime
import json
import os
from pathlib import Path

version = os.environ["VERSION"]
base = f"https://github.com/{os.environ['GITHUB_REPOSITORY']}/releases/download/charon-v{version}"
platforms = {}
for platform, name in {
    "windows-x86_64": "Charon-Windows-x64-Setup.exe",
    "darwin-aarch64": "Charon-aarch64-apple-darwin.app.tar.gz",
    "darwin-x86_64": "Charon-x86_64-apple-darwin.app.tar.gz",
}.items():
    signature = Path(name + ".sig").read_text().strip()
    if not signature or not Path(name).stat().st_size:
        raise ValueError(name)
    platforms[platform] = {"url": f"{base}/{name}", "signature": signature}

Path("latest.json").write_text(json.dumps({
    "version": version,
    "pub_date": datetime.datetime.now(datetime.timezone.utc).isoformat(),
    "platforms": platforms,
}, indent=2) + "\n")
