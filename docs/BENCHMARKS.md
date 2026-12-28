# Benchmarks

> rawshift no longer encodes, so the encode rows and the `*_encode_*` benchmarks here are
> a record of removed code.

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
  gamut-tiff. At `5dd94e0` its LZW decoder allocated memory for every code, its strips
  were copied more than once, and it widened 8-bit samples to 16 bits slowly. All three
  are fixed, so these rows no longer describe it: see [TIFF decoding](#tiff-decoding).
  The uncompressed row also understates the slowdown at `5dd94e0`. Measured again on
  2026-12-28 with glibc's default allocator settings, 16-bit took about 22 times as long
  as before. 8-bit, which has no row, took about 30 times as long (6.9 ms against
  0.22 ms).
- **WebP encoding** ([#131](https://github.com/visualcommons/rawshift/issues/131)).
  gamut-webp 1.0 searches harder by default, and at `5dd94e0` rawshift used that
  default. Its lossless default has since moved to effort 0, and gamut-webp has changed,
  so the WebP encoding rows here no longer describe it: see [WebP effort](#webp-effort).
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

`WebpEncodeConfig::effort` is 4 by default for lossy, as in gamut-webp, and 0 for
lossless. These measurements are why.

Measured on 2026-12-26 on the same machine, with other work on it, with gamut-webp from
gamut `e470288`. The input is the five camera files that `fixtures.json` pins, developed
with the default `ProcessingOptions` and cut to 8 bits. A temporary program, not in the
repository, called gamut-webp directly in the `test` profile. SSIM is the mean over 8×8
blocks of luma, against the 8-bit input.

**Lossy: does it encode?** Yes, at every effort. With gamut-webp 1.0.0, both photographs
of 26 megapixels failed at quality 95 and effort 4, and a 6000×4000 frame of noise failed
at quality 95 and every effort from 1 to 6
([gamut#1390](https://github.com/visualcommons/gamut/issues/1390)). Now all five whole
photographs encode at qualities 75, 90, 95, and 100 and efforts 0 to 6, and the noise does
at quality 95 and efforts 0 to 6.

**Lossy: what does it cost?** Size in bytes and SSIM at quality 75. Effort 5 wrote files
of the same size as effort 4 at every quality.

| Photograph | Effort 0 | Effort 1 | Effort 3 | Effort 4 | Effort 6 | Effort 4 over 0 |
|---|---:|---:|---:|---:|---:|---:|
| `iPhone_12_Pro` | 1508352 (0.9705) | 1179364 (0.9708) | 1018024 (0.9697) | 867888 (0.9696) | 821256 (0.9686) | 0.58 |
| `ILCE-7M4_DSC06678` | 1847600 (0.9511) | 1469392 (0.9520) | 1354172 (0.9533) | 1087592 (0.9513) | 1063838 (0.9513) | 0.59 |
| `ILCE-7M4_DSC06681` | 2049742 (0.9523) | 1609198 (0.9530) | 1482890 (0.9538) | 1207308 (0.9529) | 1172600 (0.9524) | 0.59 |
| `_JIC7790` | 2798364 (0.9574) | 2390766 (0.9576) | 2266526 (0.9593) | 1836162 (0.9574) | 1800926 (0.9576) | 0.66 |
| `_JIC7792` | 3382556 (0.9555) | 2961308 (0.9553) | 2667122 (0.9553) | 2217446 (0.9552) | 2174422 (0.9551) | 0.66 |

And at quality 95, where the encoder now replaces some prediction modes of the last two:

| Photograph | Effort 0 | Effort 1 | Effort 3 | Effort 4 | Effort 6 | Effort 4 over 0 |
|---|---:|---:|---:|---:|---:|---:|
| `iPhone_12_Pro` | 6260172 (0.9904) | 4883348 (0.9904) | 3400580 (0.9898) | 3023932 (0.9910) | 2837668 (0.9906) | 0.48 |
| `ILCE-7M4_DSC06678` | 7890892 (0.9881) | 6313986 (0.9879) | 4846580 (0.9876) | 4419334 (0.9896) | 4156776 (0.9889) | 0.56 |
| `ILCE-7M4_DSC06681` | 8150306 (0.9871) | 6376992 (0.9869) | 5037250 (0.9881) | 4607902 (0.9901) | 4348450 (0.9894) | 0.57 |
| `_JIC7790` | 11749400 (0.9891) | 9688396 (0.9891) | 7535818 (0.9888) | 6917916 (0.9905) | 6532488 (0.9901) | 0.59 |
| `_JIC7792` | 13252598 (0.9896) | 10759886 (0.9894) | 8429064 (0.9903) | 7669266 (0.9916) | 7341960 (0.9914) | 0.58 |

Time in seconds on one core, best of three:

| Photograph | Quality | Effort 0 | Effort 1 | Effort 3 | Effort 4 | Effort 6 |
|---|---:|---:|---:|---:|---:|---:|
| `ILCE-7M4_DSC06678` | 75 | 1.21 | 1.59 | 1.23 | 4.30 | 6.13 |
| `ILCE-7M4_DSC06678` | 95 | 2.35 | 2.21 | 2.44 | 6.12 | 10.2 |
| `_JIC7790` | 75 | 2.85 | 2.92 | 5.71 | 11.4 | 12.1 |
| `_JIC7790` | 95 | 3.91 | 4.16 | 6.38 | 16.6 | 24.9 |

Other work ran on the machine, so read only the large differences. Another run of the
first row took up to about twice as long.

Effort 4 is the default because it saves 34 to 42% over effort 0 at quality 75, and 41 to
52% at 95, for a similar SSIM. Files of effort 3 are 17 to 25% larger at quality 75.
Effort 6 saves another 2 to 6%.

Before the upgrade, with gamut-webp 0.3.1, `_JIC7790` was 2065552 bytes at quality 75 and
7062502 at 95. At effort 4 it is 1836162 and 6917916. The quality curve changed between
the versions, and the SSIM of the older files was not measured.

**Lossless.** The central 1024×1024 pixels of `_JIC7790` on one core, best of three:

| Effort | Time (ms) | Size (bytes) |
|---:|---:|---:|
| 0 | 222 | 1468306 |
| 1 | 1321 | 1463926 |
| 2 | 3244 | 1453662 |
| 3 | 5393 | 1453662 |
| 4 | 8555 | 1428202 |
| 5 | 11927 | 1412794 |
| 6 | 18609 | 1412794 |

Over the central 1024×1024 pixels of all five photographs, effort 4 saved 1.5 to 2.7%
over effort 0 on the Sony files and 6.1% on `iPhone_12_Pro`, and effort 6 saved 2.8 to
7.4%. Effort 4 took more than 20 times as long as effort 0 on every one, so 0 stays the
default.

The synthetic image of the tables above gained more with gamut-webp 1.0.0: 605758 bytes in
348 ms at effort 0, against 566362 in 6805 ms at 4. It was not measured again.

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

8-bit Deflate files decode as fast as they did with the `tiff` crate, and 16-bit
uncompressed ones faster. gamut-tiff now decodes strips straight into the page and widens
8-bit samples to 16 bits in one step
([gamut#1401](https://github.com/visualcommons/gamut/issues/1401)). It had already stopped
allocating memory for every LZW code
([gamut#1389](https://github.com/visualcommons/gamut/issues/1389)). 8-bit uncompressed
files are the one kind measured here that still takes longer: 0.03 to 0.05 ms more per
megapixel.

Measured on 2026-12-28 on the same machine, in the `bench` profile. **Before** is
`cf33081` (`tiff` 0.11.3), **old pin** is `09f85d1` (gamut `e470288`), and **new pin** is
that commit with gamut `da2b7b92`. A temporary program, not in the repository, called
`decode_standard_image` on a synthetic 1024×1024 RGB gradient with texture and noise. All
three read the same files, written once by gamut-tiff in strips of at most 8 KiB, and
decoded them to the same pixels. Each file and commit had a process of its own in each of
five rounds, for 0.6 s after a warm-up, and the order of the commits changed between
rounds. Nothing else ran, and the host took under 2% of the busy CPU time.

The allocator is glibc 2.44's malloc, with its default settings. Medians in milliseconds,
each with its range over the rounds. The ratios are taken within each round.

One core:

| File | Before | Old pin | New pin | Old pin over before | New pin over before |
|---|---:|---:|---:|---:|---:|
| 8-bit, Deflate | 12.3 (12.1–13.2) | 19.3 (18.9–20.3) | 12.5 (12.3–13.1) | 1.55 (1.53–1.61) | **1.01** (1.00–1.02) |
| 16-bit, uncompressed | 0.220 (0.216–0.224) | 4.83 (4.72–5.28) | 0.137 (0.133–0.142) | 21.9 (21.7–23.6) | **0.63** (0.61–0.64) |
| 8-bit, uncompressed | 0.211 (0.209–0.218) | 6.77 (6.67–7.10) | 0.241 (0.234–0.250) | 32.2 (31.9–32.6) | 1.14 (1.12–1.17) |
| 16-bit, Deflate | 21.5 (20.7–22.7) | 26.4 (25.4–28.1) | 21.3 (20.7–22.2) | 1.23 (1.22–1.24) | 1.00 (0.98–1.00) |
| 16-bit, LZW | 39.0 (37.8–40.4) | 32.6 (31.6–36.4) | 28.7 (28.5–29.4) | 0.83 (0.81–0.93) | 0.74 (0.71–0.77) |

12 threads:

| File | Before | Old pin | New pin | Old pin over before | New pin over before |
|---|---:|---:|---:|---:|---:|
| 8-bit, Deflate | 12.5 (12.1–12.9) | 19.1 (18.8–19.5) | 12.6 (12.2–12.9) | 1.54 (1.50–1.57) | **1.00** (0.99–1.02) |
| 16-bit, uncompressed | 0.219 (0.217–0.221) | 4.82 (4.69–4.94) | 0.137 (0.136–0.139) | 22.2 (21.6–22.4) | **0.63** (0.62–0.63) |
| 8-bit, uncompressed | 0.212 (0.210–0.213) | 6.77 (6.69–6.89) | 0.238 (0.228–0.243) | 31.9 (31.7–32.5) | 1.11 (1.08–1.16) |
| 16-bit, Deflate | 21.7 (20.8–22.2) | 26.0 (25.4–27.5) | 21.1 (20.6–22.1) | 1.23 (1.17–1.27) | 0.99 (0.95–1.02) |
| 16-bit, LZW | 39.1 (37.5–40.0) | 33.2 (31.6–34.5) | 30.5 (28.6–31.3) | 0.86 (0.84–0.88) | 0.77 (0.76–0.80) |

The new pin no longer depends much on the allocator's settings. The same five rounds ran
again with `MALLOC_MMAP_THRESHOLD_=1073741824` and
`MALLOC_TRIM_THRESHOLD_=2147483648`, which keep glibc from returning the image buffers to
the system after each decode. In these rows they changed only the old pin's 16-bit
uncompressed time much. With them, the new pin took 0.98 to 0.99 of the time before for
16-bit Deflate, and 0.76 to 0.77 for LZW.

| File | Threads | Before | Old pin | New pin | Old pin over before | New pin over before |
|---|---:|---:|---:|---:|---:|---:|
| 8-bit, Deflate | 1 | 12.2 (12.1–13.2) | 18.9 (18.7–19.8) | 12.4 (12.2–13.7) | 1.54 (1.51–1.55) | 1.01 (1.01–1.04) |
| 8-bit, Deflate | 12 | 13.2 (12.0–13.3) | 20.1 (18.8–20.3) | 13.2 (12.3–13.4) | 1.53 (1.51–1.56) | 1.00 (0.99–1.02) |
| 16-bit, uncompressed | 1 | 0.216 (0.209–0.223) | 0.529 (0.522–0.543) | 0.137 (0.133–0.139) | 2.44 (2.42–2.53) | 0.64 (0.61–0.65) |
| 16-bit, uncompressed | 12 | 0.228 (0.206–0.229) | 0.543 (0.510–0.555) | 0.141 (0.130–0.144) | 2.44 (2.37–2.48) | 0.63 (0.62–0.63) |
| 8-bit, uncompressed | 1 | 0.211 (0.209–0.212) | 6.71 (6.69–6.86) | 0.253 (0.247–0.262) | 31.9 (31.7–32.4) | 1.20 (1.18–1.23) |
| 8-bit, uncompressed | 12 | 0.213 (0.203–0.218) | 7.08 (6.77–7.09) | 0.260 (0.240–0.269) | 33.0 (32.5–33.4) | 1.21 (1.19–1.27) |

#### With the old pin, on a busy host

The first measurement of the old pin, kept for its column at the upgrade. Measured on
2026-12-26 on the same machine, in the `bench` profile. **Before** is
`cf33081` (`tiff` 0.11.3), **upgrade** is `5dd94e0` (gamut-tiff 2.0.0), and **old pin** is
`108c78a` (gamut-tiff from gamut `e470288`). A temporary benchmark, not in the
repository, decoded another synthetic 1024×1024 RGB gradient with texture and noise. All
three commits read the same files, written by `5dd94e0`, and decoded them to the same
pixels. Five rounds ran on one core and four with 12 threads, and the order of the
commits changed between rounds.

**The host was busy.** It took 15 to 51% of the CPU time in the runs on one core, and
16 to 29% with 12 threads. The times are therefore up to about twice those in the tables
above, and the ranges are wide. Read only the ratios, and only the large ones.

One core, medians in milliseconds:

| File | Before | Upgrade | Old pin | Upgrade over before | Old pin over before |
|---|---:|---:|---:|---:|---:|
| 16-bit, LZW | 70.6 | 539 | 52.3 | 7.64 (5.55–9.72) | **0.92** (0.73–1.63) |
| 8-bit, Deflate | 17.6 | 29.9 | 28.9 | 1.50 (0.97–2.72) | 1.67 (1.54–2.92) |
| 16-bit, uncompressed | 0.390 | 0.909 | 0.828 | 2.80 (1.66–7.10) | 2.39 (1.88–11.37) |
| 16-bit, Deflate | 47.8 | 43.3 | 54.3 | 0.91 (0.80–1.58) | 0.91 (0.85–1.58) |

12 threads:

| File | Before | Upgrade | Old pin | Upgrade over before | Old pin over before |
|---|---:|---:|---:|---:|---:|
| 16-bit, LZW | 62.4 | 603 | 62.7 | 9.38 (7.84–10.59) | **0.95** (0.87–2.04) |
| 8-bit, Deflate | 21.9 | 25.9 | 49.1 | 1.30 (1.06–2.44) | 2.39 (1.18–3.29) |
| 16-bit, uncompressed | 0.470 | 1.45 | 1.17 | 2.73 (1.95–3.42) | 2.88 (1.22–7.09) |
| 16-bit, Deflate | 47.8 | 40.5 | 41.1 | 0.86 (0.66–1.11) | 0.84 (0.73–1.06) |

Every run set the two `MALLOC_` variables above. The uncompressed row depends on them.
With glibc's defaults, one run took 0.53 ms before, 9.6 ms at the upgrade, and 9.7 ms with
the old pin, because gamut-tiff's extra buffers were faulted in again every time.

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
