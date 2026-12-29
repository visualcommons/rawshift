//! Reading the movie header, and mapping its tracks onto rawshift's model.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use mp4_atom::{
    Atom, Codec, Colr, Decode, DecodeAtom, Encode, FourCC, Ftyp, Header, Moof, Moov, Mvex,
    ReadAtom, ReadFrom, Trak, Visual,
};

use rawshift_core::metadata::URational;
use rawshift_core::{BitDepth, Dimensions, MetadataNamespace, MetadataValue};
use rawshift_video_core::{
    AudioCodecId, AudioTrack, ChromaSubsampling, CicpColor, CodecConfig, ContainerId, FourCc,
    OtherTrack, Rotation, Track, TrackId, TrackKind, VideoCodecId, VideoError, VideoMetadata,
    VideoResult, VideoTrack,
};

use crate::allow::{first_entry, keep_listed_atoms};
use crate::aperture::clean_aperture;
use crate::index::{SampleIndex, child, children, index_fragment, presentation_shift};
use crate::quicktime::{content_identifier, creation_date};

/// The name that appears in [`VideoError::Container`] messages.
pub const CONTAINER_NAME: &str = "MP4";

/// The sample entry types of ProRes 422 HQ, 422, 422 LT, 422 Proxy, 4444, and
/// 4444 XQ.
const PRORES_ENTRIES: [&[u8; 4]; 6] = [b"apch", b"apcn", b"apcs", b"apco", b"ap4h", b"ap4x"];

/// The sample entry types of uncompressed audio, AMR, and text.
const OTHER_ENTRIES: [&[u8; 4]; 13] = [
    b"ipcm", b"fpcm", b"sowt", b"twos", b"lpcm", b"in24", b"in32", b"fl32", b"fl64", b"s16l",
    b"samr", b"tx3g", b"wvtt",
];

/// The movie header, and everything derived from it.
pub struct Movie {
    /// One entry per track, in the file's own order.
    pub tracks: Vec<Track>,
    /// Sample indices, parallel to `tracks`.
    pub indices: Vec<SampleIndex>,
    /// The container flavour.
    pub container: ContainerId,
    /// File-level metadata.
    pub metadata: VideoMetadata,
}

