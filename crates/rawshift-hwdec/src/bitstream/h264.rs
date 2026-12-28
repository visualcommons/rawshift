//! H.264 parameter sets and slice headers, and the VAAPI buffers made from them.
//!
//! Section numbers are those of ITU-T H.264 (V14, 08/2021). What a picture refers to, and
//! when it is output, is worked out in [`dpb`](super::dpb).
//!
//! A parameter set is kept as bytes and read when a picture uses it, so one that nothing
//! uses cannot fail a stream. Reading reports what is malformed. Whether the backend decodes
//! it is a separate question, which [`Sps::require_in_scope`] and [`Pps::require_in_scope`]
//! answer.

use std::collections::HashMap;

use super::bits::{BitReader, OutOfScope, PResult, ParseError, Rbsp, rbsp_from_nal_payload};
#[cfg(hwdec_backend = "vaapi")]
use super::dpb::{H264Plan, H264Reference, List};
use crate::VideoSignal;
#[cfg(hwdec_backend = "vaapi")]
use crate::vaapi::sys;

// NAL unit types (Table 7-1).
const NAL_SLICE: u8 = 1;
const NAL_PARTITION_A: u8 = 2;
const NAL_PARTITION_C: u8 = 4;
const NAL_IDR: u8 = 5;
const NAL_SEI: u8 = 6;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;

/// The type of a NAL unit (§7.3.1).
fn nal_type(nal: &[u8]) -> PResult<u8> {
    match nal.first() {
        Some(header) if header & 0x80 == 0 => Ok(header & 0x1f),
        Some(_) => Err(ParseError("H.264 NAL unit with the forbidden bit set")),
        None => Err(ParseError("empty H.264 NAL unit")),
    }
}

/// Whether other pictures may refer to the one a NAL unit is part of: `nal_ref_idc`.
fn is_reference(nal: &[u8]) -> bool {
    nal.first().is_some_and(|header| header & 0x60 != 0)
}

// ── avcC ────────────────────────────────────────────────────────────────────

/// What is needed of an `AVCDecoderConfigurationRecord` (ISO/IEC 14496-15 §5.3.3.1).
#[derive(Debug)]
pub struct Avcc {
    /// The width of the length before each NAL unit of a packet: 1, 2, or 4.
    pub nal_length_size: usize,
    pub sets: ParameterSets,
}

/// Reads an `avcC` record.
///
/// The fields for the High profiles after the parameter sets are not read. Many muxers leave
/// them out, and the sequence parameter set states the same.
pub fn parse_avcc(record: &[u8]) -> PResult<Avcc> {
    const TRUNCATED: super::bits::HeaderError = ParseError("avcC is truncated");
    if record.first().ok_or(TRUNCATED)? != &1 {
        return Err(ParseError("avcC has an unknown version"));
    }
    let nal_length_size = match (record.get(4).ok_or(TRUNCATED)? & 3) + 1 {
        3 => return Err(ParseError("avcC states an illegal length of 3 bytes")),
        size => usize::from(size),
    };
    let mut sets = ParameterSets::default();
    let mut rest = &record[5..];
    for count_mask in [0x1f, 0xff] {
        let (&count, mut units) = rest.split_first().ok_or(TRUNCATED)?;
        for _ in 0..count & count_mask {
            let (size, tail) = units.split_first_chunk().ok_or(TRUNCATED)?;
            let size = usize::from(u16::from_be_bytes(*size));
            let (nal, tail) = tail.split_at_checked(size).ok_or(TRUNCATED)?;
            sets.store(nal)?;
            units = tail;
        }
        rest = units;
    }
    Ok(Avcc {
        nal_length_size,
        sets,
    })
}

// ── Parameter set storage ───────────────────────────────────────────────────

/// The parameter sets of a stream, by their ids. A later one replaces an earlier one.
#[derive(Debug, Clone, Default)]
pub struct ParameterSets {
    sequences: HashMap<u32, Vec<u8>>,
    pictures: HashMap<u32, Vec<u8>>,
}

impl ParameterSets {
    /// Keeps `nal` if it is a parameter set, and ignores it if not.
    pub fn store(&mut self, nal: &[u8]) -> PResult<()> {
        match nal_type(nal)? {
            NAL_SPS => {
                let rbsp = rbsp_of(nal);
                let mut r = BitReader::new(&rbsp.data);
                r.skip(24)?; // profile, constraint flags, and level
                let id = r.ue_max(31, SPS_ID_RANGE)?;
                self.sequences.insert(id, nal.to_vec());
            }
            NAL_PPS => {
                let rbsp = rbsp_of(nal);
                let id = BitReader::new(&rbsp.data).ue_max(255, PPS_ID_RANGE)?;
                self.pictures.insert(id, nal.to_vec());
            }
            _ => {}
        }
        Ok(())
    }

    /// The sequence parameter sets, read, in the order of their ids.
    pub fn sequences(&self) -> impl Iterator<Item = PResult<Sps>> {
        let mut ids: Vec<_> = self.sequences.iter().collect();
        ids.sort_unstable_by_key(|(id, _)| **id);
        ids.into_iter().map(|(_, nal)| parse_sps(nal))
    }

    /// The two sets that the picture parameter set `id` selects, once both are in scope.
    fn active(&self, id: u32) -> PResult<(Sps, Pps)> {
        let nal = self
            .pictures
            .get(&id)
            .ok_or(ParseError("slice names a missing PPS"))?;
        let rbsp = rbsp_of(nal);
        let mut r = BitReader::new(&rbsp.data);
        r.ue()?;
        let sps = self
            .sequences
            .get(&r.ue_max(31, SPS_ID_RANGE)?)
            .ok_or(ParseError("PPS names a missing SPS"))?;
        let sps = parse_sps(sps)?;
        // Before the PPS, whose syntax depends on it.
        sps.require_in_scope()?;
        let pps = parse_pps(nal, &sps)?;
        pps.require_in_scope()?;
        Ok((sps, pps))
    }

    /// Reads the picture in `nals`, one access unit.
    pub fn picture<'a>(&self, nals: &[&'a [u8]]) -> PResult<Picture<'a>> {
        let mut active: Option<(Sps, Pps)> = None;
        let mut slices: Vec<Slice<'a>> = Vec::new();
        for &nal in nals {
            match nal_type(nal)? {
                NAL_SLICE | NAL_IDR => {}
                NAL_PARTITION_A..=NAL_PARTITION_C => {
                    return Err(OutOfScope("H.264 data partitioning"));
                }
                // Among them slices of auxiliary pictures (19) and of other layers and
                // views (20 and 21), without which the base picture decodes.
                _ => continue,
            }
            let rbsp = header_rbsp_of(nal);
            let pps_id = slice_pps_id(&rbsp)?;
            let (sps, pps) = match &mut active {
                Some(active) if active.1.id == pps_id => active,
                Some(_) => {
                    return Err(OutOfScope(
                        "H.264 slices of one picture with different PPSs",
                    ));
                }
                none => none.insert(self.active(pps_id)?),
            };
            let header = parse_slice_header(nal, &rbsp, sps, pps)?;
            // A copy of a primary slice, for when that is lost.
            if header.redundant_pic_cnt > 0 {
                continue;
            }
            if header.field.is_some() {
                return Err(OutOfScope("H.264 field pictures (PAFF)"));
            }
            if matches!(header.kind, SliceKind::Sp | SliceKind::Si) {
                return Err(OutOfScope("H.264 switching slices"));
            }
            if slices.len() == super::MOST_SLICES {
                return Err(super::TOO_MANY_SLICES);
            }
            let slice = Slice { nal, header };
            if let Some(first) = slices.first()
                && !first.is_of_same_picture(&slice)
            {
                return Err(ParseError("H.264 access unit with slices of two pictures"));
            }
            slices.push(slice);
        }
        let (Some((sps, pps)), Some(first)) = (active, slices.first()) else {
            return Err(ParseError("H.264 access unit without a slice"));
        };
        if !slices.iter().any(|slice| slice.header.first_mb == 0) {
            return Err(ParseError("the first slice of an H.264 picture is missing"));
        }
        if !slices.is_sorted_by(|a, b| a.header.first_mb < b.header.first_mb) {
            return Err(OutOfScope("H.264 slices in arbitrary order"));
        }
        let is_reference = is_reference(first.nal);
        if is_idr(first.nal) && !is_reference {
            return Err(ParseError("an H.264 IDR picture that is no reference"));
        }
        Ok(Picture {
            is_reference,
            is_random_access_point: is_random_access_point(nals),
            sps,
            pps,
            slices,
        })
    }
}

fn is_idr(nal: &[u8]) -> bool {
    nal_type(nal) == Ok(NAL_IDR)
}

/// Whether `nals`, one access unit, hold a slice.
pub fn has_slice(nals: &[&[u8]]) -> bool {
    nals.iter()
        .any(|nal| matches!(nal_type(nal), Ok(NAL_SLICE..=NAL_IDR)))
}

/// Whether other pictures can refer to the one in `nals`, as far as the first bytes of its
/// slices tell.
pub fn can_be_reference(nals: &[&[u8]]) -> bool {
    nals.iter()
        .any(|nal| matches!(nal_type(nal), Ok(NAL_SLICE..=NAL_IDR)) && is_reference(nal))
}

/// Whether decoding can start on `nals`, one access unit: an IDR picture, or a reference
/// picture with a recovery point that promises exact pictures from it on.
///
/// `rawshift_video_core::nal::is_random_access_point` answers the same, for demuxers.
pub fn is_random_access_point(nals: &[&[u8]]) -> bool {
    let mut recovers = false;
    for nal in nals {
        // The messages come before the slices, so the first slice decides.
        match nal_type(nal) {
            Ok(NAL_IDR) => return true,
            Ok(NAL_SLICE | NAL_PARTITION_A) => return recovers && is_reference(nal),
            Ok(NAL_SEI) => recovers |= recovers_at_once(nal).unwrap_or(false),
            _ => {}
        }
    }
    false
}

/// Whether a supplemental enhancement unit has a recovery point message with a
/// `recovery_frame_cnt` of 0 and `exact_match_flag` set (§D.1.8).
fn recovers_at_once(nal: &[u8]) -> PResult<bool> {
    const RECOVERY_POINT: usize = 6;
    let rbsp = rbsp_of(nal);
    // Once for the unit: a search for each message takes quadratic time where zeros follow.
    let stop = stop_bit(&rbsp);
    let mut r = BitReader::new(&rbsp.data);
    while r.bit_pos() < stop {
        // A type or size is the sum of its bytes, the last of which is not 255 (§7.3.2.3.1).
        let mut sum = || -> PResult<usize> {
            let mut sum = 0;
            loop {
                let byte = r.bits(8)?;
                sum += byte as usize;
                if byte != 255 {
                    return Ok(sum);
                }
            }
        };
        let (kind, size) = (sum()?, sum()?);
        if kind == RECOVERY_POINT {
            return Ok(r.ue()? == 0 && r.flag()?);
        }
        r.skip(size * 8)?;
    }
    Ok(false)
}

// ── Raw byte sequence payloads ──────────────────────────────────────────────

/// The payload of a NAL unit without emulation prevention bytes.
fn rbsp_of(nal: &[u8]) -> Rbsp {
    rbsp_from_nal_payload(nal.get(1..).unwrap_or_default())
}

/// The start of the payload of a slice, as long as a header can be: the drivers take its
/// length in 16 bits. The macroblocks after it can be megabytes.
fn header_rbsp_of(nal: &[u8]) -> Rbsp {
    // Up to a third of the bytes are emulation prevention bytes.
    const LONGEST: usize = (u16::MAX as usize).div_ceil(8) * 3 / 2;
    rbsp_of(&nal[..nal.len().min(1 + LONGEST)])
}

/// The position of the stop bit, the last bit that is set, or 0 without one. Data is left
/// before it as long as `more_rbsp_data()` (§7.2) is true.
///
/// This reads the zeros at the end of the unit, so a loop must not call it for each step.
fn stop_bit(rbsp: &Rbsp) -> usize {
    #[cfg(test)]
    tests::STOP_BIT_SEARCHES.with(|count| count.set(count.get() + 1));
    let last = rbsp.data.iter().rposition(|&byte| byte != 0);
    last.map_or(0, |last| {
        last * 8 + 7 - rbsp.data[last].trailing_zeros() as usize
    })
}

// ── Scaling lists ───────────────────────────────────────────────────────────

/// Weights in the order the stream codes them, the frame zigzag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalingLists {
    /// Intra Y, Cb, and Cr, then inter Y, Cb, and Cr.
    size_4x4: [[u8; 16]; 6],
    /// Intra Y and inter Y. The chroma ones exist in 4:4:4 only.
    size_8x8: [[u8; 64]; 2],
}

/// `Default_4x4_Intra` and `Default_4x4_Inter` (Table 7-3).
const DEFAULT_4X4: [[u8; 16]; 2] = [
    [
        6, 13, 13, 20, 20, 20, 28, 28, 28, 28, 32, 32, 32, 37, 37, 42,
    ],
    [
        10, 14, 14, 20, 20, 20, 24, 24, 24, 24, 27, 27, 27, 30, 30, 34,
    ],
];

/// `Default_8x8_Intra` and `Default_8x8_Inter` (Table 7-4).
const DEFAULT_8X8: [[u8; 64]; 2] = [
    [
        6, 10, 10, 13, 11, 13, 16, 16, 16, 16, 18, 18, 18, 18, 18, 23, //
        23, 23, 23, 23, 23, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27, //
        27, 27, 27, 27, 29, 29, 29, 29, 29, 29, 29, 31, 31, 31, 31, 31, //
        31, 33, 33, 33, 33, 33, 36, 36, 36, 36, 38, 38, 38, 40, 40, 42,
    ],
    [
        9, 13, 13, 15, 13, 15, 17, 17, 17, 17, 19, 19, 19, 19, 19, 21, //
        21, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 24, 24, 24, 24, //
        24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27, 27, //
        27, 28, 28, 28, 28, 28, 30, 30, 30, 30, 32, 32, 32, 33, 33, 35,
    ],
];

impl ScalingLists {
    /// `Flat_4x4_16` and `Flat_8x8_16`, of a stream that codes no lists.
    const FLAT: Self = Self {
        size_4x4: [[16; 16]; 6],
        size_8x8: [[16; 64]; 2],
    };

