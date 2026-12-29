# rawshift-image-crw

Canon CRW (CIFF) support for
[rawshift](https://github.com/visualcommons/rawshift).

`CrwFile` reads the metadata of a CRW and decodes its sensor data. The size, image area, and
bit depth come from the file, and so do the black levels and the white balance of the picture
where it states them. A PowerShot states no black level, and `decode_raw` measures it from the
masked pixels. It stays 0 where these are missing or uneven. PowerShots and the EOS D30 state no
white balance if that was automatic. `with_limits` holds a decode to a memory budget.

The complementary colours of the PowerShot Pro90 IS and G1 return `RawError::Unsupported`. Raw
dumps of CHDK, which share the extension `.CRW`, are not CIFF files and are refused.

The sensor values equal LibRaw's on files from a Canon EOS D30 and 10D, and a PowerShot G5
and G6. [`docs/SUPPORT.md`](../../docs/SUPPORT.md#camera-raw) lists them.

What is known about the format, with sources, is in
[`references/canon-crw`](../../references/canon-crw/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the parser and the decoder. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