impl Movie {
    /// Read `ftyp` and `moov`, and build the tracks and their sample indices.
    ///
    /// Walks the top-level atoms by header so that `mdat` — which is the whole
    /// media payload and routinely gigabytes — is skipped rather than read
    /// into memory. An atom that states a size past the end of the file ends the
    /// walk, so each step moves forward and stays inside the file.
    ///
    /// The movie header of a fragmented file is followed by a `moof` for each
    /// fragment, so there the walk goes on to the end of the file.
    ///
    /// # Errors
    ///
    /// [`VideoError::Container`] when no `moov` is present or an atom is
    /// malformed, and [`VideoError::Io`] for a reader failure.
    pub fn read<R: Read + Seek>(reader: &mut R) -> VideoResult<Self> {
        let end = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;

        let mut ftyp: Option<Ftyp> = None;
        let mut moov: Option<Moov> = None;
        let mut moov_end = end;
        let mut tracks = Vec::new();
        let mut recorded = None;
        let mut identifier = None;

        while let Some((header, next)) = next_atom(reader, end)? {
            if next > end {
                if header.kind == Moov::KIND {
                    return Err(VideoError::container(
                        CONTAINER_NAME,
                        "the moov atom runs past the end of the file",
                    ));
                }
                break;
            }

            match header.kind {
                Ftyp::KIND => {
                    ftyp = Ftyp::read_atom(&header, reader).ok();
                }
                Moov::KIND => {
                    moov_end = next;
                    let mut body = Vec::new();
                    let size = next - reader.stream_position()?;
                    reader.by_ref().take(size).read_to_end(&mut body)?;
                    // What the box layer does not get to see has to be read before it is gone.
                    recorded = creation_date(&body);
                    identifier = content_identifier(&body);
                    let entries: Vec<_> = children(&body, Trak::KIND).map(first_entry).collect();
                    let read = read_listed_atoms(body)
                        .map_err(|e| VideoError::container(CONTAINER_NAME, e))?;
                    // Both hold every `trak`, in the same order.
                    tracks = read
                        .trak
                        .iter()
                        .zip(entries)
                        .map(|(trak, entry)| map_track(trak, entry))
                        .collect();
                    moov = Some(read);
                }
                _ => {}
            }
            reader.seek(SeekFrom::Start(next))?;

            if ftyp.is_some() && moov.is_some() {
                break;
            }
        }

        let Some(moov) = moov else {
            return Err(VideoError::container(
                CONTAINER_NAME,
                "no moov atom: not a playable ISOBMFF file",
            ));
        };

        let container = container_of(ftyp.as_ref());
        let mut indices = Vec::with_capacity(moov.trak.len());

        // Shared by all tracks; see `SampleIndex::build`.
        let mut budget = end;
        for trak in &moov.trak {
            let mdia = &trak.mdia;
            let shift =
                presentation_shift(trak.edts.as_ref(), moov.mvhd.timescale, mdia.mdhd.timescale);
            let audio_timescale =
                (mdia.hdlr.handler.as_ref() == b"soun").then_some(mdia.mdhd.timescale);
            indices.push(SampleIndex::build(
                &mdia.minf.stbl,
                audio_timescale,
                shift,
                end,
                &mut budget,
            ));
        }

        let mut metadata = build_metadata(&moov, ftyp.as_ref(), container);
        metadata.common.datetime = recorded.unwrap_or_default();
        metadata.common.content_identifier = identifier;

        if let Some(mvex) = &moov.mvex {
            reader.seek(SeekFrom::Start(moov_end))?;
            read_fragments(reader, end, &moov, mvex, &mut indices, &mut budget)?;
            for (track, index) in tracks.iter_mut().zip(&indices) {
                count_fragments(track, index);
            }
            metadata.container.duration = fragmented_duration(&moov, mvex, &tracks);
        }

        for (track, index) in tracks.iter_mut().zip(&mut indices) {
            if is_prores(track) {
                index.mark_all_sync();
            }
            if let Track::Video(video) = track {
                video.frame_rate = index.frame_rate(video.time_base);
            }
        }

        Ok(Self {
            tracks,
            indices,
            container,
            metadata,
        })
    }
}

/// Decode what rawshift uses of `body`, the body of a `moov`. It is gone before the sample
/// indices are built, which need more memory.
fn read_listed_atoms(mut body: Vec<u8>) -> mp4_atom::Result<Moov> {
    keep_listed_atoms(&mut body)?;
    let header = Header {
        kind: Moov::KIND,
        size: None,
    };
    Moov::decode_atom(&header, &mut body.as_slice())
}

/// The header of the next top-level atom, and where the atom ends, which may be
/// past `end`, the end of the file. Leaves the reader at the atom's body.
///
/// `None` at the end of the file. A trailing partial atom is where damaged files
/// end, so that is `None` too, and does not fail a file whose `moov` was read.
fn next_atom<R: Read + Seek>(reader: &mut R, end: u64) -> VideoResult<Option<(Header, u64)>> {
    if reader.stream_position()? >= end {
        return Ok(None);
    }
    let Ok(header) = Header::read_from(reader) else {
        return Ok(None);
    };
    let body = reader.stream_position()?;
    // An atom with no stated size runs to the end of the file.
    let next = header
        .size
        .map_or(end, |size| body.saturating_add(size as u64));
    Ok(Some((header, next)))
}

