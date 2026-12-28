//! Shared fixture generation for the container integration tests.
//!
//! Fixtures are generated with `ffmpeg` at test time rather than committed,
//! following `TEST_FIXTURES.md`: generated inputs stay out of the repository,
//! and **tests skip gracefully when the tooling is absent**, so `cargo test`
//! passes on a machine with no ffmpeg.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Whether ffmpeg is available to generate fixtures.
pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Where generated fixtures live: a temp directory, never the repository.
fn fixture_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("rawshift-video-fixtures");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Generate a test clip, returning its path.
///
/// Cached across runs: regenerating clips for every test would dominate the
/// suite's runtime. Returns `None` when ffmpeg is missing or lacks the
/// encoder, which callers treat as a skip — the tests assert rawshift's
/// behaviour, not the machine's codec inventory.
pub fn clip(name: &str, args: &[&str]) -> Option<PathBuf> {
    if !ffmpeg_available() {
        return None;
    }
    let path = fixture_dir().join(name);
    if path.exists() {
        return Some(path);
    }

    // Generate to a unique name and rename into place. Tests run in parallel
    // and share this cache; writing directly to `path` would make it exist —
    // and so look ready — while ffmpeg is still filling it, and the other
    // tests would open a half-written file.
    // The name keeps its extension, which ffmpeg picks the container by.
    let staging = path.with_file_name(format!(
        "{}.{}.{name}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));

    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error"])
        .args(args)
        .arg(&staging)
        .status()
        .is_ok_and(|s| s.success());

    if !ok || !staging.exists() {
        let _ = std::fs::remove_file(&staging);
        return None;
    }
    // Rename is atomic within a filesystem, so `path` goes from absent to
    // complete with nothing observable in between. A concurrent generator
    // renaming its own copy over ours is harmless: both are complete.
    if std::fs::rename(&staging, &path).is_err() {
        let _ = std::fs::remove_file(&staging);
        return None;
    }
    Some(path)
}

/// A short H.264 clip with B-frames and a 12-frame GOP.
pub fn h264_mp4() -> Option<PathBuf> {
    clip(
        "h264.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x96:duration=2:rate=25",
            "-c:v",
            "libx264",
            "-bf",
            "3",
            "-g",
            "12",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
        ],
    )
}

/// The same content as HEVC — the case that motivated owning the sample index.
pub fn hevc_mp4() -> Option<PathBuf> {
    clip(
        "hevc.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x96:duration=2:rate=25",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error",
            "-g",
            "12",
            "-pix_fmt",
            "yuv420p",
        ],
    )
}

/// H.264 in a QuickTime container.
pub fn h264_mov() -> Option<PathBuf> {
    clip(
        "h264.mov",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x96:duration=1:rate=25",
            "-c:v",
            "libx264",
            "-g",
            "12",
            "-pix_fmt",
            "yuv420p",
        ],
    )
}

/// H.264 with B-frames and AAC audio, in fragments written as `movflags` says.
pub fn fragmented(name: &str, movflags: &str) -> Option<PathBuf> {
    clip(
        name,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x96:duration=2:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:v",
            "libx264",
            "-bf",
            "3",
            "-g",
            "12",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-movflags",
            movflags,
        ],
    )
}

/// The packets of one stream, as ffprobe reads them: `pts`, `dts`, `duration`,
/// `size`, and `pos`. `None` stands for a value it does not know.
pub fn ffprobe_packets(path: &Path, stream: &str) -> Option<Vec<[Option<i64>; 5]>> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", stream, "-show_entries"])
        .args([
            "packet=pts,dts,duration,size,pos",
            "-of",
            "csv=print_section=0",
        ])
        .arg(path)
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let packets = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split(',').map(|field| field.trim().parse().ok());
            std::array::from_fn(|_| fields.next().flatten())
        })
        .collect();
    Some(packets)
}

/// Ask ffprobe for values, as ground truth to compare rawshift against.
pub fn ffprobe(path: &Path, entries: &str, extra: &[&str]) -> Option<String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .arg(entries)
        .args(extra)
        .args(["-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(path)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A clip with Apple's key for the local creation time, and another one before it. The
/// extension of `name` picks the container.
pub fn creation_date(name: &str) -> Option<PathBuf> {
    clip(
        name,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x96:duration=1:rate=25",
            "-c:v",
            "mpeg4",
            "-movflags",
            "use_metadata_tags",
            "-metadata",
            "com.apple.quicktime.make=Apple",
            "-metadata",
            "com.apple.quicktime.creationdate=2023-07-14T21:03:11+0200",
        ],
    )
}
