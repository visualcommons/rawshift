# Benchmarks

The Criterion benchmarks live in `crates/rawshift-image/benches/`: `decode`,
`demosaic`, and `pipeline`.

```bash
# What `mise run verify:heavy` runs
mise run bench

# One benchmark, with the hardware HEIC and AVIF decoders compiled in
cargo bench -p rawshift-image --features full --bench decode
```

The hardware HEIC and AVIF benchmarks (feature `hw`) make their input with
`heif-enc` and `avifenc`. They are skipped when a tool is missing or the machine
has no usable hardware decoder.

## Comparing two commits

Times from different machines, or from different days on one machine, are not
comparable. To see what a change costs, such as an update of the gamut crates:

1. Check out both commits side by side and build their benchmarks first, with
   `cargo bench -p rawshift-image --benches --no-run`.
2. Stop everything else on the machine.
3. Run the two sets of binaries in turn, for at least three rounds, and change
   which commit goes first. Drift of the machine then falls on both.
4. Compare the commits within each round, and report the range over the rounds
   next to the median. A difference inside that range is noise.
5. For a small difference, repeat on one core:
   `RAYON_NUM_THREADS=1 taskset -c 6 <benchmark binary> --bench`.

Give both commits the same input files when a decoder is measured. The benchmarks
in the repository decode what their own encoder wrote, so a change of the encoder
changes their input.

## v0.2.0: before and after the gamut upgrade