/// Append the samples of every `moof` from the reader's position on to
/// `indices`, which are parallel to the movie's tracks.
fn read_fragments<R: Read + Seek>(
    reader: &mut R,
    end: u64,
    moov: &Moov,
    mvex: &Mvex,
    indices: &mut [SampleIndex],
    budget: &mut u64,
) -> VideoResult<()> {
    let defaults: HashMap<_, _> = mvex.trex.iter().map(|trex| (trex.track_id, trex)).collect();
    let mut tracks = HashMap::with_capacity(indices.len());
    for (trak, index) in moov.trak.iter().zip(indices) {
        tracks.entry(trak.tkhd.track_id).or_insert(index);
    }

    loop {
        let start = reader.stream_position()?;
        let Some((header, next)) = next_atom(reader, end)? else {
            break;
        };
        if next > end {
            break;
        }
        if header.kind == Moof::KIND {
            let mut moof = Vec::new();
            let size = next - reader.stream_position()?;
            reader.by_ref().take(size).read_to_end(&mut moof)?;
            index_fragment(&moof, start, &mut tracks, &defaults, end, budget);
        }
        reader.seek(SeekFrom::Start(next))?;
    }
    Ok(())
}

/// Give a track of a fragmented file the duration and frame count of the samples
/// that were found. Its own header covers only what is outside the fragments.
fn count_fragments(track: &mut Track, index: &SampleIndex) {
    let duration = ticks_to_duration(index.duration(), track.time_base());
    match track {
        Track::Video(video) => {
            video.duration = duration;
            video.frame_count = Some(index.samples().len() as u64);
        }
        Track::Audio(audio) => audio.duration = duration,
        Track::Other(other) => other.duration = duration,
        _ => {}
    }
}

/// The duration of a fragmented movie: the one it states for all fragments
/// together, or that of its longest track. A writer that could be interrupted
/// cannot state one up front.
fn fragmented_duration(moov: &Moov, mvex: &Mvex, tracks: &[Track]) -> Option<Duration> {
    let stated = mvex.mehd.as_ref().map_or(0, |mehd| mehd.fragment_duration);
    if stated != 0 {
        return ticks_to_duration(stated, URational::new(1, moov.mvhd.timescale.max(1)));
    }
    tracks
        .iter()
        .filter_map(|track| match track {
            Track::Video(video) => video.duration,
            Track::Audio(audio) => audio.duration,
            Track::Other(other) => other.duration,
            _ => None,
        })
        .max()
}

/// The container flavour implied by the `ftyp` brands.
///
/// The QuickTime brand `qt  ` means [`ContainerId::Mov`]; anything else with a
/// `ftyp` is MP4. A file with no `ftyp` is old-style QuickTime.
fn container_of(ftyp: Option<&Ftyp>) -> ContainerId {
    let Some(ftyp) = ftyp else {
        return ContainerId::Mov;
    };
    let quicktime = ftyp.major_brand.as_ref() == b"qt  "
        || ftyp.compatible_brands.iter().any(|b| b.as_ref() == b"qt  ");
    if quicktime {
        ContainerId::Mov
    } else {
        ContainerId::Mp4
    }
}

/// `entry` is the [`first_entry`] of the atom that `trak` was decoded from. The box layer does
/// not get to see all of them.
fn map_track(trak: &Trak, entry: Option<(FourCC, Vec<u8>)>) -> Track {
    let id = TrackId::new(trak.tkhd.track_id);
    let mdhd = &trak.mdia.mdhd;
    // The media timescale is the unit of this track's timestamps.
    let time_base = URational::new(1, mdhd.timescale.max(1));
    let duration = ticks_to_duration(mdhd.duration, time_base);
    let language = (!mdhd.language.is_empty()).then(|| mdhd.language.clone());

    let stbl = &trak.mdia.minf.stbl;
    let entry = entry.as_ref().map(|(kind, body)| (*kind, &body[..]));
    let kind = entry.map(|(kind, _)| kind);
    let codec = stbl.stsd.codecs.first();
    let video = codec
        .and_then(|codec| map_video_track(id, codec, time_base))
        .or_else(|| map_unread_video_track(id, trak, entry?, time_base));
    if let Some(mut video) = video {
        video.fourcc = kind.and_then(video_entry_type);
        video.duration = duration;
        video.frame_count = Some(stbl_sample_count(stbl));
        video.rotation = rotation_of(trak);
        if let (Some(_), Some((_, entry)), Some(size)) = (video.fourcc, entry, video.dimensions) {
            video.clean_aperture = clean_aperture(entry, size);
        }
        return Track::Video(video);
    }

    match kind.and_then(audio_codec_of) {
        Some(codec) => {
            let mut audio = AudioTrack::new(id, codec, time_base);
            audio.duration = duration;
            audio.language = language;
            Track::Audio(audio)
        }
        None => {
            let mut other = OtherTrack::new(id, TrackKind::Data, time_base);
            other.duration = duration;
            other.language = language;
            Track::Other(other)
        }
    }
}

