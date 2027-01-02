//! Decodes every sample file and records what happened: `mise run compat`.
//!
//! `compat/README.md` describes the output and the page that is built from it.

#![forbid(unsafe_code)]

use rawshift_image::formats::{HeicFile, RawFile};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Files decoded at once. A 48 megapixel picture takes about 300 MB.
const WORKERS: usize = 4;

const USAGE: &str = "usage: compat-report [--device NAME] [--samples DIR]... [--out FILE]

  --device NAME   the GPU and driver, for a build with `hw`
  --samples DIR   files that are not pinned, such as those compat/samples.json lists
  --out FILE      where to write the report, instead of standard output";

#[derive(Debug, Default)]
struct Arguments {
    device: Option<String>,
    samples: Vec<PathBuf>,
    out: Option<PathBuf>,
}

fn arguments(mut from: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut arguments = Arguments::default();
    while let Some(name) = from.next() {
        let mut value = || from.next().ok_or(format!("{name} needs a value\n{USAGE}"));
        match name.as_str() {
            "--device" => arguments.device = Some(value()?),
            "--samples" => arguments.samples.push(value()?.into()),
            "--out" => arguments.out = Some(value()?.into()),
            _ => return Err(format!("unknown argument {name}\n{USAGE}")),
        }
    }
    Ok(arguments)
}

/// Samples that were decoded, as `expected.json` and `compat/samples.json` hash them.
#[derive(Debug, PartialEq)]
struct Decoded {
    width: u32,
    height: u32,
    sha256_u16le: String,
}

impl Decoded {
    fn new(width: u32, height: u32, samples: &[u16]) -> Self {
        let mut hash = Sha256::new();
        for block in samples.chunks(1 << 16) {
            let bytes: Vec<u8> = block.iter().flat_map(|v| v.to_le_bytes()).collect();
            hash.update(&bytes);
        }
        Self {
            width,
            height,
            sha256_u16le: format!("{:x}", hash.finalize()),
        }
    }
}

/// The result of one file, and the message that explains it.
fn judge(
    decoded: Result<Decoded, (bool, String)>,
    reference: Option<&Value>,
) -> (&'static str, String) {
    let decoded = match decoded {
        Ok(decoded) => decoded,
        Err((true, message)) => return ("unsupported", message),
        Err((false, message)) => return ("error", message),
    };
    let size = format!("{}x{}", decoded.width, decoded.height);
    let Some(reference) = reference else {
        return ("decoded", size);
    };
    if reference["width"] == decoded.width
        && reference["height"] == decoded.height
        && reference["sha256_u16le"] == decoded.sha256_u16le.as_str()
    {
        ("exact", size)
    } else {
        let hash = decoded.sha256_u16le;
        ("mismatch", format!("{size}, samples hash to {hash}"))
    }
}

/// Decodes one file. The error says whether it is a refusal of an unsupported file.
fn decode(name: &str, data: &[u8]) -> Result<Decoded, (bool, String)> {
    let extension = name.rsplit('.').next().unwrap_or_default();
    let result = catch_unwind(AssertUnwindSafe(|| {
        if ["heic", "heif", "hif"].contains(&extension.to_ascii_lowercase().as_str()) {
            let image = HeicFile::open(data.to_vec())?.decode_primary()?;
            return Ok(Decoded::new(image.width(), image.height(), image.data()));
        }
        let mut raw = RawFile::open(Cursor::new(data))?;
        // Demosaiced data has no sensor samples to return.
        if let RawFile::Dng(dng) = &mut raw
            && let Ok(image) = dng.decode_linear_raw()
        {
            return Ok(Decoded::new(image.width(), image.height(), image.data()));
        }
        let image = raw.decode_raw()?;
        let size = image.size();
        Ok(Decoded::new(size.width(), size.height(), &image.data))
    }));
    match result {
        Ok(result) => result.map_err(|error: rawshift_image::error::RawError| {
            (error.is_unsupported(), error.to_string())
        }),
        Err(_) => Err((false, "panicked".to_string())),
    }
}

fn read_json(path: &Path) -> Result<Value, Box<dyn Error>> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?)
}

/// The files of a directory, sorted.
fn files_in(directory: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("{}: {error}", directory.display()))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut files: Vec<PathBuf> = entries.into_iter().map(|entry| entry.path()).collect();
    files.retain(|path| path.is_file());
    files.sort();
    Ok(files)
}

/// Each pinned file, with the directory of its `expected.json`.
fn pinned(root: &Path) -> Result<Vec<(PathBuf, PathBuf)>, Box<dyn Error>> {
    let manifest = read_json(&root.join("fixtures.json"))?;
    let devices = manifest["devices"].as_object().ok_or("no devices")?;
    let mut files = Vec::new();
    for device in devices.values() {
        let (Some(make), Some(model)) = (device["make"].as_str(), device["model"].as_str()) else {
            return Err("a device in fixtures.json has no make or model".into());
        };
        for path in files_in(&root.join("test_data").join(make).join(model))? {
            let stem = path.file_stem().unwrap_or_default();
            let sidecars = root.join("test_fixtures").join(make).join(model).join(stem);
            files.push((path, sidecars));
        }
    }
    Ok(files)
}

