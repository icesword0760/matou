#!/usr/bin/env python3
"""Record the native macOS README demos against an offline, disposable profile.

Run with Python 3, Pillow and ffmpeg from a logged-in macOS session on a Retina display.
The calling terminal needs macOS Screen Recording permission. The native Cargo
dependencies and libghostty-vt must already be prepared in this checkout.
"""
import argparse
import io
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import wave
import zipfile

from PIL import Image, ImageDraw, ImageStat

ROOT = Path(__file__).resolve().parents[2]
TARGET = ROOT / "apps/native/target"
PROBE = TARGET / "debug/examples/workspace_wiring_probe"
POSTERS = ("unit-02-ref", "starry-night", "temple-of-time", "natsume", "naruto", "gintama")
HIGHLIGHTS = {"unit-02-ref": "custom-skin-unit02", "starry-night": "custom-skin-starry"}
SOUND_NAMES = {"zh": "明日香-你是笨蛋吗.wav", "en": "asuka-anta-baka.wav"}

# Raw window captures are listed in playback order with their holds in seconds.
GIFS = {
    "workspace-demo": ("workspace", [2.0, 1.7, 1.5, 2.2, 1.7, 1.7, 2.2, 1.6, 1.8]),
    "provider-routing-demo": ("provider", [2.2, 2.5, 1.8, 2.2]),
    "account-switch-demo": ("account", [1.8, 2.3, 2.2]),
    "dispatch-foreman-demo": ("dispatch", [2.5, 1.5, 2.5]),
    "context-optimizer-demo": ("context", [2.4, 2.0, 2.2, 2.3]),
    "card-width-drag-demo": ("card-width", [1.6, 0.5, 0.55, 0.65, 0.55, 1.65]),
    "custom-skin-demo": ("skin", [2.2, 2.0, 2.0, 2.4, 2.0, 2.25]),
    "notification-settings-demo": ("notification", [2.3, 2.0, 2.2, 2.4]),
}

STILLS = {
    "workspace-demo": "workspace-01",
    "session-dag-demo": "workspace-07",
    "agent-hud-notifications-demo": "workspace-04",
    "workspace-board-demo": "workspace-08",
    "history-seam-demo": "history",
}


def run(*args, **options):
    options.setdefault("cwd", ROOT)
    subprocess.run(args, check=True, **options)