    /// What fall-back rule set A (Table 7-2) uses for the first list of each kind.
    const DEFAULT: Self = Self {
        size_4x4: [
            DEFAULT_4X4[0],
            DEFAULT_4X4[0],
            DEFAULT_4X4[0],
            DEFAULT_4X4[1],
            DEFAULT_4X4[1],
            DEFAULT_4X4[1],
        ],
        size_8x8: DEFAULT_8X8,
    };

    /// Reads the lists of a parameter set, `count_8x8` of them of the larger size.
    ///
    /// The first list of each kind falls back to that of `fallback` when the stream does not
    /// code it, and every other one to the list before it of its kind. That is rule set A
    /// with the default lists, and B with those of the SPS.
    fn parse(r: &mut BitReader<'_>, count_8x8: usize, fallback: &Self) -> PResult<Self> {
        let mut lists = fallback.clone();
        for i in 0..6 {
            lists.size_4x4[i] = match parse_scaling_list(r)? {
                CodedList::Weights(weights) => weights,
                CodedList::Default => DEFAULT_4X4[i / 3],
                CodedList::Absent if i % 3 == 0 => fallback.size_4x4[i],
                CodedList::Absent => lists.size_4x4[i - 1],
            };
        }
        for i in 0..count_8x8 {
            let list = parse_scaling_list(r)?;
            // The rest are for the chroma of 4:4:4, which is not decoded.
            if let Some(kept) = lists.size_8x8.get_mut(i) {
                *kept = match list {
                    CodedList::Weights(weights) => weights,
                    CodedList::Default => DEFAULT_8X8[i],
                    CodedList::Absent => fallback.size_8x8[i],
                };
            }
        }
        Ok(lists)
    }
}

/// One `scaling_list()` after its presence flag.
enum CodedList<const N: usize> {
    Absent,
    /// `UseDefaultScalingMatrixFlag`.
    Default,
    Weights([u8; N]),
}

/// Reads a presence flag and the `scaling_list()` (§7.3.2.1.1.1) after it.
fn parse_scaling_list<const N: usize>(r: &mut BitReader<'_>) -> PResult<CodedList<N>> {
    if !r.flag()? {
        return Ok(CodedList::Absent);
    }
    let mut weights = [0u8; N];
    let (mut last, mut next) = (8u8, 8u8);
    for (j, weight) in weights.iter_mut().enumerate() {
        if next != 0 {
            let delta = i8::try_from(r.se()?)
                .map_err(|_| ParseError("H.264 scaling list delta out of range"))?;
            next = last.wrapping_add_signed(delta);
            if j == 0 && next == 0 {
                return Ok(CodedList::Default);
            }
        }
        if next != 0 {
            last = next;
        }
        *weight = last;
    }
    Ok(CodedList::Weights(weights))
}

/// Puts a list from the frame zigzag (§8.5.6) into raster order, as the drivers take it.
fn raster_from_zigzag<const SIDE: usize, const N: usize>(coded: &[u8; N]) -> [u8; N] {
    const { assert!(SIDE * SIDE == N) };
    let mut raster = [0; N];
    let mut coded = coded.iter();
    for diagonal in 0..2 * SIDE - 1 {
        let columns = diagonal.saturating_sub(SIDE - 1)..=diagonal.min(SIDE - 1);
        for step in columns.clone() {
            // Even diagonals go up and to the right, odd ones down and to the left.
            let x = if diagonal % 2 == 0 {
                step
            } else {
                columns.end() + columns.start() - step
            };
            if let Some(&weight) = coded.next() {
                raster[(diagonal - x) * SIDE + x] = weight;
            }
        }
    }
    raster
}

// ── SPS ─────────────────────────────────────────────────────────────────────

const SPS_ID_RANGE: &str = "H.264 SPS id out of range";
const PPS_ID_RANGE: &str = "H.264 PPS id out of range";

/// How pictures state their place in output order: `pic_order_cnt_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderCountCoding {
    /// Type 0: the low bits.
    Lsb { bits: u32 },
    /// Type 1: the difference to a pattern that repeats.
    Cycle {
        /// `delta_pic_order_always_zero_flag`.
        no_deltas: bool,
        offset_for_non_ref_pic: i32,
        offset_for_top_to_bottom_field: i32,
        /// `offset_for_ref_frame`.
        offsets: Vec<i32>,
    },
    /// Type 2: output order is decoding order.
    FrameNum,
}

/// `bitstream_restriction` of the VUI, as far as output order depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reordering {
    pub max_num_reorder_frames: u32,
    pub max_dec_frame_buffering: u32,
}

/// A sequence parameter set (§7.3.2.1.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sps {
    pub profile_idc: u8,
    /// `constraint_set0_flag` is the highest bit.
    pub constraint_flags: u8,
    pub level_idc: u8,
    pub chroma_format_idc: u32,
    pub separate_colour_planes: bool,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    pub lossless_bypass: bool,
    /// `None` when the SPS codes no lists.
    pub scaling_lists: Option<ScalingLists>,
    pub frame_num_bits: u32,
    pub order_count: OrderCountCoding,
    pub max_num_ref_frames: u8,
    pub gaps_in_frame_num_allowed: bool,
    pub width_in_mbs: u32,
    /// Of a frame, also where the stream codes fields.
    pub height_in_mbs: u32,
    pub frame_mbs_only: bool,
    pub mb_adaptive_frame_field: bool,
    pub direct_8x8_inference: bool,
    /// Left, right, top, and bottom, in luma samples.
    pub crop: [u32; 4],
    pub video_signal: Option<VideoSignal>,
    pub reordering: Option<Reordering>,
}

impl Sps {
    /// `ChromaArrayType != 0`.
    fn has_chroma(&self) -> bool {
        self.chroma_format_idc != 0 && !self.separate_colour_planes
    }

    pub fn coded_size(&self) -> (u32, u32) {
        (self.width_in_mbs * 16, self.height_in_mbs * 16)
    }

    /// The size without the cropped edges, never zero.
    pub fn cropped_size(&self) -> (u32, u32) {
        let (width, height) = self.coded_size();
        let [left, right, top, bottom] = self.crop;
        (width - left - right, height - top - bottom)
    }

    /// Refuses what the backend does not decode.
    pub fn require_in_scope(&self) -> PResult<()> {
        if self.bit_depth_luma != 8 || self.bit_depth_chroma != 8 {
            return Err(OutOfScope("H.264 with more than 8 bits per sample"));
        }
        if self.separate_colour_planes {
            return Err(OutOfScope("H.264 with separate colour planes"));
        }
        if self.chroma_format_idc != 1 {
            return Err(OutOfScope("H.264 chroma formats other than 4:2:0"));
        }
        if self.lossless_bypass {
            return Err(OutOfScope("lossless H.264"));
        }
        match self.profile_idc {
            // What Baseline adds to Constrained Baseline is refused by itself: slice groups
            // and arbitrary slice order. Redundant slices are dropped.
            66 | 77 | 100 => Ok(()),
            // Extended that is also Main.
            88 if self.constraint_flags & 0x40 != 0 => Ok(()),
            _ => Err(OutOfScope(
                "H.264 profiles other than Baseline, Main, and High",
            )),
        }
    }
}

/// Reads a sequence parameter set to its end.
pub fn parse_sps(nal: &[u8]) -> PResult<Sps> {
    let rbsp = rbsp_of(nal);
    let r = &mut BitReader::new(&rbsp.data);
    let profile_idc = r.bits(8)? as u8;
    let constraint_flags = r.bits(8)? as u8;
    let level_idc = r.bits(8)? as u8;
    r.ue_max(31, SPS_ID_RANGE)?;

    let mut sps = Sps {
        profile_idc,
        constraint_flags,
        level_idc,
        chroma_format_idc: 1,
        separate_colour_planes: false,
        bit_depth_luma: 8,
        bit_depth_chroma: 8,
        lossless_bypass: false,
        scaling_lists: None,
        frame_num_bits: 0,
        order_count: OrderCountCoding::FrameNum,
        max_num_ref_frames: 0,
        gaps_in_frame_num_allowed: false,
        width_in_mbs: 0,
        height_in_mbs: 0,
        frame_mbs_only: true,
        mb_adaptive_frame_field: false,
        direct_8x8_inference: false,
        crop: [0; 4],
        video_signal: None,
        reordering: None,
    };
    // 144 is a High 4:4:4 profile that was withdrawn.
    if matches!(
        profile_idc,
        44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244
    ) {
        sps.chroma_format_idc = r.ue_max(3, "H.264 chroma_format_idc out of range")?;
        sps.separate_colour_planes = sps.chroma_format_idc == 3 && r.flag()?;
        sps.bit_depth_luma = 8 + r.ue_max(6, "H.264 luma bit depth out of range")?;
        sps.bit_depth_chroma = 8 + r.ue_max(6, "H.264 chroma bit depth out of range")?;
        sps.lossless_bypass = r.flag()?;
        if r.flag()? {
            let count_8x8 = if sps.chroma_format_idc == 3 { 6 } else { 2 };
            let lists = ScalingLists::parse(r, count_8x8, &ScalingLists::DEFAULT)?;
            sps.scaling_lists = Some(lists);
        }
    }
    sps.frame_num_bits = 4 + r.ue_max(12, "H.264 log2_max_frame_num_minus4 out of range")?;
    sps.order_count = match r.ue_max(2, "H.264 pic_order_cnt_type out of range")? {
        0 => OrderCountCoding::Lsb {
            bits: 4 + r.ue_max(12, "H.264 log2_max_pic_order_cnt_lsb_minus4 out of range")?,
        },
        1 => OrderCountCoding::Cycle {
            no_deltas: r.flag()?,
            offset_for_non_ref_pic: r.se()?,
            offset_for_top_to_bottom_field: r.se()?,
            offsets: (0..r.ue_max(255, "H.264 order count cycle is too long")?)
                .map(|_| r.se())
                .collect::<PResult<_>>()?,
        },
        _ => OrderCountCoding::FrameNum,
    };
    sps.max_num_ref_frames = r.ue_max(16, "H.264 max_num_ref_frames out of range")? as u8;
    sps.gaps_in_frame_num_allowed = r.flag()?;

    // The largest level has 1055 macroblocks to a side. This bound only keeps the sums below
    // from overflowing. The caller's limits hold for the size itself.
    const SIDE_RANGE: &str = "H.264 picture size out of range";
    sps.width_in_mbs = 1 + r.ue_max(4095, SIDE_RANGE)?;
    let height_in_map_units = 1 + r.ue_max(4095, SIDE_RANGE)?;
    sps.frame_mbs_only = r.flag()?;
    let fields = if sps.frame_mbs_only { 1 } else { 2 };
    sps.height_in_mbs = height_in_map_units * fields;
    sps.mb_adaptive_frame_field = !sps.frame_mbs_only && r.flag()?;
    sps.direct_8x8_inference = r.flag()?;
    if r.flag()? {
        // `CropUnitX` and `CropUnitY`.
        let (sub_width, sub_height) = match sps.chroma_format_idc {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let (width, height) = sps.coded_size();
        let mut crop = |unit: u32| -> PResult<u32> { Ok(r.ue()?.saturating_mul(unit)) };
        sps.crop = [
            crop(sub_width)?,
            crop(sub_width)?,
            crop(sub_height * fields)?,
            crop(sub_height * fields)?,
        ];
        let [left, right, top, bottom] = sps.crop;
        if left.saturating_add(right) >= width || top.saturating_add(bottom) >= height {
            return Err(ParseError("H.264 cropping leaves no picture"));
        }
    }
    if r.flag()? {
        parse_vui(r, &mut sps)?;
    }
    Ok(sps)
}

/// Reads `vui_parameters()` (§E.1.1).
fn parse_vui(r: &mut BitReader<'_>, sps: &mut Sps) -> PResult<()> {
    const EXTENDED_SAR: u32 = 255;
    if r.flag()? && r.bits(8)? == EXTENDED_SAR {
        r.skip(32)?;
    }
    if r.flag()? {
        r.skip(1)?; // overscan_appropriate_flag
    }
    if r.flag()? {
        r.skip(3)?; // video_format
        let full_range = r.flag()?;
        let mut matrix_coefficients = None;
        if r.flag()? {
            r.skip(16)?; // primaries and transfer characteristics
            matrix_coefficients = Some(r.bits(8)? as u8);
        }
        sps.video_signal = Some(VideoSignal {
            full_range,
            matrix_coefficients,
        });
    }
    if r.flag()? {
        // The chroma sample location of each field.
        r.ue()?;
        r.ue()?;
    }
    if r.flag()? {
        r.skip(65)?; // num_units_in_tick, time_scale, and fixed_frame_rate_flag
    }
    let mut has_hrd = false;
    for _ in ["NAL", "VCL"] {
        if r.flag()? {
            has_hrd = true;
            skip_hrd(r)?;
        }
    }
    if has_hrd {
        r.skip(1)?; // low_delay_hrd_flag
    }
    r.skip(1)?; // pic_struct_present_flag
    if r.flag()? {
        r.skip(1)?; // motion_vectors_over_pic_boundaries_flag
        for _ in 0..4 {
            r.ue()?; // the sizes of pictures and macroblocks, and the lengths of vectors
        }
        sps.reordering = Some(Reordering {
            max_num_reorder_frames: r.ue()?,
            max_dec_frame_buffering: r.ue()?,
        });
    }
    Ok(())
}

/// Skips `hrd_parameters()` (§E.1.2).
fn skip_hrd(r: &mut BitReader<'_>) -> PResult<()> {
    let cpb_count = 1 + r.ue_max(31, "H.264 cpb_cnt_minus1 out of range")?;
    r.skip(8)?; // bit_rate_scale and cpb_size_scale
    for _ in 0..cpb_count {
        r.ue()?; // bit_rate_value_minus1
        r.ue()?; // cpb_size_value_minus1
        r.skip(1)?; // cbr_flag
    }
    r.skip(20) // the lengths of three delays and of the time offset
}

// ── PPS ─────────────────────────────────────────────────────────────────────

/// A picture parameter set (§7.3.2.2), with the lists of the SPS where it codes none.
#[derive(Debug, Clone)]
pub struct Pps {
    pub id: u32,
    pub cabac: bool,
    pub bottom_field_pic_order: bool,
    /// Set when the picture is split into slice groups. The rest was not read then.
    pub slice_groups: bool,
    /// `num_ref_idx_l0_default_active_minus1` and that of list 1, each plus 1.
    pub default_ref_counts: [u32; 2],
    pub weighted_pred: bool,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    /// `chroma_qp_index_offset` and the second one.
    pub chroma_qp_index_offsets: [i8; 2],
    pub deblocking_control: bool,
    pub constrained_intra_pred: bool,
    pub redundant_pic_cnt: bool,
    pub transform_8x8: bool,
    pub scaling_lists: ScalingLists,
}

impl Pps {
    /// Refuses what the backend does not decode.
    pub fn require_in_scope(&self) -> PResult<()> {
        if self.slice_groups {
            return Err(OutOfScope("H.264 slice groups (FMO)"));
        }
        Ok(())
    }
}

/// Reads a signed number that has to be from `low` to `high`.
fn se_in(r: &mut BitReader<'_>, low: i8, high: i8, what: &'static str) -> PResult<i8> {
    i8::try_from(r.se()?)
        .ok()
        .filter(|value| (low..=high).contains(value))
        .ok_or(ParseError(what))
}

/// Reads a picture parameter set that uses `sps`.
pub fn parse_pps(nal: &[u8], sps: &Sps) -> PResult<Pps> {
    const REF_COUNT_RANGE: &str = "H.264 default reference count out of range";
    const QP_OFFSET_RANGE: &str = "H.264 chroma QP offset out of range";
    let rbsp = rbsp_of(nal);
    let r = &mut BitReader::new(&rbsp.data);
    let id = r.ue_max(255, PPS_ID_RANGE)?;
    r.ue()?; // seq_parameter_set_id
    let mut pps = Pps {
        id,
        cabac: r.flag()?,
        bottom_field_pic_order: r.flag()?,
        slice_groups: r.ue_max(7, "H.264 slice group count out of range")? > 0,
        default_ref_counts: [1; 2],
        weighted_pred: false,
        weighted_bipred_idc: 0,
        pic_init_qp_minus26: 0,
        pic_init_qs_minus26: 0,
        chroma_qp_index_offsets: [0; 2],
        deblocking_control: false,
        constrained_intra_pred: false,
        redundant_pic_cnt: false,
        transform_8x8: false,
        scaling_lists: sps.scaling_lists.clone().unwrap_or(ScalingLists::FLAT),
    };
    if pps.slice_groups {
        return Ok(pps);
    }
    for count in &mut pps.default_ref_counts {
        *count = 1 + r.ue_max(31, REF_COUNT_RANGE)?;
    }
    pps.weighted_pred = r.flag()?;
    pps.weighted_bipred_idc = r.bits(2)?;
    if pps.weighted_bipred_idc == 3 {
        return Err(ParseError("H.264 weighted_bipred_idc out of range"));
    }
    let lowest_qp = -26 - 6 * (sps.bit_depth_luma as i8 - 8);
    pps.pic_init_qp_minus26 = se_in(r, lowest_qp, 25, "H.264 initial QP out of range")?;
    pps.pic_init_qs_minus26 = se_in(r, -26, 25, "H.264 initial QS out of range")?;
    pps.chroma_qp_index_offsets = [se_in(r, -12, 12, QP_OFFSET_RANGE)?; 2];
    pps.deblocking_control = r.flag()?;
    pps.constrained_intra_pred = r.flag()?;
    pps.redundant_pic_cnt = r.flag()?;
    if r.bit_pos() < stop_bit(&rbsp) {
        pps.transform_8x8 = r.flag()?;
        if r.flag()? {
            let count_8x8 = match (pps.transform_8x8, sps.chroma_format_idc) {
                (false, _) => 0,
                (true, 3) => 6,
                (true, _) => 2,
            };
            let fallback = sps.scaling_lists.as_ref();
            let fallback = fallback.unwrap_or(&ScalingLists::DEFAULT);
            pps.scaling_lists = ScalingLists::parse(r, count_8x8, fallback)?;
        }
        pps.chroma_qp_index_offsets[1] = se_in(r, -12, 12, QP_OFFSET_RANGE)?;
    }
    Ok(pps)
}

// ── Slice header ────────────────────────────────────────────────────────────

/// `slice_type` modulo 5 (Table 7-6), whose numbers the drivers use too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceKind {
    P = 0,
    B = 1,
    I = 2,
    Sp = 3,
    Si = 4,
}

