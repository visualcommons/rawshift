//! Header metadata: the sets that describe the tracks of a file.

use std::collections::HashMap;

use rawshift_core::metadata::URational;
use rawshift_core::{BitDepth, Dimensions, MetadataNamespace, MetadataValue};
use rawshift_video_core::{
    AudioCodecId, AudioTrack, ChromaSubsampling, ContainerId, OtherTrack, Packet, Track, TrackId,
    TrackKind, VideoMetadata, VideoTrack,
};

use crate::klv::{Label, batch, local_set, u32_at, u64_at};
use crate::labels::{self, Mapping};

/// The kinds of set that matter here.
mod kind {
    pub const PREFACE: u8 = 0x2f;
    pub const IDENTIFICATION: u8 = 0x30;
    pub const ESSENCE_CONTAINER_DATA: u8 = 0x23;
    pub const MATERIAL_PACKAGE: u8 = 0x36;
    pub const SOURCE_PACKAGE: u8 = 0x37;
    pub const RGBA_DESCRIPTOR: u8 = 0x29;
    pub const AES3_DESCRIPTOR: u8 = 0x47;
    pub const WAVE_DESCRIPTOR: u8 = 0x48;
}

/// The tags of the properties that matter here. They are the same in every
/// file, unlike the ones a primer pack hands out.
mod tag {
    pub const INSTANCE: u16 = 0x3c0a;
    pub const PREFACE_MODIFIED: u16 = 0x3b02;
    pub const COMPANY: u16 = 0x3c01;
    pub const PRODUCT: u16 = 0x3c02;
    pub const VERSION: u16 = 0x3c04;
    pub const LINKED_PACKAGE: u16 = 0x2701;
    pub const INDEX_SID: u16 = 0x3f06;
    pub const BODY_SID: u16 = 0x3f07;
    pub const PACKAGE_ID: u16 = 0x4401;
    pub const PACKAGE_TRACKS: u16 = 0x4403;
    pub const PACKAGE_CREATED: u16 = 0x4405;
    pub const DESCRIPTOR: u16 = 0x4701;
    pub const TRACK_ID: u16 = 0x4801;
    pub const TRACK_NUMBER: u16 = 0x4804;
    pub const TRACK_SEQUENCE: u16 = 0x4803;
    pub const EDIT_RATE: u16 = 0x4b01;
    pub const DATA_DEFINITION: u16 = 0x0201;
    pub const DURATION: u16 = 0x0202;
    pub const SUB_DESCRIPTORS: u16 = 0x3f01;
    pub const LINKED_TRACK: u16 = 0x3006;
    pub const ESSENCE_CONTAINER: u16 = 0x3004;
    pub const PICTURE_CODING: u16 = 0x3201;
    pub const STORED_HEIGHT: u16 = 0x3202;
    pub const STORED_WIDTH: u16 = 0x3203;
    pub const SAMPLED_HEIGHT: u16 = 0x3204;
    pub const SAMPLED_WIDTH: u16 = 0x3205;
    pub const FRAME_LAYOUT: u16 = 0x320c;
    pub const TRANSFER: u16 = 0x3210;
    pub const PRIMARIES: u16 = 0x3219;
    pub const MATRIX: u16 = 0x321a;
    pub const COMPONENT_DEPTH: u16 = 0x3301;
    pub const HORIZONTAL_SUBSAMPLING: u16 = 0x3302;
    pub const BLACK_LEVEL: u16 = 0x3304;
    pub const WHITE_LEVEL: u16 = 0x3305;
    pub const VERTICAL_SUBSAMPLING: u16 = 0x3308;
    pub const SAMPLE_BITS: u16 = 0x3d01;
    pub const SAMPLING_RATE: u16 = 0x3d03;
    pub const SOUND_CODING: u16 = 0x3d06;
    pub const CHANNELS: u16 = 0x3d07;
    pub const BLOCK_ALIGN: u16 = 0x3d0a;
}