/// A video track whose sample entry the box layer parses, or `None` for any
/// other sample entry.
fn map_video_track(id: TrackId, codec: &Codec, time_base: URational) -> Option<VideoTrack> {
    let (video_codec, visual, colr, config) = match codec {
        Codec::Avc1(a) => (
            VideoCodecId::H264,
            &a.visual,
            a.colr.as_ref(),
            encode_body(&a.avcc),
        ),
        Codec::Hvc1(h) => (
            VideoCodecId::Hevc,
            &h.visual,
            h.colr.as_ref(),
            encode_body(&h.hvcc),
        ),
        Codec::Hev1(h) => (
            VideoCodecId::Hevc,
            &h.visual,
            h.colr.as_ref(),
            encode_body(&h.hvcc),
        ),
        Codec::Av01(a) => (
            VideoCodecId::Av1,
            &a.visual,
            a.colr.as_ref(),
            encode_body(&a.av1c),
        ),
        Codec::Vp09(v) => (VideoCodecId::Vp9, &v.visual, None, Vec::new()),
        _ => return None,
    };

    let mut track = VideoTrack::new(
        id,
        video_codec,
        Dimensions::new(u32::from(visual.width), u32::from(visual.height)).ok(),
        time_base,
    )
    .with_codec_config(CodecConfig::new(config));
    track.color = colour_of(colr);
    if let Codec::Vp09(v) = codec {
        // VP9 decoders take no configuration record, but the box states these.
        track.bit_depth = BitDepth::from_bits(u32::from(v.vpcc.bit_depth));
        track.chroma = match v.vpcc.chroma_subsampling {
            0 | 1 => Some(ChromaSubsampling::Cs420),
            2 => Some(ChromaSubsampling::Cs422),
            3 => Some(ChromaSubsampling::Cs444),
            _ => None,
        };
    }
    Some(track)
}

/// A video track whose sample entry, of this type and body, the box layer does
/// not get, or `None` when the track handler is not video.
///
/// It stays a video track so that asking for a decoder answers "unsupported
/// codec" and not "no such track". Except for ProRes, the size comes from the
/// track header, which states the size the track is shown at.
fn map_unread_video_track(
    id: TrackId,
    trak: &Trak,
    (kind, entry): (FourCC, &[u8]),
    time_base: URational,
) -> Option<VideoTrack> {
    if trak.mdia.hdlr.handler.as_ref() != b"vide" {
        return None;
    }
    let is_prores = PRORES_ENTRIES.contains(&kind.as_ref());
    let codec = if is_prores {
        VideoCodecId::ProRes
    } else {
        VideoCodecId::Other
    };

    let tkhd = &trak.tkhd;
    let size = (!tkhd.size_is_aspect_ratio)
        .then(|| {
            Dimensions::new(
                u32::from(tkhd.width.integer()),
                u32::from(tkhd.height.integer()),
            )
        })
        .and_then(Result::ok);
    let mut video = VideoTrack::new(id, codec, size, time_base);
    if is_prores {
        read_prores_entry(&mut video, entry);
    }
    Some(video)
}

