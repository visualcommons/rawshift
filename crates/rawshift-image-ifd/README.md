# rawshift-image-ifd

Shared IFD helpers for the RAW format crates of
[rawshift](https://github.com/visualcommons/rawshift).

Many RAW formats store their directories as TIFF does. This crate reads them with
[`gamut-ifd`](https://github.com/visualcommons/gamut) and adds what the RAW
decoders share:

- `parse_tree` reads the directories of a file and the ones they point to. It
  skips a malformed child instead of failing.
- `tags` names the tags the decoders read, including private ones of Sony.
- `canon` reads the levels and the image area from the MakerNote of a Canon file, and
  measures the black level of one that states none from the masked pixels.
- `extract_exif`, `extract_gps`, and similar functions fill the metadata types of
  `rawshift-core`.

Applications normally use it through
[`rawshift`](https://crates.io/crates/rawshift).

## License

Licensed under [MPL-2.0](../../LICENSE).
