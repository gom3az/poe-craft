#!/usr/bin/env python3
"""Generate latest.json update manifest for poe-craft releases."""

from __future__ import annotations

import json
import os
import sys
from datetime import datetime, timezone


def main() -> None:
    version = os.environ["VERSION"]
    tag = os.environ["TAG"]
    repo = os.environ["GITHUB_REPOSITORY"]
    win_sha = os.environ["WIN_SHA"]
    linux_sha = os.environ["LINUX_SHA"]
    pub_date = os.environ.get("PUB_DATE") or datetime.now(timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ"
    )
    out = sys.argv[1] if len(sys.argv) > 1 else "latest.json"

    base = f"https://github.com/{repo}/releases/download/{tag}"
    manifest = {
        "version": version,
        "tag": tag,
        "pub_date": pub_date,
        "notes_url": f"https://github.com/{repo}/releases/tag/{tag}",
        "platforms": {
            "windows-x86_64": {
                "url": f"{base}/poe-craft-windows-x86_64.zip",
                "sha256": win_sha,
                "name": "poe-craft-windows-x86_64.zip",
            },
            "linux-x86_64": {
                "url": f"{base}/poe-craft-linux-x86_64.tar.gz",
                "sha256": linux_sha,
                "name": "poe-craft-linux-x86_64.tar.gz",
            },
        },
    }

    with open(out, "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")

    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