/// Which field a field picture is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Top,
    Bottom,
}

/// One entry of `ref_pic_list_modification()` (§7.3.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListModification {
    /// `abs_diff_pic_num_minus1` plus 1, subtracted.
    Subtract(u32),
    /// The same, added.
    Add(u32),
    /// `long_term_pic_num`.
    LongTerm(u32),
}

/// A weight and an offset of `pred_weight_table()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Weight {
    pub weight: i16,
    pub offset: i16,
}

/// `pred_weight_table()` (§7.3.3.2). A weight that the stream leaves out has its inferred
/// value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeightTable {
    pub luma_log2_denominator: u32,
    pub chroma_log2_denominator: u32,
    /// For each list and reference: Y, Cb, and Cr.
    pub lists: [Vec<[Weight; 3]>; 2],
}

/// One `memory_management_control_operation` (§7.4.3.3), with its operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkingOperation {
    /// 1, with `difference_of_pic_nums_minus1` plus 1.
    ForgetShortTerm(u32),
    /// 2, with `long_term_pic_num`.
    ForgetLongTerm(u32),
    /// 3, with `difference_of_pic_nums_minus1` plus 1.
    MakeLongTerm { back: u32, frame_index: u32 },
    /// 4, with `max_long_term_frame_idx_plus1`.
    LimitLongTerm(u32),
    /// 5.
    ForgetAll,
    /// 6.
    CurrentIsLongTerm { frame_index: u32 },
}

/// `dec_ref_pic_marking()` (§7.3.3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marking {
    /// The picture is no reference.
    None,
    Idr {
        no_output_of_prior_pics: bool,
        long_term_reference: bool,
    },
    SlidingWindow,
    Adaptive(Vec<MarkingOperation>),
}

/// A slice header (§7.3.3).
#[derive(Debug, Clone)]
pub struct SliceHeader {
    pub first_mb: u32,
    pub kind: SliceKind,
    pub frame_num: u32,
    pub field: Option<Field>,
    /// `pic_order_cnt_lsb`, or 0.
    pub order_count_lsb: u32,
    /// `delta_pic_order_cnt_bottom` for type 0, and `delta_pic_order_cnt` for type 1.
    pub order_count_deltas: [i32; 2],
    pub redundant_pic_cnt: u32,
    pub direct_spatial_mv_pred: bool,
    /// How many pictures each list has: 0 for a list that the slice does not use.
    pub ref_counts: [u32; 2],
    pub list_modifications: [Vec<ListModification>; 2],
    /// Explicit weights only.
    pub weights: Option<WeightTable>,
    pub marking: Marking,
    pub cabac_init_idc: u8,
    pub qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub alpha_c0_offset_div2: i8,
    pub beta_offset_div2: i8,
    /// How many bits come before `slice_data()`: those of the NAL unit header, and those of
    /// the slice header without emulation prevention bytes.
    pub data_bit_offset: u16,
}

impl SliceHeader {
    /// What decoding assumes of a reference frame that a gap in `frame_num` leaves out
    /// (§8.2.5.2).
    pub fn of_frame_left_out(frame_num: u32) -> Self {
        Self {
            first_mb: 0,
            kind: SliceKind::P,
            frame_num,
            field: None,
            order_count_lsb: 0,
            order_count_deltas: [0; 2],
            redundant_pic_cnt: 0,
            direct_spatial_mv_pred: false,
            ref_counts: [0; 2],
            list_modifications: [Vec::new(), Vec::new()],
            weights: None,
            marking: Marking::SlidingWindow,
            cabac_init_idc: 0,
            qp_delta: 0,
            disable_deblocking_filter_idc: 0,
            alpha_c0_offset_div2: 0,
            beta_offset_div2: 0,
            data_bit_offset: 0,
        }
    }
}

/// The id of the PPS that a slice uses.
fn slice_pps_id(rbsp: &Rbsp) -> PResult<u32> {
    let mut r = BitReader::new(&rbsp.data);
    r.ue()?; // first_mb_in_slice
    r.ue()?; // slice_type
    r.ue_max(255, PPS_ID_RANGE)
}

/// Reads the header of the slice `nal`, whose payload starts with `rbsp`.
fn parse_slice_header(nal: &[u8], rbsp: &Rbsp, sps: &Sps, pps: &Pps) -> PResult<SliceHeader> {
    let idr = is_idr(nal);
    let r = &mut BitReader::new(&rbsp.data);
    let first_mb = r.ue()?;
    let kind = match r.ue_max(9, "H.264 slice_type out of range")? % 5 {
        0 => SliceKind::P,
        1 => SliceKind::B,
        2 => SliceKind::I,
        3 => SliceKind::Sp,
        _ => SliceKind::Si,
    };
    if idr && !matches!(kind, SliceKind::I | SliceKind::Si) {
        return Err(ParseError("H.264 IDR slice that refers to other pictures"));
    }
    r.ue()?; // pic_parameter_set_id
    if sps.separate_colour_planes {
        r.skip(2)?; // colour_plane_id
    }
    let frame_num = r.bits(sps.frame_num_bits)?;
    let field = if !sps.frame_mbs_only && r.flag()? {
        Some(if r.flag()? { Field::Bottom } else { Field::Top })
    } else {
        None
    };
    // One address stands for a pair of macroblocks in a frame that switches between frame
    // and field ones, and a field has half the rows.
    let paired = !sps.frame_mbs_only && (field.is_some() || sps.mb_adaptive_frame_field);
    let addresses = (sps.width_in_mbs * sps.height_in_mbs) >> u32::from(paired);
    if first_mb >= addresses {
        return Err(ParseError("H.264 slice starts outside the picture"));
    }
    if idr {
        r.ue_max(65535, "H.264 idr_pic_id out of range")?;
    }
    let (mut order_count_lsb, mut order_count_deltas) = (0, [0; 2]);
    let bottom_delta = pps.bottom_field_pic_order && field.is_none();
    match &sps.order_count {
        OrderCountCoding::Lsb { bits } => {
            order_count_lsb = r.bits(*bits)?;
            if bottom_delta {
                order_count_deltas[0] = r.se()?;
            }
        }
        OrderCountCoding::Cycle {
            no_deltas: false, ..
        } => {
            order_count_deltas[0] = r.se()?;
            if bottom_delta {
                order_count_deltas[1] = r.se()?;
            }
        }
        _ => {}
    }
    let redundant_pic_cnt = if pps.redundant_pic_cnt {
        r.ue_max(127, "H.264 redundant_pic_cnt out of range")?
    } else {
        0
    };
    let direct_spatial_mv_pred = kind == SliceKind::B && r.flag()?;

    let lists = match kind {
        SliceKind::I | SliceKind::Si => 0,
        SliceKind::P | SliceKind::Sp => 1,
        SliceKind::B => 2,
    };
    let mut ref_counts = [0; 2];
    if lists > 0 {
        ref_counts[..lists].copy_from_slice(&pps.default_ref_counts[..lists]);
        if r.flag()? {
            for count in &mut ref_counts[..lists] {
                *count = 1 + r.ue_max(31, "H.264 reference count out of range")?;
            }
        }
        let most = if field.is_some() { 32 } else { 16 };
        if ref_counts.iter().any(|&count| count > most) {
            return Err(ParseError("H.264 reference count out of range"));
        }
    }
    let mut list_modifications = [Vec::new(), Vec::new()];
    for (list, &count) in list_modifications[..lists].iter_mut().zip(&ref_counts) {
        if !r.flag()? {
            continue;
        }
        loop {
            // `count` entries and the end.
            if list.len() > count as usize {
                return Err(ParseError("too many H.264 list modifications"));
            }
            // The operand is one less than a difference, which fits as `ue` ends below the
            // largest number.
            list.push(match r.ue()? {
                0 => ListModification::Subtract(r.ue()? + 1),
                1 => ListModification::Add(r.ue()? + 1),
                2 => ListModification::LongTerm(r.ue()?),
                3 => break,
                _ => return Err(ParseError("H.264 list modification out of range")),
            });
        }
    }
    let weighted = match kind {
        SliceKind::P | SliceKind::Sp => pps.weighted_pred,
        SliceKind::B => pps.weighted_bipred_idc == 1,
        SliceKind::I | SliceKind::Si => false,
    };
    let weights = if weighted {
        Some(parse_weights(r, sps.has_chroma(), &ref_counts[..lists])?)
    } else {
        None
    };
    let marking = if is_reference(nal) {
        parse_marking(r, idr)?
    } else {
        Marking::None
    };
    let mut cabac_init_idc = 0;
    if pps.cabac && lists > 0 {
        cabac_init_idc = r.ue_max(2, "H.264 cabac_init_idc out of range")? as u8;
    }
    let qp_delta = se_in(r, -51 - 36, 51 + 36, "H.264 slice_qp_delta out of range")?;
    if matches!(kind, SliceKind::Sp | SliceKind::Si) {
        if kind == SliceKind::Sp {
            r.skip(1)?; // sp_for_switch_flag
        }
        r.se()?; // slice_qs_delta
    }
    let mut disable_deblocking_filter_idc = 0;
    let mut offsets = [0; 2];
    if pps.deblocking_control {
        disable_deblocking_filter_idc =
            r.ue_max(2, "H.264 disable_deblocking_filter_idc out of range")? as u8;
        if disable_deblocking_filter_idc != 1 {
            for offset in &mut offsets {
                *offset = se_in(r, -6, 6, "H.264 deblocking offset out of range")?;
            }
        }
    }
    let data_bit_offset = u16::try_from(8 + r.bit_pos())
        .map_err(|_| OutOfScope("an H.264 slice header longer than 65535 bits"))?;
    Ok(SliceHeader {
        first_mb,
        kind,
        frame_num,
        field,
        order_count_lsb,
        order_count_deltas,
        redundant_pic_cnt,
        direct_spatial_mv_pred,
        ref_counts,
        list_modifications,
        weights,
        marking,
        cabac_init_idc,
        qp_delta,
        disable_deblocking_filter_idc,
        alpha_c0_offset_div2: offsets[0],
        beta_offset_div2: offsets[1],
        data_bit_offset,
    })
}

