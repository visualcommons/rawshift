//! Measures the pinned camera files and writes the tables of `docs/RAW_COMPRESSION.md`.

use crate::noise::{self, Area, Mosaic, Noise};
use crate::pack::pack;
use rawshift_image::core::image::{RawImage, white_level_from_bit_depth};
use rawshift_image::formats::RawFile;
use std::error::Error;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

/// The zstd level that issue #76 names as the baseline.
const ZSTD_LEVEL: i32 = 3;

/// What was measured in one camera file.
#[derive(Debug, Clone, PartialEq)]
pub struct FileReport {
    /// Name of the file, without its directory.
    pub name: String,
    pub camera: String,
    pub original_bytes: usize,
    /// The reason instead, if rawshift does not decode this kind of file.
    pub samples: Result<SampleReport, String>,
}

/// What was measured in the decoded samples of one file.
#[derive(Debug, Clone, PartialEq)]
pub struct SampleReport {
    pub layout: String,
    pub width: usize,
    pub height: usize,
    pub per_pixel: usize,
    pub bit_depth: u8,
    pub packed_bytes: usize,
    pub packed_zstd_bytes: usize,
    pub u16_zstd_bytes: usize,
    /// `None` if no part of the picture could be measured.
    pub noise: Option<Noise>,
}

impl SampleReport {
    pub fn count(&self) -> usize {
        self.width * self.height * self.per_pixel
    }
}

/// Decoded samples, and what is needed to measure them.
struct Samples {
    layout: String,
    data: Vec<u16>,
    width: usize,
    height: usize,
    per_pixel: usize,
    bit_depth: u8,
    white_level: u16,
    /// The picture without its masked borders, in samples.
    area: Area,
    mosaic: Mosaic,
}

/// The files of every device in `fixtures.json`, sorted by path. `root` is the repository.
///
/// A device whose files were not fetched is an error.
pub fn pinned_files(root: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("fixtures.json"))?)?;
    let devices = manifest["devices"]
        .as_object()
        .ok_or("fixtures.json has no devices")?;
    let mut files = Vec::new();
    for (slug, device) in devices {
        let (Some(make), Some(model)) = (device["make"].as_str(), device["model"].as_str()) else {
            return Err(format!("{slug}: no make or model in fixtures.json").into());
        };
        let directory = root.join("test_data").join(make).join(model);
        let entries = fs::read_dir(&directory).map_err(|error| {
            format!("{}: {error} (mise run fixtures:fetch)", directory.display())
        })?;
        for entry in entries {
            files.push(entry?.path());
        }
    }
    files.sort();
    Ok(files)
}

/// Measures one camera file. A kind of file that rawshift does not decode is reported, and
/// any other failure is an error.
pub fn measure_file(path: &Path) -> Result<FileReport, Box<dyn Error>> {
    let file = File::open(path)?;
    let original_bytes = usize::try_from(file.metadata()?.len())?;
    let mut raw = RawFile::open(BufReader::new(file))?;
    let camera = raw.metadata().camera;
    let samples = match read_samples(&mut raw) {
        Ok(samples) => Ok(measure_samples(&samples)?),
        Err(error) if error.is_unsupported() => Err(error.to_string()),
        Err(error) => return Err(error.into()),
    };
    Ok(FileReport {
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        camera: camera_name(&camera.make, &camera.model),
        original_bytes,
        samples,
    })
}

/// The make and the model, without the make twice ("Canon Canon EOS R6").
fn camera_name(make: &str, model: &str) -> String {
    let brand = make.split_whitespace().next().unwrap_or_default();
    if model.to_lowercase().starts_with(&brand.to_lowercase()) {
        model.to_string()
    } else {
        format!("{make} {model}")
    }
}

