# RAW compression: sizes and noise

Groundwork for [#76](https://github.com/visualcommons/rawshift/issues/76), which asks how
small the RAW data of a photo can become. This document measures the camera files that
`fixtures.json` pins. It proposes no codec, and the [open questions](#open-questions) are not
decided.

- **Measured:** every size, and the bits per sample that follow from it.
- **Estimated:** the noise. The [method](#the-noise-estimate) has limits, and some files are
  outside them.

## Running it

```sh
mise run raw:measure
```

The tool is `tools/raw-measure`. It is not published, and no published crate depends on it.
It fetches the fixtures, decodes each one with rawshift, and prints the two tables below. The
result is the same on every run. A new version of zstd can change the two zstd columns. These
are from zstd 1.6.0, through version 0.14.6 of the `zstd` crate.

The package also has `psnr`, for comparing later candidates. Nothing uses it yet.

## Sizes

In MB of 1,000,000 bytes.

- **Samples:** all that rawshift decodes, with the masked borders of the sensor. A linear RGB
  file has three per pixel.
- **Bits:** the bit depth that rawshift reports, or what the largest sample needs if that is
  more. It is more for `ILCE-7M4_DSC06681.ARW`, whose samples reach 16628, and for
  `iPhone_12_Pro.DNG`, whose linearization table turns stored values into 16-bit ones.
- **Original:** the whole file, with its previews and metadata.
- **Packed:** the samples in that many bits each, without padding.
- **Packed, zstd** and **16-bit, zstd:** the packed samples, and the same samples as 16-bit
  little-endian integers, after zstd at level 3. This is the baseline that #76 names.

| File | Camera | Layout | Samples | Bits | Original | Packed | Packed, zstd | 16-bit, zstd |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `iPhone_12_Pro.DNG` | Apple iPhone 12 Pro | Linear RGB | 36578304 | 16 | 29.19 | 73.16 | 45.73 | 45.85 |
| `EOS_10D_table2.CRW` | Canon EOS 10D | Bayer RGGB | 6518336 | 12 | 10.82 | 9.78 | 9.21 | 9.68 |
| `EOS_5D_Mark_II_RAW.CR2` | Canon EOS 5D Mark II | Bayer GBRG | 22032768 | 14 | 26.74 | 38.56 | 37.08 | 35.56 |
| `EOS_5D_Mark_II_sRAW1.CR2` | Canon EOS 5D Mark II | Unsupported: CR2 sRaw or mRaw (YCbCr) | - | - | 15.06 | - | - | - |
| `EOS_80D_RAW.CR2` | Canon EOS 80D | Bayer RGGB | 25504128 | 14 | 36.49 | 44.63 | 41.22 | 38.90 |
| `EOS_D30.CRW` | Canon EOS D30 | Bayer RGGB | 3238144 | 12 | 2.99 | 4.86 | 4.22 | 4.08 |
| `EOS_M50_CRAW.CR3` | Canon EOS M50 | Bayer RGGB | 25504128 | 14 | 14.85 | 44.63 | 42.59 | 41.29 |
| `EOS_M50_RAW.CR3` | Canon EOS M50 | Bayer RGGB | 25504128 | 14 | 28.35 | 44.63 | 43.47 | 42.66 |
| `EOS_R6_CRAW_crop.CR3` | Canon EOS R6 | Bayer RGGB | 8551424 | 14 | 5.27 | 14.96 | 13.48 | 12.55 |
| `EOS_R6_RAW.CR3` | Canon EOS R6 | Bayer RGGB | 20646144 | 14 | 22.90 | 36.13 | 34.10 | 31.62 |
| `PowerShot_G5.CRW` | Canon PowerShot G5 | Bayer RGGB | 5258496 | 12 | 4.89 | 7.89 | 6.70 | 6.59 |
| `PowerShot_G6.CRW` | Canon PowerShot G6 | Bayer RGGB | 7407040 | 12 | 8.05 | 11.11 | 10.38 | 10.79 |
| `X-A1_12bit_uncompressed.RAF` | FUJIFILM X-A1 | Bayer RGGB | 16834560 | 12 | 26.11 | 25.25 | 21.31 | 22.18 |
| `X-T2_lossless.RAF` | FUJIFILM X-T2 | X-Trans | 24421824 | 14 | 23.29 | 42.74 | 38.99 | 35.53 |
| `X-T2_uncompressed.RAF` | FUJIFILM X-T2 | X-Trans | 24837120 | 14 | 50.52 | 43.46 | 40.74 | 39.30 |
| `X-T4_lossless.RAF` | FUJIFILM X-T4 | X-Trans | 26697888 | 14 | 27.89 | 46.72 | 43.44 | 40.62 |
| `X-T4_lossy.RAF` | FUJIFILM X-T4 | X-Trans | 26697888 | 14 | 26.92 | 46.72 | 43.47 | 40.68 |
| `D300_12bit_lossless.NEF` | NIKON D300 | Bayer RGGB | 12481536 | 12 | 11.56 | 18.72 | 17.39 | 17.31 |
| `D300_12bit_lossy.NEF` | NIKON D300 | Bayer RGGB | 12481536 | 12 | 9.13 | 18.72 | 12.37 | 11.43 |
| `D300_12bit_uncompressed.NEF` | NIKON D300 | Bayer RGGB | 12481536 | 12 | 19.43 | 18.72 | 17.27 | 17.12 |
| `D300_14bit_lossless.NEF` | NIKON D300 | Bayer RGGB | 12481536 | 14 | 14.66 | 21.84 | 21.32 | 21.17 |
| `D300_14bit_lossy.NEF` | NIKON D300 | Bayer RGGB | 12481536 | 14 | 11.55 | 21.84 | 20.93 | 17.65 |
| `D300_14bit_uncompressed.NEF` | NIKON D300 | Bayer RGGB | 12481536 | 14 | 25.67 | 21.84 | 21.33 | 21.19 |
| `Z_6_14bit_lossless.NEF` | NIKON Z 6 | Bayer RGGB | 24498560 | 14 | 30.16 | 42.87 | 40.08 | 36.69 |
| `Z_6_14bit_uncompressed.NEF` | NIKON Z 6 | Bayer RGGB | 24498560 | 14 | 47.49 | 42.87 | 40.09 | 36.72 |
| `_JIC7790.ARW` | SONY ILCE-6700 | Bayer RGGB | 30670848 | 14 | 41.05 | 53.67 | 44.39 | 42.93 |
| `_JIC7792.ARW` | SONY ILCE-6700 | Bayer RGGB | 30670848 | 14 | 42.77 | 53.67 | 43.81 | 41.52 |
| `ILCE-7M4_DSC06678.ARW` | SONY ILCE-7M4 | Bayer RGGB | 14833152 | 14 | 34.18 | 25.96 | 25.12 | 24.03 |
| `ILCE-7M4_DSC06681.ARW` | SONY ILCE-7M4 | Bayer RGGB | 14833152 | 15 | 19.64 | 27.81 | 25.05 | 21.49 |
| `SM-S901E_JXL.DNG` | samsung SM-S901E | Linear RGB | 36000000 | 16 | 42.97 | 72.00 | 67.17 | 67.17 |

rawshift does not decode sRaw, so only the size of that file is known.

## Bits per sample

The same sizes in bits, divided by the number of samples, beside the estimated noise.

- **Noise:** the entropy of the noise in bits per sample, as the mean over the picture.
- **Noise deviation:** the standard deviation of the noise, in sample values, as the median
  over the picture. Values of files with different bit depths are not comparable.
- **Measured:** the share of the picture that the estimate covers. The rest is clipped.

| File | Original | Packed, zstd | 16-bit, zstd | Noise | Noise deviation | Measured |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `iPhone_12_Pro.DNG` | 6.39 | 10.00 | 10.03 | 2.77 | 56.2 | 100.0% |
| `EOS_10D_table2.CRW` | 13.28 | 11.30 | 11.88 | 5.69 | 12.0 | 100.0% |
| `EOS_5D_Mark_II_RAW.CR2` | 9.71 | 13.47 | 12.91 | 7.32 | 43.5 | 100.0% |
| `EOS_80D_RAW.CR2` | 11.45 | 12.93 | 12.20 | 6.54 | 22.3 | 89.4% |
| `EOS_D30.CRW` | 7.40 | 10.42 | 10.08 | 5.95 | 13.3 | 100.0% |
| `EOS_M50_CRAW.CR3` | 4.66 | 13.36 | 12.95 | 6.80 | 28.9 | 100.0% |
| `EOS_M50_RAW.CR3` | 8.89 | 13.63 | 13.38 | 7.16 | 37.3 | 100.0% |
| `EOS_R6_CRAW_crop.CR3` | 4.93 | 12.61 | 11.74 | 5.87 | 16.4 | 100.0% |
| `EOS_R6_RAW.CR3` | 8.87 | 13.21 | 12.25 | 5.80 | 14.1 | 100.0% |
| `PowerShot_G5.CRW` | 7.45 | 10.19 | 10.02 | 6.41 | 22.5 | 100.0% |
| `PowerShot_G6.CRW` | 8.70 | 11.21 | 11.66 | 6.69 | 23.3 | 98.5% |
| `X-A1_12bit_uncompressed.RAF` | 12.41 | 10.13 | 10.54 | 5.59 | 12.5 | 99.1% |
| `X-T2_lossless.RAF` | 7.63 | 12.77 | 11.64 | 6.57 | 24.0 | 100.0% |
| `X-T2_uncompressed.RAF` | 16.27 | 13.12 | 12.66 | 7.35 | 42.0 | 100.0% |
| `X-T4_lossless.RAF` | 8.36 | 13.02 | 12.17 | 6.34 | 18.7 | 100.0% |
| `X-T4_lossy.RAF` | 8.07 | 13.03 | 12.19 | 6.36 | 19.1 | 100.0% |
| `D300_12bit_lossless.NEF` | 7.41 | 11.14 | 11.10 | 5.68 | 13.8 | 100.0% |
| `D300_12bit_lossy.NEF` | 5.85 | 7.93 | 7.33 | 3.23 | 14.0 | 100.0% |
| `D300_12bit_uncompressed.NEF` | 12.46 | 11.07 | 10.97 | 5.64 | 13.3 | 100.0% |
| `D300_14bit_lossless.NEF` | 9.40 | 13.67 | 13.57 | 7.52 | 54.6 | 100.0% |
| `D300_14bit_lossy.NEF` | 7.40 | 13.41 | 11.31 | 5.19 | 55.2 | 100.0% |
| `D300_14bit_uncompressed.NEF` | 16.45 | 13.67 | 13.58 | 7.53 | 55.3 | 100.0% |
| `Z_6_14bit_lossless.NEF` | 9.85 | 13.09 | 11.98 | 5.68 | 13.7 | 100.0% |
| `Z_6_14bit_uncompressed.NEF` | 15.51 | 13.09 | 11.99 | 5.69 | 13.6 | 100.0% |
| `_JIC7790.ARW` | 10.71 | 11.58 | 11.20 | 6.87 | 26.2 | 100.0% |
| `_JIC7792.ARW` | 11.16 | 11.43 | 10.83 | 6.95 | 31.4 | 98.4% |
| `ILCE-7M4_DSC06678.ARW` | 18.43 | 13.55 | 12.96 | 7.67 | 49.0 | 99.9% |
| `ILCE-7M4_DSC06681.ARW` | 10.59 | 13.51 | 11.59 | 6.39 | 47.7 | 99.6% |
| `SM-S901E_JXL.DNG` | 9.55 | 14.93 | 14.93 | 4.49 | 4.0 | 100.0% |

What the tables show:

- The better of the two zstd sizes is 77 to 97% of the packed size. The exceptions are
  `D300_12bit_lossy.NEF` and `iPhone_12_Pro.DNG`, at 61 and 63%, whose samples use only some
  of the values of their bit depth.
- It is a weak baseline. Nearly every file that its camera compressed is smaller than the
  samples after zstd, although the file also holds previews. The exceptions are
  `EOS_10D_table2.CRW` and `_JIC7792.ARW`.
- In the files that store sensor samples without loss, compressed or not, the estimated noise
  alone is 5.6 to 7.7 bits per sample, or 41 to 56% of the packed size. A lossless format
  cannot remove it, so none can come near the size of a thumbnail.

## The noise estimate

There is no second exposure to compare with, so the noise is estimated from one picture:

1. Samples of one position in the colour filter form a picture of their own. It is cut into
   blocks of 16x16 samples, without the masked borders. A block with a sample at or above the
   white level is left out.
2. In each block, a 3x3 filter removes flat areas, gradients, and straight horizontal and
   vertical edges. Noise is what remains ([Immerkær, 1996][immerkaer]).
3. Noise grows with brightness, so the blocks of each colour are sorted by brightness into up
   to 32 levels of equal size. The tenth of a level's blocks with the least variance is taken
   to be free of detail. The variance at the edge of that tenth, corrected for having picked
   the lowest ones, is the noise of the level.
4. Normal noise with a standard deviation of σ has an entropy of log2(σ √(2πe) / s) bits,
   where s is the mean distance between the values that occur near that brightness. It is 1,
   except in files that skip values.

The unit tests check this on made-up pictures with known noise: flat, with detail, with noise
that grows with the signal, with clipping, and with skipped values.

Limits:

- **It is too high where no tenth of a level is smooth,** because fine detail then counts as
  noise. X-Trans is more exposed to this, as its samples of one position are 6 pixels apart.
- **It is too low for noise that neighbouring samples share,** which the filter partly removes.
  The demosaiced files, `iPhone_12_Pro.DNG` and `SM-S901E_JXL.DNG`, are the clearest case.
- **It does not describe lossy files.** Their error counts as noise. Both C-RAW files
  (`EOS_M50_CRAW.CR3` and `EOS_R6_CRAW_crop.CR3`) hold fewer bits per sample than the estimate,
  which could not be if it were information that the file stores.
- **It is too low where a sensor clips below the white level,** because clipped samples have no
  noise and their blocks are not left out. Partly clipped blocks are enough: flat made-up noise
  with a deviation of 60, cut at its mean, is estimated at 35.5 and 6.49 bits instead of 60.6
  and 7.97. `EOS_10D_table2.CRW` shows signs of this. It clips at about 4002 to 4005, below its
  white level of 4095, and the deviation of both greens falls in the brightest of their 32
  levels, from 63.2 to 42.6 and from 61.3 to 40.8, where noise should grow. With the deviation
  of the level below in those two, the 5.69 bits of the file would be 0.01 higher. Leaving out
  every block with such a sample is no correction: it takes out 9% of the blocks, mostly bright
  ones with strong noise, and the result falls to 5.50 bits. The other files were not checked
  for early clipping.
- **It is not a lower bound for a whole file.** Detail and the cost of a real code come on top.

[immerkaer]: https://doi.org/10.1006/cviu.1996.0060

## PSNR

`psnr` is 10 log10(peak² / MSE) in dB, where MSE is the mean squared difference of the samples.
The peak is the white level minus the black level, not the largest number of the bit depth.
Two results are comparable only for the same file and peak.

A PSNR against the original counts the loss of noise like the loss of detail. To be read, it
needs the noise beside it: a candidate whose error has the noise's own standard deviation σ has
a PSNR of 20 log10(peak / σ).

## Open questions

These are for the maintainer, and #76 waits for them:

1. **What is the target size?** #76 says "thumbnail sizes" without a number. It could be a
   number of MB, bits per sample, or a share of the original.
2. **How much loss is acceptable?** For example none, no more than the noise, or a
   visible loss after a strong edit. This also decides how a candidate is judged.
3. **Must the result be a DNG?** A DNG opens in other software, but limits the codecs to those
   that the format allows. Another container has no such limit, but other software cannot
   read it.
