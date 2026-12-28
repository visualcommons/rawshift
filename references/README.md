# Proprietary format references

What is publicly known about the undocumented RAW formats rawshift reads, who
found it out, and what nobody has explained yet. Each family has one directory
whose `README.md` stands on its own.

| Family | Covers | rawshift pixel decode today |
| --- | --- | --- |
| [Sony ARW](sony-arw/README.md) | ARW 1.0 to 6.0, SR2, SRF | Lossless compressed, uncompressed, and ARW 2 lossy |
| [Canon CR2](canon-cr2/README.md) | CR2, sRaw/mRaw, Dual Pixel RAW | Lossless compressed; not sRaw or mRaw |
| [Canon CR3](canon-cr3/README.md) | CR3, the CRX codec, C-RAW | RAW and C-RAW; not RAW burst |
| [Canon CRW](canon-crw/README.md) | CRW (CIFF) | 12 and 10 bits; not the complementary colours of the PowerShot Pro90 IS and G1 |
| [Fujifilm RAF](fujifilm-raf/README.md) | RAF, compressed and uncompressed | Uncompressed 16-bit, packed 12-bit on the X-A1, and compressed X-Trans |
| [Nikon NEF](nikon-nef/README.md) | NEF, sNEF, High Efficiency | Uncompressed, lossless compressed, and lossy with one Huffman table |

The last column was read from the source at commit `cf33081`, for Sony ARW with
[rawshift#63](https://github.com/visualcommons/rawshift/issues/63), and for CR2, CRW,
RAF, and NEF with [rawshift#95](https://github.com/visualcommons/rawshift/issues/95).
Camera files confirm the rows for ARW, CR2, RAF, and NEF, with
[rawshift#88](https://github.com/visualcommons/rawshift/issues/88), the row for CR3, with
[rawshift#157](https://github.com/visualcommons/rawshift/issues/157), and the row for CRW, with
[rawshift#158](https://github.com/visualcommons/rawshift/issues/158). [SUPPORT.md] lists each
variant and its file.

[SUPPORT.md]: ../docs/SUPPORT.md#camera-raw

## What belongs here

- Container layouts, tags, and bitstreams that a vendor has not published.
- How a proprietary format wraps or departs from a standard codec.

Standard codecs and containers do not belong here: lossless JPEG, HEVC, JPEG XS,
TIFF, and ISOBMFF have specifications, and their implementations belong to
[gamut](https://github.com/visualcommons/gamut). Link to the specification and
describe only the difference. DNG is published by Adobe and is also excluded.

## Layout of a family README

1. **Scope**: what is covered and how to recognise the format.
2. **Container** and **Sensor data**: the findings, with sources cited inline.
3. **rawshift today**: what the code does, and at which commit that was checked.
4. **Open questions**: a table, described below.
5. **Sources**: each with its author and a pinned revision or a date.

Split a topic into a second file in the same directory when the README becomes
hard to navigate, and link it from there.

## Rules for findings

- **Cite every finding.** Link to a commit, not a branch, so the citation keeps
  its meaning. Credit the person who made the discovery where it is known.
- **State facts in your own words.** Do not copy code, code tables, or prose.
  Most sources are LGPL, GPL, or CC BY-NC-SA, and rawshift is not. Point to the
  source file for large constant tables.
- **Say how a claim is known** when it is weaker than "independent decoders
  agree": one implementation, one camera, or an inference.
- **Record contradictions.** When sources disagree, keep both and add an open
  question.

Unless a section says otherwise, integers use the byte order of the container,
offsets are in bytes from the start of the structure being described, and
"MSB-first" means the first bit read is the highest bit of the first byte.

## Open questions

Each question has an ID that is never reused, such as `ARW-3`, and one status:

| Status | Meaning | Required |
| --- | --- | --- |
| Open | Nobody has a sourced answer | What is known, and what would settle it |
| Resolved | Answered | The answer or a link to it, with its source |
| Out of scope | Permanently dropped | A brief reason, such as "too convoluted and lacking samples for analysis" |

Keep resolved and out-of-scope rows, so that nobody investigates them twice.