fn parse_weights(
    r: &mut BitReader<'_>,
    has_chroma: bool,
    ref_counts: &[u32],
) -> PResult<WeightTable> {
    const DENOMINATOR_RANGE: &str = "H.264 weight denominator out of range";
    const WEIGHT_RANGE: &str = "H.264 weight or offset out of range";
    let luma_log2_denominator = r.ue_max(7, DENOMINATOR_RANGE)?;
    let chroma_log2_denominator = if has_chroma {
        r.ue_max(7, DENOMINATOR_RANGE)?
    } else {
        0
    };
    let mut lists = [Vec::new(), Vec::new()];
    for (list, &count) in lists.iter_mut().zip(ref_counts) {
        for _ in 0..count {
            let inferred = |log2: u32| Weight {
                weight: 1 << log2,
                offset: 0,
            };
            let mut entry = [
                inferred(luma_log2_denominator),
                inferred(chroma_log2_denominator),
                inferred(chroma_log2_denominator),
            ];
            let (luma, chroma) = entry.split_at_mut(1);
            for (planes, present) in [(luma, true), (chroma, has_chroma)] {
                if present && r.flag()? {
                    for plane in planes {
                        plane.weight = se_in(r, i8::MIN, i8::MAX, WEIGHT_RANGE)?.into();
                        plane.offset = se_in(r, i8::MIN, i8::MAX, WEIGHT_RANGE)?.into();
                    }
                }
            }
            list.push(entry);
        }
    }
    Ok(WeightTable {
        luma_log2_denominator,
        chroma_log2_denominator,
        lists,
    })
}

fn parse_marking(r: &mut BitReader<'_>, idr: bool) -> PResult<Marking> {
    if idr {
        return Ok(Marking::Idr {
            no_output_of_prior_pics: r.flag()?,
            long_term_reference: r.flag()?,
        });
    }
    if !r.flag()? {
        return Ok(Marking::SlidingWindow);
    }
    // More than any picture needs: two for each of 16 frames, and one of each other kind.
    const MOST_OPERATIONS: usize = 66;
    let mut operations = Vec::new();
    loop {
        if operations.len() > MOST_OPERATIONS {
            return Err(ParseError("too many H.264 marking operations"));
        }
        operations.push(match r.ue()? {
            0 => return Ok(Marking::Adaptive(operations)),
            1 => MarkingOperation::ForgetShortTerm(r.ue()? + 1),
            2 => MarkingOperation::ForgetLongTerm(r.ue()?),
            3 => MarkingOperation::MakeLongTerm {
                back: r.ue()? + 1,
                frame_index: r.ue()?,
            },
            4 => MarkingOperation::LimitLongTerm(r.ue()?),
            5 => MarkingOperation::ForgetAll,
            6 => MarkingOperation::CurrentIsLongTerm {
                frame_index: r.ue()?,
            },
            _ => return Err(ParseError("H.264 marking operation out of range")),
        });
    }
}

// ── Pictures ────────────────────────────────────────────────────────────────

/// One slice of a picture.
#[derive(Debug)]
pub struct Slice<'a> {
    /// The whole NAL unit, with its emulation prevention bytes.
    pub nal: &'a [u8],
    pub header: SliceHeader,
}

impl Slice<'_> {
    /// Whether the two are slices of one picture (§7.4.1.2.4), without field pictures.
    fn is_of_same_picture(&self, other: &Slice<'_>) -> bool {
        let of_picture = |slice: &Slice<'_>| {
            let header = &slice.header;
            (
                is_idr(slice.nal),
                is_reference(slice.nal),
                header.frame_num,
                header.order_count_lsb,
                header.order_count_deltas,
            )
        };
        of_picture(self) == of_picture(other) && self.header.marking == other.header.marking
    }
}

/// A frame, with what decodes it.
#[derive(Debug)]
pub struct Picture<'a> {
    pub sps: Sps,
    pub pps: Pps,
    /// At least one.
    pub slices: Vec<Slice<'a>>,
    pub is_reference: bool,
    pub is_random_access_point: bool,
}

impl Picture<'_> {
    /// The header of the first slice. What is the same for the whole picture is read there.
    pub fn header(&self) -> &SliceHeader {
        &self.slices[0].header
    }

    pub fn is_idr(&self) -> bool {
        is_idr(self.slices[0].nal)
    }
}

// ── VAAPI buffers ───────────────────────────────────────────────────────────

/// `VAPictureH264` of a reference picture.
#[cfg(hwdec_backend = "vaapi")]
fn va_reference(
    reference: &H264Reference,
    surfaces: &[sys::VASurfaceID],
) -> PResult<sys::VAPictureH264> {
    Ok(sys::VAPictureH264 {
        picture_id: surface_of(surfaces, reference.surface)?,
        frame_idx: reference.number,
        flags: if reference.is_long_term {
            sys::VA_PICTURE_H264_LONG_TERM_REFERENCE
        } else {
            sys::VA_PICTURE_H264_SHORT_TERM_REFERENCE
        },
        TopFieldOrderCnt: reference.order_counts[0],
        BottomFieldOrderCnt: reference.order_counts[1],
        va_reserved: [0; sys::VA_PADDING_LOW],
    })
}

/// The surface with a number of the decoded picture buffer.
#[cfg(hwdec_backend = "vaapi")]
pub(super) fn surface_of(
    surfaces: &[sys::VASurfaceID],
    number: usize,
) -> PResult<sys::VASurfaceID> {
    let surface = surfaces.get(number).copied();
    surface.ok_or(ParseError("a picture without a surface"))
}

/// Fills `VAPictureParameterBufferH264`. `surfaces` are those that `plan` counts.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_pic_param(
    picture: &Picture<'_>,
    plan: &H264Plan,
    surfaces: &[sys::VASurfaceID],
) -> PResult<sys::VAPictureParameterBufferH264> {
    let Picture { sps, pps, .. } = picture;
    let side = |mbs: u32| {
        u16::try_from(mbs - 1).map_err(|_| OutOfScope("an H.264 picture too large for VAAPI"))
    };
    let frame_num = picture.header().frame_num;
    let [top, bottom] = plan.order_counts;
    let mut references = [sys::VAPictureH264::invalid(); 16];
    for (entry, reference) in references.iter_mut().zip(&plan.references) {
        *entry = va_reference(reference, surfaces)?;
    }

    let (mut order_type, mut lsb_bits, mut no_deltas) = (2, 4, false);
    match &sps.order_count {
        OrderCountCoding::Lsb { bits } => (order_type, lsb_bits) = (0, *bits),
        OrderCountCoding::Cycle {
            no_deltas: none, ..
        } => (order_type, no_deltas) = (1, *none),
        OrderCountCoding::FrameNum => {}
    }
    // The first field is in the lowest bits.
    let seq_fields = sps.chroma_format_idc
        | u32::from(sps.separate_colour_planes) << 2
        | u32::from(sps.gaps_in_frame_num_allowed) << 3
        | u32::from(sps.frame_mbs_only) << 4
        | u32::from(sps.mb_adaptive_frame_field) << 5
        | u32::from(sps.direct_8x8_inference) << 6
        // `MinLumaBiPredSize8x8` (§A.3.3.2): from level 3.1 on.
        | u32::from(sps.level_idc >= 31) << 7
        | (sps.frame_num_bits - 4) << 8
        | order_type << 12
        | (lsb_bits - 4) << 14
        | u32::from(no_deltas) << 18;
    let pic_fields = u32::from(pps.cabac)
        | u32::from(pps.weighted_pred) << 1
        | pps.weighted_bipred_idc << 2
        | u32::from(pps.transform_8x8) << 4
        // Bit 5 is `field_pic_flag`: only frames are decoded.
        | u32::from(pps.constrained_intra_pred) << 6
        | u32::from(pps.bottom_field_pic_order) << 7
        | u32::from(pps.deblocking_control) << 8
        | u32::from(pps.redundant_pic_cnt) << 9
        | u32::from(picture.is_reference) << 10;

    Ok(sys::VAPictureParameterBufferH264 {
        CurrPic: sys::VAPictureH264 {
            picture_id: surface_of(surfaces, plan.surface)?,
            frame_idx: frame_num,
            flags: if picture.is_reference {
                sys::VA_PICTURE_H264_SHORT_TERM_REFERENCE
            } else {
                0
            },
            TopFieldOrderCnt: top,
            BottomFieldOrderCnt: bottom,
            va_reserved: [0; sys::VA_PADDING_LOW],
        },
        ReferenceFrames: references,
        picture_width_in_mbs_minus1: side(sps.width_in_mbs)?,
        picture_height_in_mbs_minus1: side(sps.height_in_mbs)?,
        bit_depth_luma_minus8: sps.bit_depth_luma as u8 - 8,
        bit_depth_chroma_minus8: sps.bit_depth_chroma as u8 - 8,
        num_ref_frames: sps.max_num_ref_frames,
        padding: 0,
        seq_fields,
        num_slice_groups_minus1: 0,
        slice_group_map_type: 0,
        slice_group_change_rate_minus1: 0,
        pic_init_qp_minus26: pps.pic_init_qp_minus26,
        pic_init_qs_minus26: pps.pic_init_qs_minus26,
        chroma_qp_index_offset: pps.chroma_qp_index_offsets[0],
        second_chroma_qp_index_offset: pps.chroma_qp_index_offsets[1],
        pic_fields,
        frame_num: frame_num as u16,
        padding_end: [0; 2],
        va_reserved: [0; sys::VA_PADDING_MEDIUM],
    })
}

/// Fills `VAIQMatrixBufferH264`, which every picture needs. A stream without lists of its own
/// uses the flat ones.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_iq_matrix(pps: &Pps) -> sys::VAIQMatrixBufferH264 {
    let lists = &pps.scaling_lists;
    sys::VAIQMatrixBufferH264 {
        ScalingList4x4: lists.size_4x4.each_ref().map(raster_from_zigzag::<4, 16>),
        ScalingList8x8: lists.size_8x8.each_ref().map(raster_from_zigzag::<8, 64>),
        va_reserved: [0; sys::VA_PADDING_LOW],
    }
}

/// `VASliceParameterBufferH264` wants each weight of a list, also those that the stream
/// leaves out. Its flags say whether the stream codes any.
#[cfg(hwdec_backend = "vaapi")]
fn va_weights(table: &WeightTable, list: &[[Weight; 3]]) -> sys::VAWeightsH264 {
    let mut weights = sys::VAWeightsH264::NONE;
    let default = |log2: u32| Weight {
        weight: 1 << log2,
        offset: 0,
    };
    let luma_default = default(table.luma_log2_denominator);
    let chroma_default = default(table.chroma_log2_denominator);
    for (i, [luma, cb, cr]) in list.iter().enumerate().take(32) {
        weights.luma_weight_flag |= u8::from(*luma != luma_default);
        weights.luma_weight[i] = luma.weight;
        weights.luma_offset[i] = luma.offset;
        weights.chroma_weight_flag |= u8::from([*cb, *cr] != [chroma_default; 2]);
        weights.chroma_weight[i] = [cb.weight, cr.weight];
        weights.chroma_offset[i] = [cb.offset, cr.offset];
    }
    weights
}

