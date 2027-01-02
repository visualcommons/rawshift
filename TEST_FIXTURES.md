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
(`heif-enc`, see `tests/heic_hw_decode.rs` module docs) because gamut has no HEIC
encoder. The JXL fixture is copied from `crates/rawshift-image/tests/data/jxl/`, because
writing one needs libjxl.

> **After a gamut update:** the JPEG, PNG, WebP, TIFF, and AVIF fixtures are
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
    ├── avif/test_8x8.avif
    ├── jxl/test_8x8.jxl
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
independent decoder. A RAW format joins the `raw-stabilizing` feature once its samples pass.

Every pinned file:

<!-- fixtures:begin (mise run fixtures:docs) -->
| Camera | File | Sensor data | License | Compared with |
| --- | --- | --- | --- | --- |
| Apple iPhone 12 Pro | [`iPhone_12_Pro.DNG`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/apple-iphone-12-pro/v1) | 4032x3024, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS 10D | [`EOS_10D_table2.CRW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-10d/v1) | 3152x2068, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS 5D Mark II | [`EOS_5D_Mark_II_RAW.CR2`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-5d-mark-ii/v1) | 5792x3804, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS 5D Mark II | [`EOS_5D_Mark_II_sRAW1.CR2`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-5d-mark-ii/v1) | 3866x2574, 15 bits | CC0-1.0 | nothing: it is refused, or only its size is checked |
| Canon EOS 80D | [`EOS_80D_RAW.CR2`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-80d/v1) | 6288x4056, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS D30 | [`EOS_D30.CRW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-d30/v1) | 2224x1456, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS M50 | [`EOS_M50_CRAW.CR3`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-m50/v1) | 6288x4056, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS M50 | [`EOS_M50_RAW.CR3`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-m50/v1) | 6288x4056, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS R6 | [`EOS_R6_CRAW_crop.CR3`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-r6/v1) | 3584x2386, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon EOS R6 | [`EOS_R6_RAW.CR3`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-eos-r6/v1) | 5568x3708, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon PowerShot G5 | [`PowerShot_G5.CRW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-powershot-g5/v1) | 2672x1968, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| Canon PowerShot G6 | [`PowerShot_G6.CRW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/canon-canon-powershot-g6/v1) | 3160x2344, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| FUJIFILM X-A1 | [`X-A1_12bit_uncompressed.RAF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/fujifilm-x-a1/v1) | 5120x3288, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| FUJIFILM X-T2 | [`X-T2_lossless.RAF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/fujifilm-x-t2/v1) | 6048x4038, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| FUJIFILM X-T2 | [`X-T2_uncompressed.RAF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/fujifilm-x-t2/v1) | 6160x4032, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| FUJIFILM X-T4 | [`X-T4_lossless.RAF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/fujifilm-x-t4/v1) | 6384x4182, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| FUJIFILM X-T4 | [`X-T4_lossy.RAF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/fujifilm-x-t4/v1) | 6384x4182, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON D300 | [`D300_12bit_lossless.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-d300/v1) | 4352x2868, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON D300 | [`D300_12bit_lossy.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-d300/v1) | 4352x2868, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON D300 | [`D300_12bit_uncompressed.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-d300/v1) | 4352x2868, 12 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON D300 | [`D300_14bit_lossless.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-d300/v1) | 4352x2868, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON D300 | [`D300_14bit_lossy.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-d300/v1) | 4352x2868, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON D300 | [`D300_14bit_uncompressed.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-d300/v1) | 4352x2868, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON Z 6 | [`Z_6_14bit_lossless.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-z-6/v1) | 6064x4040, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| NIKON Z 6 | [`Z_6_14bit_uncompressed.NEF`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/nikon-corporation-nikon-z-6/v1) | 6064x4040, 14 bits | CC0-1.0 | LibRaw 0.22.3 |
| samsung SM-S901E | [`SM-S901E_JXL.DNG`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/samsung-sm-s901e/v1) | 4000x3000, 16 bits | CC0-1.0 | libjxl djxl 0.11.2 |
| SONY ILCE-6700 | [`_JIC7790.ARW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/sony-ilce-6700/v2) | 6656x4608, 14 bits | CC0-1.0 | LibRaw 0.22.2 |
| SONY ILCE-6700 | [`_JIC7792.ARW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/sony-ilce-6700/v2) | 6656x4608, 14 bits | CC0-1.0 | LibRaw 0.22.2 |
| SONY ILCE-7M4 | [`ILCE-7M4_DSC06678.ARW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/sony-ilce-7m4/v1) | 4736x3132, 14 bits | CC0-1.0 | LibRaw 0.22.2 |
| SONY ILCE-7M4 | [`ILCE-7M4_DSC06681.ARW`](https://github.com/visualcommons/rawshift-test-fixtures/releases/tag/device/sony-ilce-7m4/v1) | 4736x3132, 14 bits | CC0-1.0 | LibRaw 0.22.2 |
<!-- fixtures:end -->

CI decodes all of them on Linux, macOS, and Windows. The
[compatibility page](https://visualcommons.github.io/rawshift/) shows the result of each file on
each platform, and [compat/README.md](compat/README.md) how to add a machine.

**No HEIC is pinned yet.** Real iPhone files were checked by hand:
[docs/SUPPORT.md](docs/SUPPORT.md#iphone-heic) lists them.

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
| AVIF   | Complete | EXIF + ICC + XMP                    |
| JXL    | Complete | EXIF + ICC + XMP                    |
| HEIC   | By hand  | None. `heif-enc` writes the file, and CI has none; `heic_libav_decode` builds its own |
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
- [ ] An original HEIC from an iPhone 16 or later that is CC0 or CC-BY
- [ ] DNG with JPEG XL data from an iPhone 16 or later (ProRAW) — the published ProRAW
      sample is lossless JPEG, and the JPEG XL one is from a Samsung SM-S901E
- [ ] NEF and RAF storage variants without a sample
      ([#177](https://github.com/visualcommons/rawshift/issues/177))
- [ ] JXL fixture decode test — `standard_decode_fixtures` has no JXL case yet
      (decode itself is covered by `tests/jxl_colour.rs`)
- [ ] TIFF metadata — library reads EXIF from TIFF but no metadata is embedded
      in the TIFF test fixture (`tests/standard_metadata.rs` covers a file that
      gamut wrote)

### Metadata coverage gaps
- [ ] IPTC metadata — read from TIFF only, as raw bytes (`iptc_raw`); no other
      format reads it
- [ ] EXIF and XMP from JXL — rawshift reads only the ICC profile of a JXL.
      gamut-jxl 1.0 can read the `Exif` and `xml ` boxes
      (`JxlDecoder::metadata`), but rawshift does not call it yet
- [ ] XMP content — tests check that a packet is found in AVIF, JPEG, PNG, TIFF, and
      WebP, on files that gamut wrote
- [ ] Custom ICC profiles — tests decode Adobe RGB and Display P3 profiles, but
      they are built by gamut-icc or by hand; no camera or phone file is used
- [ ] Metadata loss detection — no tests verify what metadata is lost per format