/// Set in [`tag::FRAME_LAYOUT`] when each of the two fields is stored on its
/// own, and the heights are those of one field.
const SEPARATE_FIELDS: u8 = 1;

/// The rate of a track that states none.
const DEFAULT_RATE: (u32, u32) = (25, 1);

/// One set: its kind, and its properties by tag.
struct Set {
    kind: u8,
    items: HashMap<u16, Vec<u8>>,
}

impl Set {
    fn bytes(&self, tag: u16) -> Option<&[u8]> {
        self.items.get(&tag).map(Vec::as_slice)
    }

    fn u32(&self, tag: u16) -> Option<u32> {
        u32_at(self.bytes(tag)?, 0)
    }

    fn label(&self, tag: u16) -> Option<Label> {
        self.bytes(tag)?.try_into().ok()
    }

    /// A fraction, neither part of which is zero or negative.
    fn rate(&self, tag: u16) -> Option<(u32, u32)> {
        let (a, b) = self.u32(tag).zip(u32_at(self.bytes(tag)?, 4))?;
        let positive = 1..=i32::MAX as u32;
        (positive.contains(&a) && positive.contains(&b)).then_some((a, b))
    }

    /// A text, stored as UTF-16.
    fn text(&self, tag: u16) -> Option<String> {
        let units: Vec<_> = self
            .bytes(tag)?
            .as_chunks()
            .0
            .iter()
            .map(|unit| u16::from_be_bytes(*unit))
            .take_while(|&unit| unit != 0)
            .collect();
        (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
    }

    /// A date and time. The file does not say in which time zone it is.
    fn time(&self, tag: u16) -> Option<String> {
        let &[y, z, month, day, hour, minute, second, _] = self.bytes(tag)? else {
            return None;
        };
        let year = u16::from_be_bytes([y, z]);
        (month != 0 && day != 0)
            .then(|| format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}"))
    }
}

/// The header metadata of one partition.
#[derive(Default)]
pub struct Sets {
    sets: Vec<Set>,
    /// Which set has an instance identifier.
    by_id: HashMap<Label, usize>,
}

/// A track that has essence in the file.
#[derive(Debug, Clone)]
pub struct EssenceTrack {
    pub track: Track,
    /// The essence container the track is in.
    pub body_sid: u32,
    /// The last four bytes of the key of its elements.
    pub number: [u8; 4],
    /// Edit units per second, as a fraction.
    pub edit_rate: (u32, u32),
    /// The duration, in edit units.
    pub duration: Option<u64>,
    /// Whether the labels say that the track is one element.
    pub clip_wrapped: Option<bool>,
    /// Whether every picture stands on its own.
    pub is_intra: bool,
    /// The bytes of one PCM sample of every channel, for a track whose times
    /// count samples.
    pub sample_size: Option<u32>,
}

impl Sets {
    /// Add one set.
    pub fn push(&mut self, kind: u8, data: &[u8]) {
        let items = local_set(data)
            .map(|(tag, value)| (tag, value.to_vec()))
            .collect();
        let set = Set { kind, items };
        if let Some(id) = set.label(tag::INSTANCE) {
            self.by_id.insert(id, self.sets.len());
        }
        self.sets.push(set);
    }

    fn of_kind(&self, kind: u8) -> impl Iterator<Item = &Set> {
        self.sets.iter().filter(move |set| set.kind == kind)
    }

    fn get(&self, id: &[u8]) -> Option<&Set> {
        self.sets.get(*self.by_id.get(id)?)
    }

    /// The set that property `tag` of `set` refers to.
    fn target(&self, set: &Set, tag: u16) -> Option<&Set> {
        self.get(set.bytes(tag)?)
    }

    /// The sets that the list in property `tag` of `set` refers to.
    fn targets<'a>(&'a self, set: &'a Set, tag: u16) -> impl Iterator<Item = &'a Set> {
        batch(set.bytes(tag).unwrap_or_default()).filter_map(|id| self.get(id))
    }