/// Fills `VASliceParameterBufferH264` for a slice at the start of its own data buffer, which
/// holds the whole NAL unit. `lists` are those of the slice in `plan`.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_slice_param(
    slice: &Slice<'_>,
    plan: &H264Plan,
    lists: &[List; 2],
    surfaces: &[sys::VASurfaceID],
) -> PResult<sys::VASliceParameterBufferH264> {
    const TOO_LARGE: super::bits::HeaderError = OutOfScope("an H.264 slice too large for VAAPI");
    let header = &slice.header;
    let mut va_lists = [[sys::VAPictureH264::invalid(); 32]; 2];
    for (va_list, list) in va_lists.iter_mut().zip(lists) {
        for (entry, &position) in va_list.iter_mut().zip(list) {
            let reference = plan.references.get(usize::from(position));
            let reference = reference.ok_or(ParseError("an H.264 list without its picture"))?;
            *entry = va_reference(reference, surfaces)?;
        }
    }
    let last_of = |list: usize| header.ref_counts[list].saturating_sub(1) as u8;
    let mut weights = [sys::VAWeightsH264::NONE; 2];
    let mut denominators = [0; 2];
    if let Some(table) = &header.weights {
        weights = table.lists.each_ref().map(|list| va_weights(table, list));
        denominators = [table.luma_log2_denominator, table.chroma_log2_denominator];
    }
    Ok(sys::VASliceParameterBufferH264 {
        slice_data_size: u32::try_from(slice.nal.len()).map_err(|_| TOO_LARGE)?,
        slice_data_offset: 0,
        slice_data_flag: sys::VA_SLICE_DATA_FLAG_ALL,
        // `va.h` counts the bits after the removal of emulation prevention bytes, although
        // the data still has those. FFmpeg and GStreamer fill it so, and the Intel drivers
        // read it so. Mesa and nvidia-vaapi-driver leave the header to the hardware.
        slice_data_bit_offset: header.data_bit_offset,
        first_mb_in_slice: u16::try_from(header.first_mb).map_err(|_| TOO_LARGE)?,
        slice_type: header.kind as u8,
        direct_spatial_mv_pred_flag: header.direct_spatial_mv_pred.into(),
        num_ref_idx_l0_active_minus1: last_of(0),
        num_ref_idx_l1_active_minus1: last_of(1),
        cabac_init_idc: header.cabac_init_idc,
        slice_qp_delta: header.qp_delta,
        disable_deblocking_filter_idc: header.disable_deblocking_filter_idc,
        slice_alpha_c0_offset_div2: header.alpha_c0_offset_div2,
        slice_beta_offset_div2: header.beta_offset_div2,
        padding: [0; 3],
        RefPicList0: va_lists[0],
        RefPicList1: va_lists[1],
        luma_log2_weight_denom: denominators[0] as u8,
        chroma_log2_weight_denom: denominators[1] as u8,
        weights_l0: weights[0],
        weights_l1: weights[1],
        padding_end: [0; 2],
        va_reserved: [0; sys::VA_PADDING_LOW],
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// How often [`stop_bit`] ran on this thread.
        pub(super) static STOP_BIT_SEARCHES: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
    }

    // All by x264, unless noted. The values that the tests expect are those of FFmpeg's
    // `trace_headers` for the same bytes.

    // One IDR picture, with a file of asymmetric matrices as `cqmfile`.
    pub(crate) const SPS_CQM: &[u8] = &[
        0x67, 0x64, 0x10, 0x0b, 0xac, 0xb8, 0x49, 0xfc, 0x44, 0x46, 0x02, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x20, 0x00, 0x00, 0x06, 0x40, 0x80,
    ];
    const PPS_CQM: &[u8] = &[
        0x68, 0xee, 0x0f, 0x2c, 0xe4, 0x30, 0x48, 0x30, 0x13, 0x09, 0x98, 0x24, 0x12, 0x09, 0x18,
        0x26, 0x13, 0x0c, 0x04, 0x8d, 0x03, 0xe1, 0x46, 0x84, 0x46, 0x0c, 0x28, 0xd1, 0xa3, 0x4a,
        0x30, 0x60, 0x44, 0x69, 0x51, 0x02, 0x83, 0xc0, 0xa0, 0x3e, 0x1f, 0x14, 0x1e, 0x0f, 0x07,
        0x85, 0x07, 0xc3, 0xe0, 0xa0, 0x3c, 0x2a, 0x43, 0x04, 0x83, 0x01, 0x30, 0x99, 0x82, 0x41,
        0x20, 0x91, 0x82, 0x61, 0x30, 0xc0, 0x48, 0xcc, 0x81, 0xc0, 0x40, 0x1d, 0x0e, 0x90, 0x38,
        0x1c, 0x0e, 0x02, 0x00, 0xe8, 0x74, 0x3a, 0x1d, 0x20, 0x70, 0x38, 0x1c, 0x0e, 0x07, 0x01,
        0x00, 0x74, 0x3a, 0x1d, 0x0e, 0x87, 0x43, 0xa4, 0x0e, 0x07, 0x03, 0x81, 0xc0, 0xe0, 0x70,
        0x38, 0x40, 0xe8, 0x74, 0x3a, 0x1d, 0x0e, 0x87, 0x41, 0x00, 0x70, 0x38, 0x1c, 0x0e, 0x07,
        0x08, 0x1d, 0x0e, 0x87, 0x43, 0xa0, 0x80, 0x38, 0x1c, 0x0e, 0x10, 0x3a, 0x1d, 0x04, 0x01,
        0xc2, 0x40, 0x40, 0x9c, 0x15, 0x83, 0x10, 0x54, 0x0a, 0x8e, 0x0a, 0xc1, 0x58, 0x2b, 0x06,
        0x20, 0xa8, 0x15, 0x02, 0xa0, 0x54, 0x70, 0x56, 0x0a, 0xc1, 0x58, 0x2b, 0x05, 0x60, 0xc4,
        0x15, 0x02, 0xa0, 0x54, 0x0a, 0x81, 0x50, 0x2a, 0x38, 0x2b, 0x05, 0x60, 0xac, 0x15, 0x82,
        0xb0, 0x56, 0x0a, 0xce, 0x0a, 0x81, 0x50, 0x2a, 0x05, 0x40, 0xa8, 0x15, 0x03, 0x10, 0x56,
        0x0a, 0xc1, 0x58, 0x2b, 0x05, 0x67, 0x05, 0x40, 0xa8, 0x15, 0x02, 0xa0, 0x62, 0x0a, 0xc1,
        0x58, 0x2b, 0x38, 0x2a, 0x05, 0x40, 0xc4, 0x15, 0x9c, 0xb0,
    ];
    pub(crate) const SLICE_CQM: &[u8] = &[
        0x65, 0x88, 0x84, 0x27, 0xd9, 0x49, 0x94, 0x4a, 0x7f, 0xab, 0x81, 0x16,
    ];

    // With `nal-hrd=vbr`, an aspect ratio, and a matrix.
    pub(crate) const SPS_VUI: &[u8] = &[
        0x67, 0x64, 0x10, 0x14, 0xac, 0xb8, 0x49, 0xfc, 0x44, 0x46, 0x03, 0x6e, 0x04, 0x04, 0x03,
        0x4a, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x64, 0xc4, 0xc0, 0x01, 0xe8,
        0x48, 0x00, 0x3d, 0x09, 0x48, 0x96, 0x01, 0x40,
    ];
    pub(crate) const PPS_PLAIN: &[u8] = &[0x68, 0xee, 0x0f, 0x2c, 0x8b];

    // With `interlaced=1` and `slices=2`, which codes frames with field macroblocks (MBAFF).
    const SPS_MBAFF: &[u8] = &[
        0x67, 0x64, 0x10, 0x15, 0xac, 0xf0, 0x92, 0x3c, 0x44, 0x46, 0x02, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x20, 0x00, 0x00, 0x06, 0x42, 0x80,
    ];
    const PPS_MBAFF: &[u8] = &[0x68, 0xfe, 0x0f, 0x2c, 0x8b];
    const SLICE_MBAFF_0: &[u8] = &[
        0x65, 0x88, 0x82, 0x2c, 0x27, 0xd1, 0x67, 0x4d, 0x7d, 0xda, 0x78, 0x11,
    ];
    const SLICE_MBAFF_1: &[u8] = &[
        0x65, 0x09, 0x88, 0x82, 0x2c, 0x04, 0xbf, 0xf6, 0xe8, 0xc9, 0xfc, 0xcb,
    ];

    // With `b-pyramid=strict`, B-frames, and `weightp=2`.
    pub(crate) const SPS_GOP: &[u8] = &[
        0x67, 0x64, 0x00, 0x0b, 0xac, 0xd9, 0x02, 0x4f, 0xe2, 0x22, 0x30, 0x11, 0x00, 0x00, 0x03,
        0x00, 0x01, 0x00, 0x00, 0x03, 0x00, 0x32, 0x0f, 0x14, 0x29, 0x96,
    ];
    pub(crate) const PPS_GOP: &[u8] = &[0x68, 0xcb, 0xe3, 0xcb, 0x22, 0xc0];
    pub(crate) const SLICE_P: &[u8] = &[
        0x41, 0x9a, 0x6c, 0x35, 0x08, 0x64, 0xca, 0x62, 0xb3, 0x79, 0x3f, 0x7f, 0xf0, 0xde, 0xea,
        0x68,
    ];
    const SLICE_B: &[u8] = &[
        0x01, 0x9e, 0x61, 0x74, 0x05, 0xbd, 0x72, 0xb6, 0x1b, 0x40, 0x04, 0xf4,
    ];

    // Written by hand, for what x264 does not write: order count type 1, two HRDs of
    // different sizes before `bitstream_restriction`, an IDR slice whose header has an
    // emulation prevention byte, and a B slice with explicit weights, long-term references,
    // and marking operations 1 to 4 and 6.
    const SPS_CRAFTED: &[u8] = &[
        0x67, 0x64, 0x00, 0x29, 0x22, 0xc1, 0xa8, 0x76, 0xc4, 0x0c, 0x2c, 0x49, 0xf7, 0xfe, 0x00,
        0x08, 0x00, 0x06, 0xd4, 0x24, 0x40, 0x25, 0x00, 0x00, 0x03, 0x03, 0xe9, 0x00, 0x00, 0xea,
        0x60, 0xd0, 0x90, 0x03, 0xe9, 0x00, 0x3e, 0x88, 0x01, 0xf5, 0x00, 0x1f, 0x4b, 0x7b, 0xdf,
        0x16, 0x24, 0x00, 0xfa, 0x40, 0x0f, 0xa2, 0x00, 0x7d, 0x40, 0x07, 0xd2, 0x80, 0x3e, 0xb0,
        0x03, 0xe9, 0xaf, 0x7b, 0xe1, 0xda, 0x1c, 0x31, 0x96,
    ];
    const PPS_CRAFTED: &[u8] = &[0x68, 0x31, 0x39, 0x15, 0x10, 0x53, 0x58];
    const SLICE_ESCAPED: &[u8] = &[
        0x65, 0x88, 0x30, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x71, 0x68, 0x4e, 0x34, 0x65,
        0x9c, 0x7c,
    ];
    const SLICE_B_CRAFTED: &[u8] = &[
        0x21, 0x21, 0xcc, 0x00, 0x12, 0xbd, 0x69, 0xb6, 0x41, 0x8f, 0x00, 0x80, 0x80, 0xfe, 0x28,
        0xa6, 0x12, 0x53, 0x64, 0x21, 0x11, 0x59, 0xf6, 0x29, 0x59, 0xc7, 0xc0,
    ];

    // Streams of one picture that the backend does not decode.
    pub(crate) const SPS_TEN: &[u8] = &[
        0x67, 0x6e, 0x10, 0x0b, 0xa6, 0xcb, 0x84, 0x9f, 0xc4, 0x44, 0x60, 0x22, 0x00, 0x00, 0x03,
        0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x64, 0x08,
    ];
    const SPS_S422: &[u8] = &[
        0x67, 0x7a, 0x10, 0x0b, 0xbc, 0xb8, 0x49, 0xfc, 0x44, 0x7e, 0x02, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x20, 0x00, 0x00, 0x06, 0x40, 0x80,
    ];
    const SPS_S444: &[u8] = &[
        0x67, 0xf4, 0x10, 0x0b, 0x91, 0x97, 0x09, 0x3f, 0x8f, 0x8f, 0xc0, 0x44, 0x00, 0x00, 0x03,
        0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x10,
    ];
    const SPS_GRAY: &[u8] = &[
        0x67, 0x64, 0x10, 0x0b, 0xf2, 0xe1, 0x27, 0xf1, 0xf1, 0xf8, 0x0b, 0x64, 0x00, 0x00, 0x03,
        0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x10,
    ];
    const SPS_LOSSLESS: &[u8] = &[
        0x67, 0xf4, 0x10, 0x0b, 0xae, 0xb8, 0x49, 0xfc, 0x44, 0x46, 0x02, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x20, 0x00, 0x00, 0x06, 0x40, 0x80,
    ];

    /// Unsigned Exp-Golomb `value`, as text.
    fn ue(value: u32) -> String {
        let code = format!("{:b}", value + 1);
        "0".repeat(code.len() - 1) + &code
    }

    /// Signed Exp-Golomb `value`, as text.
    fn se(value: i32) -> String {
        ue(value.unsigned_abs() * 2 - u32::from(value > 0))
    }

    fn pack(bits: &str) -> Vec<u8> {
        let byte = |bits: &[u8]| {
            let value = bits.iter().fold(0u8, |acc, bit| (acc << 1) | (bit - b'0'));
            value << (8 - bits.len())
        };
        bits.as_bytes().chunks(8).map(byte).collect()
    }

    /// A NAL unit of `bits` and the stop bit. They must need no emulation prevention.
    fn nal(header: u8, bits: &str) -> Vec<u8> {
        let unit = [vec![header], pack(&(bits.to_owned() + "1"))].concat();
        assert_eq!(rbsp_of(&unit).data, unit[1..]);
        unit
    }

    fn sets(nals: &[&[u8]]) -> ParameterSets {
        let mut sets = ParameterSets::default();
        for nal in nals {
            sets.store(nal).expect("a parameter set");
        }
        sets
    }

    fn header(sps: &[u8], pps: &[u8], slice: &[u8]) -> PResult<SliceHeader> {
        let sps = parse_sps(sps)?;
        let pps = parse_pps(pps, &sps)?;
        parse_slice_header(slice, &header_rbsp_of(slice), &sps, &pps)
    }

    /// Whether the reader of a parameter set would have stopped at the stop bit: with the
    /// last bit before it cut off, reading fails.
    fn is_read_to_its_end(unit: &[u8], reads: impl Fn(&[u8]) -> bool) -> bool {
        let mut payload = rbsp_of(unit).data;
        while payload.last() == Some(&0) {
            payload.pop();
        }
        // Without the byte that holds the stop bit. The cases below all have syntax in it.
        payload.pop();
        reads(unit) && !reads(&[&unit[..1], &payload[..]].concat())
    }

    #[test]
    fn avcc_gives_the_length_size_and_the_parameter_sets() {
        let record = |tail: &[u8]| {
            let mut record = vec![1, 0x64, 0, 0x0b, 0xff, 0xe1];
            for (i, set) in [SPS_GOP, PPS_GOP].into_iter().enumerate() {
                if i == 1 {
                    record.push(1);
                }
                record.extend_from_slice(&(set.len() as u16).to_be_bytes());
                record.extend_from_slice(set);
            }
            record.extend_from_slice(tail);
            record
        };
        // With and without the fields for the High profiles.
        for tail in [&[][..], &[0xfd, 0xf8, 0xf8, 0]] {
            let avcc = parse_avcc(&record(tail)).expect("a record");
            assert_eq!(avcc.nal_length_size, 4);
            assert_eq!(avcc.sets.sequences().count(), 1);
            assert!(avcc.sets.active(0).is_ok());
        }
        let whole = record(&[]);
        for length in 0..whole.len() {
            let error = parse_avcc(&whole[..length]).expect_err("cut short");
            assert!(matches!(error, ParseError(_)), "{error:?}");
        }
        for (at, value) in [(0, 0), (4, 0xfe)] {
            let mut bad = whole.clone();
            bad[at] = value;
            assert!(parse_avcc(&bad).is_err());
        }
        // Parameter sets that are in the packets.
        let empty = parse_avcc(&[1, 0x64, 0, 0x0b, 0xfd, 0xe0, 0]).expect("no sets");
        assert_eq!(empty.nal_length_size, 2);
        assert_eq!(empty.sets.sequences().count(), 0);
    }

    #[test]
    fn an_sps_of_x264_is_read() {
        let sps = parse_sps(SPS_GOP).expect("reads");
        assert_eq!((sps.profile_idc, sps.level_idc), (100, 11));
        assert_eq!(sps.frame_num_bits, 4);
        assert_eq!(sps.order_count, OrderCountCoding::Lsb { bits: 6 });
        assert_eq!(sps.max_num_ref_frames, 3);
        assert_eq!(sps.coded_size(), (144, 112));
        assert_eq!(sps.cropped_size(), (130, 98));
        assert!(sps.frame_mbs_only && sps.direct_8x8_inference);
        assert_eq!(sps.video_signal, None);
        assert_eq!(sps.scaling_lists, None);
        let reordering = Reordering {
            max_num_reorder_frames: 2,
            max_dec_frame_buffering: 4,
        };
        assert_eq!(sps.reordering, Some(reordering));
        assert!(is_read_to_its_end(SPS_GOP, |nal| parse_sps(nal).is_ok()));

        let vui = parse_sps(SPS_VUI).expect("reads");
        assert_eq!(vui.order_count, OrderCountCoding::FrameNum);
        let signal = VideoSignal {
            full_range: true,
            matrix_coefficients: Some(1),
        };
        assert_eq!(vui.video_signal, Some(signal));

        // The cropping of a stream that can code fields counts rows of both.
        let mbaff = parse_sps(SPS_MBAFF).expect("reads");
        assert!(!mbaff.frame_mbs_only && mbaff.mb_adaptive_frame_field);
        assert_eq!(mbaff.coded_size(), (144, 128));
        assert_eq!(mbaff.cropped_size(), (130, 100));
    }

    #[test]
    fn hrd_parameters_are_skipped_exactly() {
        let sps = parse_sps(SPS_CRAFTED).expect("reads");
        let reordering = Reordering {
            max_num_reorder_frames: 2,
            max_dec_frame_buffering: 4,
        };
        assert_eq!(sps.reordering, Some(reordering));
        assert!(is_read_to_its_end(SPS_CRAFTED, |nal| parse_sps(nal).is_ok()));
        assert_eq!(
            sps.order_count,
            OrderCountCoding::Cycle {
                no_deltas: false,
                offset_for_non_ref_pic: -3,
                offset_for_top_to_bottom_field: -1,
                offsets: vec![4, 6],
            }
        );
        assert_eq!(sps.frame_num_bits, 16);
        assert!(sps.gaps_in_frame_num_allowed);
    }

    #[test]
    fn a_pps_is_read_with_and_without_its_tail() {
        let sps = parse_sps(SPS_CRAFTED).expect("reads");
        // Without the tail, the second chroma offset is the first one.
        let pps = parse_pps(PPS_CRAFTED, &sps).expect("reads");
        assert_eq!(pps.id, 5);
        assert!(pps.cabac && pps.bottom_field_pic_order && pps.weighted_pred);
        assert!(pps.deblocking_control && pps.redundant_pic_cnt);
        assert!(!pps.constrained_intra_pred && !pps.transform_8x8);
        assert_eq!(pps.default_ref_counts, [4, 2]);
        assert_eq!(pps.weighted_bipred_idc, 1);
        assert_eq!((pps.pic_init_qp_minus26, pps.pic_init_qs_minus26), (4, -2));
        assert_eq!(pps.chroma_qp_index_offsets, [3, 3]);
        assert_eq!(pps.scaling_lists, ScalingLists::FLAT);

        let sps = parse_sps(SPS_GOP).expect("reads");
        let pps = parse_pps(PPS_GOP, &sps).expect("reads");
        assert!(pps.transform_8x8 && !pps.cabac);
        assert_eq!(pps.default_ref_counts, [3, 1]);
        assert_eq!(pps.chroma_qp_index_offsets, [-2, -2]);
    }

    // ── scaling lists ───────────────────────────────────────────────────────

    /// The matrices are the asymmetric ones that x264 was given, in raster order. A transposed
    /// or a missing scan would change them.
    #[test]
    fn matrices_come_back_in_raster_order() {
        let sps = parse_sps(SPS_CQM).expect("reads");
        let pps = parse_pps(PPS_CQM, &sps).expect("reads");
        let lists = &pps.scaling_lists;
        let luma_intra: [u8; 16] = std::array::from_fn(|i| 10 + 3 * i as u8);
        let chroma_intra: [u8; 16] = std::array::from_fn(|i| 70 - 2 * i as u8);
        let luma_inter: [u8; 16] = std::array::from_fn(|i| 12 + 5 * i as u8);
        assert_eq!(
            lists.size_4x4.each_ref().map(raster_from_zigzag::<4, 16>),
            [
                luma_intra,
                chroma_intra,
                chroma_intra,
                luma_inter,
                luma_intra,
                luma_intra,
            ]
        );
        let intra: [u8; 64] = std::array::from_fn(|i| 8 + 2 * i as u8);
        let inter: [u8; 64] = std::array::from_fn(|i| 200 - 3 * i as u8);
        assert_eq!(
            lists.size_8x8.each_ref().map(raster_from_zigzag::<8, 64>),
            [intra, inter]
        );
        assert!(is_read_to_its_end(PPS_CQM, |nal| {
            parse_pps(nal, &sps).is_ok()
        }));
    }

    #[test]
    fn the_scans_are_the_frame_zigzag() {
        let positions: [u8; 16] = std::array::from_fn(|i| i as u8);
        assert_eq!(
            raster_from_zigzag::<4, 16>(&positions),
            [0, 1, 5, 6, 2, 4, 7, 12, 3, 8, 11, 13, 9, 10, 14, 15]
        );
        let positions: [u8; 64] = std::array::from_fn(|i| i as u8);
        let raster = raster_from_zigzag::<8, 64>(&positions);
        assert_eq!(raster[..8], [0, 1, 5, 6, 14, 15, 27, 28]);
        assert_eq!(raster[8..16], [2, 4, 7, 13, 16, 26, 29, 42]);
        assert_eq!(raster[56..], [35, 36, 48, 49, 57, 58, 62, 63]);
        // The rows of the default matrices, as FFmpeg has them.
        let rows = raster_from_zigzag::<4, 16>(&DEFAULT_4X4[0]);
        assert_eq!(rows[..8], [6, 13, 20, 28, 13, 20, 28, 32]);
        let rows = raster_from_zigzag::<8, 64>(&DEFAULT_8X8[1]);
        assert_eq!(rows[..8], [9, 13, 15, 17, 19, 21, 22, 24]);
        assert_eq!(rows[56..], [24, 25, 27, 28, 30, 32, 33, 35]);
    }

    /// A coded list whose weights are all `weight`.
    fn even(weight: i32) -> String {
        // A next weight of 0 repeats the last one.
        format!("1{}{}", se(weight - 8), se(-weight))
    }

    fn lists(bits: &str, count_8x8: usize, fallback: &ScalingLists) -> PResult<ScalingLists> {
        let bytes = pack(&(bits.to_owned() + "10000000"));
        let mut r = BitReader::new(&bytes);
        let lists = ScalingLists::parse(&mut r, count_8x8, fallback)?;
        assert_eq!(r.bit_pos(), bits.len());
        Ok(lists)
    }

    #[test]
    fn absent_lists_fall_back_by_rule_a_or_b() {
        // Rule A: the default lists, also for the chroma after a luma list that is absent.
        let absent = lists("00000000", 2, &ScalingLists::DEFAULT).expect("reads");
        assert_eq!(absent, ScalingLists::DEFAULT);
        assert_eq!(absent.size_4x4[2], DEFAULT_4X4[0]);
        assert_eq!(absent.size_4x4[5], DEFAULT_4X4[1]);

        // A coded list goes on to the ones after it of its kind, and no further.
        let coded = "0".to_owned() + &even(40) + "00" + &even(50) + "0" + &even(60) + "0";
        let sequence = lists(&coded, 2, &ScalingLists::DEFAULT).expect("reads");
        assert_eq!(
            sequence.size_4x4,
            [
                DEFAULT_4X4[0],
                [40; 16],
                [40; 16],
                DEFAULT_4X4[1],
                [50; 16],
                [50; 16]
            ]
        );
        assert_eq!(sequence.size_8x8, [[60; 64], DEFAULT_8X8[1]]);

        // Rule B: the first of each kind from the sequence, the others from the one before,
        // not from the sequence.
        let picture = lists("00000000", 2, &sequence).expect("reads");
        assert_eq!(picture.size_4x4[..3], [DEFAULT_4X4[0]; 3]);
        assert_eq!(picture.size_4x4[3..], [DEFAULT_4X4[1]; 3]);
        assert_eq!(picture.size_8x8, sequence.size_8x8);

        // A list that says "default" is that one, whatever the rule.
        let default = "1".to_owned() + &se(-8);
        let picture = lists(&default.repeat(8), 2, &sequence).expect("reads");
        assert_eq!(picture, ScalingLists::DEFAULT);
    }

    #[test]
    fn weights_wrap_and_repeat() {
        // 8 + 127 + 127 wraps to 6, and then 0 ends the list.
        let list = "1".to_owned() + &se(127) + &se(127) + &se(-6);
        let read = lists(&(list + "00000"), 0, &ScalingLists::DEFAULT).expect("reads");
        assert_eq!(read.size_4x4[0][..3], [135, 6, 6]);
        assert_eq!(read.size_4x4[0][15], 6);

        for delta in [-129, 128] {
            let bits = "1".to_owned() + &se(delta);
            assert!(matches!(
                lists(&bits, 0, &ScalingLists::DEFAULT),
                Err(ParseError(_))
            ));
        }
    }

    /// An SPS of the High profile, with `lists` after the flag that says whether it has any.
    fn sps_with_lists(lists: &str) -> Vec<u8> {
        let profile = "011001001000000010001011";
        let format = ue(0) + &ue(1) + &ue(0) + &ue(0) + "0" + lists;
        // Order count type 2, one reference, and 32x32 samples of frames without a VUI.
        let rest = ue(0) + &ue(2) + &ue(1) + "0" + &ue(1) + &ue(1) + "1100";
        nal(0x67, &(profile.to_owned() + &format + &rest))
    }

    fn pps_with_tail(tail: &str) -> Vec<u8> {
        let head = ue(0) + &ue(0) + "00" + &ue(0) + &ue(0) + &ue(0) + "000";
        let rest = se(0) + &se(0) + &se(0) + "000" + tail;
        nal(0x68, &(head + &rest))
    }

    #[test]
    fn the_lists_of_a_pps_override_those_of_the_sps() {
        let flat = ScalingLists::FLAT;
        let of = |sps: &str, pps: &str| {
            let sps = parse_sps(&sps_with_lists(sps)).expect("an SPS");
            assert_eq!(sps.coded_size(), (32, 32), "read past the lists");
            parse_pps(&pps_with_tail(pps), &sps)
                .expect("a PPS")
                .scaling_lists
        };
        let sequence = "1".to_owned() + &even(40) + "00" + &even(50) + "00" + &even(60) + "0";

        assert_eq!(of("0", ""), flat);
        assert_eq!(of("0", &("00".to_owned() + &se(0))), flat);
        let inherited = of(&sequence, "");
        assert_eq!(inherited.size_4x4[2], [40; 16]);
        assert_eq!(inherited.size_8x8, [[60; 64], DEFAULT_8X8[1]]);
        // Lists of its own that are all absent: rule A without lists in the SPS, and B with.
        let absent = "11".to_owned() + "00000000" + &se(0);
        assert_eq!(of("0", &absent), ScalingLists::DEFAULT);
        assert_eq!(of(&sequence, &absent), inherited);
        // Without the 8x8 transform, a PPS has only the six small lists.
        let small = "01".to_owned() + &even(70) + "00000" + &se(3);
        let picture = of(&sequence, &small);
        assert_eq!(picture.size_4x4[..3], [[70; 16]; 3]);
        assert_eq!(picture.size_4x4[3..], [[50; 16]; 3]);
        let sps = parse_sps(&sps_with_lists(&sequence)).expect("an SPS");
        let pps = parse_pps(&pps_with_tail(&small), &sps).expect("a PPS");
        assert_eq!(pps.chroma_qp_index_offsets, [0, 3]);
    }

    // ── slice headers ───────────────────────────────────────────────────────

    #[test]
    fn the_offset_of_the_data_leaves_out_emulation_prevention_bytes() {
        let slice = header(SPS_CQM, PPS_CQM, SLICE_CQM).expect("reads");
        assert_eq!((slice.kind, slice.qp_delta), (SliceKind::I, 2));
        assert_eq!(slice.data_bit_offset, 32);

        // The sixth byte is one, in the middle of the header.
        assert_eq!(SLICE_ESCAPED[3..6], [0, 0, 3]);
        let slice = header(SPS_CRAFTED, PPS_CRAFTED, SLICE_ESCAPED).expect("reads");
        assert_eq!(slice.order_count_deltas, [7, -2]);
        assert_eq!(slice.qp_delta, -9);
        assert_eq!(
            (slice.alpha_c0_offset_div2, slice.beta_offset_div2),
            (-6, 6)
        );
        assert_eq!(slice.data_bit_offset, 109, "not 117");
    }

    #[test]
    fn a_picture_has_no_more_marking_operations_than_it_can_need() {
        let read = |count: usize| {
            let forget = ue(1) + &ue(0);
            let bits = pack(&["1", &forget.repeat(count), &ue(0)].concat());
            parse_marking(&mut BitReader::new(&bits), false)
        };
        let marking = Marking::Adaptive(vec![MarkingOperation::ForgetShortTerm(1); 66]);
        assert_eq!(read(66), Ok(marking));
        assert!(read(67).is_err());
    }

    #[test]
    fn slices_that_refer_to_other_pictures_are_read_whole() {
        let p = header(SPS_GOP, PPS_GOP, SLICE_P).expect("reads");
        assert_eq!(
            (p.kind, p.frame_num, p.order_count_lsb),
            (SliceKind::P, 3, 24)
        );
        assert_eq!(p.ref_counts, [3, 0]);
        use ListModification::*;
        assert_eq!(
            p.list_modifications,
            [vec![Subtract(2), Subtract(16), Subtract(1)], vec![]]
        );
        let weight = |weight, offset| Weight { weight, offset };
        let table = p.weights.expect("explicit weights");
        assert_eq!(table.lists[0].len(), 3);
        assert_eq!(table.lists[0][0], [weight(1, 0); 3]);
        assert_eq!(
            table.lists[0][1],
            [weight(1, -1), weight(1, 0), weight(1, 0)]
        );
        assert_eq!(
            p.marking,
            Marking::Adaptive(vec![MarkingOperation::ForgetShortTerm(1)])
        );
        assert_eq!((p.qp_delta, p.data_bit_offset), (3, 76));

        // Implicit weights are not in the header.
        let b = header(SPS_GOP, PPS_GOP, SLICE_B).expect("reads");
        assert_eq!(
            (b.kind, b.frame_num, b.order_count_lsb),
            (SliceKind::B, 3, 2)
        );
        assert!(b.direct_spatial_mv_pred);
        assert_eq!((b.ref_counts, b.weights), ([1, 2], None));
        assert_eq!(b.marking, Marking::None);
        assert_eq!((b.qp_delta, b.data_bit_offset), (11, 45));

        let b = header(SPS_CRAFTED, PPS_CRAFTED, SLICE_B_CRAFTED).expect("reads");
        assert_eq!((b.first_mb, b.frame_num, b.ref_counts), (3, 9, [2, 1]));
        assert_eq!(b.list_modifications, [vec![Add(3), LongTerm(2)], vec![]]);
        let table = b.weights.expect("explicit weights");
        let (luma, chroma) = (weight(32, 0), weight(64, 0));
        assert_eq!(
            (table.luma_log2_denominator, table.chroma_log2_denominator),
            (5, 6)
        );
        assert_eq!(
            table.lists,
            [
                vec![
                    [weight(-128, 127), chroma, chroma],
                    [luma, weight(1, -2), weight(3, -4)],
                ],
                vec![[luma, chroma, chroma]],
            ]
        );
        use MarkingOperation::*;
        assert_eq!(
            b.marking,
            Marking::Adaptive(vec![
                ForgetShortTerm(3),
                ForgetLongTerm(3),
                MakeLongTerm {
                    back: 4,
                    frame_index: 1
                },
                LimitLongTerm(2),
                CurrentIsLongTerm { frame_index: 0 },
            ])
        );
        assert_eq!((b.cabac_init_idc, b.qp_delta), (2, 5));
        assert_eq!(b.disable_deblocking_filter_idc, 1);
        assert_eq!(b.data_bit_offset, 193);
    }

    // ── pictures ────────────────────────────────────────────────────────────

    #[test]
    fn a_frame_with_field_macroblocks_is_a_picture() {
        let sets = sets(&[SPS_MBAFF, PPS_MBAFF]);
        let picture = sets
            .picture(&[SLICE_MBAFF_0, SLICE_MBAFF_1])
            .expect("a picture");
        // 9 macroblocks to a row, and an address for each pair of them.
        assert_eq!(picture.slices[1].header.first_mb, 18);
        assert_eq!(picture.slices[1].header.data_bit_offset, 54);
        assert!(picture.is_reference && picture.is_idr() && picture.is_random_access_point);

        let error = |nals: &[&[u8]]| sets.picture(nals).expect_err("no picture");
        assert!(matches!(error(&[SLICE_MBAFF_1]), ParseError(_)));
        assert!(matches!(
            error(&[SLICE_MBAFF_1, SLICE_MBAFF_0]),
            OutOfScope(reason) if reason.contains("order")
        ));
        assert!(matches!(error(&[]), ParseError(_)));
        // Data partitioning.
        assert!(matches!(error(&[&[0x62, 0x88]]), OutOfScope(_)));
    }

    #[test]
    fn what_is_not_decoded_is_out_of_scope_not_malformed() {
        // The withdrawn High 4:4:4 profile, twice. If its chroma format were not read, SPS_S444
        // would be misread and refused only for its profile, and the other SPS would run out of
        // bits and fail as a ParseError.
        let mut withdrawn = SPS_S444.to_vec();
        withdrawn[1] = 144;
        let format = ue(3) + "0" + &ue(0) + &ue(0) + "00";
        let rest = ue(1) + &ue(2) + &ue(2) + "0" + &ue(1) + &ue(1) + "1100";
        let start = format!("{:08b}{:08b}{:08b}", 144, 0, 10) + &ue(0);
        let withdrawn_by_frame_num = nal(0x67, &(start + &format + &rest));
        for (sps, expected) in [
            (SPS_TEN, "8 bits"),
            (SPS_S422, "4:2:0"),
            (SPS_S444, "4:2:0"),
            (SPS_GRAY, "4:2:0"),
            (SPS_LOSSLESS, "lossless"),
            (&withdrawn, "4:2:0"),
            (&withdrawn_by_frame_num, "4:2:0"),
        ] {
            let error = sets(&[sps, PPS_PLAIN]).picture(&[SLICE_CQM]);
            let error = error.expect_err("not decoded");
            assert!(
                matches!(error, OutOfScope(reason) if reason.contains(expected)),
                "{error:?}"
            );
        }

        let refuses = |sps: &Sps, expected: &str| {
            let error = sps.require_in_scope().expect_err("not decoded");
            assert!(
                matches!(error, OutOfScope(reason) if reason.contains(expected)),
                "{error:?}"
            );
        };
        let decoded = parse_sps(SPS_GOP).expect("reads");
        let planes = Sps {
            chroma_format_idc: 3,
            separate_colour_planes: true,
            ..decoded.clone()
        };
        refuses(&planes, "colour planes");
        for (profile_idc, constraint_flags, passes) in [
            (66, 0, true),
            (77, 0, true),
            (100, 0, true),
            (88, 0x40, true),
            (88, 0, false),
            (110, 0, false),
        ] {
            let sps = Sps {
                profile_idc,
                constraint_flags,
                ..decoded.clone()
            };
            assert_eq!(sps.require_in_scope().is_ok(), passes, "{profile_idc}");
        }

        // Two slice groups.
        let groups = nal(0x68, &(ue(0) + &ue(0) + "10" + &ue(1) + &ue(0)));
        let error = sets(&[SPS_CQM, &groups]).picture(&[SLICE_CQM]);
        assert!(matches!(error, Err(OutOfScope(reason)) if reason.contains("groups")));

        // The header of SLICE_MBAFF_0 as that of a bottom field.
        let bits = ue(0) + &ue(7) + &ue(0) + "0000" + "11" + &ue(0) + "0001" + "00";
        let field = nal(0x65, &(bits + &se(2) + &ue(0) + &se(0) + &se(0) + "1111"));
        let read = header(SPS_MBAFF, PPS_MBAFF, &field).expect("reads");
        assert_eq!(read.field, Some(Field::Bottom));
        let error = sets(&[SPS_MBAFF, PPS_MBAFF]).picture(&[&field]);
        assert!(matches!(error, Err(OutOfScope(reason)) if reason.contains("field")));
    }

    /// An SPS of the High profile, with `order_count` for the type of that and its fields.
    fn plain_sps(level: u8, order_count: &str) -> Vec<u8> {
        let start = format!("0110010000000000{level:08b}");
        let format = ue(0) + &ue(1) + &ue(0) + &ue(0) + "00";
        // 5 bits of frame_num, 2 references, and 32x32 samples of frames without a VUI.
        let rest = ue(1) + order_count + &ue(2) + "0" + &ue(1) + &ue(1) + "1100";
        nal(0x67, &(start + &format + &rest))
    }

    /// Type 0, with 7 bits.
    fn by_lsb() -> String {
        ue(0) + &ue(3)
    }

    /// CAVLC, implicit weights, deblocking control, constrained intra prediction, and a second
    /// chroma offset.
    fn plain_pps(id: u32) -> Vec<u8> {
        let head = ue(id) + &ue(0) + "00" + &ue(0) + &ue(0) + &ue(0) + "010";
        let rest = se(5) + &se(-7) + &se(4) + "110" + "00" + &se(-5);
        nal(0x68, &(head + &rest))
    }

    /// The fields that a slice of `plain_sps` and `plain_pps` starts with.
    fn slice_start(first_mb: u32, slice_type: u32, pps: u32, frame_num: u32) -> String {
        ue(first_mb) + &ue(slice_type) + &ue(pps) + &format!("{frame_num:05b}")
    }

    /// A quantiser, `between` it and the deblocking filter, and that at the slice's own edges.
    fn slice_end(between: &str) -> String {
        se(3) + between + &ue(2) + &se(1) + &se(-2) + "1111"
    }

    /// An I slice of a picture that no other refers to, with an order count of 6.
    fn plain_slice(first_mb: u32, pps: u32, frame_num: u32) -> Vec<u8> {
        let start = slice_start(first_mb, 7, pps, frame_num);
        nal(0x01, &(start + "0000110" + &slice_end("")))
    }

    #[test]
    fn a_picture_has_no_more_slices_than_the_buffers_for_them_may_take() {
        // 128x65 macroblocks, by x264.
        let sps: &[u8] = &[
            0x67, 0x4d, 0x40, 0x2a, 0xec, 0xa0, 0x10, 0x00, 0x41, 0xd8, 0x08, 0x80, 0x00, 0x00,
            0x03, 0x00, 0x80, 0x00, 0x00, 0x19, 0x07, 0x8c, 0x18, 0xcb,
        ];
        let sets = sets(&[sps, &plain_pps(0)]);
        let read = parse_sps(sps).expect("reads");
        let OrderCountCoding::Lsb { bits } = read.order_count else {
            panic!("{:?}", read.order_count);
        };
        let zeros = "0".repeat((read.frame_num_bits + bits) as usize);
        let slice = |first_mb| {
            let start = ue(first_mb) + &ue(7) + &ue(0);
            nal(0x01, &(start + &zeros + &slice_end("")))
        };
        let slices: Vec<_> = (0..8193).map(slice).collect();
        let mut nals: Vec<_> = slices.iter().map(Vec::as_slice).collect();
        let error = sets.picture(&nals);
        assert!(
            matches!(error, Err(OutOfScope(m)) if m.contains("8192")),
            "{error:?}"
        );
        nals.pop();
        assert_eq!(sets.picture(&nals).expect("a picture").slices.len(), 8192);
    }

    #[test]
    fn slices_that_do_not_make_one_picture_are_refused() {
        let sets = sets(&[&plain_sps(31, &by_lsb()), &plain_pps(0), &plain_pps(1)]);
        let first = plain_slice(0, 0, 19);
        let (same, other_pps) = (plain_slice(1, 0, 19), plain_slice(1, 1, 19));
        let picture = sets.picture(&[&first, &same]).expect("a picture");
        assert_eq!(picture.slices.len(), 2);

        let error = sets.picture(&[&first, &other_pps]);
        assert!(
            matches!(error, Err(OutOfScope(reason)) if reason.contains("different PPSs")),
            "{error:?}"
        );

        // SP, with a flag for its list and one for its changes, and SI.
        let sp =
            slice_start(0, 8, 0, 19) + "0000110" + "00" + &slice_end(&("0".to_owned() + &se(0)));
        let si = slice_start(0, 9, 0, 19) + "0000110" + &slice_end(&se(0));
        for (bits, kind) in [(sp, SliceKind::Sp), (si, SliceKind::Si)] {
            let slice = nal(0x01, &bits);
            let read = header(&plain_sps(31, &by_lsb()), &plain_pps(0), &slice);
            assert_eq!(read.expect("reads").kind, kind);
            let error = sets.picture(&[&slice]);
            assert!(
                matches!(error, Err(OutOfScope(reason)) if reason.contains("switching")),
                "{error:?}"
            );
        }

        // Another frame_num, and an IDR slice with the same one.
        let idr = slice_start(1, 7, 0, 19) + &ue(0) + "0000110" + "00" + &slice_end("");
        for second in [plain_slice(1, 0, 20), nal(0x65, &idr)] {
            assert!(header(&plain_sps(31, &by_lsb()), &plain_pps(0), &second).is_ok());
            let error = sets.picture(&[&first, &second]);
            assert!(
                matches!(error, Err(ParseError(reason)) if reason.contains("two pictures")),
                "{error:?}"
            );
        }
    }

    #[test]
    fn a_slice_of_field_macroblocks_starts_at_one_of_half_the_addresses() {
        let slice = |first_mb| {
            let start = ue(first_mb) + &ue(7) + &ue(0) + "0000" + "0" + &ue(0);
            let rest = "0001".to_owned() + &se(-1) + "00" + &se(2) + &ue(0) + &se(0) + &se(0);
            nal(0x65, &(start + &rest + "1111"))
        };
        // 9 by 8 macroblocks are 36 pairs.
        let last = header(SPS_MBAFF, PPS_MBAFF, &slice(35)).expect("reads");
        assert_eq!((last.first_mb, last.field), (35, None));
        let error = header(SPS_MBAFF, PPS_MBAFF, &slice(36)).expect_err("outside");
        assert!(matches!(error, ParseError(reason) if reason.contains("outside")));
    }

    #[test]
    fn broken_streams_are_malformed() {
        let missing = [sets(&[]), sets(&[SPS_CQM]), sets(&[PPS_CQM])];
        for sets in missing {
            let error = sets.picture(&[SLICE_CQM]);
            assert!(matches!(error, Err(ParseError(_))));
        }
        for length in 1..SPS_CRAFTED.len() - 1 {
            assert!(parse_sps(&SPS_CRAFTED[..length]).is_err(), "{length}");
        }
        let (sps, pps) = (SPS_CRAFTED, PPS_CRAFTED);
        for length in 1..13 {
            assert!(header(sps, pps, &SLICE_ESCAPED[..length]).is_err());
        }
        // A P slice in an IDR picture.
        let p = nal(0x65, &(ue(0) + &ue(5) + &ue(0) + "00001111"));
        assert!(matches!(header(SPS_CQM, PPS_CQM, &p), Err(ParseError(_))));
        // The picture has 63 macroblocks.
        let outside = nal(0x65, &(ue(63) + &ue(7) + &ue(0) + "00001111"));
        let error = header(SPS_CQM, PPS_CQM, &outside).expect_err("outside");
        assert!(matches!(error, ParseError(reason) if reason.contains("outside")));
        assert!(ParameterSets::default().store(&[]).is_err());
        assert!(ParameterSets::default().store(&[0xe7]).is_err());
    }

    #[test]
    fn redundant_slices_are_dropped() {
        // SLICE_ESCAPED, and with a `redundant_pic_cnt` of 1.
        let bits = |count| {
            let start = ue(0) + &ue(7) + &ue(5) + "0000000000000001" + &ue(0);
            let rest = se(7) + &se(-2) + &ue(count) + "01" + &se(-9) + &ue(1);
            nal(0x65, &(start + &rest + "1111"))
        };
        let (primary, copy) = (bits(0), bits(1));
        let sets = sets(&[SPS_CRAFTED, PPS_CRAFTED]);
        let picture = sets.picture(&[&primary, &copy]).expect("a picture");
        assert_eq!(picture.slices.len(), 1);
        assert!(sets.picture(&[&copy]).is_err());
    }

    #[test]
    fn decoding_starts_at_idr_pictures_and_exact_recovery_points() {
        // By x264, before the first picture of an open group.
        const RECOVERY: &[u8] = &[0x06, 0x06, 0x01, 0xc4, 0x80];
        const INEXACT: &[u8] = &[0x06, 0x06, 0x01, 0x84, 0x80];
        const LATER: &[u8] = &[0x06, 0x06, 0x02, 0x2a, 0x40, 0x80];
        // A message of another type and of 2 bytes before it.
        const SECOND: &[u8] = &[0x06, 0x05, 0x02, 0x06, 0x01, 0x06, 0x01, 0xc4, 0x80];
        const SLICE: &[u8] = &[0x41, 0x88];
        const UNUSED: &[u8] = &[0x01, 0x88];
        for (nals, starts) in [
            (&[&[0x65][..]][..], true),
            (&[RECOVERY, SLICE], true),
            (&[SECOND, SLICE], true),
            (&[RECOVERY, UNUSED], false),
            (&[INEXACT, SLICE], false),
            (&[LATER, SLICE], false),
            (&[SLICE], false),
            (&[SLICE, RECOVERY], false),
            (&[RECOVERY], false),
            (&[&[0x06, 0x06], SLICE], false),
        ] {
            assert_eq!(is_random_access_point(nals), starts, "{nals:x?}");
        }
        assert!(has_slice(&[RECOVERY, SLICE]));
        assert!(!has_slice(&[RECOVERY, SPS_GOP, &[]]));
    }

    /// Empty messages, and zeros after the stop bit, each of which a search for that bit reads.
    #[test]
    fn a_unit_of_many_messages_is_searched_once_for_its_end() {
        let messages = [1, 0].repeat(1000);
        let unit = [&[NAL_SEI][..], &messages, &[0x80], &[0; 2000]].concat();
        let searches = STOP_BIT_SEARCHES.get();
        assert_eq!(recovers_at_once(&unit), Ok(false));
        assert_eq!(STOP_BIT_SEARCHES.get() - searches, 1);
        // A message after all of them is still found.
        let unit = [&[NAL_SEI][..], &messages, &[6, 1, 0xc4, 0x80]].concat();
        assert_eq!(recovers_at_once(&unit), Ok(true));
    }

    // ── VAAPI buffers ───────────────────────────────────────────────────────

    /// The plan of a picture that refers to no other.
    #[cfg(hwdec_backend = "vaapi")]
    fn alone(picture: &Picture<'_>, order_counts: [i32; 2]) -> H264Plan {
        H264Plan {
            surfaces: 1,
            surface: 0,
            order_counts,
            references: Vec::new(),
            lists: vec![Default::default(); picture.slices.len()],
        }
    }

    #[cfg(hwdec_backend = "vaapi")]
    fn slice_param_alone(slice: &Slice<'_>, plan: &H264Plan) -> sys::VASliceParameterBufferH264 {
        build_slice_param(slice, plan, &Default::default(), &[42]).expect("fits")
    }

    /// An inter slice of `kind` with explicit weights, and a plan with a short-term and a
    /// long-term reference.
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn buffers_hold_references_lists_and_weights() {
        let sets = sets(&[SPS_CRAFTED, PPS_CRAFTED]);
        let (sps, pps) = sets.active(5).expect("sets");
        let slice = Slice {
            nal: SLICE_B_CRAFTED,
            header: header(SPS_CRAFTED, PPS_CRAFTED, SLICE_B_CRAFTED).expect("reads"),
        };
        let picture = Picture {
            sps,
            pps,
            slices: vec![slice],
            is_reference: true,
            is_random_access_point: false,
        };
        let plan = H264Plan {
            surfaces: 5,
            surface: 4,
            order_counts: [20, 21],
            references: vec![
                H264Reference {
                    surface: 3,
                    is_long_term: false,
                    number: 7,
                    order_counts: [10, 11],
                },
                H264Reference {
                    surface: 1,
                    is_long_term: true,
                    number: 2,
                    order_counts: [4, 5],
                },
            ],
            lists: vec![[vec![1, 0], vec![0]]],
        };
        let surfaces = [50, 51, 52, 53, 54];
        let fields = |p: &sys::VAPictureH264| {
            let counts = (p.TopFieldOrderCnt, p.BottomFieldOrderCnt);
            (p.picture_id, p.frame_idx, p.flags, counts)
        };
        let short = (53, 7, 0x8, (10, 11));
        let long = (51, 2, 0x10, (4, 5));
        let none = (sys::VA_INVALID_SURFACE, 0, 1, (0, 0));

        let pic = build_pic_param(&picture, &plan, &surfaces).expect("fits");
        assert_eq!(fields(&pic.CurrPic), (54, 9, 0x8, (20, 21)));
        let references = pic.ReferenceFrames.each_ref().map(fields);
        assert_eq!(references[..3], [short, long, none]);

        let param = |header: SliceHeader| {
            let nal = SLICE_B_CRAFTED;
            let slice = Slice { nal, header };
            build_slice_param(&slice, &plan, &plan.lists[0], &surfaces).expect("fits")
        };
        let coded = &picture.slices[0].header;
        let slice = param(coded.clone());
        assert_eq!(slice.slice_type, 1);
        assert_eq!(
            slice.RefPicList0.each_ref().map(fields)[..3],
            [long, short, none]
        );
        assert_eq!(slice.RefPicList1.each_ref().map(fields)[..2], [short, none]);
        assert_eq!(
            (
                slice.num_ref_idx_l0_active_minus1,
                slice.num_ref_idx_l1_active_minus1
            ),
            (1, 0)
        );
        assert_eq!(slice.cabac_init_idc, 2);
        assert_eq!(
            slice.direct_spatial_mv_pred_flag,
            u8::from(coded.direct_spatial_mv_pred)
        );
        let flipped = param(SliceHeader {
            direct_spatial_mv_pred: !coded.direct_spatial_mv_pred,
            ..coded.clone()
        });
        assert_ne!(
            flipped.direct_spatial_mv_pred_flag,
            slice.direct_spatial_mv_pred_flag
        );

        assert_eq!(
            (slice.luma_log2_weight_denom, slice.chroma_log2_weight_denom),
            (5, 6)
        );
        let (l0, l1) = (&slice.weights_l0, &slice.weights_l1);
        assert_eq!((l0.luma_weight_flag, l0.chroma_weight_flag), (1, 1));
        assert_eq!((l1.luma_weight_flag, l1.chroma_weight_flag), (0, 0));
        assert_eq!(l0.luma_weight[..3], [-128, 32, 0]);
        assert_eq!(l0.luma_offset[..3], [127, 0, 0]);
        assert_eq!(l0.chroma_weight[..3], [[64, 64], [1, 3], [0, 0]]);
        assert_eq!(l0.chroma_offset[..3], [[0, 0], [-2, -4], [0, 0]]);
        assert_eq!((l1.luma_weight[0], l1.chroma_weight[0]), (32, [64, 64]));

        // A reference without a surface is an error, not another surface.
        assert!(build_pic_param(&picture, &plan, &surfaces[..3]).is_err());
        let slice = &picture.slices[0];
        assert!(build_slice_param(slice, &plan, &[vec![2], vec![]], &surfaces).is_err());
    }

    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn buffers_hold_what_the_headers_state() {
        let sets = sets(&[SPS_MBAFF, PPS_MBAFF, SPS_CRAFTED, PPS_CRAFTED]);
        let picture = sets
            .picture(&[SLICE_MBAFF_0, SLICE_MBAFF_1])
            .expect("a picture");
        let plan = alone(&picture, [1, 0]);
        let pic = build_pic_param(&picture, &plan, &[42]).expect("fits");
        assert_eq!(pic.CurrPic.picture_id, 42);
        assert_eq!(pic.CurrPic.flags, sys::VA_PICTURE_H264_SHORT_TERM_REFERENCE);
        assert_eq!(
            (
                pic.CurrPic.TopFieldOrderCnt,
                pic.CurrPic.BottomFieldOrderCnt
            ),
            (1, 0)
        );
        for reference in &pic.ReferenceFrames {
            assert_eq!(reference.picture_id, sys::VA_INVALID_SURFACE);
            assert_eq!(reference.flags, sys::VA_PICTURE_H264_INVALID);
        }
        assert_eq!(
            (
                pic.picture_width_in_mbs_minus1,
                pic.picture_height_in_mbs_minus1
            ),
            (8, 7)
        );
        // 4:2:0, MBAFF, and direct_8x8_inference.
        assert_eq!(pic.seq_fields, 1 | 1 << 5 | 1 << 6);
        // CABAC, 8x8 transform, order counts of both fields, deblocking control, reference.
        assert_eq!(pic.pic_fields, 1 | 1 << 4 | 1 << 7 | 1 << 8 | 1 << 10);
        assert_eq!(
            (pic.pic_init_qp_minus26, pic.chroma_qp_index_offset),
            (-3, -2)
        );
        assert_eq!(build_iq_matrix(&picture.pps).ScalingList8x8, [[16; 64]; 2]);

        let slice = slice_param_alone(&picture.slices[1], &plan);
        assert_eq!(slice.slice_data_size, SLICE_MBAFF_1.len() as u32);
        assert_eq!(
            (slice.slice_data_bit_offset, slice.first_mb_in_slice),
            (54, 18)
        );
        assert_eq!((slice.slice_type, slice.slice_qp_delta), (2, -18));
        assert_eq!(slice.disable_deblocking_filter_idc, 0);

        let picture = sets.picture(&[SLICE_ESCAPED]).expect("a picture");
        let plan = alone(&picture, [7, 4]);
        let pic = build_pic_param(&picture, &plan, &[0]).expect("fits");
        // As above, and gaps, frames only, level 4.1, 16 bits of frame_num, and type 1.
        assert_eq!(
            pic.seq_fields,
            1 | 1 << 3 | 1 << 4 | 1 << 6 | 1 << 7 | 12 << 8 | 1 << 12
        );
        // CABAC, both kinds of explicit weights, and redundant slices.
        assert_eq!(
            pic.pic_fields,
            1 | 1 << 1 | 1 << 2 | 1 << 7 | 1 << 8 | 1 << 9 | 1 << 10
        );
        assert_eq!(pic.num_ref_frames, 4);
        assert_eq!(
            (
                pic.CurrPic.TopFieldOrderCnt,
                pic.CurrPic.BottomFieldOrderCnt
            ),
            (7, 4)
        );
        let slice = slice_param_alone(&picture.slices[0], &plan);
        assert_eq!(slice.slice_data_bit_offset, 109);
        assert_eq!(
            (
                slice.slice_alpha_c0_offset_div2,
                slice.slice_beta_offset_div2
            ),
            (-6, 6)
        );

        let picture = {
            let mut sets = sets.clone();
            for set in [SPS_CQM, PPS_CQM] {
                sets.store(set).expect("a parameter set");
            }
            sets.picture(&[SLICE_CQM]).expect("a picture")
        };
        let matrices = build_iq_matrix(&picture.pps);
        assert_eq!(matrices.ScalingList4x4[3][..4], [12, 17, 22, 27]);
        assert_eq!(matrices.ScalingList8x8[1][..4], [200, 197, 194, 191]);
    }

    /// With values that differ from 0, from each other, and from those of the test above.
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn buffers_hold_the_values_of_a_picture_that_is_no_reference() {
        let slice = plain_slice(0, 0, 19);
        let pic_param = |sps: &[u8], slice: &[u8]| {
            let sets = sets(&[sps, &plain_pps(0)]);
            let picture = sets.picture(&[slice]).expect("a picture");
            build_pic_param(&picture, &alone(&picture, [0; 2]), &[0]).expect("fits")
        };
        // 4:2:0, frames only, direct_8x8_inference, 5 bits of frame_num, and type 0 with 7.
        let common = 1 | 1 << 4 | 1 << 6 | 1 << 8;
        for (level, small_blocks_barred) in [(30, 0), (31, 1 << 7)] {
            let pic = pic_param(&plain_sps(level, &by_lsb()), &slice);
            assert_eq!(pic.seq_fields, common | small_blocks_barred | 3 << 14);
        }
        // Type 1 without deltas, and without anything in the slice.
        let no_deltas = ue(1) + "1" + &se(0) + &se(0) + &ue(0);
        let short = nal(0x01, &(slice_start(0, 7, 0, 19) + &slice_end("")));
        let pic = pic_param(&plain_sps(30, &no_deltas), &short);
        assert_eq!(pic.seq_fields, common | 1 << 12 | 1 << 18);

        let pic = pic_param(&plain_sps(31, &by_lsb()), &slice);
        assert_eq!((pic.frame_num, pic.CurrPic.frame_idx), (19, 19));
        assert_eq!(pic.CurrPic.flags, 0);
        // Implicit weights, constrained intra prediction, and deblocking control.
        assert_eq!(pic.pic_fields, 2 << 2 | 1 << 6 | 1 << 8);
        assert_eq!((pic.pic_init_qp_minus26, pic.pic_init_qs_minus26), (5, -7));
        assert_eq!(
            (
                pic.chroma_qp_index_offset,
                pic.second_chroma_qp_index_offset
            ),
            (4, -5)
        );
        assert_eq!(pic.num_ref_frames, 2);
        assert_eq!(
            (pic.bit_depth_luma_minus8, pic.bit_depth_chroma_minus8),
            (0, 0)
        );

        let sets = sets(&[&plain_sps(31, &by_lsb()), &plain_pps(0)]);
        let picture = sets.picture(&[&slice]).expect("a picture");
        let param = slice_param_alone(&picture.slices[0], &alone(&picture, [0; 2]));
        assert_eq!(param.disable_deblocking_filter_idc, 2);
        assert_eq!(
            (
                param.slice_alpha_c0_offset_div2,
                param.slice_beta_offset_div2
            ),
            (1, -2)
        );
        assert_eq!(
            (param.slice_data_offset, param.slice_data_flag),
            (0, sys::VA_SLICE_DATA_FLAG_ALL)
        );
        for reference in param.RefPicList0.iter().chain(&param.RefPicList1) {
            assert_eq!(reference.picture_id, sys::VA_INVALID_SURFACE);
            assert_eq!(reference.flags, sys::VA_PICTURE_H264_INVALID);
        }
    }
}