fn output_of(program: &str, arguments: &[&str], root: &Path) -> Option<String> {
    let output = Command::new(program)
        .args(arguments)
        .current_dir(root)
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_string())
}

/// What decodes HEVC in this build on this machine.
fn hevc_decoder() -> String {
    #[cfg(feature = "libav")]
    {
        match rawshift_libav::probe(rawshift_libav::Codec::Hevc) {
            Ok(version) => format!("FFmpeg, {version}"),
            Err(error) => format!("none: {error}"),
        }
    }
    #[cfg(all(feature = "hw", not(feature = "libav")))]
    {
        match rawshift_hwdec::decoder(rawshift_hwdec::HwCodec::Hevc).and(rawshift_hwdec::backend())
        {
            Some(backend) => backend.name().to_string(),
            None => "none: no hardware decodes HEVC here".to_string(),
        }
    }
    #[cfg(not(any(feature = "hw", feature = "libav")))]
    {
        "none: built without `hw` and `libav`".to_string()
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    if cfg!(all(feature = "hw", feature = "libav")) {
        return Err("build with `hw` or `libav`, not both".into());
    }
    let arguments = arguments(std::env::args().skip(1))?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let known = read_json(&root.join("compat/samples.json"))?;

    let mut files = pinned(&root)?;
    for directory in &arguments.samples {
        files.extend(
            files_in(directory)?
                .into_iter()
                .map(|path| (path, PathBuf::new())),
        );
    }

    let queue = Mutex::new(files.into_iter().enumerate());
    let results = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().expect("no worker panics").next();
                    let Some((index, (path, sidecars))) = next else {
                        return;
                    };
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let result = match fs::read(&path) {
                        Ok(data) => {
                            let sha256 = format!("{:x}", Sha256::digest(&data));
                            let expected = read_json(&sidecars.join("expected.json")).ok();
                            let reference = expected
                                .as_ref()
                                .and_then(|expected| expected.get("decoded"))
                                .or_else(|| known["samples"][&sha256].get("decoded"));
                            let (status, detail) = judge(decode(&name, &data), reference);
                            json!({
                                "sha256": sha256,
                                "file": name,
                                "status": status,
                                "detail": detail,
                            })
                        }
                        Err(error) => json!({
                            "file": name,
                            "status": "error",
                            "detail": error.to_string(),
                        }),
                    };
                    eprintln!(
                        "{:<12} {name}",
                        result["status"].as_str().unwrap_or_default()
                    );
                    results
                        .lock()
                        .expect("no worker panics")
                        .push((index, result));
                }
            });
        }
    });
    let mut results = results.into_inner()?;
    results.sort_by_key(|(index, _)| *index);
    let results: Vec<Value> = results.into_iter().map(|(_, result)| result).collect();

    // In a CI container, git refuses a checkout that another user owns.
    let commit = std::env::var("GITHUB_SHA")
        .ok()
        .or_else(|| output_of("git", &["rev-parse", "HEAD"], &root));
    let modified = output_of("git", &["status", "--porcelain"], &root).map(|s| !s.is_empty());
    let report = json!({
        "schema": 1,
        "finished_at": SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "commit": commit,
        "modified": modified,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "hevc_decoder": hevc_decoder(),
        "device": arguments.device,
        "results": results,
    });
    let text = serde_json::to_string_pretty(&report)? + "\n";
    match arguments.out {
        Some(path) => fs::write(path, text)?,
        None => print!("{text}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded() -> Decoded {
        Decoded::new(2, 1, &[1, 0x0203])
    }

    #[test]
    fn samples_are_hashed_as_little_endian() {
        let expected = format!("{:x}", Sha256::digest([1, 0, 3, 2]));
        assert_eq!(decoded().sha256_u16le, expected);
    }

    #[test]
    fn only_equal_samples_of_the_same_size_are_exact() {
        let hash = decoded().sha256_u16le;
        let reference =
            |width: u32, hash: &str| json!({"width": width, "height": 1, "sha256_u16le": hash});
        let status = |reference: Option<&Value>| judge(Ok(decoded()), reference).0;
        assert_eq!(status(Some(&reference(2, &hash))), "exact");
        assert_eq!(status(Some(&reference(1, &hash))), "mismatch");
        assert_eq!(status(Some(&reference(2, "00"))), "mismatch");
        assert_eq!(status(Some(&json!({}))), "mismatch");
        assert_eq!(status(None), "decoded");
    }

    #[test]
    fn a_refusal_is_told_from_a_failure() {
        let message = || "why".to_string();
        assert_eq!(
            judge(Err((true, message())), None),
            ("unsupported", message())
        );
        assert_eq!(judge(Err((false, message())), None), ("error", message()));
        // Not an image, and nothing this build lacks.
        assert!(!decode("a.heic", b"junk").unwrap_err().0);
    }

    #[test]
    fn arguments_are_read() {
        let read = |list: &[&str]| arguments(list.iter().map(ToString::to_string));
        let parsed = read(&["--device", "GPU", "--samples", "a", "--samples", "b"]).unwrap();
        assert_eq!(parsed.device.as_deref(), Some("GPU"));
        assert_eq!(parsed.samples, [Path::new("a"), Path::new("b")]);
        assert!(read(&["--out"]).is_err());
        assert!(read(&["file.heic"]).is_err());
    }
}