    /// Which essence container each index belongs to, for index segments that
    /// name only the index.
    pub fn body_of_index(&self, index_sid: u32) -> Option<u32> {
        self.of_kind(kind::ESSENCE_CONTAINER_DATA)
            .find(|data| data.u32(tag::INDEX_SID) == Some(index_sid))?
            .u32(tag::BODY_SID)
    }

    /// Every track with essence in this file.
    ///
    /// Packages also describe tapes and other files that the essence came from.
    /// Only the ones that a container is linked to are in this file.
    pub fn tracks(&self) -> Vec<EssenceTrack> {
        let mut out: Vec<EssenceTrack> = Vec::new();
        for data in self.of_kind(kind::ESSENCE_CONTAINER_DATA) {
            let Some(body_sid) = data.u32(tag::BODY_SID).filter(|&sid| sid != 0) else {
                continue;
            };
            let id = data.bytes(tag::LINKED_PACKAGE);
            let package = self
                .of_kind(kind::SOURCE_PACKAGE)
                .find(|package| id.is_some() && package.bytes(tag::PACKAGE_ID) == id);
            let Some(package) = package else { continue };

            let descriptor = self.target(package, tag::DESCRIPTOR);
            let descriptors: Vec<_> = match descriptor {
                Some(set) if set.bytes(tag::SUB_DESCRIPTORS).is_some() => {
                    self.targets(set, tag::SUB_DESCRIPTORS).collect()
                }
                other => other.into_iter().collect(),
            };
            for track in self.targets(package, tag::PACKAGE_TRACKS) {
                let Some(mut track) = self.track(track, &descriptors) else {
                    continue;
                };
                track.body_sid = body_sid;
                // Packages number their tracks on their own.
                if out.iter().any(|other| other.track.id() == track.track.id()) {
                    let last = out.iter().map(|other| other.track.id().get()).max();
                    let Some(next) = last.and_then(|id| id.checked_add(1)) else {
                        continue;
                    };
                    set_id(&mut track.track, TrackId::new(next));
                }
                out.push(track);
            }
        }
        share_clock(&mut out);
        out
    }

    /// Read a track of a package, or `None` for one without essence, such as a
    /// timecode track.
    fn track(&self, track: &Set, descriptors: &[&Set]) -> Option<EssenceTrack> {
        let id = track.u32(tag::TRACK_ID)?;
        let number = track.u32(tag::TRACK_NUMBER).unwrap_or(0);
        let sequence = self.target(track, tag::TRACK_SEQUENCE);
        let descriptor = descriptors
            .iter()
            .find(|set| set.u32(tag::LINKED_TRACK) == Some(id))
            .or(match descriptors {
                [only] => Some(only),
                _ => None,
            })
            .copied();
        let kind = sequence
            .and_then(|sequence| track_kind(sequence.label(tag::DATA_DEFINITION)?))
            .or_else(|| {
                // An unknown definition. The descriptor can only stand in for
                // one track.
                let set = descriptor.filter(|_| number != 0)?;
                if set.bytes(tag::STORED_WIDTH).is_some() {
                    Some(TrackKind::Video)
                } else if set.bytes(tag::SAMPLING_RATE).is_some() {
                    Some(TrackKind::Audio)
                } else {
                    Some(TrackKind::Data)
                }
            })
            .filter(|&kind| kind != TrackKind::Data || number != 0)?;

        let edit_rate = track.rate(tag::EDIT_RATE).unwrap_or(DEFAULT_RATE);
        // An unfinished file has -1 here.
        let duration = sequence
            .and_then(|sequence| u64_at(sequence.bytes(tag::DURATION)?, 0))
            .filter(|&duration| i64::try_from(duration).is_ok());
        let mapping = Mapping::new(descriptor.and_then(|set| set.label(tag::ESSENCE_CONTAINER)));
        let coding = descriptor.and_then(|set| set.label(tag::PICTURE_CODING));

        let mut out = EssenceTrack {
            track: Track::Other(OtherTrack::new(
                TrackId::new(id),
                TrackKind::Data,
                seconds(edit_rate),
            )),
            body_sid: 0,
            number: number.to_be_bytes(),
            edit_rate,
            duration,
            clip_wrapped: mapping.and_then(Mapping::is_clip_wrapped),
            is_intra: labels::is_intra(coding, mapping),
            sample_size: None,
        };
        match kind {
            TrackKind::Video => {
                let codec = labels::video_codec(coding, mapping);
                let mut video = VideoTrack::new(TrackId::new(id), codec, None, seconds(edit_rate));
                video.frame_rate = Some(URational::new(edit_rate.0, edit_rate.1));
                video.frame_count = duration;
                video.fourcc = labels::prores_code(coding);
                if let Some(set) = descriptor {
                    picture(&mut video, set);
                }
                out.track = Track::Video(video);
            }
            TrackKind::Audio => {
                let coding = descriptor.and_then(|set| set.label(tag::SOUND_CODING));
                let is_wave = descriptor.is_some_and(|set| {
                    matches!(set.kind, kind::AES3_DESCRIPTOR | kind::WAVE_DESCRIPTOR)
                });
                let codec = labels::audio_codec(coding, mapping, is_wave);
                let mut audio = AudioTrack::new(TrackId::new(id), codec, seconds(edit_rate));
                if let Some(set) = descriptor {
                    out.sample_size = sound(&mut audio, set);
                }
                out.track = Track::Audio(audio);
            }
            _ => {}
        }
        Some(out)
    }

