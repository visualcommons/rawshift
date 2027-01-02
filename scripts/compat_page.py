#!/usr/bin/env python3
"""Joins the sample files and the compatibility reports into one overview.

    python3 scripts/compat_page.py page OUT_DIR [RUNS_DIR ...]   the web page and database.json
    python3 scripts/compat_page.py table [--check]               the table in TEST_FIXTURES.md

Both read the fixtures that `mise run fixtures:fetch` links. See compat/README.md.
"""

import json
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCUMENT = ROOT / "TEST_FIXTURES.md"
BEGIN = "<!-- fixtures:begin (mise run fixtures:docs) -->"
END = "<!-- fixtures:end -->"
STATUSES = {"exact", "decoded", "mismatch", "unsupported", "error"}


def load(path):
    return json.loads(path.read_text(encoding="utf-8"))


def camera_name(make, model):
    """Make and model, without a make that the model repeats."""
    return model if model.split()[0].lower() == make.split()[0].lower() else f"{make} {model}"


def pinned_samples():
    """One entry for each file of each device in fixtures.json."""
    manifest = load(ROOT / "fixtures.json")
    samples = []
    for slug, device in sorted(manifest["devices"].items()):
        place = Path(device["make"]) / device["model"]
        directory = ROOT / "test_fixtures" / place
        if not directory.is_dir():
            sys.exit(f"{slug}: {directory} is missing (mise run fixtures:fetch)")
        for sidecars in sorted(directory.iterdir()):
            expected = load(sidecars / "expected.json")
            provenance = load(sidecars / "provenance.json")
            frame = expected["primary_raw_frame"]
            camera = expected["camera_info"]
            samples.append({
                "sha256": provenance["sha256"],
                "file": expected["file_name"],
                "camera": camera_name(camera["make"], camera["model"]),
                "format": expected["file_name"].rsplit(".", 1)[1].upper(),
                "variant": f"{frame['width']}x{frame['height']}, {frame['bit_depth']} bits",
                "license": provenance["license"],
                "source_url": provenance.get("source_url"),
                "release": f"https://github.com/{manifest['repo']}/releases/tag/"
                           f"device/{slug}/v{device['version']}",
                "compared_with": (expected.get("decoded") or {}).get("decoder"),
            })
    return samples


def all_samples():
    """The pinned files, and then those that compat/samples.json only lists."""
    listed = load(ROOT / "compat" / "samples.json")["samples"]
    samples = pinned_samples()
    for sample in samples:
        extra = listed.pop(sample["sha256"], None)
        if extra:
            sample["compared_with"] = extra["decoded"]["decoder"]
    for sha256, sample in listed.items():
        if "file" not in sample:
            sys.exit(f"compat/samples.json: {sha256} is not pinned, and has no file name")
        samples.append({
            "sha256": sha256,
            "file": sample["file"],
            "camera": sample["camera"],
            "format": sample["file"].rsplit(".", 1)[1].upper(),
            "variant": sample["variant"],
            "license": sample["license"],
            "source_url": sample["source_url"],
            "release": None,
            "compared_with": sample["decoded"]["decoder"],
        })
    return samples


def platform(run):
    """The name of a column: the system, what decodes HEVC there, and the device."""
    system = {"linux": "Linux", "macos": "macOS", "windows": "Windows"}.get(run["os"], run["os"])
    decoder = run["hevc_decoder"]
    if decoder.startswith("FFmpeg, libavcodec "):
        decoder = f"FFmpeg {int(decoder.split()[2].split('.')[0]) - 54}"
    elif decoder.startswith("none: built without"):
        decoder = "no HEVC decoder in the build"
    elif decoder.startswith("none"):
        decoder = "no HEVC decoder found"
    parts = [f"{system} {run['arch']}", decoder, run["device"]]
    return ", ".join(part for part in parts if part)


def columns(directories):
    """The latest run of each platform."""
    latest = {}
    for directory in directories:
        for path in sorted(Path(directory).rglob("*.json")):
            run = load(path)
            if run.get("schema") != 1:
                sys.exit(f"{path}: not a report of this version")
            unknown = {result["status"] for result in run["results"]} - STATUSES
            if unknown:
                sys.exit(f"{path}: unknown status {unknown}")
            if ROOT / "compat" / "runs" in path.resolve().parents and not run["device"]:
                sys.exit(f"{path}: no device, so a run of CI could replace it (--device)")
            name = platform(run)
            if name not in latest or latest[name]["finished_at"] < run["finished_at"]:
                latest[name] = run
    return [
        {
            "name": name,
            "commit": run["commit"],
            "modified": bool(run["modified"]),
            "finished_at": run["finished_at"],
            "hevc_decoder": run["hevc_decoder"],
            "results": {
                result["sha256"]: {"status": result["status"], "detail": result["detail"]}
                for result in run["results"] if "sha256" in result
            },
        }
        for name, run in sorted(latest.items())
    ]


def write_page(out, directories):
    database = {"samples": all_samples(), "platforms": columns(directories)}
    out.mkdir(parents=True, exist_ok=True)
    (out / "database.json").write_text(json.dumps(database, indent=1) + "\n", encoding="utf-8")
    shutil.copyfile(ROOT / "compat" / "index.html", out / "index.html")
    print(f"{len(database['samples'])} samples, {len(database['platforms'])} platforms: {out}")


def table():
    lines = ["| Camera | File | Sensor data | License | Compared with |",
             "| --- | --- | --- | --- | --- |"]
    for sample in all_samples():
        if sample["release"]:
            lines.append(
                f"| {sample['camera']} | [`{sample['file']}`]({sample['release']}) "
                f"| {sample['variant']} | {sample['license']} "
                f"| {sample['compared_with'] or 'nothing: it is refused, or only its size is checked'} |")
    return "\n".join(lines)


def write_table(check):
    text = DOCUMENT.read_text(encoding="utf-8")
    before, rest = text.split(BEGIN)
    _, after = rest.split(END)
    updated = f"{before}{BEGIN}\n{table()}\n{END}{after}"
    if check and updated != text:
        sys.exit("TEST_FIXTURES.md is out of date: run `mise run fixtures:docs`")
    if not check:
        DOCUMENT.write_text(updated, encoding="utf-8")


def main(arguments):
    match arguments:
        case ["page", out, *directories]:
            write_page(Path(out), directories or [ROOT / "compat" / "runs"])
        case ["table"]:
            write_table(check=False)
        case ["table", "--check"]:
            write_table(check=True)
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