fn is_prores(track: &Track) -> bool {
    track
        .as_video()
        .is_some_and(|video| video.codec == VideoCodecId::ProRes)
}

/// Take the size and the colour of a ProRes track from `entry`, the body of its sample entry,
/// which the box layer does not read. What cannot be read changes nothing.
///
/// The size there is the coded one. The one in the track header, which is all there is for
/// other such codecs, can be cropped, or stretched to square pixels.
fn read_prores_entry(video: &mut VideoTrack, mut entry: &[u8]) -> Option<()> {
    let visual = Visual::decode(&mut entry).ok()?;
    if let Ok(size) = Dimensions::new(visual.width.into(), visual.height.into()) {
        video.dimensions = Some(size);
    }
    video.color = colour_of(child::<Colr>(entry).as_ref());
    Some(())
}

/// The type of a sample entry in a video track, or `None` for one that is known to be audio
/// or text, which a damaged file can have there.
fn video_entry_type(kind: FourCC) -> Option<FourCc> {
    let is_other = audio_codec_of(kind).is_some() || OTHER_ENTRIES.contains(&kind.as_ref());
    (!is_other).then(|| FourCc::new(kind.into()))
}

/// Re-encode a configuration atom back to its record body.
///
/// The box layer parses `avcC`/`hvcC` into fields, but a decoder wants the
/// record exactly as the file stored it — that is what a hardware decoder's
/// configuration input is defined in terms of. Encoding the body back is the
/// faithful round trip, and it keeps rawshift from having to re-serialise the
/// record itself.
fn encode_body<A: Atom>(atom: &A) -> Vec<u8> {
    let mut buf = Vec::new();
    // Encoding into a Vec cannot fail for these small, fully-owned atoms.
    if atom.encode(&mut buf).is_err() {
        return Vec::new();
    }
    // `encode` writes the full box; the record body is what follows the
    // 8-byte size and type header.
    buf.split_off(8.min(buf.len()))
}

/// Translate a `colr` box into rawshift's colour signalling.
///
/// `nclx` carries the full CICP triple plus the range flag; the older `nclc`
/// has no range flag, and studio range is the correct reading for it. An
/// absent or ICC-profile-only `colr` leaves everything unspecified, which
/// resolves by picture height at decode time.
fn colour_of(colr: Option<&Colr>) -> CicpColor {
    match colr {
        Some(Colr::Nclx {
            colour_primaries,
            transfer_characteristics,
            matrix_coefficients,
            full_range_flag,
        }) => CicpColor {
            primaries: *colour_primaries,
            transfer: *transfer_characteristics,
            matrix: *matrix_coefficients,
            full_range: *full_range_flag,
        },
        Some(Colr::Nclc {
            colour_primaries,
            transfer_characteristics,
            matrix_coefficients,
        }) => CicpColor {
            primaries: *colour_primaries,
            transfer: *transfer_characteristics,
            matrix: *matrix_coefficients,
            full_range: false,
        },
        _ => CicpColor::UNSPECIFIED,
    }
}

/// Recover display rotation from the `tkhd` matrix.
///
/// The matrix values are 16.16 fixed point; only `a`, `b`, `c`, `d` carry
/// rotation.
fn rotation_of(trak: &Trak) -> Rotation {
    let m = &trak.tkhd.matrix;
    let fixed = |v: i32| f64::from(v) / 65536.0;
    Rotation::from_display_matrix(fixed(m.a), fixed(m.b), fixed(m.c), fixed(m.d))
}

/// The codec of an audio sample entry of type `kind`, or `None` for any other type.
fn audio_codec_of(kind: FourCC) -> Option<AudioCodecId> {
    match kind.as_ref() {
        b"mp4a" => Some(AudioCodecId::Aac),
        b"Opus" => Some(AudioCodecId::Opus),
        b"fLaC" => Some(AudioCodecId::Flac),
        b"ac-3" | b"ec-3" => Some(AudioCodecId::Ac3),
        _ => None,
    }
}