    /// The facts about the file as a whole.
    pub fn metadata(&self, tracks: &[EssenceTrack]) -> VideoMetadata {
        let mut out = VideoMetadata::default();
        let container = &mut out.container;
        container.container = Some(ContainerId::Mxf);
        container.duration = tracks
            .iter()
            .filter_map(|track| {
                let ticks = i64::try_from(track.duration?).ok()?;
                Packet::timestamp_to_duration(ticks, seconds(track.edit_rate))
            })
            .max();
        container.creation_time = self
            .of_kind(kind::MATERIAL_PACKAGE)
            .find_map(|package| package.time(tag::PACKAGE_CREATED));
        container.modification_time = self
            .of_kind(kind::PREFACE)
            .find_map(|preface| preface.time(tag::PREFACE_MODIFIED));

        // The first one is what wrote the file, and later ones changed it.
        if let Some(writer) = self.of_kind(kind::IDENTIFICATION).next() {
            container.writing_app = writer.text(tag::PRODUCT);
            for (name, tag) in [
                ("CompanyName", tag::COMPANY),
                ("ProductName", tag::PRODUCT),
                ("VersionString", tag::VERSION),
            ] {
                if let Some(value) = writer.text(tag) {
                    out.push_container_entry(
                        MetadataNamespace::Other,
                        format!("mxf.{name}"),
                        MetadataValue::Text(value),
                    );
                }
            }
        }
        out
    }
}

/// Give the tracks that count content packages the rate of the pictures.
///
/// A sound track can state its sampling rate as its edit rate, although one
/// element holds a frame's worth of samples.
fn share_clock(tracks: &mut [EssenceTrack]) {
    for at in 0..tracks.len() {
        let video = tracks
            .iter()
            .find(|other| other.body_sid == tracks[at].body_sid && other.track.as_video().is_some())
            .map(|video| video.edit_rate);
        let track = &mut tracks[at];
        let duration = track
            .duration
            .and_then(|ticks| i64::try_from(ticks).ok())
            .and_then(|ticks| Packet::timestamp_to_duration(ticks, seconds(track.edit_rate)));
        let clock = video.filter(|_| track.sample_size.is_none());
        match &mut track.track {
            Track::Video(video) => video.duration = duration,
            Track::Audio(audio) => {
                audio.duration = duration;
                audio.time_base = clock.map_or(audio.time_base, seconds);
            }
            Track::Other(other) => {
                other.duration = duration;
                other.time_base = clock.map_or(other.time_base, seconds);
            }
            _ => {}
        }
    }
}

fn set_id(track: &mut Track, id: TrackId) {
    match track {
        Track::Video(video) => video.id = id,
        Track::Audio(audio) => audio.id = id,
        Track::Other(other) => other.id = id,
        _ => {}
    }
}

/// The duration of one edit unit, in seconds.
pub fn seconds((units, seconds): (u32, u32)) -> URational {
    URational::new(seconds, units)
}

/// What a data definition stands for, among the kinds that have essence.
fn track_kind(definition: Label) -> Option<TrackKind> {
    // The labels of older Avid files are not in the register.
    const AVID: [u8; 8] = [0x80, 0x7d, 0x00, 0x60, 0x08, 0x14, 0x3e, 0x6f];

    match definition[8..13] {
        [0x01, 0x03, 0x02, 0x02, 0x01] => Some(TrackKind::Video),
        [0x01, 0x03, 0x02, 0x02, 0x02] => Some(TrackKind::Audio),
        [0x01, 0x03, 0x02, 0x02, 0x03] => Some(TrackKind::Data),
        [0x6f, 0x3c, 0x8c, 0xe1, 0x6c] if definition.starts_with(&AVID) => Some(TrackKind::Video),
        [0x78, 0xe1, 0xeb, 0xe1, 0x6c] if definition.starts_with(&AVID) => Some(TrackKind::Audio),
        _ => None,
    }
}

/// Read a picture descriptor.
fn picture(video: &mut VideoTrack, set: &Set) {
    // What is stored can have padding below, such as 1088 lines for 1080.
    let width = set.u32(tag::SAMPLED_WIDTH).or(set.u32(tag::STORED_WIDTH));
    let height = set.u32(tag::SAMPLED_HEIGHT).or(set.u32(tag::STORED_HEIGHT));
    let fields = match set.bytes(tag::FRAME_LAYOUT) {
        Some([SEPARATE_FIELDS]) => 2,
        _ => 1,
    };
    video.dimensions = width
        .zip(height)
        .and_then(|(width, height)| Dimensions::new(width, height.checked_mul(fields)?).ok());

    let depth = set.u32(tag::COMPONENT_DEPTH);
    video.bit_depth = depth.and_then(BitDepth::from_bits);
    video.chroma = if set.kind == kind::RGBA_DESCRIPTOR {
        Some(ChromaSubsampling::Cs444)
    } else {
        // The vertical factor is optional, and 1 when it is missing.
        let vertical = set.u32(tag::VERTICAL_SUBSAMPLING).unwrap_or(1);
        match (set.u32(tag::HORIZONTAL_SUBSAMPLING), vertical) {
            (Some(1), 1) => Some(ChromaSubsampling::Cs444),
            (Some(2), 1) => Some(ChromaSubsampling::Cs422),
            (Some(2), 2) => Some(ChromaSubsampling::Cs420),
            _ => None,
        }
    };
    video.color = labels::color(
        set.label(tag::PRIMARIES),
        set.label(tag::TRANSFER),
        set.label(tag::MATRIX),
    );
    let largest = depth
        .and_then(|depth| 1u32.checked_shl(depth))
        .map(|codes| codes - 1);
    video.color.full_range = set.u32(tag::BLACK_LEVEL) == Some(0)
        && largest.is_some()
        && set.u32(tag::WHITE_LEVEL) == largest;
}

/// Read a sound descriptor. Returns the size of a sample when the track is PCM.
fn sound(audio: &mut AudioTrack, set: &Set) -> Option<u32> {
    let rate = set.rate(tag::SAMPLING_RATE);
    let channels = set.u32(tag::CHANNELS).filter(|&channels| channels != 0);
    audio.sample_rate = rate.map(|(samples, seconds)| samples / seconds);
    audio.channels = channels.and_then(|channels| u16::try_from(channels).ok());
    if audio.codec != AudioCodecId::Pcm {
        return None;
    }
    let block = set
        .bytes(tag::BLOCK_ALIGN)
        .and_then(|value| Some(u16::from_be_bytes(*value.first_chunk()?).into()));
    let size = block.filter(|&size| size != 0).or_else(|| {
        let bytes = set.u32(tag::SAMPLE_BITS)?.div_ceil(8);
        bytes.checked_mul(channels?).filter(|&size| size != 0)
    })?;
    audio.time_base = seconds(rate?);
    Some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CDCI_DESCRIPTOR: u8 = 0x28;

    fn described(kind: u8, items: &[(u16, u32)]) -> VideoTrack {
        let mut set = Set {
            kind,
            items: HashMap::new(),
        };
        for &(tag, value) in items {
            // The frame layout is one byte, and the rest here are four.
            let value = match tag {
                tag::FRAME_LAYOUT => vec![value as u8],
                _ => value.to_be_bytes().to_vec(),
            };
            set.items.insert(tag, value);
        }
        let codec = rawshift_video_core::VideoCodecId::Other;
        let mut video = VideoTrack::new(TrackId::new(1), codec, None, seconds(DEFAULT_RATE));
        picture(&mut video, &set);
        video
    }

    #[test]
    fn separate_fields_make_a_frame_of_twice_their_height() {
        let height = |layout| {
            let size = [
                (tag::STORED_WIDTH, 1920),
                (tag::STORED_HEIGHT, 540),
                (tag::FRAME_LAYOUT, layout),
            ];
            let video = described(CDCI_DESCRIPTOR, &size);
            video.dimensions.unwrap().height()
        };
        assert_eq!(height(u32::from(SEPARATE_FIELDS)), 1080);
        assert_eq!(height(0), 540);
        assert_eq!(height(3), 540);
    }

    #[test]
    fn chroma_comes_from_the_descriptor_and_its_factors() {
        let chroma = |horizontal, vertical: Option<u32>| {
            let mut items = vec![(tag::HORIZONTAL_SUBSAMPLING, horizontal)];
            items.extend(vertical.map(|factor| (tag::VERTICAL_SUBSAMPLING, factor)));
            described(CDCI_DESCRIPTOR, &items).chroma
        };
        assert_eq!(chroma(2, Some(2)), Some(ChromaSubsampling::Cs420));
        assert_eq!(chroma(2, Some(1)), Some(ChromaSubsampling::Cs422));
        assert_eq!(chroma(2, None), Some(ChromaSubsampling::Cs422));
        assert_eq!(chroma(1, None), Some(ChromaSubsampling::Cs444));
        assert_eq!(chroma(4, None), None);
        // RGB has no factors.
        let rgb = described(kind::RGBA_DESCRIPTOR, &[]);
        assert_eq!(rgb.chroma, Some(ChromaSubsampling::Cs444));
        assert_eq!(described(CDCI_DESCRIPTOR, &[]).chroma, None);
    }

    #[test]
    fn data_definitions_of_the_register_and_of_avid_are_known() {
        let registered = |kind| {
            let label = [6, 0x0e, 0x2b, 0x34, 4, 1, 1, 1, 1, 3, 2, 2, kind, 0, 0, 0];
            track_kind(label)
        };
        assert_eq!(registered(1), Some(TrackKind::Video));
        assert_eq!(registered(2), Some(TrackKind::Audio));
        assert_eq!(registered(3), Some(TrackKind::Data));
        assert_eq!(registered(9), None);

        let mut avid = [
            0x80, 0x7d, 0x00, 0x60, 0x08, 0x14, 0x3e, 0x6f, 0x6f, 0x3c, 0x8c, 0xe1, 0x6c, 0xef,
            0x11, 0xd2,
        ];
        assert_eq!(track_kind(avid), Some(TrackKind::Video));
        avid[8..11].copy_from_slice(&[0x78, 0xe1, 0xeb]);
        assert_eq!(track_kind(avid), Some(TrackKind::Audio));
        avid[0] = 6;
        assert_eq!(track_kind(avid), None);
    }
}
