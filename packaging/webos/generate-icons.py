#!/usr/bin/env python3
"""Generate LG webOS PNG icons and splash screen from packaging/icons/spotifast.svg."""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image


SPLASH_SIZE = (1920, 1080)
SPLASH_BG = (0x12, 0x12, 0x12, 0xFF)
SPLASH_LOGO_SIZE = 280


def render_svg_to_png(svg_path: Path, out_path: Path, width: int, height: int) -> None:
    rsvg = shutil.which("rsvg-convert")
    if rsvg is None:
        raise RuntimeError(
            "rsvg-convert not found; install librsvg2-bin (e.g. apt-get install -y librsvg2-bin)"
        )
    subprocess.run(
        [
            rsvg,
            "--width",
            str(width),
            "--height",
            str(height),
            "--format",
            "png",
            "--output",
            str(out_path),
            str(svg_path),
        ],
        check=True,
    )
    # Normalize to RGBA PNG so webOS launcher always gets 32-bit RGBA icons.
    with Image.open(out_path) as img:
        rgba = img.convert("RGBA")
        rgba.save(out_path, format="PNG")


def generate_assets(svg_path: Path, out_dir: Path) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)

    icon80 = out_dir / "icon80.png"
    icon130 = out_dir / "icon130.png"
    splash = out_dir / "splashBackground.png"

    render_svg_to_png(svg_path, icon80, 80, 80)
    render_svg_to_png(svg_path, icon130, 130, 130)

    with tempfile.TemporaryDirectory() as tmpdir:
        logo_path = Path(tmpdir) / "splash_logo.png"
        render_svg_to_png(svg_path, logo_path, SPLASH_LOGO_SIZE, SPLASH_LOGO_SIZE)

        canvas = Image.new("RGBA", SPLASH_SIZE, SPLASH_BG)
        with Image.open(logo_path) as logo_img:
            logo = logo_img.convert("RGBA")
            x = (SPLASH_SIZE[0] - logo.width) // 2
            y = (SPLASH_SIZE[1] - logo.height) // 2
            canvas.alpha_composite(logo, (x, y))
        # Save as RGB PNG (opaque 1920x1080 splash)
        canvas.convert("RGB").save(splash, format="PNG", optimize=True)


def main() -> int:
    script_dir = Path(__file__).resolve().parent
    repo_root = script_dir.parent.parent
    default_svg = repo_root / "packaging" / "icons" / "spotifast.svg"
    default_out = script_dir / "assets"

    parser = argparse.ArgumentParser(description="Generate webOS PNG icons and splash screen.")
    parser.add_argument("--svg", type=Path, default=default_svg, help="Source SVG path")
    parser.add_argument("--out-dir", type=Path, default=default_out, help="Output directory")
    args = parser.parse_args()

    if not args.svg.is_file():
        print(f"error: SVG not found: {args.svg}", file=sys.stderr)
        return 1

    generate_assets(args.svg, args.out_dir)
    for name in ("icon80.png", "icon130.png", "splashBackground.png"):
        path = args.out_dir / name
        with Image.open(path) as img:
            print(f"generated {path}: {img.size[0]}x{img.size[1]} mode={img.mode}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