def ffmpeg(*args):
    run("ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *args)


def seed_media(locale, scratch, skin_dir):
    media = scratch / "media"
    media.mkdir()
    shutil.copyfile(skin_dir / "starry-night.matouskin", media / "starry-night.matouskin")
    if locale == "zh":
        shutil.copyfile(skin_dir / "unit-02-ref.matouskin", media / "unit-02-ref.matouskin")
    else:
        tidal = TARGET / "skin-stage2/tidal-paper.matouskin"
        if tidal.is_file():
            shutil.copyfile(tidal, media / tidal.name)
        else:
            with zipfile.ZipFile(media / tidal.name, "w") as pack:
                pack.writestr("skin.json", """{
                    "schema": "matou-skin/v2",
                    "name": "Tidal Paper",
                    "zones": {
                        "sidebar": {"background": "#d8ebe5"},
                        "canvas": {"background": "#e7f3ef"},
                        "terminal": {"background": "#f9f5ea"}
                    }
                }""")
    with wave.open(str(media / SOUND_NAMES[locale]), "wb") as audio:
        audio.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
        audio.writeframes(bytes(1600))


def record(locale, scratch, skin_dir):
    frames = scratch / "frames"
    frames.mkdir()
    home = scratch / "home"
    home.mkdir()
    temporary = scratch / "tmp"
    temporary.mkdir()
    seed_media(locale, scratch, skin_dir)
    # In particular, inherit no agent credentials, provider variables or app paths.
    env = {
        "HOME": str(home),
        "CFFIXED_USER_HOME": str(home),
        "TMPDIR": str(temporary),
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "LANG": "en_US.UTF-8",
        "TZ": "UTC",
        "MATOU_README_CAPTURE": frames.name,
        "MATOU_README_LOCALE": locale,
        "MATOU_README_MEDIA": "media",
    }
    run(str(PROBE), cwd=scratch, env=env, timeout=150)
    return frames


def encode(frames, output):
    output.mkdir()
    for name, (prefix, holds) in GIFS.items():
        files = []
        for index in range(1, len(holds) + 1):
            source = frames / f"{prefix}-{index:02}.png"
            frame = frames / f"{prefix}-scaled-{index:02}.png"
            ffmpeg(
                "-i", str(source), "-vf",
                "scale=1200:738:force_original_aspect_ratio=decrease:flags=lanczos,"
                "pad=1200:738:(ow-iw)/2:(oh-ih)/2:color=0xf7f8fa,setsar=1,format=rgb24",
                "-frames:v", "1", str(frame),
            )
            files.append(frame)
        manifest = frames / f"{prefix}.ffconcat"
        # Relative names avoid quoting user paths in the concat file.
        lines = ["ffconcat version 1.0"]
        for file, hold in zip(files, holds):
            lines.extend([f"file {file.name}", "option framerate 100", f"duration {hold:.2f}"])
        manifest.write_text("\n".join(lines) + "\n")
        ffmpeg(
            "-f", "concat", "-safe", "0", "-i", str(manifest), "-filter_complex_threads", "1",
            "-filter_complex",
            "split[a][b];[a]palettegen=stats_mode=diff[p];"
            "[b][p]paletteuse=dither=bayer:bayer_scale=3:diff_mode=rectangle",
            "-fps_mode", "vfr", "-gifflags", "+offsetting+transdiff",
            "-loop", "0", "-final_delay", str(round(holds[-1] * 100)), str(output / f"{name}.gif"),
        )
    for name, scene in STILLS.items():
        ffmpeg(
            "-i", str(frames / f"{scene}.png"), "-vf", "scale=1600:-1:flags=lanczos",
            "-frames:v", "1", "-compression_level", "9", str(output / f"{name}.png"),
        )


def render_posters(skin_dir, preview, destination):
    originals = preview / "posters"
    run(str(PROBE), *(str(skin_dir / f"{name}.matouskin") for name in POSTERS),
        env={"MATOU_README_POSTERS": str(originals)}, timeout=90)
    destination.mkdir(parents=True, exist_ok=True)

    gap = 24
    tile_width = (1800 - 4 * gap) // 3
    tile_height = round(tile_width * 9 / 16)
    wall = Image.new("RGB", (1800, 2 * tile_height + 3 * gap), "#111318")
    mask = Image.new("L", (tile_width, tile_height))
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, tile_width - 1, tile_height - 1), 12, fill=255)
    for index, name in enumerate(POSTERS):
        with Image.open(originals / f"{name}.png") as original:
            assert original.size == (1920, 1080), name
            poster = original.convert("RGB")
        if name in HIGHLIGHTS:
            poster.resize((1600, 900), Image.Resampling.LANCZOS).save(
                destination / f"{HIGHLIGHTS[name]}.png", compress_level=9,
            )
        tile = poster.resize((tile_width, tile_height), Image.Resampling.LANCZOS)
        ImageDraw.Draw(tile, "RGBA").rounded_rectangle(
            (0, 0, tile_width - 1, tile_height - 1), 12, outline=(255, 255, 255, 45),
        )
        origin = (gap + (index % 3) * (tile_width + gap), gap + (index // 3) * (tile_height + gap))
        wall.paste(tile, origin, mask)

    # Keep smooth gradients in RGB whenever the lossless PNG fits.
    encoded = io.BytesIO()
    wall.save(encoded, format="PNG", compress_level=9)
    if encoded.tell() > 1_500_000:
        encoded = io.BytesIO()
        wall.quantize(colors=256).save(encoded, format="PNG", compress_level=9)
    if encoded.tell() > 1_500_000:
        raise RuntimeError("Skin gallery exceeds the 1.5 MB limit")
    (destination / "custom-skins-gallery.png").write_bytes(encoded.getvalue())


def extract_and_validate(output, preview):
    preview.mkdir(parents=True, exist_ok=True)
    for name, (_, holds) in GIFS.items():
        with Image.open(output / f"{name}.gif") as gif:
            assert gif.size == (1200, 738) and gif.n_frames == len(holds), name
            for index, hold in enumerate(holds):
                gif.seek(index)
                assert abs(gif.info["duration"] - round(hold * 1000)) <= 10, (name, index)
                frame = gif.convert("RGB")
                assert max(ImageStat.Stat(frame).stddev) > 2, (name, index)
                frame.save(preview / f"{name}-{index + 1:02}.png", compress_level=9)
    for name in STILLS:
        with Image.open(output / f"{name}.png") as still:
            assert still.width == 1600 and max(ImageStat.Stat(still.convert("RGB")).stddev) > 2, name


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--locale", choices=("zh", "en"), action="append", help="defaults to both")
    parser.add_argument("--skip-build", action="store_true", help="use an existing probe build")
    parser.add_argument("--preview", type=Path, default=Path("/tmp/matou-readme-033-review"))
    parser.add_argument("--stage-only", type=Path, help="write review assets here instead of assets/shots")
    parser.add_argument("--skin-dir", type=Path, default=Path.home() / "Desktop")
    parser.add_argument("--posters-only", action="store_true", help="render the six skin posters offline")
    args = parser.parse_args()
    if platform.system() != "Darwin":
        parser.error("the native capture probe requires macOS")
    if not args.skip_build:
        run(
            "cargo", "build", "--offline", "--locked", "--manifest-path", "apps/native/Cargo.toml",
            "--target-dir", str(TARGET), "--example", "workspace_wiring_probe",
        )
    if args.posters_only:
        destination = args.stage_only / "zh" if args.stage_only else ROOT / "assets/shots"
        render_posters(args.skin_dir.resolve(), args.preview.resolve(), destination)
        return
    locales = args.locale or ("zh", "en")
    args.preview.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="readme-capture-", dir=args.preview.resolve()) as temp:
        scratch = Path(temp)
        for locale in locales:
            folder = scratch / locale
            folder.mkdir()
            frames = record(locale, folder, args.skin_dir)
            output = folder / "output"
            encode(frames, output)
            extract_and_validate(output, args.preview / locale)
        for locale in locales:
            if args.stage_only:
                destination = args.stage_only / locale
            else:
                destination = ROOT / "assets/shots" / ("en" if locale == "en" else "")
            destination.mkdir(parents=True, exist_ok=True)
            for file in (scratch / locale / "output").iterdir():
                shutil.copyfile(file, destination / file.name)
            print(f"Saved {locale} assets to {destination}", flush=True)


if __name__ == "__main__":
    main()