Measured on 2026-12-26. **Before** is `cf33081`, the last commit before the
upgrade to the 2026-12-25 gamut release (#92). **After** is `5dd94e0`. The
difference is therefore everything merged between the two, not gamut alone.

**Machine.** A KVM virtual machine with 12 virtual CPUs of an AMD Ryzen 7 7800X3D
and 7 GB of memory, without a GPU. Fedora 45, Linux 7.3.10, rustc 1.101.0,
the `bench` profile.

**Noise.** Nothing else ran in the virtual machine, but its host is shared: the
host took up to 26% of the CPU time during a run with 12 threads, and under 1% in
nearly every run on one core. The same binary often varied by 10 to 60%
between rounds with 12 threads. Read a ratio between about 0.8 and 1.25 as no measured change.

Times are medians over the rounds, in milliseconds. The ratio is after divided by
before, as the median and range of the ratios within each round. Every run took 10
samples over one second.

### Codecs, colour, and RAW decoding

A temporary benchmark, not in the repository, ran the same code on both commits. Its
image is a synthetic 1024×1024 gradient with texture and noise. Both commits decoded
the same files, written by the later one. Five rounds ran on one core and four with
12 threads.

| Operation | Before, one core | After, one core | Ratio, one core | Ratio, 12 threads |
|---|---:|---:|---:|---:|
| Decode JPEG | 25.9 | 7.66 | 0.30 (0.28–0.37) | 0.32 (0.29–0.42) |
| Decode PNG | 37.8 | 36.2 | 0.90 (0.83–1.17) | 0.86 (0.76–1.06) |
| Decode WebP, lossy | 19.1 | 21.1 | 0.98 (0.93–1.46) | 0.94 (0.68–1.21) |
| Decode WebP, lossless | 25.9 | 33.6 | 1.30 (1.15–1.45) | 1.20 (0.93–1.45) |
| Decode TIFF, 16-bit, uncompressed | 0.290 | 0.678 | 2.39 (2.09–2.75) | 2.30 (2.13–2.98) |
| Decode TIFF, 16-bit, Deflate | 25.7 | 27.9 | 1.02 (0.99–1.34) | 1.07 (0.69–1.23) |
| Decode TIFF, 8-bit, Deflate | 8.84 | 16.5 | 1.88 (1.60–2.33) | 1.87 (1.15–2.20) |
| Decode TIFF, 16-bit, LZW | 37.0 | 241 | **6.12** (5.41–9.72) | 6.77 (3.61–7.72) |
| Decode AVIF, lossless 4:4:4 | unsupported | 302 | | |
| Decode AVIF, lossy 4:2:0 | unsupported | 107 | | |
| Encode JPEG | 32.2 | 34.3 | 1.01 (0.82–1.36) | 1.07 (0.93–1.26) |
| Encode PNG | 334 | 257 | 0.75 (0.68–0.92) | 0.71 (0.58–0.80) |
| Encode WebP, lossy | 41.8 | 146 | **3.62** (3.35–4.37) | 3.38 (2.89–3.89) |
| Encode WebP, lossless | 211 | 3597 | **17** (one round) | 15 and 21 (two rounds) |
| Encode AVIF, lossless | 86.1 | 125 | 1.45 (1.33–1.60) | 1.47 (1.38–1.78) |
| Lossless JPEG (`rawshift-image-ljpeg`), 2048×2048 | 37.3 | 39.2 | 1.05 (0.88–1.59) | 0.94 (0.79–1.02) |
| Lossless ARW, ILCE-6700, 26 megapixels | 344 | 335 | 0.92 (0.85–1.36) | 0.91 (0.73–0.95) |
| Linear sRGB to sRGB, 12 megapixels | 174 | 515 | **2.77** (2.68–3.78) | 0.49 (0.38–0.61) |
| Display P3 to sRGB, 12 megapixels | unsupported | 493 | | |

Sizes of the files the encoders wrote, in bytes:

| Encoder | Before | After |
|---|---:|---:|
| JPEG | 75968 | 75968 |
| PNG | 4226003 | 4226005 |
| WebP, lossy, quality 75 | 22354 | 12092 |
| WebP, lossless | 607668 | 566872 |
| AVIF, lossless | 1000379 | 873054 |

What is slower, and why:

- **LZW TIFF, 8-bit Deflate TIFF, and uncompressed TIFF**
  ([#132](https://github.com/visualcommons/rawshift/issues/132)). The time is spent in
  gamut-tiff. At `5dd94e0` its LZW decoder allocated memory for every code. That is
  fixed, so the LZW row no longer describes it: see [TIFF decoding](#tiff-decoding).
  The other two are still slower
  ([#168](https://github.com/visualcommons/rawshift/issues/168)). For 8-bit files, most
  of the added time is widening the samples to 16 bits.
- **WebP encoding** ([#131](https://github.com/visualcommons/rawshift/issues/131)).
  gamut-webp 1.0 searches harder by default, and at `5dd94e0` rawshift used that
  default. It has since moved to effort 0, so the WebP encoding rows here no longer
  describe it: see [WebP effort](#webp-effort).
- **Linear sRGB to sRGB** ([#133](https://github.com/visualcommons/rawshift/issues/133)).
  At `5dd94e0` the conversion ran a matrix in double precision for every pixel, on
  every core. It has since moved to a lookup table, so this row no longer describes it:
  see [Linear sRGB to sRGB](#linear-srgb-to-srgb).
- **Lossless AVIF encoding and lossless WebP decoding.** Neither was investigated. The
  AVIF files are 13% smaller.

### Benchmarks in the repository

Three rounds with 12 threads, features `avif,arw`.

| Benchmark | Before | After | Ratio |
|---|---:|---:|---:|
| `jpeg_encode_512x512` | 7.93 | 6.96 | 0.88 (0.70–1.00) |
| `jpeg_decode_512x512` | 6.79 | 1.96 | 0.29 (0.16–0.29) |
| `png_encode_512x512` | 26.6 | 7.04 | 0.26 (0.17–0.28) |
| `png_decode_512x512` | 5.12 | 5.01 | 0.91 (0.75–0.98) |
| `webp_encode_512x512` | 10.8 | 32.2 | 2.98 (1.92–3.03) |
| `webp_decode_512x512` | 5.23 | 4.60 | 0.86 (0.61–0.90) |
| `tiff_encode_512x512` | none | 7.79 | |
| `tiff_decode_512x512` | none | 1.89 | |
| `pixel_get_4000x3000` | 0.088 | 0.055 | 0.73 (0.58–1.03) |
| `raw_image_creation/1000x1000` | 0.0170 | 0.0178 | 1.05 (1.03–1.11) |
| `raw_image_creation/4000x3000` | 0.397 | 0.388 | 0.95 (0.91–1.11) |
| `black_level/1000x1000` | 1.41 | 1.37 | 0.95 (0.94–1.11) |
| `black_level/4000x3000` | 17.2 | 16.6 | 0.96 (0.96–1.02) |
| `white_balance/1000x1000` | 3.24 | 2.94 | 0.91 (0.64–1.00) |
| `white_balance/4000x3000` | 36.9 | 36.8 | 0.97 (0.70–1.05) |
| `color_matrix/1000x1000` | 3.22 | 3.22 | 1.00 (0.70–1.02) |
| `color_matrix/4000x3000` | 38.1 | 38.9 | 1.01 (0.73–1.02) |
| `tone_mapping/1000x1000` | 1.26 | 1.24 | 1.02 (0.52–1.07) |
| `tone_mapping/4000x3000` | 9.83 | 10.4 | 1.00 (0.60–1.09) |

`raw_image_creation/8000x6000` is left out: the allocator hands out untouched zero
pages at that size, so it does not measure throughput.

### WebP effort

`WebpEncodeConfig::effort` is 0 by default in both modes. gamut-webp's own default is
4. These measurements, on the same machine, are why.

The input is the five camera files that `fixtures.json` pins, developed with the default
`ProcessingOptions` and cut to 8 bits. A temporary program, not in the repository, called
gamut-webp 1.0.0 directly in the `test` profile. SSIM is the mean over 8×8 blocks of
luma, against the 8-bit input.

**Lossy: does it encode?** Each whole photograph at qualities 75, 90, 95, and 100.
"Fails" is the error `control partition exceeds the frame tag's 19-bit size field`.

| Photograph | Megapixels | Effort 0 | Effort 1 | Efforts 2 and 3 | Effort 4 |
|---|---:|---|---|---|---|
| `iPhone_12_Pro` | 12 | encodes | encodes | encodes | encodes |
| `ILCE-7M4_DSC06678` | 14 | encodes | encodes | encodes | encodes |
| `ILCE-7M4_DSC06681` | 14 | encodes | encodes | encodes | encodes |
| `_JIC7790` | 26 | encodes | encodes | fails at all four | fails at 95 |
| `_JIC7792` | 26 | encodes | fails at all four | fails at all four | fails at 90, 95, and 100 |

Efforts 5 and 6 were tried on the last two only, and failed at quality 95 on both. A
6000×4000 frame of noise at quality 95 fails at every effort from 1 to 6. Only effort 0
cannot fail this way, so only it can be the default.

**Lossy: what does it cost?** Size in bytes and SSIM at quality 75:

| Photograph | Effort 0 | Effort 1 | Effort 4 | Effort 0 over 4 |
|---|---:|---:|---:|---:|
| `iPhone_12_Pro` | 1508352 (0.9703) | 1179364 (0.9706) | 867888 (0.9694) | 1.74 |
| `ILCE-7M4_DSC06678` | 1847600 (0.9510) | 1469392 (0.9519) | 1087592 (0.9511) | 1.70 |
| `ILCE-7M4_DSC06681` | 2049742 (0.9522) | 1609198 (0.9529) | 1207308 (0.9526) | 1.70 |
| `_JIC7790` | 2798364 (0.9572) | 2390766 (0.9575) | 1836162 (0.9571) | 1.52 |
| `_JIC7792` | 3382556 (0.9554) | fails | 2217446 (0.9551) | 1.53 |

On one core, best of three, effort 0 took 0.94 s and effort 4 took 3.78 s for
`ILCE-7M4_DSC06678`; for `_JIC7790` they took 1.93 s and 6.37 s. Before the upgrade,
with gamut-webp 0.3.1, `_JIC7790` was 2065552 bytes at quality 75 and 7062502 at 95.
At effort 0 it is 2798364 and 11749400. The quality curve changed between the
versions, and the SSIM of the older files was not measured.

**Lossless.** The central 1024×1024 pixels of `_JIC7790` on one core, best of three:

| Effort | Time (ms) | Size (bytes) |
|---:|---:|---:|
| 0 | 341 | 1468324 |
| 1 | 1076 | 1468324 |
| 2 | 1972 | 1468316 |
| 3 | 3756 | 1462244 |
| 4 | 4813 | 1462244 |
| 5 | 5757 | 1412810 |
| 6 | 8243 | 1412810 |

Over the central 2048×2048 pixels of all five photographs, effort 4 saved 0.3 to 0.6%
over effort 0 and effort 6 saved 0.9 to 3.2%. Whole, `_JIC7790` took 7.4 s at effort 0
and 22.7 s at effort 1, for the same size. The synthetic image of the tables above gains
more: 605758 bytes in 348 ms at effort 0, against 566362 in 6805 ms at 4. Before the
upgrade it took 211 ms.

### Linear sRGB to sRGB

`convert_to_srgb` now looks up each sample of a linear sRGB image in a table of all
65536 results. The output is the same as at `5dd94e0`.

Measured on 2026-12-26 on the same machine, with other light work on it. A temporary
program, not in the repository, converted a gradient with noise and took the median of
101 conversions, or 11 at 4000×3000. Five rounds ran on one core and four with 12
threads. **Before** is `cf33081`, **general path** is `eac8ce0`, which converts as
`5dd94e0` does, and **table** is `eac8ce0` with the change for
[#133](https://github.com/visualcommons/rawshift/issues/133). The ratio is table over
before.

| Image | Threads | Before | General path | Table | Ratio |
|---|---:|---:|---:|---:|---:|
| 16×16 | 1 | 0.0034 | 0.115 | 0.0004 | 0.12 (0.05–0.14) |
| 160×120 | 1 | 0.271 | 0.941 | 0.032 | 0.12 (0.10–0.22) |
| 320×240 | 1 | 1.09 | 3.21 | 0.110 | 0.10 (0.07–0.19) |
| 1000×1000 | 1 | 14.4 | 40.8 | 1.40 | 0.09 (0.07–0.14) |
| 4000×3000 | 1 | 188 | 573 | 17.9 | 0.10 (0.07–0.11) |
| 1000×1000 | 12 | 15.1 | 6.87 | 0.548 | 0.04 (0.03–0.10) |
| 4000×3000 | 12 | 184 | 71.8 | 4.09 | 0.02 (0.02–0.02) |

The first conversion in a process also builds the table, which takes about 0.8 ms on
one core. The medians leave that out. It makes a single conversion of an image below
about 0.06 megapixels slower than before.

### TIFF decoding

gamut-tiff no longer allocates memory for every LZW code
([gamut#1389](https://github.com/visualcommons/gamut/issues/1389)). LZW files now decode
as fast as they did with the `tiff` crate, within the noise. 8-bit Deflate and
uncompressed files are still slower
([#168](https://github.com/visualcommons/rawshift/issues/168)).

Measured on 2026-12-26 on the same machine, in the `bench` profile. **Before** is
`cf33081` (`tiff` 0.11.3), **upgrade** is `5dd94e0` (gamut-tiff 2.0.0), and **now** is
`108c78a` (gamut-tiff from gamut `e470288`). A temporary benchmark, not in the
repository, decoded a new synthetic 1024×1024 RGB gradient with texture and noise. All
three commits read the same files, written by `5dd94e0`, and decoded them to the same
pixels. Five rounds ran on one core and four with 12 threads, and the order of the
commits changed between rounds.

**The host was busy.** It took 15 to 51% of the CPU time in the runs on one core, and
16 to 29% with 12 threads. The times are therefore up to about twice those in the tables
above, and the ranges are wide. Read only the ratios, and only the large ones.

One core, medians in milliseconds:

| File | Before | Upgrade | Now | Upgrade over before | Now over before |
|---|---:|---:|---:|---:|---:|
| 16-bit, LZW | 70.6 | 539 | 52.3 | 7.64 (5.55–9.72) | **0.92** (0.73–1.63) |
| 8-bit, Deflate | 17.6 | 29.9 | 28.9 | 1.50 (0.97–2.72) | 1.67 (1.54–2.92) |
| 16-bit, uncompressed | 0.390 | 0.909 | 0.828 | 2.80 (1.66–7.10) | 2.39 (1.88–11.37) |
| 16-bit, Deflate | 47.8 | 43.3 | 54.3 | 0.91 (0.80–1.58) | 0.91 (0.85–1.58) |

12 threads:

| File | Before | Upgrade | Now | Upgrade over before | Now over before |
|---|---:|---:|---:|---:|---:|
| 16-bit, LZW | 62.4 | 603 | 62.7 | 9.38 (7.84–10.59) | **0.95** (0.87–2.04) |
| 8-bit, Deflate | 21.9 | 25.9 | 49.1 | 1.30 (1.06–2.44) | 2.39 (1.18–3.29) |
| 16-bit, uncompressed | 0.470 | 1.45 | 1.17 | 2.73 (1.95–3.42) | 2.88 (1.22–7.09) |
| 16-bit, Deflate | 47.8 | 40.5 | 41.1 | 0.86 (0.66–1.11) | 0.84 (0.73–1.06) |

Every run set `MALLOC_MMAP_THRESHOLD_=1073741824` and
`MALLOC_TRIM_THRESHOLD_=2147483648`, which keep glibc from returning the image buffers
to the system after each decode. The uncompressed row depends on it. With glibc's
defaults, one run took 0.53 ms before, 9.6 ms at the upgrade, and 9.7 ms now, because
gamut-tiff's extra buffers were faulted in again every time.

### Demosaicing: the border colour fixes

#128 corrected the border pixels of `Bilinear` (`98c9256` to `c02452f`), and #129
those of AMaZE, LMMSE, and RCD (`c02452f` to `5dd94e0`).

The benchmark is `crates/rawshift-image/benches/demosaic.rs`. Its input is a
synthetic 14-bit RGGB sensor image: a diagonal gradient from 0 to 8000, with a
white level of 16383. The copies of the file at these three commits have no LMMSE or
RCD, so copy the current one over them before building:

```bash
cargo bench -p rawshift-image --bench demosaic --no-run
RAYON_NUM_THREADS=1 taskset -c 6 <benchmark binary> --bench \
  --sample-size 10 --measurement-time 1 --warm-up-time 1 '[05]00x|000x'
```

Five rounds on one core:

| Algorithm | Size | `98c9256` | `c02452f` | `5dd94e0` | Ratio across its fix |
|---|---|---:|---:|---:|---:|
| Bilinear | 500×500 | 1.60 | 1.71 | 1.75 | 1.06 (0.90–1.11) |
| Bilinear | 1000×1000 | 6.50 | 7.15 | 6.80 | 1.10 (0.74–1.16) |
| Bilinear | 2000×2000 | 26.8 | 29.2 | 28.0 | 1.08 (1.04–1.24) |
| AMaZE | 500×500 | 11.5 | 11.4 | 11.5 | 1.02 (0.96–1.04) |
| AMaZE | 1000×1000 | 45.9 | 46.4 | 44.4 | 0.96 (0.94–1.00) |
| AMaZE | 2000×2000 | 303 | 301 | 286 | 0.92 (0.78–1.02) |
| LMMSE | 500×500 | 9.75 | 9.71 | 9.94 | 1.03 (0.97–1.10) |
| LMMSE | 1000×1000 | 39.6 | 38.6 | 40.5 | 1.01 (0.94–1.26) |
| LMMSE | 2000×2000 | 196 | 194 | 203 | 1.05 (1.00–1.12) |
| RCD | 500×500 | 5.03 | 5.20 | 4.87 | 0.92 (0.90–1.00) |
| RCD | 1000×1000 | 21.9 | 20.5 | 19.9 | 0.96 (0.87–1.08) |
| RCD | 2000×2000 | 113 | 114 | 114 | 1.00 (0.75–1.11) |

The LMMSE and RCD rows were timed before those two were added to the benchmark, and
the code that timed them was not kept. A second set of five rounds therefore ran the
benchmark above at all three commits. The host was busier, and ratios within a round
ranged from 0.45 to 2.06, so the table keeps the first set. The fastest round of the
second set is within 15% of the table for every algorithm, size, and commit except
AMaZE at 2000×2000, which was 9 to 16% faster.

- `Bilinear` became slower on one core: 6 to 10% in the table, and 15 to 19% between
  the fastest rounds of the second set. Both are inside the noise of single rounds,
  but they agree in direction at every size. With 12 threads, 4 megapixels took
  6.9 ms before the fix and 6.7 ms after it. This is the price of a correct border,
  and nothing was changed for it.
- AMaZE, LMMSE, and RCD show no slowdown above the noise on one core. Between the
  fastest rounds of the second set they changed by -4 to +4%. With 12 threads both
  sets were too noisy to tell: the ratios across the fix ranged from 0.8 to 1.7 in
  the first and from 0.5 to 1.7 in the second.

### Not measured

- Every hardware decoder, and so HEIC pixels: the machine has no GPU.
- JPEG XL.
- X-Trans demosaicing.

## Older results

From another machine: the same processor model without a virtual machine, with a
Radeon RX 7900 GPU and Fedora 44. Do not compare them with the tables above.

- Hardware decoding through VAAPI on 2026-07-18, at commit `217c596` in Criterion's
  `--quick` mode: a 512×512 HEIC took 9.20 ms and a 512×512 AVIF 9.48 ms.
- libwebp 0.14.2 against gamut-webp 0.3.1 on 2026-08-05, lossy at quality 75: a
  512×512 image encoded in 7.40 ms against 9.97 ms, and decoded in 0.766 ms against
  4.88 ms. Each decoder read its own encoder's file.
