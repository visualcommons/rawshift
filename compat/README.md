# What was tested where

`mise run compat` decodes every sample file on your machine and records the result. A page
joins the reports of all machines: <https://visualcommons.github.io/rawshift/>.

| File | Content |
| --- | --- |
| `samples.json` | References for pinned files whose `expected.json` has none, and real files that we may not publish. Those have only a hash, a description, and a link |
| `runs/` | Reports from real devices, committed by hand. CI makes its own on each push to `master` |
| `index.html` | The page. `scripts/compat_page.py` adds its data |

The pinned files are in [`fixtures.json`](../fixtures.json), and published by
[rawshift-test-fixtures](https://github.com/visualcommons/rawshift-test-fixtures).
The SHA-256 of a file identifies it everywhere.

## Add your machine

A GPU and FFmpeg are separate runs. With both in one build, one could hide the failure of
the other.

```sh
# Linux with FFmpeg 7, 8, or 9
mise run compat libav --device "Fedora 45 PC" --out compat/runs/fedora-pc-ffmpeg.json

# A GPU. Name it and its driver
mise run compat hw --device "Radeon RX 7900 XT, Mesa 26.2.3" --out compat/runs/radeon-rx-7900-xt.json
```

Always name the device: without a name, the page could not tell your run from one of CI.
Run it on a clean checkout, because the page shows the commit. Commit the file under
`runs/`, one for each device, and replace it on the next run.

Add `--samples DIR` for files that are not pinned. Download the ones in `samples.json` from
their links. The report then holds the name and hash of every file in that directory, so
leave out what you do not want to publish.

## Results

| Result | Meaning |
| --- | --- |
| `exact` | Every sample equals the reference |
| `decoded` | It decodes, but there is no reference to compare it with |
| `unsupported` | Refused. The message says whether the build, the machine, or rawshift lacks something |
| `mismatch` | It decodes to other samples than the reference. A defect |
| `error` | It fails in another way. A defect, unless the file is damaged |

The reference of a HEIC is rawshift's own output, after a check that no 8-bit sample
differs from libheif's by more than 1. rawshift returns 16 bits, so the hashes of the two cannot be equal.