fn read_samples(raw: &mut RawFile<BufReader<File>>) -> rawshift_image::error::RawResult<Samples> {
    if raw.is_linear_raw_dng()
        && let RawFile::Dng(dng) = raw
    {
        let metadata = dng.metadata();
        let bit_depth = metadata.map_or(16, |m| m.bit_depth);
        let white_level = metadata
            .and_then(|m| m.white_levels.iter().min())
            .and_then(|&white| u16::try_from(white).ok())
            .unwrap_or(white_level_from_bit_depth(bit_depth));
        let image = dng.decode_linear_raw()?;
        let (width, height) = (image.width() as usize, image.height() as usize);
        return Ok(Samples {
            layout: "Linear RGB".into(),
            data: image.data().to_vec(),
            width,
            height,
            per_pixel: 3,
            bit_depth,
            white_level,
            area: Area {
                left: 0,
                top: 0,
                width: 3 * width,
                height,
            },
            mosaic: Mosaic::rgb(),
        });
    }
    Ok(mosaic_samples(raw.decode_raw()?))
}

fn mosaic_samples(image: RawImage) -> Samples {
    let area = image.active_area();
    let (layout, mosaic) = match image.xtrans_pattern() {
        Some(pattern) => ("X-Trans".into(), Mosaic::xtrans(&pattern.cells)),
        None => (
            format!("Bayer {}", image.cfa_pattern().name()),
            Mosaic::bayer(),
        ),
    };
    Samples {
        layout,
        width: image.width() as usize,
        height: image.height() as usize,
        per_pixel: 1,
        bit_depth: image.bit_depth(),
        white_level: image.white_level(),
        area: Area {
            left: area.origin.x as usize,
            top: area.origin.y as usize,
            width: area.size.width() as usize,
            height: area.size.height() as usize,
        },
        mosaic,
        data: image.data,
    }
}

fn measure_samples(samples: &Samples) -> Result<SampleReport, Box<dyn Error>> {
    // rawshift undoes tone curves and linearization tables, and their results can need more
    // bits than the file states.
    let largest = samples.data.iter().max().copied().unwrap_or_default();
    let needed = (u16::BITS - largest.leading_zeros()) as u8;
    let bit_depth = samples.bit_depth.max(needed);
    let packed = pack(&samples.data, bit_depth)
        .ok_or_else(|| format!("no samples have {bit_depth} bits"))?;
    let unpacked: Vec<u8> = samples.data.iter().flat_map(|v| v.to_le_bytes()).collect();
    Ok(SampleReport {
        layout: samples.layout.clone(),
        width: samples.width,
        height: samples.height,
        per_pixel: samples.per_pixel,
        bit_depth,
        packed_bytes: packed.len(),
        packed_zstd_bytes: zstd::bulk::compress(&packed, ZSTD_LEVEL)?.len(),
        u16_zstd_bytes: zstd::bulk::compress(&unpacked, ZSTD_LEVEL)?.len(),
        noise: noise::estimate(
            &samples.data,
            samples.width * samples.per_pixel,
            samples.area,
            &samples.mosaic,
            samples.white_level,
        ),
    })
}

