# Test Data & Fixtures

This document explains how rawshift's image-driven integration tests work,
how to get test data, and how to add new test images.

## Overview

Real RAW test images and their reference sidecar files live in a **separate repo**:

> **[visualcommons/rawshift-test-fixtures](https://github.com/visualcommons/rawshift-test-fixtures)**

Each camera device (Make/Model) is independently versioned and released as a
tarball via GitHub Releases. This repo pins a version and a sha256 for each device
in `fixtures.json` and fetches only the devices it needs. The repo is public, so
fetching needs no account or token.

Standard-format fixtures (JPEG, PNG, GIF, TIFF, WebP, SVG, AVIF, JXL) are
generated locally by `examples/generate_test_fixtures.rs` with full EXIF, ICC,
and XMP metadata embedded. The HEIC fixture is generated with external tools
(`heif-enc`, see `tests/heic_hw_decode.rs` module docs) because rawshift is
deliberately HEIC decode-only.

> **After a gamut update:** the JPEG, PNG, WebP, TIFF, AVIF, and JXL fixtures are
> written by gamut encoders, whose output bytes change between releases. Re-run
> `mise run fixtures:generate` to refresh them. The `expected.json` ground truth
> does not depend on the encoded bytes and stays valid.

---

## Getting Test Data (Contributors)

```bash
# Download + extract all pinned device fixtures
mise run fixtures:fetch

# Also generate the tiny synthetic standard-format images
mise run fixtures     # fixtures:fetch + fixtures:generate

# Fetch a specific device only
mise run fixtures:fetch sony-ilce-6700
```

Or manually:
```bash
bash scripts/fetch_test_fixtures.sh
cargo run -p rawshift-image --example generate_test_fixtures
```

### The shared cache

A tarball is unpacked once, into `~/.cache/rawshift-fixtures/<sha256>/`, and
`test_data/` and `test_fixtures/` link into it. Every checkout and worktree on the
machine shares that cache. Set `RAWSHIFT_FIXTURES_CACHE` to put it elsewhere.

- A pin that is already cached needs no network.
- A download that fails, or whose sha256 differs from the pin, is an error.
- A tarball listed in the fixtures repository's `withdrawn.json` is deleted from
  the cache and refused. Each run refreshes the list; offline, the last one seen
  applies. Nothing is downloaded while the list cannot be read.
- Where Git Bash cannot create symlinks on Windows, the files are copied.

---

## Directory Structure

### `test_data/` (local, gitignored)

```
test_data/
├── <Make>/                         # RAW formats (from fixtures repo)
│   └── <Model>/                    # link into the shared cache
│       └── <Filename>.<Ext>
└── standard/                       # Standard formats (synthetic)
    ├── jpeg/test_8x8.jpg
    ├── png/test_8x8.png
    ├── gif/test_4x4.gif
    ├── tiff/test_8x8.tiff
    ├── webp/test_8x8.webp
    ├── svg/test_8x8.svg
    ├── avif/test_8x8.avif         # (with avif-encode feature)
    ├── jxl/test_8x8.jxl           # (with jxl-encode feature)
    └── heic/test_64x64.heic       # (external: heif-enc, see tests/heic_hw_decode.rs)
```

### `test_fixtures/` (local, gitignored)

```
test_fixtures/
├── <Make>/                         # RAW format fixtures
│   └── <Model>/                    # link into the shared cache
│       └── <Filename>/
│           ├── expected.json         # Source-of-truth for Rust tests
│           ├── exiftool.json         # Full `exiftool -j -g -struct` output
│           ├── file_identify.txt     # `file --mime-type --mime-encoding` output
│           ├── libraw_identify.txt   # `raw-identify -v` output (if available)
│           └── dcraw_identify.txt    # `dcraw -i -v` output (if available)
└── standard/
    └── <format>/
        └── expected.json             # Ground truth (dimensions, channels, metadata)
```

### `fixtures.json` (committed, project root)

Pins which device versions to fetch, and what each tarball must hash to:
```json
{
  "repo": "visualcommons/rawshift-test-fixtures",
  "devices": {
    "sony-ilce-6700": {
      "version": 2,
      "sha256": "63fa052f…",
      "make": "SONY",
      "model": "ILCE-6700"
    }
  }
}
```

### Standard fixture `expected.json` format

Formats with metadata (JPEG, PNG, WebP, AVIF) include a `metadata` block:
```json
{
  "format": "JPEG",
  "file_name": "test_8x8.jpg",
  "width": 8, "height": 8,
  "channels": 3, "bit_depth_output": 16,
  "metadata": {
    "make": "rawshift-test",
    "model": "Synthetic-v1",
    "iso": 200,
    "focal_length_num": 50,
    "datetime_original": "2025:01:15 10:30:00",
    "has_icc": true,
    "has_xmp": true
  }
}
```

The GIF and SVG fixtures omit the `metadata` block because rawshift reads no
metadata from those formats. The TIFF and JXL ones omit it because the generator
does not write it (see [Metadata coverage gaps](#metadata-coverage-gaps)).

---

## Test Coverage

See which decoders have test data and which test aspects are covered:

```bash
mise run coverage-report
# or:
python3 scripts/test_coverage_report.py
```

---

## Camera RAW Formats

[docs/SUPPORT.md](docs/SUPPORT.md#camera-raw) lists each supported storage variant and the
sample that proves it. `raw_decode_fixtures` compares the decoded samples with the
`decoded` block of `expected.json`: the size and the sha256 of the samples, from an
independent decoder. A RAW format leaves the `raw-incomplete` feature once its samples pass.

| Family | Pinned devices |
|--------|----------------|
| ARW    | Sony ILCE-6700, ILCE-7M4 |
| CR2    | Canon EOS 5D Mark II, EOS 80D |
| CR3    | Canon EOS M50, EOS R6 (detection and metadata) |
| CRW    | Canon EOS D30, EOS 10D, PowerShot G5, PowerShot G6 (detection and metadata) |
| DNG    | Apple iPhone 12 Pro, Samsung SM-S901E |
| NEF    | Nikon D300, Z 6 |
| RAF    | Fujifilm X-A1, X-T2, X-T4 |

---

## Standard Formats

| Format | Status   | Metadata Embedded                   |
|--------|----------|-------------------------------------|
| JPEG   | Complete | EXIF + ICC + XMP                    |
| PNG    | Complete | EXIF + ICC + XMP                    |
| WebP   | Complete | EXIF + ICC + XMP                    |
| GIF    | Complete | None (format limitation)            |
| TIFF   | Complete | None (the fixture carries no blocks) |
| SVG    | Complete | None (not raster metadata)          |
| AVIF   | Feature  | EXIF + ICC + XMP (`avif-encode`)    |
| JXL    | Feature  | EXIF + ICC + XMP (`jxl-encode`)     |
| HEIC   | Feature  | Read-only EXIF/ICC/XMP (`heic`)     |
| APV    | N/A      | Detection only (no decode)          |

---

## Adding New RAW Test Images

See the [rawshift-test-fixtures README](https://github.com/visualcommons/rawshift-test-fixtures)
for the full workflow. Summary:

1. Source a CC0-licensed sample from **raw.pixls.us** or **DPReview**
2. In the fixtures repo: `bash ingest.sh /path/to/file.ARW`
3. Review `expected.json`, commit, then `bash pack.sh <device-slug>`
4. In this repo: add the device to `fixtures.json` with its version and the
   sha256 that `pack.sh` recorded in `devices.json`
5. Run `bash scripts/fetch_test_fixtures.sh <device-slug>` to verify

---

## Running Fixture Tests

```bash
# Full test suite (fetches fixtures + generates standard ones first)
mise run test

# Individual test files
cargo test --features=experimental --test raw_decode_fixtures
cargo test --test standard_decode_fixtures
cargo test --features=arw --test ifd_decoder_tests
cargo test --features=dng --test dng_check
cargo test --features=heic --test heic_aux

# Hardware decode (compiled with `hw`; skips gracefully without a decoder).
# Prefer the mise task: it also runs the backend's own device tests and
# prints what was actually exercised, which matters because these tests skip
# silently when no hardware decoder is present.
mise run test:hw

# ...or the end-to-end half on its own. Not `full`: the HEIC tests skip with its `libav`.
cargo test -p rawshift-image --features heic,avif,hw --test heic_hw_decode --test avif_hw_decode

# With specific features
cargo test --features=full
```

The pre-migration `tiff_parser_tests` suite died with the in-repo binrw TIFF
parser (rawshift#21) — IFD structure walking is now gamut-ifd, exercised by
`ifd_decoder_tests` and `dng_check`; its malformed-input corpus was
contributed upstream (visualcommons/gamut#262, #264).

A plain `cargo test` skips the tests whose fixture files are missing. The mise
tasks `test` and `test:default`, which CI runs, set `RAWSHIFT_REQUIRE_FIXTURES`:
a missing file that `fixtures.json` pins then fails its test. Each file a RAW test
opens is logged as `opened fixture <path>`.

---

## TODO

### Infrastructure
- [ ] End-to-end validation: pack → upload → fetch → test cycle

### Test data gaps
- [ ] DNG with JPEG XL data from an iPhone 16 or later (ProRAW) — the published ProRAW
      sample is lossless JPEG, and the JPEG XL one is from a Samsung SM-S901E
- [ ] NEF and RAF storage variants without a sample
      ([#177](https://github.com/visualcommons/rawshift/issues/177))
- [ ] JXL fixture decode test — generator (gated behind `jxl-encode`) writes
      `test_8x8.jxl` and its `expected.json`, but `standard_decode_fixtures`
      has no JXL case yet (decode itself is covered by the
      `export_format_tests` round-trips)
- [ ] TIFF metadata — library reads EXIF from TIFF but no metadata is embedded
      in the TIFF test fixture (the round trip through rawshift's own encoder is
      covered by `export_format_tests`)

### Metadata coverage gaps
- [ ] IPTC metadata — read from TIFF only, as raw bytes (`iptc_raw`); no other
      format reads it, and no encoder writes it
- [ ] EXIF and XMP from JXL — rawshift reads only the ICC profile of a JXL.
      gamut-jxl 1.0 can read the `Exif` and `xml ` boxes
      (`JxlDecoder::metadata`), but rawshift does not call it yet
- [ ] XMP round-trip — tests read the packet back from AVIF, JPEG, TIFF, and
      WebP (WebP only that one is present); the PNG export test only looks for the
      written chunk
- [ ] Custom ICC profiles — tests decode Adobe RGB and Display P3 profiles, but
      they are built by gamut-icc or by hand; no camera or phone file is used
- [ ] Metadata loss detection — no tests verify what metadata is lost per format