fn stbl_sample_count(stbl: &mp4_atom::Stbl) -> u64 {
    match &stbl.stsz.samples {
        mp4_atom::StszSamples::Identical { count, .. } => u64::from(*count),
        mp4_atom::StszSamples::Different { sizes } => sizes.len() as u64,
    }
}

/// Convert a tick count in `time_base` units to a [`Duration`].
pub fn ticks_to_duration(ticks: u64, time_base: URational) -> Option<Duration> {
    if time_base.denominator == 0 {
        return None;
    }
    let seconds = ticks as f64 * f64::from(time_base.numerator) / f64::from(time_base.denominator);
    Duration::try_from_secs_f64(seconds).ok()
}

fn build_metadata(moov: &Moov, ftyp: Option<&Ftyp>, container: ContainerId) -> VideoMetadata {
    let mut md = VideoMetadata::default();
    let mvhd = &moov.mvhd;

    md.container.container = Some(container);
    md.container.timescale = Some(mvhd.timescale);
    md.container.duration =
        ticks_to_duration(mvhd.duration, URational::new(1, mvhd.timescale.max(1)));
    md.container.creation_time = Some(format_iso_time(mvhd.creation_time));
    md.container.modification_time = Some(format_iso_time(mvhd.modification_time));

    if let Some(ftyp) = ftyp {
        md.container.brands = std::iter::once(&ftyp.major_brand)
            .chain(ftyp.compatible_brands.iter())
            .map(|b| brand_string(b.as_ref()))
            .collect();
    }

    for brand in md.container.brands.clone() {
        md.push_container_entry(
            MetadataNamespace::Quicktime,
            "ftyp.brand",
            MetadataValue::Text(brand),
        );
    }
    md.push_container_entry(
        MetadataNamespace::Quicktime,
        "mvhd.timescale",
        MetadataValue::U64(u64::from(mvhd.timescale)),
    );

    md
}

