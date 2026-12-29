//! Inspect a video file, decode its first frame, and then every frame, or those from a
//! time in seconds on, through the public API.
//!
//! ```text
//! cargo run -p rawshift-video --features full --example video_inspect -- FILE [SECONDS]
//! ```
//!
//! Everything except decoding works on every supported target with no
//! decoder at all; the decode step reports why when none is
//! available rather than failing the run.

use std::fs::File;

use rawshift_video::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: video_inspect FILE")?;

    let mut video = VideoFile::open(File::open(&path)?)?;

    println!("container : {}", video.container());
    let md = video.metadata();
    if !md.container.brands.is_empty() {
        println!("brands    : {}", md.container.brands.join(", "));
    }
    println!("duration  : {:?}", md.container.duration);
    if let Some(created) = &md.container.creation_time {
        println!("created   : {created}");
    }
    if let Some(recorded) = &md.common.datetime.datetime_original {
        let fraction = md.common.datetime.subsec_time.as_deref();
        let fraction = fraction.map_or(String::new(), |digits| format!(".{digits}"));
        let offset = md.common.datetime.offset_time.as_deref();
        let offset = offset.unwrap_or("(no offset)");
        println!("recorded  : {recorded}{fraction} {offset}");
    }
    if let Some(identifier) = &md.common.content_identifier {
        println!("live photo: {identifier}");
    }

    println!("\ntracks");
    for track in video.tracks() {
        match track {
            Track::Video(v) => println!(
                "  #{} video  {}{} {} rotation {} {:?} frames, {} fps, config {} bytes",
                v.id,
                v.codec,
                v.fourcc.map_or(String::new(), |f| format!(" ({f})")),
                v.dimensions.map_or("unsized".to_owned(), |d| format!(
                    "{}x{}",
                    d.width(),
                    d.height()
                )),
                v.rotation,
                v.frame_count,
                v.frame_rate.map_or("unknown".to_owned(), |r| format!(
                    "{}/{}",
                    r.numerator, r.denominator
                )),
                v.codec_config.as_bytes().len(),
            ),
            Track::Audio(a) => println!(
                "  #{} audio  {} {:?} Hz, {:?} channels",
                a.id, a.codec, a.sample_rate, a.channels
            ),
            other => println!("  #{} {:?}", other.id(), other.kind()),
        }
        if let Some(clean) = track.as_video().and_then(|v| v.clean_aperture) {
            println!(
                "     clean aperture {}x{} at {}, {}",
                clean.size.width(),
                clean.size.height(),
                clean.origin.x,
                clean.origin.y
            );
        }
        if let Some(codec_id) = track.codec_id() {
            println!("     codec id {codec_id:?}");
        }
    }

    println!("\ndecoders compiled in");
    for codec in available_decoders() {
        println!("  {} ({})", codec.id, codec.version);
    }

    let Some(track) = video.tracks().iter().find_map(Track::as_video) else {
        println!("\nno video track to decode");
        return Ok(());
    };
    println!(
        "\n{} decode available here: {} (in hardware: {})",
        track.codec,
        decode_available(track.codec),
        hw_decode_available(track.codec)
    );
    let (track, unit) = (track.id, track.time_base);

    match video.thumbnail() {
        Ok(Some(frame)) => println!(
            "first frame: {}x{} {:?} {}-bit, pts {:?}",
            frame.width(),
            frame.height(),
            frame.format(),
            frame.bit_depth(),
            frame.pts(),
        ),
        Ok(None) => println!("first frame: none decodable"),
        // A missing backend is the expected outcome on most targets, and is
        // reported rather than treated as a failure of the file.
        Err(e) if e.is_capability_gap() => {
            println!("first frame: unavailable — {e}");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    }

    let seconds: f64 = std::env::args().nth(2).map_or(Ok(0.0), |s| s.parse())?;
    let from = (seconds * f64::from(unit.denominator) / f64::from(unit.numerator)) as i64;
    match count_frames(&mut video, track, from) {
        Ok((count, first, last)) => {
            println!("frames from {seconds} s: {count}, pts {first:?} to {last:?}");
        }
        // The hardware does not take every stream.
        Err(e) if e.is_capability_gap() => println!("frames: unavailable — {e}"),
        Err(e) => return Err(e.into()),
    }

    Ok(())
}

/// Decodes the frames shown at `from` or later: how many, and the first and last time.
fn count_frames(
    video: &mut VideoFile,
    track: TrackId,
    from: i64,
) -> VideoResult<(usize, Option<i64>, Option<i64>)> {
    let mut decoder = video.decoder(track)?;
    // Lands on the keyframe before, so the frames up to `from` come out too.
    video.seek(track, SeekTo::Timestamp(from), SeekMode::Precise)?;
    let mut shown = (0, None, None);
    loop {
        let packet = video.next_packet()?;
        match &packet {
            Some(packet) if packet.track == track => decoder.send_packet(packet)?,
            Some(_) => continue,
            None => decoder.flush()?,
        }
        while let Some(frame) = decoder.receive_frame()? {
            if frame.pts().is_none_or(|pts| pts >= from) {
                shown = (shown.0 + 1, shown.1.or(frame.pts()), frame.pts());
            }
        }
        if packet.is_none() {
            return Ok(shown);
        }
    }
}
