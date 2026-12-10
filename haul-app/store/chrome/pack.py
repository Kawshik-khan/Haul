"""Build the Chrome Web Store zip of the Haul extension.

Run from anywhere:  python store/chrome/pack.py
Writes haul-app/haul-extension-<version>-store.zip.

The store build differs from extension/ in one way: YouTube is blocked (the video button,
the popup's video card and sending YouTube pages to Haul), because the Chrome Web Store
rejects extensions that download YouTube videos. Load extension/ unpacked to keep YouTube.
"""
import json
import pathlib
import zipfile

APP = pathlib.Path(__file__).resolve().parents[2]
SRC = APP / "extension"
BLOCKED = r"/(^|\.)(youtube\.com|youtu\.be|youtube-nocookie\.com)$/i"
EXCLUDE = ["*://*.youtube.com/*", "*://youtube.com/*", "*://youtu.be/*", "*://*.youtube-nocookie.com/*"]


def patched(rel: str, data: bytes) -> bytes:
    if rel == "filetypes.js":
        text = data.decode("utf-8")
        old = "const BLOCKED_SITES = null;"
        assert text.count(old) == 1, "filetypes.js: BLOCKED_SITES line not found"
        return text.replace(old, f"const BLOCKED_SITES = {BLOCKED};").encode("utf-8")
    if rel == "manifest.json":
        m = json.loads(data)
        for cs in m.get("content_scripts", []):
            cs["exclude_matches"] = EXCLUDE
        return (json.dumps(m, indent=2) + "\n").encode("utf-8")
    return data


def main() -> None:
    version = json.loads((SRC / "manifest.json").read_text("utf-8"))["version"]
    out = APP / f"haul-extension-{version}-store.zip"
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        for p in sorted(SRC.rglob("*")):
            if p.is_file():
                rel = p.relative_to(SRC).as_posix()
                z.writestr(rel, patched(rel, p.read_bytes()))
    print(out, out.stat().st_size, "bytes")


if __name__ == "__main__":
    main()