/// The two tables of `docs/RAW_COMPRESSION.md`, in Markdown.
pub fn tables(reports: &[FileReport]) -> String {
    let megabytes = |bytes: usize| bytes as f64 / 1e6;
    let mut sizes = String::from(
        "| File | Camera | Layout | Samples | Bits | Original | Packed | Packed, zstd | 16-bit, zstd |\n\
         | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    let mut rates = String::from(
        "| File | Original | Packed, zstd | 16-bit, zstd | Noise | Noise deviation | Measured |\n\
         | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    for report in reports {
        let original = megabytes(report.original_bytes);
        let (name, camera) = (&report.name, &report.camera);
        let row = match &report.samples {
            Ok(s) => {
                let per_sample = |bytes: usize| 8.0 * bytes as f64 / s.count() as f64;
                let noise = s.noise.map_or("- | - | -".into(), |noise| {
                    format!(
                        "{:.2} | {:.1} | {:.1}%",
                        noise.bits_per_sample,
                        noise.sigma,
                        100.0 * noise.measured
                    )
                });
                // Writing to a `String` cannot fail.
                let _ = writeln!(
                    rates,
                    "| `{name}` | {:.2} | {:.2} | {:.2} | {noise} |",
                    per_sample(report.original_bytes),
                    per_sample(s.packed_zstd_bytes),
                    per_sample(s.u16_zstd_bytes),
                );
                format!(
                    "{} | {} | {} | {original:.2} | {:.2} | {:.2} | {:.2}",
                    s.layout,
                    s.count(),
                    s.bit_depth,
                    megabytes(s.packed_bytes),
                    megabytes(s.packed_zstd_bytes),
                    megabytes(s.u16_zstd_bytes),
                )
            }
            Err(reason) => format!("{reason} | - | - | {original:.2} | - | - | -"),
        };
        let _ = writeln!(sizes, "| `{name}` | {camera} | {row} |");
    }
    format!("{sizes}\n{rates}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_names_hold_the_make_once() {
        assert_eq!(camera_name("Canon", "Canon EOS R6"), "Canon EOS R6");
        assert_eq!(camera_name("NIKON CORPORATION", "NIKON Z 6"), "NIKON Z 6");
        assert_eq!(camera_name("SONY", "ILCE-7M4"), "SONY ILCE-7M4");
    }

    fn samples(data: Vec<u16>, bit_depth: u8) -> Samples {
        Samples {
            layout: "Bayer RGGB".into(),
            width: data.len(),
            height: 1,
            per_pixel: 1,
            data,
            bit_depth,
            white_level: white_level_from_bit_depth(bit_depth),
            area: Area {
                left: 0,
                top: 0,
                width: 0,
                height: 0,
            },
            mosaic: Mosaic::bayer(),
        }
    }

    #[test]
    fn samples_past_the_stated_depth_are_packed_with_more_bits() {
        let report = measure_samples(&samples(vec![16628; 8], 14)).unwrap();
        assert_eq!((report.bit_depth, report.packed_bytes), (15, 15));
        let report = measure_samples(&samples(vec![100; 8], 14)).unwrap();
        assert_eq!((report.bit_depth, report.packed_bytes), (14, 14));
    }

    #[test]
    fn zstd_sizes_are_those_of_frames_that_decode() {
        let data: Vec<u16> = (0..4096).map(|i| i % 97).collect();
        let report = measure_samples(&samples(data.clone(), 12)).unwrap();
        let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
        let frame = zstd::bulk::compress(&bytes, 3).unwrap();
        assert_eq!(report.u16_zstd_bytes, frame.len());
        assert_eq!(zstd::bulk::decompress(&frame, bytes.len()).unwrap(), bytes);
        assert!(report.packed_zstd_bytes < report.packed_bytes);
    }

    #[test]
    fn tables_show_what_was_measured() {
        let decoded = FileReport {
            name: "a.NEF".into(),
            camera: "NIKON D300".into(),
            original_bytes: 2_000_000,
            samples: Ok(SampleReport {
                layout: "Bayer RGGB".into(),
                width: 1000,
                height: 1000,
                per_pixel: 1,
                bit_depth: 12,
                packed_bytes: 1_500_000,
                packed_zstd_bytes: 1_250_000,
                u16_zstd_bytes: 1_000_000,
                noise: Some(Noise {
                    sigma: 10.0,
                    bits_per_sample: 5.37,
                    measured: 0.5,
                }),
            }),
        };
        let refused = FileReport {
            name: "b.CR2".into(),
            camera: "Canon".into(),
            original_bytes: 3_000_000,
            samples: Err("Unsupported".into()),
        };
        let tables = tables(&[decoded, refused]);
        let rows: Vec<&str> = tables.lines().collect();
        assert_eq!(
            rows[2..4],
            [
                "| `a.NEF` | NIKON D300 | Bayer RGGB | 1000000 | 12 | 2.00 | 1.50 | 1.25 | 1.00 |",
                "| `b.CR2` | Canon | Unsupported | - | - | 3.00 | - | - | - |",
            ]
        );
        assert_eq!(
            rows[7..],
            ["| `a.NEF` | 16.00 | 10.00 | 8.00 | 5.37 | 10.0 | 50.0% |"]
        );
    }
}