/// Render a four-character brand, replacing non-printable bytes.
///
/// A crafted brand must not smuggle control characters into a log line or an
/// error message.
fn brand_string(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// Render an ISOBMFF timestamp as an ISO 8601 date-time in UTC.
///
/// ISOBMFF counts seconds from 1904-01-01, not the Unix epoch. Formatted here
/// rather than by pulling in a date library for one field.
pub fn format_iso_time(seconds_since_1904: u64) -> String {
    /// Seconds between 1904-01-01 and 1970-01-01.
    const EPOCH_OFFSET: u64 = 2_082_844_800;

    if seconds_since_1904 < EPOCH_OFFSET {
        // Before the Unix epoch: report the raw value rather than a wrong date.
        return format!("{seconds_since_1904} (seconds since 1904-01-01)");
    }
    let unix = seconds_since_1904 - EPOCH_OFFSET;

    let (days, time) = (unix / 86_400, unix % 86_400);
    let (hour, minute, second) = (time / 3_600, (time % 3_600) / 60, time % 60);
    let (year, month, day) = civil_from_days(days as i64);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Convert days since 1970-01-01 to a proleptic Gregorian date.
///
/// Howard Hinnant's `civil_from_days`: exact over the whole representable
/// range and table-free.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp4_atom::FourCC;

    #[test]
    fn the_isobmff_epoch_is_offset_from_unix_not_equal_to_it() {
        assert_eq!(format_iso_time(2_082_844_800), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_iso_time(2_082_844_800 + 1_705_321_845),
            "2024-01-15T12:30:45Z"
        );
    }

    #[test]
    fn a_timestamp_before_the_unix_epoch_reports_raw_rather_than_a_wrong_date() {
        let s = format_iso_time(0);
        assert!(s.contains("1904"), "{s}");
        assert!(!s.starts_with("1970"), "{s}");
    }

    #[test]
    fn civil_from_days_handles_leap_years_and_epoch_edges() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(59), (1970, 3, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(19_783), (2024, 3, 1));
    }

    #[test]
    fn the_quicktime_brand_selects_mov_from_either_position() {
        let major = Ftyp {
            major_brand: FourCC::new(b"qt  "),
            minor_version: 0,
            compatible_brands: vec![],
        };
        assert_eq!(container_of(Some(&major)), ContainerId::Mov);

        let compatible = Ftyp {
            major_brand: FourCC::new(b"isom"),
            minor_version: 0,
            compatible_brands: vec![FourCC::new(b"qt  ")],
        };
        assert_eq!(container_of(Some(&compatible)), ContainerId::Mov);
    }

    #[test]
    fn other_brands_are_mp4_and_a_missing_ftyp_is_legacy_quicktime() {
        let mp4 = Ftyp {
            major_brand: FourCC::new(b"isom"),
            minor_version: 512,
            compatible_brands: vec![FourCC::new(b"mp41")],
        };
        assert_eq!(container_of(Some(&mp4)), ContainerId::Mp4);
        assert_eq!(container_of(None), ContainerId::Mov);
    }

    #[test]
    fn nclx_colour_carries_the_full_cicp_triple_and_range() {
        let colr = Colr::Nclx {
            colour_primaries: 9,
            transfer_characteristics: 16,
            matrix_coefficients: 9,
            full_range_flag: true,
        };
        let c = colour_of(Some(&colr));
        assert_eq!((c.primaries, c.transfer, c.matrix), (9, 16, 9));
        assert!(c.full_range, "the range flag must survive");
    }

    #[test]
    fn nclc_colour_has_no_range_flag_and_reads_as_studio() {
        let colr = Colr::Nclc {
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
        };
        let c = colour_of(Some(&colr));
        assert_eq!(c.primaries, 1);
        assert!(
            !c.full_range,
            "nclc has no range flag; studio is the reading"
        );
    }

    #[test]
    fn an_absent_or_icc_only_colr_leaves_colour_unspecified() {
        assert_eq!(colour_of(None), CicpColor::UNSPECIFIED);
        let icc = Colr::Prof {
            profile: vec![0u8; 16],
        };
        assert_eq!(colour_of(Some(&icc)), CicpColor::UNSPECIFIED);
    }

    #[test]
    fn a_zero_size_is_none_and_the_track_survives() {
        let size = |width, height| {
            let mut entry = mp4_atom::Vp09::default();
            entry.visual.width = width;
            entry.visual.height = height;
            let track = map_video_track(
                TrackId::new(1),
                &Codec::Vp09(entry),
                URational::new(1, 1000),
            )
            .expect("a video sample entry");
            assert_eq!(track.codec, VideoCodecId::Vp9);
            track.dimensions.map(|d| (d.width(), d.height()))
        };
        assert_eq!(size(1920, 1080), Some((1920, 1080)));
        assert_eq!(size(0, 1080), None);
    }

    #[test]
    fn a_video_entry_keeps_the_type_the_file_gives_it() {
        let type_of = |kind| video_entry_type(FourCC::new(kind)).map(FourCc::get);
        for kind in [
            b"avc1", b"hvc1", b"hev1", b"av01", b"vp08", b"vp09", b"uncv", b"s263",
        ] {
            assert_eq!(type_of(kind), Some(*kind));
        }
        for kind in [b"mp4a", b"Opus", b"fLaC", b"ac-3", b"ec-3"] {
            assert_eq!(type_of(kind), None);
        }
        for kind in OTHER_ENTRIES {
            assert_eq!(type_of(kind), None);
        }
    }

    #[test]
    fn brands_are_sanitised_of_control_bytes() {
        assert_eq!(brand_string(b"isom"), "isom");
        assert_eq!(brand_string(b"qt  "), "qt  ");
        assert_eq!(brand_string(&[0x00, 0x1b, b'[', b'A']), "??[A");
    }
}
