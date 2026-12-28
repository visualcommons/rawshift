//! HEVC parameter sets and slice segment headers, and the VAAPI buffers made from them, for
//! still pictures and for sequences. **Safe Rust only** (no `unsafe`; platform FFI stays in
//! backend modules).
//!
//! ## Scope
//!
//! - Main, Main 10, Main Still Picture, and Main 4:2:2 10: 4:2:0 or monochrome at 8 or 10
//!   bits, and 4:2:2 at 10 bits.
//! - Multiple slice segments (including dependent segments), tiles, wavefronts, scaling
//!   lists, and, in 4:2:2, the range extensions are supported; SCC extensions and
//!   `separate_colour_plane_flag` are **not** - such streams fail with a clear
//!   `HwDecodeError::Unavailable` reason rather than decoding incorrectly.
//! - The base layer only. NAL units of other layers are skipped, as H.265 asks for.
//!
//! Structures parsed: the `hvcC` HEVCDecoderConfigurationRecord (ISO/IEC 14496-15
//! §8.3.3.1), SPS/PPS NAL units (ITU-T H.265 §7.3.2), and slice segment headers (§7.3.6)
//! precisely far enough to fill VAAPI's `VAPictureParameterBufferHEVC` +
//! `VAIQMatrixBufferHEVC` + `VASliceParameterBufferHEVC` long-format buffers, including
//! `slice_data_byte_offset` (RBSP byte offset of `slice_data()`) and the
//! emulation-prevention-byte count VAAPI wants. What a picture refers to, and when it is
//! output, is worked out in [`dpb`](super::dpb).

use std::collections::{HashMap, HashSet};

use super::bits::{BitReader, OutOfScope, PResult, ParseError, Rbsp, rbsp_from_nal_payload};
#[cfg(hwdec_backend = "vaapi")]
use super::dpb::{HevcPlan, List, Role};
use crate::VideoSignal;
#[cfg(hwdec_backend = "vaapi")]
use crate::vaapi::sys;

// ── NAL classification ──────────────────────────────────────────────────────

const NAL_RADL_N: u8 = 6;
const NAL_RADL_R: u8 = 7;
const NAL_RASL_N: u8 = 8;
const NAL_RASL_R: u8 = 9;
/// The last of the types of pictures that are no random access points and that nothing in
/// their temporal sub-layer refers to, if it is even.
const NAL_RSV_VCL_N14: u8 = 14;
pub const NAL_BLA_W_LP: u8 = 16;
pub const NAL_IDR_W_RADL: u8 = 19;
pub const NAL_IDR_N_LP: u8 = 20;
pub const NAL_CRA: u8 = 21;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;
const NAL_END_OF_SEQUENCE: u8 = 36;
const NAL_END_OF_BITSTREAM: u8 = 37;

/// Whether `nal_type` is a random access point: BLA, IDR, or CRA. Types 22 and 23 are
/// reserved for more of them, and a decoder has to skip those.
pub fn is_irap(nal_type: u8) -> bool {
    (NAL_BLA_W_LP..=NAL_CRA).contains(&nal_type)
}

/// Whether `nal_type` is IDR (no POC / short-term RPS in the slice header).
pub fn is_idr(nal_type: u8) -> bool {
    nal_type == NAL_IDR_W_RADL || nal_type == NAL_IDR_N_LP
}

/// Whether `nal_type` is a coded slice segment. The reserved types are none.
pub fn is_slice(nal_type: u8) -> bool {
    nal_type <= NAL_RASL_R || is_irap(nal_type)
}

/// Whether a NAL unit is of the base layer, which is all that is decoded.
pub fn is_base_layer(nal: &[u8]) -> bool {
    // `nuh_layer_id`, the 6 bits after the type.
    matches!(nal, [first, second, ..] if first & 1 == 0 && second >> 3 == 0)
}

/// `TemporalId`.
fn temporal_id(nal: &[u8]) -> PResult<u8> {
    let plus1 = nal.get(1).ok_or(ParseError("HEVC NAL unit too short"))? & 7;
    plus1
        .checked_sub(1)
        .ok_or(ParseError("HEVC NAL unit with a temporal id of 0"))
}

/// Whether `nals`, one access unit, hold a slice of the base layer.
pub fn has_slice(nals: &[&[u8]]) -> bool {
    let mut base = nals.iter().filter(|nal| is_base_layer(nal));
    base.any(|nal| nal_type(nal).is_ok_and(is_slice))
}

/// Whether `nals`, one access unit, are a random access point.
pub fn is_random_access_point(nals: &[&[u8]]) -> bool {
    let mut base = nals.iter().filter(|nal| is_base_layer(nal));
    base.any(|nal| nal_type(nal).is_ok_and(is_irap))
}

/// Whether other pictures can need the one in `nals`, as far as its NAL unit headers tell.
pub fn can_be_needed(nals: &[&[u8]]) -> bool {
    let mut base = nals.iter().filter(|nal| is_base_layer(nal));
    base.any(|nal| nal_type(nal).is_ok_and(|kind| is_slice(kind) && is_needed(kind)))
}

/// Whether the loss of a picture of `nal_type` can reach the pictures up to the next random
/// access point. A picture that is not needed can still be named by others, of a higher
/// sub-layer or RASL ones. Those fail by themselves then.
fn is_needed(nal_type: u8) -> bool {
    let is_sub_layer_non_reference = nal_type <= NAL_RSV_VCL_N14 && nal_type.is_multiple_of(2);
    !is_sub_layer_non_reference && nal_type != NAL_RASL_R
}

/// Whether a sequence ends before and after the picture in `nals`.
///
/// Such a NAL unit belongs to the packet of the picture before it, but some demuxers put it at
/// the start of the next one.
pub fn sequence_ends(nals: &[&[u8]]) -> (bool, bool) {
    let has_end = |nals: &[&[u8]]| {
        let ends = [NAL_END_OF_SEQUENCE, NAL_END_OF_BITSTREAM];
        let mut base = nals.iter().filter(|nal| is_base_layer(nal));
        base.any(|nal| nal_type(nal).is_ok_and(|kind| ends.contains(&kind)))
    };
    let slice = nals.iter().position(|nal| has_slice(&[nal]));
    let (before, after) = nals.split_at(slice.unwrap_or(0));
    (has_end(before), has_end(after))
}

/// The six-bit `nal_unit_type` from the first NAL header byte.
pub fn nal_type(nal: &[u8]) -> PResult<u8> {
    let b0 = *nal.first().ok_or(ParseError("empty NAL unit"))?;
    if b0 & 0x80 != 0 {
        return Err(ParseError("HEVC NAL forbidden_zero_bit set"));
    }
    Ok((b0 >> 1) & 0x3f)
}

// ── hvcC record ─────────────────────────────────────────────────────────────

/// The parts of an `hvcC` HEVCDecoderConfigurationRecord the backend needs:
/// the NAL length-prefix width and the parameter-set NAL units.
#[derive(Debug)]
pub struct Hvcc {
    /// Length-prefix width of the item payload's NAL units (1, 2 or 4).
    pub nal_length_size: usize,
    /// All NAL units from the record's arrays, in record order.
    pub nal_units: Vec<Vec<u8>>,
}

/// Parse the raw `hvcC` record body (ISO/IEC 14496-15 §8.3.3.1).
pub fn parse_hvcc(data: &[u8]) -> PResult<Hvcc> {
    const HEADER_LEN: usize = 23;
    if data.len() < HEADER_LEN {
        return Err(ParseError("hvcC record shorter than its 23-byte header"));
    }
    if data[0] != 1 {
        return Err(ParseError("hvcC configurationVersion is not 1"));
    }
    let nal_length_size = usize::from(data[21] & 0x03) + 1;
    if nal_length_size == 3 {
        return Err(ParseError("hvcC lengthSizeMinusOne of 2 is not permitted"));
    }
    let num_arrays = usize::from(data[22]);

    let mut nal_units = Vec::new();
    let mut pos = HEADER_LEN;
    let take = |pos: &mut usize, n: usize| -> PResult<&[u8]> {
        let end = pos.checked_add(n).ok_or(ParseError("hvcC overflow"))?;
        let slice = data
            .get(*pos..end)
            .ok_or(ParseError("hvcC record truncated"))?;
        *pos = end;
        Ok(slice)
    };
    for _ in 0..num_arrays {
        let _array_header = take(&mut pos, 1)?[0];
        let num_nalus = u16::from_be_bytes(take(&mut pos, 2)?.try_into().unwrap());
        for _ in 0..num_nalus {
            let len = u16::from_be_bytes(take(&mut pos, 2)?.try_into().unwrap());
            nal_units.push(take(&mut pos, usize::from(len))?.to_vec());
        }
    }
    Ok(Hvcc {
        nal_length_size,
        nal_units,
    })
}

/// Split a length-prefixed item payload into NAL units (ISO/IEC 14496-15
/// §8.3.2 — every byte must be consumed exactly).
pub fn split_length_prefixed(payload: &[u8], length_size: usize) -> PResult<Vec<&[u8]>> {
    let mut nals = Vec::new();
    let mut pos = 0usize;
    while pos < payload.len() {
        let prefix = payload
            .get(pos..pos + length_size)
            .ok_or(ParseError("truncated NAL length prefix"))?;
        let len = prefix
            .iter()
            .fold(0usize, |a, &b| (a << 8) | usize::from(b));
        pos += length_size;
        if len == 0 {
            return Err(ParseError("zero-length NAL unit"));
        }
        let nal = payload
            .get(pos..pos + len)
            .ok_or(ParseError("truncated NAL unit body"))?;
        pos += len;
        nals.push(nal);
    }
    Ok(nals)
}

// ── Parameter set storage ───────────────────────────────────────────────────

/// The parameter sets of a stream, by their ids. A later one replaces an earlier one.
///
/// They are kept as bytes and read when a picture uses them, so one that nothing uses cannot
/// fail a stream.
#[derive(Debug, Clone, Default)]
pub struct ParameterSets {
    sequences: HashMap<u32, Vec<u8>>,
    pictures: HashMap<u32, Vec<u8>>,
}

impl ParameterSets {
    /// Keeps `nal` if it is a parameter set of the base layer, and ignores it if not.
    pub fn store(&mut self, nal: &[u8]) -> PResult<()> {
        let nal_type = nal_type(nal)?;
        if !is_base_layer(nal) {
            return Ok(());
        }
        match nal_type {
            NAL_SPS => {
                let rbsp = sps_rbsp(nal)?;
                let id = read_sps_id(&mut BitReader::new(&rbsp.data))?.0;
                self.sequences.insert(id, nal.to_vec());
            }
            NAL_PPS => {
                let rbsp = rbsp_from_nal_payload(&nal[2..]);
                let id = BitReader::new(&rbsp.data).ue_max(63, PPS_ID_RANGE)?;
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

    /// The two sets that the picture parameter set `id` selects.
    fn active(&self, id: u32) -> PResult<(Sps, Pps)> {
        let pps = self.pictures.get(&id);
        let pps = parse_pps(pps.ok_or(ParseError("slice references an unknown PPS"))?)?;
        let sps = self.sequences.get(&pps.sps_id);
        let sps = parse_sps(sps.ok_or(ParseError("PPS references an unknown SPS"))?)?;
        Ok((sps, pps))
    }

    /// Reads the picture in `nals`, one access unit.
    pub fn picture<'a>(&self, nals: &[&'a [u8]]) -> PResult<Picture<'a>> {
        let mut active: Option<(Sps, Pps)> = None;
        let mut slices: Vec<Slice<'a>> = Vec::new();
        let mut addresses = HashSet::new();
        for &nal in nals {
            let kind = nal_type(nal)?;
            if !is_slice(kind) || !is_base_layer(nal) {
                continue;
            }
            let (sps, pps) = match &mut active {
                Some(active) => active,
                none => none.insert(self.active(slice_pps_id(nal)?)?),
            };
            let previous = slices.last();
            let header = parse_slice_header(nal, sps, pps, previous.map(|s| &s.header))?;
            let follows = match previous {
                None => header.first_slice_in_pic,
                Some(previous) => {
                    nal[..2] == previous.nal[..2]
                        && header.is_of_same_picture(&previous.header)
                        // Tiles are coded one after the other, and addresses count by rows
                        // of the whole picture.
                        && (pps.tiles_enabled
                            || header.slice_segment_address
                                > previous.header.slice_segment_address)
                }
            };
            if slices.len() == super::MOST_SLICES {
                return Err(super::TOO_MANY_SLICES);
            }
            if !follows || !addresses.insert(header.slice_segment_address) {
                return Err(ParseError(
                    "an HEVC picture without its first slice, or with a slice of another one",
                ));
            }
            slices.push(Slice { nal, header });
        }
        let (Some((sps, pps)), Some(first)) = (active, slices.first()) else {
            return Err(ParseError("stream carries no coded slice"));
        };
        Ok(Picture {
            nal_type: nal_type(first.nal)?,
            temporal_id: temporal_id(first.nal)?,
            sps,
            pps,
            slices,
        })
    }
}

/// One slice segment of a picture.
#[derive(Debug)]
pub struct Slice<'a> {
    /// The whole NAL unit, with its emulation prevention bytes.
    pub nal: &'a [u8],
    pub header: SliceHeader,
}

/// A picture, with what decodes it.
#[derive(Debug)]
pub struct Picture<'a> {
    pub sps: Sps,
    pub pps: Pps,
    /// At least one.
    pub slices: Vec<Slice<'a>>,
    pub nal_type: u8,
    pub temporal_id: u8,
}

impl Picture<'_> {
    /// The header of the first slice. What is the same for the whole picture is read there.
    pub fn header(&self) -> &SliceHeader {
        &self.slices[0].header
    }

    pub fn is_cra(&self) -> bool {
        self.nal_type == NAL_CRA
    }

    pub fn is_rasl(&self) -> bool {
        matches!(self.nal_type, NAL_RASL_N | NAL_RASL_R)
    }

    /// Whether the picture comes before its random access point in output order. All of those
    /// come before the others in decoding order (§7.4.2.4.5).
    pub fn is_leading(&self) -> bool {
        (NAL_RADL_N..=NAL_RASL_R).contains(&self.nal_type)
    }

    /// Whether the loss of the picture can reach others up to the next random access point.
    pub fn is_needed(&self) -> bool {
        is_needed(self.nal_type)
    }

    /// Whether the order counts of the next pictures build on that of this one (§8.3.1).
    pub fn is_order_anchor(&self) -> bool {
        self.temporal_id == 0
            && self.is_needed()
            && !matches!(self.nal_type, NAL_RADL_N | NAL_RADL_R)
    }
}

// ── Scaling lists ───────────────────────────────────────────────────────────

/// The default 8x8 to 32x32 list for intra blocks (H.265 Table 7-6).
#[rustfmt::skip]
const DEFAULT_LIST_INTRA: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 16, 17, 16, 17, 18,
    17, 18, 18, 17, 18, 21, 19, 20, 21, 20, 19, 21, 24, 22, 22, 24,
    24, 22, 22, 24, 25, 25, 27, 30, 27, 25, 25, 29, 31, 35, 35, 31,
    29, 36, 41, 44, 41, 36, 47, 54, 54, 47, 65, 70, 65, 88, 88, 115,
];

/// The default 8x8 to 32x32 list for inter blocks (H.265 Table 7-6).
#[rustfmt::skip]
const DEFAULT_LIST_INTER: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 17, 18,
    18, 18, 18, 18, 18, 20, 20, 20, 20, 20, 20, 20, 24, 24, 24, 24,
    24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 28, 28, 28, 28, 28,
    28, 33, 33, 33, 33, 33, 41, 41, 41, 41, 54, 54, 54, 71, 71, 91,
];

/// The quantisation matrices of a parameter set (H.265 §7.4.5): `ScalingList`
/// with prediction resolved, in the order the stream codes the coefficients,
/// which is the up-right diagonal scan.
///
/// The first index is `matrixId`: intra Y, Cb, Cr, then inter Y, Cb, Cr. 32x32
/// blocks have a luma list only, so theirs is `matrixId / 3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalingLists {
    pub size_4x4: [[u8; 16]; 6],
    pub size_8x8: [[u8; 64]; 6],
    pub size_16x16: [[u8; 64]; 6],
    pub size_32x32: [[u8; 64]; 2],
    /// `scaling_list_dc_coef_minus8 + 8`.
    pub dc_16x16: [u8; 6],
    pub dc_32x32: [u8; 2],
}

impl Default for ScalingLists {
    /// The lists of a stream that enables scaling lists and codes none
    /// (H.265 Tables 7-5 and 7-6).
    fn default() -> Self {
        const INTRA: [u8; 64] = DEFAULT_LIST_INTRA;
        const INTER: [u8; 64] = DEFAULT_LIST_INTER;
        let by_matrix_id = [INTRA, INTRA, INTRA, INTER, INTER, INTER];
        ScalingLists {
            size_4x4: [[16; 16]; 6],
            size_8x8: by_matrix_id,
            size_16x16: by_matrix_id,
            size_32x32: [INTRA, INTER],
            dc_16x16: [16; 6],
            dc_32x32: [16; 2],
        }
    }
}

/// Parse `scaling_list_data()` (H.265 §7.3.4).
fn parse_scaling_list_data(r: &mut BitReader<'_>) -> PResult<ScalingLists> {
    let mut lists = ScalingLists::default();
    parse_lists_of_size(r, &mut lists.size_4x4, None)?;
    parse_lists_of_size(r, &mut lists.size_8x8, None)?;
    parse_lists_of_size(r, &mut lists.size_16x16, Some(&mut lists.dc_16x16))?;
    parse_lists_of_size(r, &mut lists.size_32x32, Some(&mut lists.dc_32x32))?;
    Ok(lists)
}

/// Parse the lists of one `sizeId` over their default values. `dc` is there for
/// the sizes that code a DC coefficient of their own.
fn parse_lists_of_size<const COEFS: usize, const LISTS: usize>(
    r: &mut BitReader<'_>,
    lists: &mut [[u8; COEFS]; LISTS],
    mut dc: Option<&mut [u8; LISTS]>,
) -> PResult<()> {
    for i in 0..LISTS {
        let coded = r.flag()?; // scaling_list_pred_mode_flag
        if !coded {
            // scaling_list_pred_matrix_id_delta. For 32x32 it counts in steps of
            // three matrixId, which is one list here.
            let delta = r.ue_max(
                i as u32,
                "scaling list predicted from one that is not there",
            )?;
            // Zero stands for the default list, which is there already.
            if delta > 0 {
                let from = i - delta as usize;
                lists[i] = lists[from];
                if let Some(dc) = &mut dc {
                    dc[i] = dc[from];
                }
            }
            continue;
        }
        let mut coef = 8;
        if let Some(dc) = &mut dc {
            coef = r.se()?.saturating_add(8); // scaling_list_dc_coef_minus8
            if !(1..=255).contains(&coef) {
                return Err(ParseError("scaling_list_dc_coef_minus8 out of range"));
            }
            dc[i] = coef as u8;
        }
        for entry in &mut lists[i] {
            let delta = r.se()?; // scaling_list_delta_coef
            if !(-128..=127).contains(&delta) {
                return Err(ParseError("scaling_list_delta_coef out of range"));
            }
            coef = (coef + delta).rem_euclid(256);
            if coef == 0 {
                return Err(ParseError("scaling list coefficient is zero"));
            }
            *entry = coef as u8;
        }
    }
    Ok(())
}

/// The lists that apply to a picture, `None` where its SPS does not enable
/// scaling. Those of the PPS override those of the SPS.
pub fn active_scaling_lists<'a>(sps: &'a Sps, pps: &'a Pps) -> Option<&'a ScalingLists> {
    let of_sps = sps.scaling_lists.as_ref()?;
    Some(pps.scaling_lists.as_ref().unwrap_or(of_sps))
}

// ── SPS ─────────────────────────────────────────────────────────────────────

/// The SPS fields the VAAPI buffers and the slice-header parser need
/// (H.265 §7.3.2.2.1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sps {
    pub sps_id: u32,
    pub chroma_format_idc: u32,
    pub pic_width_in_luma_samples: u32,
    pub pic_height_in_luma_samples: u32,
    /// Conformance window in luma samples (already scaled by SubWidthC /
    /// SubHeightC).
    pub crop_left: u32,
    pub crop_right: u32,
    pub crop_top: u32,
    pub crop_bottom: u32,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
    pub log2_max_pic_order_cnt_lsb: u32,
    /// This and the next two are those of the highest temporal sub-layer.
    pub sps_max_dec_pic_buffering_minus1: u8,
    /// `sps_max_num_reorder_pics`.
    pub max_num_reorder: u8,
    /// `sps_max_latency_increase_plus1`.
    pub max_latency_increase_plus1: u32,
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_transform_block_size_minus2: u8,
    pub log2_diff_max_min_transform_block_size: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    /// Present with `scaling_list_enabled_flag`: the lists the SPS codes, or
    /// else the default ones.
    pub scaling_lists: Option<ScalingLists>,
    pub amp_enabled: bool,
    pub sample_adaptive_offset_enabled: bool,
    pub pcm_enabled: bool,
    pub pcm_sample_bit_depth_luma_minus1: u8,
    pub pcm_sample_bit_depth_chroma_minus1: u8,
    pub log2_min_pcm_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_pcm_luma_coding_block_size: u8,
    pub pcm_loop_filter_disabled: bool,
    /// `st_ref_pic_set()` for each index, at most 64.
    pub short_term_sets: Vec<ShortTermSet>,
    pub long_term_ref_pics_present: bool,
    /// `lt_ref_pic_poc_lsb_sps` and `used_by_curr_pic_lt_sps_flag`, at most 32.
    pub long_term_pictures: Vec<(u32, bool)>,
    pub sps_temporal_mvp_enabled: bool,
    pub strong_intra_smoothing_enabled: bool,
    /// The VUI `video_signal_type` fields, when present.
    pub video_signal: Option<VideoSignal>,
    pub range_extension: SpsRangeExtension,
}

/// `sps_range_extension()` (H.265 §7.3.2.2.2). Without one, every flag is off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpsRangeExtension {
    pub transform_skip_rotation_enabled: bool,
    pub transform_skip_context_enabled: bool,
    pub implicit_rdpcm_enabled: bool,
    pub explicit_rdpcm_enabled: bool,
    pub extended_precision_processing: bool,
    pub intra_smoothing_disabled: bool,
    pub high_precision_offsets_enabled: bool,
    pub persistent_rice_adaptation_enabled: bool,
    pub cabac_bypass_alignment_enabled: bool,
}

impl SpsRangeExtension {
    fn parse(r: &mut BitReader<'_>) -> PResult<Self> {
        Ok(SpsRangeExtension {
            transform_skip_rotation_enabled: r.flag()?,
            transform_skip_context_enabled: r.flag()?,
            implicit_rdpcm_enabled: r.flag()?,
            explicit_rdpcm_enabled: r.flag()?,
            extended_precision_processing: r.flag()?,
            intra_smoothing_disabled: r.flag()?,
            high_precision_offsets_enabled: r.flag()?,
            persistent_rice_adaptation_enabled: r.flag()?,
            cabac_bypass_alignment_enabled: r.flag()?,
        })
    }
}

impl Sps {
    /// `CtbLog2SizeY` (H.265 §7.4.3.2.1).
    pub fn ctb_log2_size_y(&self) -> u32 {
        u32::from(self.log2_min_luma_coding_block_size_minus3)
            + 3
            + u32::from(self.log2_diff_max_min_luma_coding_block_size)
    }

    /// `PicWidthInCtbsY` / `PicHeightInCtbsY` / their product.
    pub fn pic_size_in_ctbs(&self) -> (u32, u32, u32) {
        let ctb = 1u32 << self.ctb_log2_size_y();
        let w = self.pic_width_in_luma_samples.div_ceil(ctb);
        let h = self.pic_height_in_luma_samples.div_ceil(ctb);
        (w, h, w * h)
    }

    /// Output (cropped) luma dimensions.
    pub fn cropped_size(&self) -> (u32, u32) {
        (
            self.pic_width_in_luma_samples
                .saturating_sub(self.crop_left + self.crop_right),
            self.pic_height_in_luma_samples
                .saturating_sub(self.crop_top + self.crop_bottom),
        )
    }

    /// Refuses a picture outside Main / Main 10: 4:2:0 or monochrome, at most
    /// 10 bits.
    pub fn require_main10(&self) -> PResult<()> {
        if self.chroma_format_idc > 1 {
            return Err(OutOfScope(
                "HEVC 4:2:2/4:4:4 chroma is outside the still-picture scope (Main/Main10)",
            ));
        }
        if self.bit_depth_luma.max(self.bit_depth_chroma) > 10 {
            return Err(OutOfScope(
                "HEVC bit depth above 10 is outside the Main/Main10 scope",
            ));
        }
        Ok(())
    }

    /// Whether the picture is 4:2:2 with 10 bits in every plane.
    pub fn is_422_10(&self) -> bool {
        self.chroma_format_idc == 2 && (self.bit_depth_luma, self.bit_depth_chroma) == (10, 10)
    }
}

/// Refuses the range extensions that the profile of the picture does not have:
/// all of them in Main and Main 10, and in Main 4:2:2 10 those for 16-bit and for
/// 4:4:4 pictures.
pub fn require_range_extensions_in_profile(sps: &Sps, pps: &Pps) -> PResult<()> {
    if !sps.is_422_10() {
        if sps.range_extension != SpsRangeExtension::default()
            || pps.range_extension != PpsRangeExtension::default()
        {
            return Err(OutOfScope(
                "HEVC range extensions are outside the Main/Main10 scope",
            ));
        }
        return Ok(());
    }
    if sps.range_extension.extended_precision_processing
        || sps.range_extension.cabac_bypass_alignment_enabled
    {
        return Err(OutOfScope(
            "HEVC extended precision and CABAC bypass alignment are outside the \
             Main 4:2:2 10 scope",
        ));
    }
    if pps.range_extension.cross_component_prediction_enabled {
        return Err(ParseError(
            "PPS cross-component prediction in a picture that is not 4:4:4",
        ));
    }
    Ok(())
}

/// Skip `profile_tier_level(1, max_sub_layers_minus1)` (H.265 §7.3.3).
fn skip_profile_tier_level(r: &mut BitReader<'_>, max_sub_layers_minus1: u32) -> PResult<()> {
    // general: profile_space(2) tier(1) profile_idc(5) compat(32)
    // constraint+reserved(48) level_idc(8) = 96 bits.
    r.skip(96)?;
    let mut profile_present = [false; 7];
    let mut level_present = [false; 7];
    for i in 0..max_sub_layers_minus1 as usize {
        profile_present[i] = r.flag()?;
        level_present[i] = r.flag()?;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.skip(2)?; // reserved_zero_2bits
        }
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if profile_present[i] {
            r.skip(88)?; // sub-layer profile block (96 - level byte)
        }
        if level_present[i] {
            r.skip(8)?;
        }
    }
    Ok(())
}

/// A picture that a short-term reference picture set names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortTermReference {
    /// Its order count, less that of the current picture.
    pub delta: i32,
    /// Whether the current picture can refer to it, and not only later ones.
    pub is_used: bool,
}

/// `st_ref_pic_set()` (H.265 §7.4.8), with the prediction from another one resolved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortTermSet {
    /// Before the current picture in output order, the closest first.
    pub before: Vec<ShortTermReference>,
    /// After it, the closest first.
    pub after: Vec<ShortTermReference>,
}

/// The most pictures that a buffer holds beside the current one, and so a set.
const MOST_REFERENCES: usize = 16;

/// Parse `st_ref_pic_set(earlier.len())` (H.265 §7.3.7). `earlier` holds the sets of the SPS
/// before this one, or all of them for the one in a slice header (`is_in_slice`).
fn parse_st_ref_pic_set(
    r: &mut BitReader<'_>,
    earlier: &[ShortTermSet],
    is_in_slice: bool,
) -> PResult<ShortTermSet> {
    let mut set = ShortTermSet::default();
    if !earlier.is_empty() && r.flag()? {
        let back = if is_in_slice {
            r.ue()?.saturating_add(1)
        } else {
            1
        };
        let source = earlier.len().checked_sub(back as usize);
        let source = source.ok_or(ParseError("st_ref_pic_set delta_idx out of range"))?;
        let source = &earlier[source];
        let is_negative = r.flag()?;
        let magnitude = 1 + r.ue_max(0x7fff, "st_ref_pic_set delta out of range")? as i32;
        let shift = if is_negative { -magnitude } else { magnitude };

        // Each picture of the source moves by `shift`, and so does the one that it was for.
        let own = ShortTermReference {
            delta: 0,
            is_used: false,
        };
        let sources = source.before.iter().chain(&source.after).chain([&own]);
        let mut moved = Vec::with_capacity(MOST_REFERENCES + 1);
        for reference in sources {
            let is_used = r.flag()?; // used_by_curr_pic_flag
            let is_kept = is_used || r.flag()?; // use_delta_flag
            let delta = reference.delta + shift;
            if is_kept && delta != 0 {
                moved.push(ShortTermReference { delta, is_used });
            }
        }
        // The specification lists each half by its distance (7-61 and 7-62).
        moved.sort_by_key(|reference| reference.delta.abs());
        (set.before, set.after) = moved.into_iter().partition(|r| r.delta < 0);
    } else {
        let before = r.ue_max(16, "st_ref_pic_set num_negative_pics too large")?;
        let after = r.ue_max(16, "st_ref_pic_set num_positive_pics too large")?;
        for (half, count, sign) in [(&mut set.before, before, -1), (&mut set.after, after, 1)] {
            let mut delta = 0;
            for _ in 0..count {
                let step = r.ue_max(0x7fff, "st_ref_pic_set delta out of range")? as i32;
                delta += sign * (step + 1);
                let is_used = r.flag()?;
                half.push(ShortTermReference { delta, is_used });
            }
        }
    }
    if set.before.len() + set.after.len() > MOST_REFERENCES {
        return Err(ParseError("st_ref_pic_set names too many pictures"));
    }
    Ok(set)
}

/// The RBSP of an SPS NAL unit (full NAL including the two-byte header).
fn sps_rbsp(nal: &[u8]) -> PResult<Rbsp> {
    let payload = nal.get(2..).ok_or(ParseError("SPS NAL too short"))?;
    Ok(rbsp_from_nal_payload(payload))
}

/// Parse an SPS NAL unit only as far as its picture format: dimensions,
/// conformance window, chroma format and bit depths. Every later field keeps
/// its default.
///
/// For a backend whose platform decoder reads the SPS itself: unlike
/// [`parse_sps`], this does not mind what follows.
pub fn parse_sps_picture_format(nal: &[u8]) -> PResult<Sps> {
    let rbsp = sps_rbsp(nal)?;
    let mut sps = Sps::default();
    read_sps_picture_format(&mut BitReader::new(&rbsp.data), &mut sps)?;
    Ok(sps)
}

const PPS_ID_RANGE: &str = "PPS id out of range";

/// Read an SPS up to and including its id, returning that and `sps_max_sub_layers_minus1`.
fn read_sps_id(r: &mut BitReader<'_>) -> PResult<(u32, u32)> {
    let _vps_id = r.bits(4)?;
    let max_sub_layers_minus1 = r.bits(3)?;
    if max_sub_layers_minus1 > 6 {
        return Err(ParseError("SPS sps_max_sub_layers_minus1 out of range"));
    }
    let _temporal_id_nesting = r.bit()?;
    skip_profile_tier_level(r, max_sub_layers_minus1)?;
    Ok((r.ue_max(15, "SPS id out of range")?, max_sub_layers_minus1))
}

/// Read an SPS up to and including `bit_depth_chroma_minus8`, returning
/// `sps_max_sub_layers_minus1`.
fn read_sps_picture_format(r: &mut BitReader<'_>, sps: &mut Sps) -> PResult<u32> {
    let max_sub_layers_minus1;
    (sps.sps_id, max_sub_layers_minus1) = read_sps_id(r)?;
    sps.chroma_format_idc = r.ue_max(3, "SPS chroma_format_idc out of range")?;
    if sps.chroma_format_idc == 3 {
        let separate = r.flag()?;
        if separate {
            return Err(OutOfScope(
                "HEVC separate_colour_plane_flag is outside the still-picture scope",
            ));
        }
    }
    sps.pic_width_in_luma_samples =
        r.ue_in_scope(16888, "SPS picture width past HEVC level 6.2")?;
    sps.pic_height_in_luma_samples =
        r.ue_in_scope(16888, "SPS picture height past HEVC level 6.2")?;
    if sps.pic_width_in_luma_samples == 0 || sps.pic_height_in_luma_samples == 0 {
        return Err(ParseError("SPS picture dimensions must be non-zero"));
    }
    if r.flag()? {
        // conformance_window_flag: offsets are in chroma units; scale to
        // luma samples with SubWidthC/SubHeightC (2 for 4:2:0, 1 otherwise).
        let (sub_w, sub_h) = match sps.chroma_format_idc {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        // Bounded like the picture itself, so the scaling cannot overflow.
        let mut offset = || r.ue_max(16888, "SPS conformance window out of range");
        sps.crop_left = offset()? * sub_w;
        sps.crop_right = offset()? * sub_w;
        sps.crop_top = offset()? * sub_h;
        sps.crop_bottom = offset()? * sub_h;
    }
    sps.bit_depth_luma = 8 + r.ue_max(8, "SPS bit_depth_luma out of range")? as u8;
    sps.bit_depth_chroma = 8 + r.ue_max(8, "SPS bit_depth_chroma out of range")? as u8;
    Ok(max_sub_layers_minus1)
}

/// Parse an SPS NAL unit (full NAL including the two-byte header).
pub fn parse_sps(nal: &[u8]) -> PResult<Sps> {
    let rbsp = sps_rbsp(nal)?;
    let r = &mut BitReader::new(&rbsp.data);
    let mut sps = Sps::default();
    let max_sub_layers_minus1 = read_sps_picture_format(r, &mut sps)?;

    sps.log2_max_pic_order_cnt_lsb = 4 + r.ue_max(12, "SPS log2_max_poc_lsb out of range")?;

    let ordering_info_present = r.flag()?;
    let first = if ordering_info_present {
        0
    } else {
        max_sub_layers_minus1
    };
    for i in first..=max_sub_layers_minus1 {
        let max_dec_pic_buffering_minus1 = r.ue_max(15, "SPS dec_pic_buffering out of range")?;
        let max_num_reorder = r.ue()?;
        let max_latency_increase_plus1 = r.ue()?;
        if i == max_sub_layers_minus1 {
            sps.sps_max_dec_pic_buffering_minus1 = max_dec_pic_buffering_minus1 as u8;
            // It shall not be more than the buffer holds.
            sps.max_num_reorder = max_num_reorder.min(max_dec_pic_buffering_minus1) as u8;
            sps.max_latency_increase_plus1 = max_latency_increase_plus1;
        }
    }

    sps.log2_min_luma_coding_block_size_minus3 = r.ue_max(3, "SPS log2_min_cb out of range")? as u8;
    sps.log2_diff_max_min_luma_coding_block_size =
        r.ue_max(3, "SPS log2_diff_cb out of range")? as u8;
    sps.log2_min_transform_block_size_minus2 = r.ue_max(3, "SPS log2_min_tb out of range")? as u8;
    sps.log2_diff_max_min_transform_block_size =
        r.ue_max(3, "SPS log2_diff_tb out of range")? as u8;
    sps.max_transform_hierarchy_depth_inter = r.ue_max(4, "SPS tx depth out of range")? as u8;
    sps.max_transform_hierarchy_depth_intra = r.ue_max(4, "SPS tx depth out of range")? as u8;

    if r.flag()? {
        // scaling_list_enabled_flag, then sps_scaling_list_data_present_flag
        sps.scaling_lists = Some(if r.flag()? {
            parse_scaling_list_data(r)?
        } else {
            ScalingLists::default()
        });
    }
    sps.amp_enabled = r.flag()?;
    sps.sample_adaptive_offset_enabled = r.flag()?;
    sps.pcm_enabled = r.flag()?;
    if sps.pcm_enabled {
        sps.pcm_sample_bit_depth_luma_minus1 = r.bits(4)? as u8;
        sps.pcm_sample_bit_depth_chroma_minus1 = r.bits(4)? as u8;
        sps.log2_min_pcm_luma_coding_block_size_minus3 =
            r.ue_max(2, "SPS pcm cb size out of range")? as u8;
        sps.log2_diff_max_min_pcm_luma_coding_block_size =
            r.ue_max(2, "SPS pcm cb diff out of range")? as u8;
        sps.pcm_loop_filter_disabled = r.flag()?;
    }

    let num_sets = r.ue_max(64, "SPS num_short_term_ref_pic_sets out of range")?;
    for _ in 0..num_sets {
        let set = parse_st_ref_pic_set(r, &sps.short_term_sets, false)?;
        sps.short_term_sets.push(set);
    }

    sps.long_term_ref_pics_present = r.flag()?;
    if sps.long_term_ref_pics_present {
        for _ in 0..r.ue_max(32, "SPS num_long_term out of range")? {
            let lsb = r.bits(sps.log2_max_pic_order_cnt_lsb)?;
            sps.long_term_pictures.push((lsb, r.flag()?));
        }
    }
    sps.sps_temporal_mvp_enabled = r.flag()?;
    sps.strong_intra_smoothing_enabled = r.flag()?;

    if r.flag()? {
        // vui_parameters_present_flag
        sps.video_signal = parse_vui_video_signal(r)?;
        skip_vui_after_video_signal(r, max_sub_layers_minus1)?;
    }
    if r.flag()? {
        // sps_extension_present_flag
        let range = r.flag()?;
        // The multilayer and 3D extensions say nothing about the base layer.
        let _multilayer_and_3d = r.bits(2)?;
        let scc = r.flag()?;
        let _sps_extension_4bits = r.bits(4)?;
        if range {
            sps.range_extension = SpsRangeExtension::parse(r)?;
        }
        if scc {
            return Err(OutOfScope(
                "HEVC SCC SPS extension is outside the still-picture scope",
            ));
        }
    }

    Ok(sps)
}

/// Skip what follows `video_signal_type` in `vui_parameters()` (H.265 §E.2.1).
fn skip_vui_after_video_signal(r: &mut BitReader<'_>, max_sub_layers_minus1: u32) -> PResult<()> {
    if r.flag()? {
        // chroma_loc_info_present_flag
        skip_ue(r, 2)?;
    }
    r.skip(3)?; // neutral_chroma_indication, field_seq, frame_field_info_present
    if r.flag()? {
        // default_display_window_flag
        skip_ue(r, 4)?;
    }
    if r.flag()? {
        // vui_timing_info_present_flag
        r.skip(64)?; // vui_num_units_in_tick + vui_time_scale
        if r.flag()? {
            skip_ue(r, 1)?; // vui_num_ticks_poc_diff_one_minus1
        }
        if r.flag()? {
            skip_hrd_parameters(r, max_sub_layers_minus1)?;
        }
    }
    if r.flag()? {
        // bitstream_restriction_flag
        r.skip(3)?;
        skip_ue(r, 5)?;
    }
    Ok(())
}

/// Skip `hrd_parameters(1, max_sub_layers_minus1)` (H.265 §E.2.2).
fn skip_hrd_parameters(r: &mut BitReader<'_>, max_sub_layers_minus1: u32) -> PResult<()> {
    let nal = r.flag()?;
    let vcl = r.flag()?;
    let mut sub_pic = false;
    if nal || vcl {
        sub_pic = r.flag()?;
        if sub_pic {
            r.skip(19)?;
        }
        r.skip(8)?; // bit_rate_scale + cpb_size_scale
        if sub_pic {
            r.skip(4)?; // cpb_size_du_scale
        }
        r.skip(15)?; // the lengths of three delays
    }
    for _ in 0..=max_sub_layers_minus1 {
        let fixed_rate_general = r.flag()?;
        let fixed_rate_within_cvs = fixed_rate_general || r.flag()?;
        let mut low_delay = false;
        if fixed_rate_within_cvs {
            skip_ue(r, 1)?; // elemental_duration_in_tc_minus1
        } else {
            low_delay = r.flag()?;
        }
        let cpb_count = if low_delay {
            1
        } else {
            1 + r.ue_max(31, "SPS cpb_cnt_minus1 out of range")?
        };
        for _ in 0..(u32::from(nal) + u32::from(vcl)) * cpb_count {
            // The bit rate and buffer size, and those for sub-pictures.
            skip_ue(r, if sub_pic { 4 } else { 2 })?;
            r.skip(1)?; // cbr_flag
        }
    }
    Ok(())
}

/// Skip `count` Exp-Golomb codes.
fn skip_ue(r: &mut BitReader<'_>, count: u32) -> PResult<()> {
    for _ in 0..count {
        r.ue()?;
    }
    Ok(())
}

/// Parse `vui_parameters()` (H.265 §E.2.1) up to `matrix_coeffs`.
fn parse_vui_video_signal(r: &mut BitReader<'_>) -> PResult<Option<VideoSignal>> {
    if r.flag()? {
        // aspect_ratio_info_present_flag
        let idc = r.bits(8)?;
        if idc == 255 {
            r.skip(32)?; // sar_width + sar_height
        }
    }
    if r.flag()? {
        // overscan_info_present_flag
        let _overscan_appropriate = r.bit()?;
    }
    if r.flag()? {
        // video_signal_type_present_flag
        let _video_format = r.bits(3)?;
        let full_range = r.flag()?;
        let mut matrix_coefficients = None;
        if r.flag()? {
            // colour_description_present_flag
            r.skip(16)?; // colour_primaries + transfer_characteristics
            matrix_coefficients = Some(r.bits(8)? as u8);
        }
        return Ok(Some(VideoSignal {
            full_range,
            matrix_coefficients,
        }));
    }
    Ok(None)
}

// ── PPS ─────────────────────────────────────────────────────────────────────

/// The PPS fields the VAAPI buffers and the slice-header parser need
/// (H.265 §7.3.2.3.1).
#[derive(Debug, Clone, Default)]
pub struct Pps {
    pub pps_id: u32,
    pub sps_id: u32,
    pub dependent_slice_segments_enabled: bool,
    pub output_flag_present: bool,
    pub num_extra_slice_header_bits: u8,
    pub sign_data_hiding_enabled: bool,
    pub cabac_init_present: bool,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub init_qp_minus26: i8,
    pub constrained_intra_pred: bool,
    pub transform_skip_enabled: bool,
    pub cu_qp_delta_enabled: bool,
    pub diff_cu_qp_delta_depth: u8,
    pub pps_cb_qp_offset: i8,
    pub pps_cr_qp_offset: i8,
    pub pps_slice_chroma_qp_offsets_present: bool,
    pub weighted_pred: bool,
    pub weighted_bipred: bool,
    pub transquant_bypass_enabled: bool,
    pub tiles_enabled: bool,
    pub entropy_coding_sync_enabled: bool,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub uniform_spacing: bool,
    /// Explicit tile column widths / row heights in CTBs (non-uniform only,
    /// without the derived last entry).
    pub column_widths_minus1: Vec<u32>,
    pub row_heights_minus1: Vec<u32>,
    pub loop_filter_across_tiles_enabled: bool,
    pub pps_loop_filter_across_slices_enabled: bool,
    pub deblocking_filter_control_present: bool,
    pub deblocking_filter_override_enabled: bool,
    pub pps_deblocking_filter_disabled: bool,
    pub pps_beta_offset_div2: i8,
    pub pps_tc_offset_div2: i8,
    /// The lists the PPS codes, if any. See [`active_scaling_lists`].
    pub scaling_lists: Option<ScalingLists>,
    pub lists_modification_present: bool,
    pub log2_parallel_merge_level_minus2: u8,
    pub slice_segment_header_extension_present: bool,
    pub range_extension: PpsRangeExtension,
}

/// `pps_range_extension()` (H.265 §7.3.2.3.2). Without one, every field is 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PpsRangeExtension {
    pub log2_max_transform_skip_block_size_minus2: u8,
    pub cross_component_prediction_enabled: bool,
    pub chroma_qp_offset_list_enabled: bool,
    pub diff_cu_chroma_qp_offset_depth: u8,
    pub chroma_qp_offset_list_len_minus1: u8,
    pub cb_qp_offset_list: [i8; 6],
    pub cr_qp_offset_list: [i8; 6],
    pub log2_sao_offset_scale_luma: u8,
    pub log2_sao_offset_scale_chroma: u8,
}

impl PpsRangeExtension {
    fn parse(r: &mut BitReader<'_>, transform_skip_enabled: bool) -> PResult<Self> {
        let mut ext = PpsRangeExtension::default();
        if transform_skip_enabled {
            ext.log2_max_transform_skip_block_size_minus2 =
                r.ue_max(3, "PPS transform skip block size out of range")? as u8;
        }
        ext.cross_component_prediction_enabled = r.flag()?;
        ext.chroma_qp_offset_list_enabled = r.flag()?;
        if ext.chroma_qp_offset_list_enabled {
            ext.diff_cu_chroma_qp_offset_depth =
                r.ue_max(3, "PPS diff_cu_chroma_qp_offset_depth out of range")? as u8;
            let last = r.ue_max(5, "PPS chroma QP offset list too long")?;
            ext.chroma_qp_offset_list_len_minus1 = last as u8;
            let mut offset = || match r.se()? {
                offset @ -12..=12 => Ok(offset as i8),
                _ => Err(ParseError("PPS chroma QP offset out of range")),
            };
            for i in 0..=last as usize {
                ext.cb_qp_offset_list[i] = offset()?;
                ext.cr_qp_offset_list[i] = offset()?;
            }
        }
        let mut sao_scale = || r.ue_max(6, "PPS log2_sao_offset_scale out of range");
        ext.log2_sao_offset_scale_luma = sao_scale()? as u8;
        ext.log2_sao_offset_scale_chroma = sao_scale()? as u8;
        Ok(ext)
    }
}

/// Parse a PPS NAL unit (full NAL including the two-byte header).
// Fields are assigned in the spec's exact syntax order — clearer for a
// parser than one giant struct literal.
#[allow(clippy::field_reassign_with_default)]
pub fn parse_pps(nal: &[u8]) -> PResult<Pps> {
    if nal.len() < 2 {
        return Err(ParseError("PPS NAL too short"));
    }
    let rbsp = rbsp_from_nal_payload(&nal[2..]);
    let r = &mut BitReader::new(&rbsp.data);
    let mut pps = Pps::default();

    pps.pps_id = r.ue_max(63, PPS_ID_RANGE)?;
    pps.sps_id = r.ue_max(15, "PPS sps id out of range")?;
    pps.dependent_slice_segments_enabled = r.flag()?;
    pps.output_flag_present = r.flag()?;
    pps.num_extra_slice_header_bits = r.bits(3)? as u8;
    pps.sign_data_hiding_enabled = r.flag()?;
    pps.cabac_init_present = r.flag()?;
    pps.num_ref_idx_l0_default_active_minus1 =
        r.ue_max(14, "PPS num_ref_idx_l0 out of range")? as u8;
    pps.num_ref_idx_l1_default_active_minus1 =
        r.ue_max(14, "PPS num_ref_idx_l1 out of range")? as u8;
    pps.init_qp_minus26 = clip_i8(r.se()?, "PPS init_qp_minus26")?;
    pps.constrained_intra_pred = r.flag()?;
    pps.transform_skip_enabled = r.flag()?;
    pps.cu_qp_delta_enabled = r.flag()?;
    if pps.cu_qp_delta_enabled {
        pps.diff_cu_qp_delta_depth = r.ue_max(3, "PPS diff_cu_qp_delta_depth")? as u8;
    }
    pps.pps_cb_qp_offset = clip_i8(r.se()?, "PPS cb_qp_offset")?;
    pps.pps_cr_qp_offset = clip_i8(r.se()?, "PPS cr_qp_offset")?;
    pps.pps_slice_chroma_qp_offsets_present = r.flag()?;
    pps.weighted_pred = r.flag()?;
    pps.weighted_bipred = r.flag()?;
    pps.transquant_bypass_enabled = r.flag()?;
    pps.tiles_enabled = r.flag()?;
    pps.entropy_coding_sync_enabled = r.flag()?;
    if pps.tiles_enabled {
        pps.num_tile_columns_minus1 =
            r.ue_in_scope(18, "PPS too many tile columns for VAAPI")? as u8;
        pps.num_tile_rows_minus1 = r.ue_in_scope(20, "PPS too many tile rows for VAAPI")? as u8;
        pps.uniform_spacing = r.flag()?;
        if !pps.uniform_spacing {
            for _ in 0..pps.num_tile_columns_minus1 {
                pps.column_widths_minus1.push(r.ue()?);
            }
            for _ in 0..pps.num_tile_rows_minus1 {
                pps.row_heights_minus1.push(r.ue()?);
            }
        }
        pps.loop_filter_across_tiles_enabled = r.flag()?;
    } else {
        pps.uniform_spacing = true;
        pps.loop_filter_across_tiles_enabled = true;
    }
    pps.pps_loop_filter_across_slices_enabled = r.flag()?;
    pps.deblocking_filter_control_present = r.flag()?;
    if pps.deblocking_filter_control_present {
        pps.deblocking_filter_override_enabled = r.flag()?;
        pps.pps_deblocking_filter_disabled = r.flag()?;
        if !pps.pps_deblocking_filter_disabled {
            pps.pps_beta_offset_div2 = clip_i8(r.se()?, "PPS beta_offset")?;
            pps.pps_tc_offset_div2 = clip_i8(r.se()?, "PPS tc_offset")?;
        }
    }
    if r.flag()? {
        // pps_scaling_list_data_present_flag
        pps.scaling_lists = Some(parse_scaling_list_data(r)?);
    }
    pps.lists_modification_present = r.flag()?;
    pps.log2_parallel_merge_level_minus2 = r.ue_max(4, "PPS parallel merge level")? as u8;
    pps.slice_segment_header_extension_present = r.flag()?;
    if r.flag()? {
        // pps_extension_present_flag. Extensions change the slice header syntax
        // this parser relies on, and it knows that of the range extension only.
        let range = r.flag()?;
        if r.bits(7)? != 0 {
            return Err(OutOfScope(
                "HEVC PPS extensions other than range are outside the still-picture scope",
            ));
        }
        if range {
            pps.range_extension = PpsRangeExtension::parse(r, pps.transform_skip_enabled)?;
        }
    }
    Ok(pps)
}

fn clip_i8(v: i32, what: &'static str) -> PResult<i8> {
    i8::try_from(v).map_err(|_| ParseError(what))
}

// ── Slice segment header ────────────────────────────────────────────────────

// `slice_type` (H.265 Table 7-7), whose numbers the drivers use too.
pub const SLICE_B: u32 = 0;
pub const SLICE_P: u32 = 1;
pub const SLICE_I: u32 = 2;

/// A picture that a slice header names as a long-term reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongTermReference {
    /// `PocLsbLt`.
    pub order_count_lsb: u32,
    /// `DeltaPocMsbCycleLt`, where the low bits alone do not tell the pictures apart.
    pub msb_cycle: Option<u32>,
    /// Whether the current picture can refer to it, and not only later ones.
    pub is_used: bool,
}

/// The weights of one reference picture in `pred_weight_table()`. Those that the stream
/// leaves out are 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Weights {
    pub delta_luma: i8,
    pub luma_offset: i16,
    /// Cb and Cr.
    pub delta_chroma: [i8; 2],
    /// `ChromaOffsetL0` or `ChromaOffsetL1`, not the difference that the stream codes.
    pub chroma_offset: [i16; 2],
}

/// `pred_weight_table()` (H.265 §7.3.6.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WeightTable {
    pub luma_log2_denominator: u8,
    pub delta_chroma_log2_denominator: i8,
    /// For each list and reference.
    pub lists: [Vec<Weights>; 2],
}

/// The parsed slice-segment-header values the decoded picture buffer and VAAPI's long-format
/// slice parameter buffer need (H.265 §7.3.6.1). A dependent segment has those of the slice
/// that it continues.
#[derive(Debug, Clone, Default)]
pub struct SliceHeader {
    pub first_slice_in_pic: bool,
    pub no_output_of_prior_pics: bool,
    pub dependent_slice_segment: bool,
    pub slice_segment_address: u32,
    /// One of [`SLICE_B`], [`SLICE_P`], and [`SLICE_I`].
    pub slice_type: u32,
    /// `pic_output_flag`.
    pub is_output: bool,
    /// `slice_pic_order_cnt_lsb`, or 0.
    pub order_count_lsb: u32,
    pub short_term: ShortTermSet,
    pub long_term: Vec<LongTermReference>,
    /// How many pictures each list has: 0 for a list that the slice does not use.
    pub ref_counts: [u8; 2],
    /// `list_entry_l0` and `list_entry_l1`, where the stream codes them.
    pub list_entries: [Option<Vec<u8>>; 2],
    pub mvd_l1_zero: bool,
    pub cabac_init: bool,
    pub collocated_from_l0: bool,
    pub collocated_ref_idx: u8,
    pub weights: Option<WeightTable>,
    pub five_minus_max_num_merge_cand: u8,
    pub slice_sao_luma: bool,
    pub slice_sao_chroma: bool,
    pub slice_temporal_mvp_enabled: bool,
    pub slice_qp_delta: i8,
    pub slice_cb_qp_offset: i8,
    pub slice_cr_qp_offset: i8,
    pub cu_chroma_qp_offset_enabled: bool,
    pub slice_deblocking_filter_disabled: bool,
    pub slice_beta_offset_div2: i8,
    pub slice_tc_offset_div2: i8,
    pub slice_loop_filter_across_slices_enabled: bool,
    pub num_entry_point_offsets: u32,
    /// Bits of an explicit `st_ref_pic_set` carried by this slice header -
    /// VAAPI's `st_rps_bits`.
    pub st_rps_bits: u32,
    /// VAAPI `slice_data_byte_offset`: bytes from the start of the NAL unit
    /// (header included) to `slice_data()`, counted on the de-escaped RBSP.
    pub slice_data_byte_offset: u32,
    /// Emulation-prevention bytes within the slice header span.
    pub num_emu_prevn_bytes: u32,
}

impl SliceHeader {
    /// Whether this is a later slice segment of the picture that `previous` is part of.
    fn is_of_same_picture(&self, previous: &SliceHeader) -> bool {
        !self.first_slice_in_pic
            && self.order_count_lsb == previous.order_count_lsb
            && self.is_output == previous.is_output
            && self.short_term == previous.short_term
            && self.long_term == previous.long_term
    }
}

/// The id of the PPS that a slice uses.
fn slice_pps_id(nal: &[u8]) -> PResult<u32> {
    // One or two flags and a code of at most 11 bits, with room for escapes.
    let payload = nal.get(2..nal.len().min(8));
    let rbsp = rbsp_from_nal_payload(payload.ok_or(ParseError("slice NAL too short"))?);
    let r = &mut BitReader::new(&rbsp.data);
    r.skip(if is_irap(nal_type(nal)?) { 2 } else { 1 })?;
    r.ue_max(63, "slice pps id out of range")
}

/// Parse a slice segment header. `previous` is that of the segment before in the picture.
pub fn parse_slice_header(
    nal: &[u8],
    sps: &Sps,
    pps: &Pps,
    previous: Option<&SliceHeader>,
) -> PResult<SliceHeader> {
    let nut = nal_type(nal)?;
    if nal.len() < 3 {
        return Err(ParseError("slice NAL too short"));
    }
    let rbsp: Rbsp = rbsp_from_nal_payload(&nal[2..]);
    let r = &mut BitReader::new(&rbsp.data);

    let first_slice_in_pic = r.flag()?;
    let no_output_of_prior_pics = is_irap(nut) && r.flag()?;
    if r.ue_max(63, "slice pps id out of range")? != pps.pps_id {
        return Err(ParseError("slice references an unknown PPS"));
    }
    let mut dependent_slice_segment = false;
    let mut slice_segment_address = 0;
    if !first_slice_in_pic {
        dependent_slice_segment = pps.dependent_slice_segments_enabled && r.flag()?;
        let (_, _, pic_size_in_ctbs) = sps.pic_size_in_ctbs();
        slice_segment_address = r.bits(ceil_log2(pic_size_in_ctbs))?;
        if slice_segment_address >= pic_size_in_ctbs {
            return Err(ParseError("HEVC slice starts outside the picture"));
        }
    }

    let mut sh = if dependent_slice_segment {
        let previous = previous.cloned();
        previous.ok_or(ParseError("dependent slice segment without its slice"))?
    } else {
        r.skip(usize::from(pps.num_extra_slice_header_bits))?;
        parse_independent_header(r, nut, sps, pps)?
    };
    sh.first_slice_in_pic = first_slice_in_pic;
    sh.no_output_of_prior_pics = no_output_of_prior_pics;
    sh.dependent_slice_segment = dependent_slice_segment;
    sh.slice_segment_address = slice_segment_address;

    sh.num_entry_point_offsets = 0;
    if pps.tiles_enabled || pps.entropy_coding_sync_enabled {
        sh.num_entry_point_offsets = r.ue_max(440, "too many entry point offsets")?;
        if sh.num_entry_point_offsets > 0 {
            let offset_len = r.ue_max(31, "entry point offset length")? + 1;
            for _ in 0..sh.num_entry_point_offsets {
                r.skip(offset_len as usize)?;
            }
        }
    }
    if pps.slice_segment_header_extension_present {
        let len = r.ue_max(256, "slice header extension length")?;
        r.skip(len as usize * 8)?;
    }
    // byte_alignment(): alignment_bit_equal_to_one + zero bits.
    if r.bit()? != 1 {
        return Err(ParseError("slice header alignment bit is not 1"));
    }
    r.align_to_byte()?;

    let rbsp_bytes = r.bit_pos() / 8;
    sh.slice_data_byte_offset = 2 + rbsp_bytes as u32;
    sh.num_emu_prevn_bytes = rbsp.epb_count_within(rbsp_bytes) as u32;
    Ok(sh)
}

/// Parse what a slice segment header has unless it is a dependent one, from `slice_type` to
/// `slice_loop_filter_across_slices_enabled_flag`.
// Fields are assigned in the spec's exact syntax order (see parse_pps).
#[allow(clippy::field_reassign_with_default)]
fn parse_independent_header(
    r: &mut BitReader<'_>,
    nut: u8,
    sps: &Sps,
    pps: &Pps,
) -> PResult<SliceHeader> {
    let mut sh = SliceHeader::default();
    sh.slice_type = r.ue_max(2, "slice_type out of range")?;
    if is_irap(nut) && sh.slice_type != SLICE_I {
        return Err(ParseError(
            "HEVC random access point with a slice that refers to other pictures",
        ));
    }
    sh.is_output = !pps.output_flag_present || r.flag()?;
    // separate_colour_plane_flag was rejected at SPS parse, so no
    // colour_plane_id here.
    if !is_idr(nut) {
        parse_reference_picture_sets(r, sps, &mut sh)?;
        if sps.sps_temporal_mvp_enabled {
            sh.slice_temporal_mvp_enabled = r.flag()?;
        }
    }
    if sps.sample_adaptive_offset_enabled {
        sh.slice_sao_luma = r.flag()?;
        if sps.chroma_format_idc != 0 {
            sh.slice_sao_chroma = r.flag()?;
        }
    }
    // Inferred (§7.4.7.1), also in an I slice, where it has no meaning. Intel's drivers pass it
    // on to the hardware there too, as with FFmpeg's same value.
    sh.collocated_from_l0 = true;
    if sh.slice_type != SLICE_I {
        parse_inter_header(r, sps, pps, &mut sh)?;
    }
    sh.slice_qp_delta = clip_i8(r.se()?, "slice_qp_delta out of range")?;
    if pps.pps_slice_chroma_qp_offsets_present {
        sh.slice_cb_qp_offset = clip_i8(r.se()?, "slice_cb_qp_offset")?;
        sh.slice_cr_qp_offset = clip_i8(r.se()?, "slice_cr_qp_offset")?;
    }
    if pps.range_extension.chroma_qp_offset_list_enabled {
        sh.cu_chroma_qp_offset_enabled = r.flag()?;
    }
    // Those of the PPS hold unless the slice has its own.
    sh.slice_deblocking_filter_disabled = pps.pps_deblocking_filter_disabled;
    sh.slice_beta_offset_div2 = pps.pps_beta_offset_div2;
    sh.slice_tc_offset_div2 = pps.pps_tc_offset_div2;
    if pps.deblocking_filter_override_enabled && r.flag()? {
        sh.slice_deblocking_filter_disabled = r.flag()?;
        if !sh.slice_deblocking_filter_disabled {
            sh.slice_beta_offset_div2 = clip_i8(r.se()?, "slice_beta_offset")?;
            sh.slice_tc_offset_div2 = clip_i8(r.se()?, "slice_tc_offset")?;
        }
    }
    sh.slice_loop_filter_across_slices_enabled = pps.pps_loop_filter_across_slices_enabled;
    if pps.pps_loop_filter_across_slices_enabled
        && (sh.slice_sao_luma || sh.slice_sao_chroma || !sh.slice_deblocking_filter_disabled)
    {
        sh.slice_loop_filter_across_slices_enabled = r.flag()?;
    }
    Ok(sh)
}

/// Parse the order count and the reference picture sets of a slice header.
fn parse_reference_picture_sets(
    r: &mut BitReader<'_>,
    sps: &Sps,
    sh: &mut SliceHeader,
) -> PResult<()> {
    let lsb_bits = sps.log2_max_pic_order_cnt_lsb;
    sh.order_count_lsb = r.bits(lsb_bits)?;
    if r.flag()? {
        // short_term_ref_pic_set_sps_flag
        let index = r.bits(ceil_log2(sps.short_term_sets.len() as u32))?;
        let set = sps.short_term_sets.get(index as usize);
        let set = set.ok_or(ParseError("slice names a missing reference picture set"))?;
        sh.short_term = set.clone();
    } else {
        let start = r.bit_pos();
        sh.short_term = parse_st_ref_pic_set(r, &sps.short_term_sets, true)?;
        sh.st_rps_bits = (r.bit_pos() - start) as u32;
    }
    if !sps.long_term_ref_pics_present {
        return Ok(());
    }
    let known = sps.long_term_pictures.len() as u32;
    let num_long_term_sps = if known > 0 {
        r.ue_max(known, "num_long_term_sps")?
    } else {
        0
    };
    let num_long_term_pics = r.ue_max(32, "num_long_term_pics")?;
    let mut msb_cycle = 0u32;
    for i in 0..num_long_term_sps + num_long_term_pics {
        let (order_count_lsb, is_used) = if i < num_long_term_sps {
            let index = r.bits(ceil_log2(known))?;
            let picture = sps.long_term_pictures.get(index as usize);
            *picture.ok_or(ParseError("slice names a missing long-term picture"))?
        } else {
            (r.bits(lsb_bits)?, r.flag()?)
        };
        if i == num_long_term_sps {
            // Each half counts from 0 (7-52).
            msb_cycle = 0;
        }
        let has_msb = r.flag()?; // delta_poc_msb_present_flag
        if has_msb {
            msb_cycle = msb_cycle.wrapping_add(r.ue()?);
        }
        sh.long_term.push(LongTermReference {
            order_count_lsb,
            msb_cycle: has_msb.then_some(msb_cycle),
            is_used,
        });
    }
    Ok(())
}

/// Parse the part of a slice header that only P and B slices have.
fn parse_inter_header(
    r: &mut BitReader<'_>,
    sps: &Sps,
    pps: &Pps,
    sh: &mut SliceHeader,
) -> PResult<()> {
    let is_b = sh.slice_type == SLICE_B;
    let lists = if is_b { 2 } else { 1 };
    let defaults = [
        pps.num_ref_idx_l0_default_active_minus1,
        pps.num_ref_idx_l1_default_active_minus1,
    ];
    let has_counts = r.flag()?; // num_ref_idx_active_override_flag
    for (count, default) in sh.ref_counts[..lists].iter_mut().zip(defaults) {
        *count = 1 + if has_counts {
            r.ue_max(14, "HEVC reference count out of range")? as u8
        } else {
            default
        };
    }

    // `NumPicTotalCurr`.
    let short_term = sh.short_term.before.iter().chain(&sh.short_term.after);
    let candidates = short_term.filter(|reference| reference.is_used).count()
        + sh.long_term.iter().filter(|r| r.is_used).count();
    if candidates == 0 {
        return Err(ParseError(
            "HEVC slice that refers to other pictures and names none",
        ));
    }
    if pps.lists_modification_present && candidates > 1 {
        for list in 0..lists {
            if !r.flag()? {
                continue;
            }
            let entries = (0..sh.ref_counts[list]).map(|_| {
                let entry = r.bits(ceil_log2(candidates as u32))?;
                if entry as usize >= candidates {
                    return Err(ParseError("HEVC list entry out of range"));
                }
                Ok(entry as u8)
            });
            sh.list_entries[list] = Some(entries.collect::<PResult<_>>()?);
        }
    }

    sh.mvd_l1_zero = is_b && r.flag()?;
    sh.cabac_init = pps.cabac_init_present && r.flag()?;
    if sh.slice_temporal_mvp_enabled {
        sh.collocated_from_l0 = !is_b || r.flag()?;
        let count = sh.ref_counts[usize::from(!sh.collocated_from_l0)];
        if count > 1 {
            let last = u32::from(count) - 1;
            sh.collocated_ref_idx = r.ue_max(last, "HEVC collocated picture out of range")? as u8;
        }
    }
    if (is_b && pps.weighted_bipred) || (!is_b && pps.weighted_pred) {
        sh.weights = Some(parse_weights(r, sps, &sh.ref_counts[..lists])?);
    }
    sh.five_minus_max_num_merge_cand =
        r.ue_max(4, "HEVC merge candidate count out of range")? as u8;
    Ok(())
}

/// Parse `pred_weight_table()`.
fn parse_weights(r: &mut BitReader<'_>, sps: &Sps, ref_counts: &[u8]) -> PResult<WeightTable> {
    const WEIGHT_RANGE: &str = "HEVC weight or offset out of range";
    const DENOMINATOR_RANGE: &str = "HEVC weight denominator out of range";
    let has_chroma = sps.chroma_format_idc != 0;
    let luma_log2 = r.ue_max(7, DENOMINATOR_RANGE)? as i32;
    let delta_log2 = if has_chroma { r.se()? } else { 0 };
    let chroma_log2 = luma_log2.saturating_add(delta_log2);
    if !(0..=7).contains(&chroma_log2) {
        return Err(ParseError(DENOMINATOR_RANGE));
    }
    // `WpOffsetHalfRangeY` and `WpOffsetHalfRangeC`.
    let half_range = |bit_depth: u8| match sps.range_extension.high_precision_offsets_enabled {
        true => 1i32 << (bit_depth - 1),
        false => 1 << 7,
    };
    let (luma_half, chroma_half) = (
        half_range(sps.bit_depth_luma),
        half_range(sps.bit_depth_chroma),
    );
    let se = |r: &mut BitReader<'_>, low: i32, high: i32| match r.se()? {
        value if (low..=high).contains(&value) => Ok(value),
        _ => Err(ParseError(WEIGHT_RANGE)),
    };

    let mut table = WeightTable {
        luma_log2_denominator: luma_log2 as u8,
        delta_chroma_log2_denominator: delta_log2 as i8,
        lists: Default::default(),
    };
    for (list, &count) in table.lists.iter_mut().zip(ref_counts) {
        let flags = |r: &mut BitReader<'_>, present: bool| -> PResult<Vec<bool>> {
            (0..count).map(|_| Ok(present && r.flag()?)).collect()
        };
        let has_luma = flags(r, true)?;
        let has_chroma = flags(r, has_chroma)?;
        for (has_luma, has_chroma) in has_luma.into_iter().zip(has_chroma) {
            let mut weights = Weights::default();
            if has_luma {
                weights.delta_luma = se(r, -128, 127)? as i8;
                weights.luma_offset = se(r, -luma_half, luma_half - 1)? as i16;
            }
            if has_chroma {
                for plane in 0..2 {
                    let delta = se(r, -128, 127)?;
                    let coded = se(r, -4 * chroma_half, 4 * chroma_half - 1)?;
                    // Relative to what the weight does to a grey sample (7-56).
                    let weight = (1 << chroma_log2) + delta;
                    let offset = chroma_half + coded - ((chroma_half * weight) >> chroma_log2);
                    weights.delta_chroma[plane] = delta as i8;
                    weights.chroma_offset[plane] =
                        offset.clamp(-chroma_half, chroma_half - 1) as i16;
                }
            }
            list.push(weights);
        }
    }
    Ok(table)
}

/// `Ceil(Log2(x))` for `x >= 1`.
fn ceil_log2(x: u32) -> u32 {
    if x <= 1 {
        0
    } else {
        32 - (x - 1).leading_zeros()
    }
}

// ── VAAPI buffer construction ───────────────────────────────────────────────

/// The surface with a number of the decoded picture buffer.
#[cfg(hwdec_backend = "vaapi")]
use super::h264::surface_of;

/// Uniform tile partition of `total` CTBs into `count` parts, as the
/// `minus1` sizes VAAPI wants (H.265 §6.5.1 derivation).
#[cfg(hwdec_backend = "vaapi")]
fn uniform_partition_minus1(total: u32, count: u32) -> Vec<u16> {
    (0..count)
        .map(|i| (((i + 1) * total) / count - (i * total) / count - 1) as u16)
        .collect()
}

/// The sizes, less 1, of the tile columns or rows that cover `total` CTBs: `count` equal ones,
/// or `coded` ones and the rest.
#[cfg(hwdec_backend = "vaapi")]
fn tile_sizes<const MOST: usize>(
    total: u32,
    count: u32,
    is_uniform: bool,
    coded: &[u32],
) -> PResult<[u16; MOST]> {
    const TOO_MANY: super::bits::HeaderError = ParseError("tiles exceed the picture");
    if count > total {
        return Err(TOO_MANY);
    }
    let sizes = if is_uniform {
        uniform_partition_minus1(total, count)
    } else {
        let mut left = total;
        let mut sizes = Vec::with_capacity(coded.len() + 1);
        for &size in coded {
            left = left
                .checked_sub(size)
                .and_then(|left| left.checked_sub(1))
                .ok_or(TOO_MANY)?;
            sizes.push(size as u16);
        }
        sizes.push(left.checked_sub(1).ok_or(TOO_MANY)? as u16);
        sizes
    };
    let mut buffer = [0; MOST];
    let places = buffer.get_mut(..sizes.len()).ok_or(TOO_MANY)?;
    places.copy_from_slice(&sizes);
    Ok(buffer)
}

/// Fill `VAPictureParameterBufferHEVC`. `surfaces` are those that `plan` counts. A `still`
/// picture is a sequence of its own.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_pic_param(
    picture: &Picture<'_>,
    plan: &HevcPlan,
    surfaces: &[sys::VASurfaceID],
    is_still: bool,
) -> PResult<sys::VAPictureParameterBufferHEVC> {
    let Picture { sps, pps, .. } = picture;
    let nut = picture.nal_type;
    let (ctbs_w, ctbs_h, _) = sps.pic_size_in_ctbs();

    let mut pic_fields = 0u32;
    let mut set = |bit: u32, on: bool| {
        if on {
            pic_fields |= 1 << bit;
        }
    };
    set(0, sps.chroma_format_idc & 1 != 0); // chroma_format_idc: 2 bits at 0
    set(1, sps.chroma_format_idc & 2 != 0);
    set(2, false); // separate_colour_plane_flag (rejected earlier)
    set(3, sps.pcm_enabled);
    set(4, sps.scaling_lists.is_some());
    set(5, pps.transform_skip_enabled);
    set(6, sps.amp_enabled);
    set(7, sps.strong_intra_smoothing_enabled);
    set(8, pps.sign_data_hiding_enabled);
    set(9, pps.constrained_intra_pred);
    set(10, pps.cu_qp_delta_enabled);
    set(11, pps.weighted_pred);
    set(12, pps.weighted_bipred);
    set(13, pps.transquant_bypass_enabled);
    set(14, pps.tiles_enabled);
    set(15, pps.entropy_coding_sync_enabled);
    set(16, pps.pps_loop_filter_across_slices_enabled);
    set(17, pps.loop_filter_across_tiles_enabled);
    set(18, sps.pcm_loop_filter_disabled);
    set(19, is_still); // NoPicReorderingFlag
    set(20, is_still); // NoBiPredFlag: known of an intra picture only

    let mut slice_parsing = 0u32;
    let mut set = |bit: u32, on: bool| {
        if on {
            slice_parsing |= 1 << bit;
        }
    };
    set(0, pps.lists_modification_present);
    set(1, sps.long_term_ref_pics_present);
    set(2, sps.sps_temporal_mvp_enabled);
    set(3, pps.cabac_init_present);
    set(4, pps.output_flag_present);
    set(5, pps.dependent_slice_segments_enabled);
    set(6, pps.pps_slice_chroma_qp_offsets_present);
    set(7, sps.sample_adaptive_offset_enabled);
    set(8, pps.deblocking_filter_override_enabled);
    set(9, pps.pps_deblocking_filter_disabled);
    set(10, pps.slice_segment_header_extension_present);
    set(11, is_irap(nut)); // RapPicFlag
    set(12, is_idr(nut)); // IdrPicFlag
    set(13, is_irap(nut)); // IntraPicFlag

    let mut column_width_minus1 = [0u16; 19];
    let mut row_height_minus1 = [0u16; 21];
    if pps.tiles_enabled {
        let columns = u32::from(pps.num_tile_columns_minus1) + 1;
        let rows = u32::from(pps.num_tile_rows_minus1) + 1;
        column_width_minus1 = tile_sizes(
            ctbs_w,
            columns,
            pps.uniform_spacing,
            &pps.column_widths_minus1,
        )?;
        row_height_minus1 = tile_sizes(ctbs_h, rows, pps.uniform_spacing, &pps.row_heights_minus1)?;
    }

    let mut references = [sys::VAPictureHEVC::invalid(); 15];
    for (entry, reference) in references.iter_mut().zip(&plan.references) {
        let role = match reference.role {
            Role::Before => sys::VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE,
            Role::After => sys::VA_PICTURE_HEVC_RPS_ST_CURR_AFTER,
            Role::LongTerm => sys::VA_PICTURE_HEVC_RPS_LT_CURR,
            Role::Later => 0,
        };
        let long_term = match reference.is_long_term {
            true => sys::VA_PICTURE_HEVC_LONG_TERM_REFERENCE,
            false => 0,
        };
        *entry = sys::VAPictureHEVC {
            picture_id: surface_of(surfaces, reference.surface)?,
            pic_order_cnt: reference.order_count,
            flags: role | long_term,
            va_reserved: [0; sys::VA_PADDING_LOW],
        };
    }

    Ok(sys::VAPictureParameterBufferHEVC {
        CurrPic: sys::VAPictureHEVC {
            picture_id: surface_of(surfaces, plan.surface)?,
            pic_order_cnt: plan.order_count,
            flags: 0,
            va_reserved: [0; sys::VA_PADDING_LOW],
        },
        ReferenceFrames: references,
        pic_width_in_luma_samples: sps.pic_width_in_luma_samples as u16,
        pic_height_in_luma_samples: sps.pic_height_in_luma_samples as u16,
        pic_fields,
        sps_max_dec_pic_buffering_minus1: sps.sps_max_dec_pic_buffering_minus1,
        bit_depth_luma_minus8: sps.bit_depth_luma - 8,
        bit_depth_chroma_minus8: sps.bit_depth_chroma - 8,
        pcm_sample_bit_depth_luma_minus1: sps.pcm_sample_bit_depth_luma_minus1,
        pcm_sample_bit_depth_chroma_minus1: sps.pcm_sample_bit_depth_chroma_minus1,
        log2_min_luma_coding_block_size_minus3: sps.log2_min_luma_coding_block_size_minus3,
        log2_diff_max_min_luma_coding_block_size: sps.log2_diff_max_min_luma_coding_block_size,
        log2_min_transform_block_size_minus2: sps.log2_min_transform_block_size_minus2,
        log2_diff_max_min_transform_block_size: sps.log2_diff_max_min_transform_block_size,
        log2_min_pcm_luma_coding_block_size_minus3: sps.log2_min_pcm_luma_coding_block_size_minus3,
        log2_diff_max_min_pcm_luma_coding_block_size: sps
            .log2_diff_max_min_pcm_luma_coding_block_size,
        max_transform_hierarchy_depth_intra: sps.max_transform_hierarchy_depth_intra,
        max_transform_hierarchy_depth_inter: sps.max_transform_hierarchy_depth_inter,
        init_qp_minus26: pps.init_qp_minus26,
        diff_cu_qp_delta_depth: pps.diff_cu_qp_delta_depth,
        pps_cb_qp_offset: pps.pps_cb_qp_offset,
        pps_cr_qp_offset: pps.pps_cr_qp_offset,
        log2_parallel_merge_level_minus2: pps.log2_parallel_merge_level_minus2,
        num_tile_columns_minus1: pps.num_tile_columns_minus1,
        num_tile_rows_minus1: pps.num_tile_rows_minus1,
        column_width_minus1,
        row_height_minus1,
        slice_parsing_fields: slice_parsing,
        log2_max_pic_order_cnt_lsb_minus4: (sps.log2_max_pic_order_cnt_lsb - 4) as u8,
        num_short_term_ref_pic_sets: sps.short_term_sets.len() as u8,
        num_long_term_ref_pic_sps: sps.long_term_pictures.len() as u8,
        num_ref_idx_l0_default_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_default_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
        pps_beta_offset_div2: pps.pps_beta_offset_div2,
        pps_tc_offset_div2: pps.pps_tc_offset_div2,
        num_extra_slice_header_bits: pps.num_extra_slice_header_bits,
        st_rps_bits: picture.header().st_rps_bits,
        va_reserved: [0; sys::VA_PADDING_MEDIUM],
    })
}

/// Fill `VAPictureParameterBufferHEVCExtension` around `base`, for a profile of the
/// range extensions.
#[cfg(hwdec_backend = "vaapi")]
pub fn extend_pic_param(
    base: sys::VAPictureParameterBufferHEVC,
    sps: &Sps,
    pps: &Pps,
) -> sys::VAPictureParameterBufferHEVCExtension {
    let (sps, pps) = (&sps.range_extension, &pps.range_extension);
    let flags = [
        sps.transform_skip_rotation_enabled,
        sps.transform_skip_context_enabled,
        sps.implicit_rdpcm_enabled,
        sps.explicit_rdpcm_enabled,
        sps.extended_precision_processing,
        sps.intra_smoothing_disabled,
        sps.high_precision_offsets_enabled,
        sps.persistent_rice_adaptation_enabled,
        sps.cabac_bypass_alignment_enabled,
        pps.cross_component_prediction_enabled,
        pps.chroma_qp_offset_list_enabled,
    ];
    let bits = flags.iter().enumerate();
    sys::VAPictureParameterBufferHEVCExtension {
        base,
        rext: sys::VAPictureParameterBufferHEVCRext {
            range_extension_pic_fields: bits.fold(0, |word, (i, &on)| word | u32::from(on) << i),
            diff_cu_chroma_qp_offset_depth: pps.diff_cu_chroma_qp_offset_depth,
            chroma_qp_offset_list_len_minus1: pps.chroma_qp_offset_list_len_minus1,
            log2_sao_offset_scale_luma: pps.log2_sao_offset_scale_luma,
            log2_sao_offset_scale_chroma: pps.log2_sao_offset_scale_chroma,
            log2_max_transform_skip_block_size_minus2: pps
                .log2_max_transform_skip_block_size_minus2,
            cb_qp_offset_list: pps.cb_qp_offset_list,
            cr_qp_offset_list: pps.cr_qp_offset_list,
            padding: [0; 3],
        },
        scc: sys::VAPictureParameterBufferHEVCScc {
            screen_content_pic_fields: 0,
            palette_max_size: 0,
            delta_palette_max_predictor_size: 0,
            predictor_palette_size: 0,
            padding: 0,
            predictor_palette_entries: [[0; 128]; 3],
            pps_act_y_qp_offset_plus5: 0,
            pps_act_cb_qp_offset_plus5: 0,
            pps_act_cr_qp_offset_plus3: 0,
            padding_end: 0,
        },
    }
}

/// Fill `VASliceParameterBufferHEVCExtension` around `base`, for a profile of the
/// range extensions.
#[cfg(hwdec_backend = "vaapi")]
pub fn extend_slice_param(
    mut base: sys::VASliceParameterBufferHEVC,
    sh: &SliceHeader,
) -> sys::VASliceParameterBufferHEVCExtension {
    // The wider offsets replace those of the base.
    base.luma_offset_l0 = [0; 15];
    base.luma_offset_l1 = [0; 15];
    base.ChromaOffsetL0 = [[0; 2]; 15];
    base.ChromaOffsetL1 = [[0; 2]; 15];
    let weights = sh.weights.as_ref();
    let luma = |list: usize| weight_fields(weights, list, |w| w.luma_offset);
    let chroma = |list: usize| weight_fields(weights, list, |w| w.chroma_offset);
    sys::VASliceParameterBufferHEVCExtension {
        base,
        rext: sys::VASliceParameterBufferHEVCRext {
            luma_offset_l0: luma(0),
            ChromaOffsetL0: chroma(0),
            luma_offset_l1: luma(1),
            ChromaOffsetL1: chroma(1),
            slice_ext_flags: u32::from(sh.cu_chroma_qp_offset_enabled),
            slice_act_y_qp_offset: 0,
            slice_act_cb_qp_offset: 0,
            slice_act_cr_qp_offset: 0,
            padding: 0,
        },
    }
}

/// One field of the weights of a list, for each reference picture, and 0 past the last one.
#[cfg(hwdec_backend = "vaapi")]
fn weight_fields<T: Copy + Default>(
    table: Option<&WeightTable>,
    list: usize,
    field: impl Fn(&Weights) -> T,
) -> [T; 15] {
    let weights = table.map_or(&[][..], |table| &table.lists[list]);
    std::array::from_fn(|i| weights.get(i).map(&field).unwrap_or_default())
}

/// `coded`, which is in up-right diagonal scan order (H.265 §6.5.3), as rows of
/// `SIDE` coefficients.
#[cfg(hwdec_backend = "vaapi")]
fn raster_from_diagonal<const SIDE: usize, const COEFS: usize>(coded: &[u8; COEFS]) -> [u8; COEFS] {
    const { assert!(SIDE * SIDE == COEFS) };
    let mut raster = [0; COEFS];
    let mut coded = coded.iter();
    for diagonal in 0..2 * SIDE - 1 {
        // Up and to the right, from the left or bottom edge.
        for x in diagonal.saturating_sub(SIDE - 1)..=diagonal.min(SIDE - 1) {
            let y = diagonal - x;
            raster[y * SIDE + x] = *coded.next().expect("a scan visits each position once");
        }
    }
    raster
}

/// Fill `VAIQMatrixBufferHEVC`, which the driver wants with every picture whose
/// SPS enables scaling lists, the default ones too, and not with others.
///
/// The buffer holds each matrix in raster order, unlike the stream.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_iq_matrix(sps: &Sps, pps: &Pps) -> Option<sys::VAIQMatrixBufferHEVC> {
    let lists = active_scaling_lists(sps, pps)?;
    Some(sys::VAIQMatrixBufferHEVC {
        ScalingList4x4: lists.size_4x4.each_ref().map(raster_from_diagonal::<4, 16>),
        ScalingList8x8: lists.size_8x8.each_ref().map(raster_from_diagonal::<8, 64>),
        ScalingList16x16: lists
            .size_16x16
            .each_ref()
            .map(raster_from_diagonal::<8, 64>),
        ScalingList32x32: lists
            .size_32x32
            .each_ref()
            .map(raster_from_diagonal::<8, 64>),
        ScalingListDC16x16: lists.dc_16x16,
        ScalingListDC32x32: lists.dc_32x32,
        va_reserved: [0; sys::VA_PADDING_LOW],
    })
}

/// Fill `VASliceParameterBufferHEVC` for a slice segment at offset 0 of its own data buffer.
/// `lists` are those of the segment in its plan.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_slice_param(
    slice: &Slice<'_>,
    lists: &[List; 2],
    last_slice_of_pic: bool,
) -> PResult<sys::VASliceParameterBufferHEVC> {
    let sh = &slice.header;
    let slice_data_size = u32::try_from(slice.nal.len())
        .map_err(|_| OutOfScope("an HEVC slice too large for VAAPI"))?;
    let mut ref_pic_list = [[0xff; 15]; 2];
    for (entries, list) in ref_pic_list.iter_mut().zip(lists) {
        for (entry, &position) in entries.iter_mut().zip(list) {
            *entry = position;
        }
    }
    let table = sh.weights.as_ref();
    let luma = |list| weight_fields(table, list, |w| w.delta_luma);
    // 8 bits hold every offset of the profiles that use these.
    let luma_offset = |list| weight_fields(table, list, |w| w.luma_offset as i8);
    let chroma = |list| weight_fields(table, list, |w| w.delta_chroma);
    let chroma_offset =
        |list| weight_fields(table, list, |w| w.chroma_offset.map(|offset| offset as i8));
    let mut flags = 0u32;
    // slice_type (2 bits at 2): I = 2; color_plane_id (2 bits at 4): 0.
    flags |= (sh.slice_type & 0x3) << 2;
    let mut set = |bit: u32, on: bool| {
        if on {
            flags |= 1 << bit;
        }
    };
    set(0, last_slice_of_pic);
    set(1, sh.dependent_slice_segment);
    set(6, sh.slice_sao_luma);
    set(7, sh.slice_sao_chroma);
    set(8, sh.mvd_l1_zero);
    set(9, sh.cabac_init);
    set(10, sh.slice_temporal_mvp_enabled);
    set(11, sh.slice_deblocking_filter_disabled);
    set(12, sh.collocated_from_l0);
    set(13, sh.slice_loop_filter_across_slices_enabled);

    Ok(sys::VASliceParameterBufferHEVC {
        slice_data_size,
        slice_data_offset: 0,
        slice_data_flag: sys::VA_SLICE_DATA_FLAG_ALL,
        slice_data_byte_offset: sh.slice_data_byte_offset,
        slice_segment_address: sh.slice_segment_address,
        RefPicList: ref_pic_list,
        LongSliceFlags: flags,
        // 0 in I slices of a picture that has it on, which FFmpeg gives the drivers too.
        collocated_ref_idx: if sh.slice_temporal_mvp_enabled {
            sh.collocated_ref_idx
        } else {
            0xff
        },
        // 0 in I slices too, and not the default of the parameter set, as from FFmpeg.
        num_ref_idx_l0_active_minus1: sh.ref_counts[0].saturating_sub(1),
        num_ref_idx_l1_active_minus1: sh.ref_counts[1].saturating_sub(1),
        slice_qp_delta: sh.slice_qp_delta,
        slice_cb_qp_offset: sh.slice_cb_qp_offset,
        slice_cr_qp_offset: sh.slice_cr_qp_offset,
        slice_beta_offset_div2: sh.slice_beta_offset_div2,
        slice_tc_offset_div2: sh.slice_tc_offset_div2,
        luma_log2_weight_denom: table.map_or(0, |t| t.luma_log2_denominator),
        delta_chroma_log2_weight_denom: table.map_or(0, |t| t.delta_chroma_log2_denominator),
        delta_luma_weight_l0: luma(0),
        luma_offset_l0: luma_offset(0),
        delta_chroma_weight_l0: chroma(0),
        ChromaOffsetL0: chroma_offset(0),
        delta_luma_weight_l1: luma(1),
        luma_offset_l1: luma_offset(1),
        delta_chroma_weight_l1: chroma(1),
        ChromaOffsetL1: chroma_offset(1),
        five_minus_max_num_merge_cand: sh.five_minus_max_num_merge_cand,
        num_entry_point_offsets: sh.num_entry_point_offsets as u16,
        entry_offset_to_subset_array: 0,
        slice_data_num_emu_prevn_bytes: sh.num_emu_prevn_bytes as u16,
        va_reserved: [0; sys::VA_PADDING_LOW - 2],
    })
}

// A real SPS/PPS pair produced by x265 (via heif-enc) for a 64x64 8-bit
// 4:2:0 full-range HEIC still picture — byte-identical to the parameter
// sets in `test_data/standard/heic/test_64x64.heic`'s hvcC record
// (extracted with `ffmpeg -i test_64x64.heic -c copy -f hevc`).
#[cfg(test)]
pub(crate) const SPS_64X64_X265: &[u8] = &[
    0x42, 0x01, 0x01, 0x03, 0x70, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0xea, 0x49, 0x29, 0xae, 0x6e, 0x02, 0x1a, 0x0c, 0x08,
    0x00, 0x00, 0x03, 0x00, 0xc8, 0x00, 0x00, 0x03, 0x00, 0x08, 0x40,
];

// As above, by x265 with `scaling-list=default`, which codes no list: the SPS only
// enables them.
#[cfg(test)]
pub(crate) const SPS_LISTS_DEFAULT: &[u8] = &[
    0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0x56, 0x69, 0x24, 0xe5, 0x78, 0x0b, 0x40, 0x40, 0x00,
    0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x03, 0x00, 0x42,
];

// As above, with the lists that `iq_matrix_holds_the_lists_in_raster_order`
// describes, as a file for `scaling-list`. FFmpeg decodes the stream.
#[cfg(test)]
const SPS_LISTS_EXPLICIT: &[u8] = &[
    0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0x56, 0x69, 0x24, 0xf8, 0x40, 0x8c, 0xcd, 0x88, 0x6d,
    0x88, 0x6c, 0xcc, 0x85, 0x0d, 0x11, 0x99, 0xb1, 0x0d, 0xb1, 0x0d, 0x99, 0x90, 0xe0, 0x88, 0x8c,
    0xcd, 0x88, 0x6d, 0x88, 0x6c, 0xcc, 0x85, 0x09, 0x11, 0x99, 0xb1, 0x0d, 0xb1, 0x4d, 0xb6, 0x31,
    0xb6, 0xd8, 0xe6, 0xdb, 0x6c, 0x20, 0xdb, 0x6d, 0xb0, 0x83, 0x6d, 0xb6, 0x39, 0xb6, 0xd8, 0xc6,
    0xdb, 0x14, 0xdb, 0x10, 0xd9, 0x99, 0x0a, 0x1c, 0x23, 0x33, 0x62, 0x1b, 0x62, 0x9b, 0x6c, 0x63,
    0x6d, 0xb1, 0xcd, 0xb6, 0xd8, 0x41, 0xb6, 0xdb, 0x61, 0x06, 0xdb, 0x6c, 0x73, 0x6d, 0xb1, 0x8d,
    0xb6, 0x29, 0xb6, 0x21, 0xb3, 0x32, 0x1c, 0x12, 0x11, 0x99, 0xb1, 0x0d, 0xb1, 0x4d, 0xb6, 0x31,
    0xb6, 0xd8, 0xe6, 0xdb, 0x6c, 0x20, 0xdb, 0x6d, 0xb0, 0x83, 0x6d, 0xb6, 0x39, 0xb6, 0xd8, 0xc6,
    0xdb, 0x14, 0xdb, 0x10, 0xd9, 0x99, 0x0a, 0x18, 0x29, 0x19, 0x9b, 0x10, 0xdb, 0x14, 0xdb, 0x63,
    0x1b, 0x6d, 0x8e, 0x6d, 0xb6, 0xc2, 0x0d, 0xb6, 0xdb, 0x08, 0x36, 0xdb, 0x63, 0x9b, 0x6d, 0x8c,
    0x6d, 0xb1, 0x4d, 0xb1, 0x0d, 0x99, 0x90, 0xa0, 0x88, 0xa4, 0x66, 0x6c, 0x43, 0x6c, 0x53, 0x6d,
    0x8c, 0x6d, 0xb6, 0x39, 0xb6, 0xdb, 0x08, 0x36, 0xdb, 0x6c, 0x20, 0xdb, 0x6d, 0x8e, 0x6d, 0xb6,
    0x31, 0xb6, 0xc5, 0x36, 0xc4, 0x36, 0x66, 0x43, 0x82, 0xa2, 0x91, 0x99, 0xb1, 0x0d, 0xb1, 0x4d,
    0xb6, 0x31, 0xb6, 0xd8, 0xe6, 0xdb, 0x6c, 0x20, 0xdb, 0x6d, 0xb0, 0x83, 0x6d, 0xb6, 0x39, 0xb6,
    0xd8, 0xc6, 0xdb, 0x14, 0xdb, 0x10, 0xd9, 0x99, 0x0a, 0x18, 0x64, 0x66, 0x6c, 0x43, 0x6c, 0x53,
    0x6d, 0x8c, 0x6d, 0xb6, 0x39, 0xb6, 0xdb, 0x08, 0x36, 0xdb, 0x6c, 0x20, 0xdb, 0x6d, 0x8e, 0x6d,
    0xb6, 0x31, 0xb6, 0xc5, 0x36, 0xc4, 0x36, 0x66, 0x48, 0x22, 0x64, 0x66, 0x6c, 0x43, 0x6c, 0x53,
    0x6d, 0x8c, 0x6d, 0xb6, 0x39, 0xb6, 0xdb, 0x08, 0x36, 0xdb, 0x6c, 0x20, 0xdb, 0x6d, 0x8e, 0x6d,
    0xb6, 0x31, 0xb6, 0xc5, 0x36, 0xc4, 0x36, 0x66, 0x45, 0x78, 0x0b, 0x40, 0x40, 0x00, 0x00, 0x03,
    0x00, 0x40, 0x00, 0x00, 0x03, 0x00, 0x42,
];

#[cfg(test)]
mod tests {
    use super::*;

    const PPS_64X64_X265: &[u8] = &[0x44, 0x01, 0xc1, 0x72, 0xb0, 0x22, 0x40];

    #[test]
    fn hvcc_parses_arrays_and_length_size() {
        // 23-byte header + one array with one 3-byte NAL.
        let mut hvcc = vec![0u8; 23];
        hvcc[0] = 1;
        hvcc[16] = 0x01; // chroma 4:2:0
        hvcc[21] = 0x03; // lengthSizeMinusOne = 3
        hvcc[22] = 1; // numOfArrays
        hvcc.extend_from_slice(&[0x80 | 33, 0x00, 0x01, 0x00, 0x03, 0x42, 0x01, 0xAA]);
        let parsed = parse_hvcc(&hvcc).expect("valid hvcC");
        assert_eq!(parsed.nal_length_size, 4);
        assert_eq!(parsed.nal_units, vec![vec![0x42, 0x01, 0xAA]]);

        assert!(parse_hvcc(&hvcc[..20]).is_err(), "truncated header");
        let mut bad = hvcc.clone();
        bad[21] = 0x02; // lengthSizeMinusOne = 2 (3-byte prefixes) is illegal
        assert!(parse_hvcc(&bad).is_err());
    }

    #[test]
    fn length_prefixed_payload_splits_exactly() {
        let payload = [0, 0, 0, 2, 0x26, 0x01, 0, 0, 0, 1, 0x40];
        let nals = split_length_prefixed(&payload, 4).unwrap();
        assert_eq!(nals, vec![&[0x26u8, 0x01][..], &[0x40u8][..]]);
        assert!(split_length_prefixed(&payload[..9], 4).is_err());
        assert!(split_length_prefixed(&[0, 0, 0, 0], 4).is_err(), "zero len");
    }

    #[test]
    fn x265_sps_parses() {
        let sps = parse_sps(SPS_64X64_X265).expect("x265 SPS");
        assert_eq!(sps.pic_width_in_luma_samples, 64);
        assert_eq!(sps.pic_height_in_luma_samples, 64);
        assert_eq!(sps.chroma_format_idc, 1);
        assert_eq!(sps.bit_depth_luma, 8);
        assert_eq!(sps.bit_depth_chroma, 8);
        assert_eq!(
            sps.video_signal.map(|signal| signal.full_range),
            Some(true),
            "heif-enc marks full range"
        );
        assert_eq!(sps.cropped_size(), (64, 64));
        assert_eq!(sps.short_term_sets, []);
        assert_eq!(sps.scaling_lists, None);
    }

    #[test]
    fn vui_video_signal_is_read_only_where_the_stream_states_it() {
        let read = |bytes: &[u8]| parse_vui_video_signal(&mut BitReader::new(bytes));
        let signal = |full_range, matrix_coefficients| {
            Ok(Some(VideoSignal {
                full_range,
                matrix_coefficients,
            }))
        };
        // No aspect ratio, no overscan, then video_signal_type_present_flag,
        // video_format 5, the range, and colour_description_present_flag.
        assert_eq!(read(&[0b0011_0100]), signal(false, None));
        assert_eq!(read(&[0b0011_0110]), signal(true, None));
        assert_eq!(read(&[0b0000_0000]), Ok(None));
        assert_eq!(read(&[0b0011_0101, 9, 16, 9]), signal(false, Some(9)));
        assert_eq!(read(&[0b0011_0111, 1, 1, 1]), signal(true, Some(1)));
        assert!(read(&[0b0011_0101, 9]).is_err(), "cut short");
    }

    /// Unsigned Exp-Golomb `value`, as text.
    fn ue(value: u32) -> String {
        let code = format!("{:b}", value + 1);
        "0".repeat(code.len() - 1) + &code
    }

    /// Signed Exp-Golomb `value`, as text.
    fn se(value: i32) -> String {
        ue(value.unsigned_abs() * 2 - u32::from(value > 0))
    }

    /// A list with a scaling_list_pred_mode_flag of 0.
    fn predicted(delta: u32) -> String {
        "0".to_string() + &ue(delta)
    }

    /// A coded list of `count` coefficients: `first`, and then each one more than
    /// the last. Steps are modulo 256.
    fn rising(dc: Option<i32>, first: i32, count: usize) -> String {
        let dc_bits = dc.map(|dc| se(dc - 8)).unwrap_or_default();
        let step = (first - dc.unwrap_or(8) + 128).rem_euclid(256) - 128;
        "1".to_string() + &dc_bits + &se(step) + &se(1).repeat(count - 1)
    }

    fn pack(bits: &str) -> Vec<u8> {
        let byte = |bits: &[u8]| {
            let value = bits.iter().fold(0u8, |acc, bit| (acc << 1) | (bit - b'0'));
            value << (8 - bits.len())
        };
        bits.as_bytes().chunks(8).map(byte).collect()
    }

    fn scaling_lists(bits: &str) -> PResult<ScalingLists> {
        // The byte after it keeps the reader from ending exactly at the last bit.
        parse_scaling_list_data(&mut BitReader::new(&pack(&(bits.to_string() + "10000000"))))
    }

    fn counting<const N: usize>(first: u8) -> [u8; N] {
        std::array::from_fn(|i| first + i as u8)
    }

    #[test]
    fn scaling_lists_predict_from_the_default_or_an_earlier_list() {
        let default = predicted(0);
        // All 20 lists by reference to the default.
        assert_eq!(
            scaling_lists(&default.repeat(20)),
            Ok(ScalingLists::default())
        );

        let bits = [
            // 4x4: coded, copied, default, copied from two and from four back.
            rising(None, 20, 16),
            predicted(1),
            predicted(0),
            predicted(2),
            predicted(4),
            predicted(1),
            // 8x8: the default inter list copied from the default intra ones.
            default.repeat(3),
            predicted(3),
            default.repeat(2),
            // 16x16: the DC coefficient goes with the list.
            rising(Some(99), 30, 64),
            predicted(1),
            predicted(0),
            rising(Some(1), 40, 64),
            predicted(3),
            predicted(0),
            // 32x32: one step is three matrixId, from intra to inter luma.
            rising(Some(255), 50, 64),
            predicted(1),
        ]
        .concat();
        let lists = scaling_lists(&bits).unwrap();
        let coded = counting::<16>(20);
        let flat = [16; 16];
        assert_eq!(lists.size_4x4, [coded, coded, flat, coded, coded, coded]);
        assert_eq!(lists.size_8x8[3], DEFAULT_LIST_INTRA);
        assert_eq!(lists.size_8x8[4], DEFAULT_LIST_INTER);
        let (a, b) = (counting::<64>(30), counting::<64>(40));
        let (intra, inter) = (DEFAULT_LIST_INTRA, DEFAULT_LIST_INTER);
        assert_eq!(lists.size_16x16, [a, a, intra, b, a, inter]);
        assert_eq!(lists.dc_16x16, [99, 99, 16, 1, 99, 16]);
        assert_eq!(lists.size_32x32, [counting::<64>(50); 2]);
        assert_eq!(lists.dc_32x32, [255, 255]);
    }

    #[test]
    fn scaling_list_coefficients_wrap_modulo_256() {
        let wrapping = ["1".to_string(), se(-9), se(-127), se(127)].concat() + &se(0).repeat(13);
        let lists = scaling_lists(&(wrapping + &predicted(0).repeat(19))).unwrap();
        assert_eq!(lists.size_4x4[0][..4], [255, 128, 255, 255]);
    }

    #[test]
    fn malformed_scaling_lists_are_refused() {
        let before_16x16 = predicted(0).repeat(12);
        let before_32x32 = predicted(0).repeat(18);
        for bits in [
            predicted(1),                         // nothing before the first
            predicted(0) + &predicted(2),         // before the first
            before_32x32.clone() + &predicted(1), // a step of three matrixId
            before_16x16.clone() + "1" + &se(-8), // a DC coefficient of 0
            before_16x16 + "1" + &se(248),        // and of 256
            before_32x32 + "1" + &se(i32::MAX),   // past the reader's range
            "1".to_string() + &se(128),           // coefficient steps
            "1".to_string() + &se(-129),
            "1".to_string() + &se(-8), // a coefficient of 0
            predicted(0).repeat(3) + "1" + &se(0).repeat(3), // cut short
        ] {
            let error = scaling_lists(&bits).unwrap_err();
            assert!(matches!(error, ParseError(_)), "{bits}: {error:?}");
        }
    }

    /// The values are those FFmpeg's `trace_headers` prints for the two streams.
    #[test]
    fn an_sps_is_read_to_its_end_after_scaling_lists() {
        let default = parse_sps(SPS_LISTS_DEFAULT).unwrap();
        assert_eq!(default.scaling_lists, Some(ScalingLists::default()));
        let explicit = parse_sps(SPS_LISTS_EXPLICIT).unwrap();
        let dc = explicit.scaling_lists.as_ref().map(|lists| lists.dc_16x16);
        assert_eq!(dc, Some([20, 20, 25, 20, 29, 29]));
        for sps in [default, explicit] {
            assert!(!sps.amp_enabled && !sps.pcm_enabled);
            assert!(sps.sample_adaptive_offset_enabled);
            assert!(sps.sps_temporal_mvp_enabled && sps.strong_intra_smoothing_enabled);
            let signal = VideoSignal {
                full_range: false,
                matrix_coefficients: None,
            };
            assert_eq!(sps.video_signal, Some(signal));
        }
    }

    /// The x265 PPS with `lists` coded in it.
    fn pps_with_lists(lists: &str) -> Vec<u8> {
        let bits: String = PPS_64X64_X265.iter().map(|b| format!("{b:08b}")).collect();
        // pps_scaling_list_data_present_flag is bit 44.
        assert_eq!(&bits[44..45], "0");
        pack(&[&bits[..44], "1", lists, &bits[45..]].concat())
    }

    #[test]
    fn lists_of_the_pps_override_those_of_the_sps() {
        let plain = parse_pps(PPS_64X64_X265).unwrap();
        assert_eq!(plain.scaling_lists, None);
        let lists = rising(None, 20, 16) + &predicted(0).repeat(19);
        let own = parse_pps(&pps_with_lists(&lists)).unwrap();
        assert_eq!(own.scaling_lists, Some(scaling_lists(&lists).unwrap()));
        // What follows the lists is read from the right place.
        assert_eq!(
            own.log2_parallel_merge_level_minus2,
            plain.log2_parallel_merge_level_minus2
        );
        assert_eq!(
            own.lists_modification_present,
            plain.lists_modification_present
        );

        let enabled = parse_sps(SPS_LISTS_DEFAULT).unwrap();
        let disabled = parse_sps(SPS_64X64_X265).unwrap();
        assert_eq!(
            active_scaling_lists(&enabled, &plain),
            Some(&ScalingLists::default())
        );
        assert_eq!(
            active_scaling_lists(&enabled, &own),
            own.scaling_lists.as_ref()
        );
        assert_eq!(active_scaling_lists(&disabled, &own), None);
    }

    /// A minimal SPS: 64x48, with the given chroma format, bit depths, and
    /// conformance window offset, cut right after the picture format.
    fn short_sps(chroma_format_idc: u32, depth_minus8: u32, crop: Option<u32>) -> Vec<u8> {
        let mut bits = String::new();
        let push = |bits: &mut String, value: u32, width: usize| {
            bits.push_str(&format!("{value:0width$b}"));
        };
        let ue = |bits: &mut String, value: u32| bits.push_str(&ue(value));
        push(&mut bits, 0, 4); // sps_video_parameter_set_id
        push(&mut bits, 0, 3); // sps_max_sub_layers_minus1
        push(&mut bits, 1, 1); // sps_temporal_id_nesting_flag
        bits.push_str(&"1".repeat(96)); // profile_tier_level, free of emulation
        ue(&mut bits, 0); // sps_seq_parameter_set_id
        ue(&mut bits, chroma_format_idc);
        if chroma_format_idc == 3 {
            push(&mut bits, 0, 1); // separate_colour_plane_flag
        }
        ue(&mut bits, 64);
        ue(&mut bits, 48);
        push(&mut bits, u32::from(crop.is_some()), 1);
        if let Some(offset) = crop {
            for _ in 0..4 {
                ue(&mut bits, offset);
            }
        }
        ue(&mut bits, depth_minus8);
        ue(&mut bits, depth_minus8);
        let mut nal = vec![NAL_SPS << 1, 0x01];
        nal.extend(pack(&bits));
        nal
    }

    #[test]
    fn picture_format_is_read_without_the_rest_of_the_sps() {
        let full = parse_sps(SPS_64X64_X265).unwrap();
        let head = parse_sps_picture_format(SPS_64X64_X265).unwrap();
        assert_eq!(head.cropped_size(), full.cropped_size());
        assert_eq!(head.bit_depth_luma, full.bit_depth_luma);

        // Nothing follows the picture format here, which only `parse_sps` minds.
        let nal = short_sps(1, 2, Some(2));
        assert!(parse_sps(&nal).is_err());
        let sps = parse_sps_picture_format(&nal).unwrap();
        assert_eq!(
            (
                sps.pic_width_in_luma_samples,
                sps.pic_height_in_luma_samples
            ),
            (64, 48)
        );
        assert_eq!(sps.cropped_size(), (56, 40));
        assert_eq!((sps.bit_depth_luma, sps.bit_depth_chroma), (10, 10));

        assert!(parse_sps_picture_format(&nal[..10]).is_err());
        assert!(parse_sps_picture_format(&[0x42]).is_err());
    }

    #[test]
    fn huge_conformance_window_is_malformed_not_an_overflow() {
        let err = parse_sps_picture_format(&short_sps(1, 0, Some(1 << 31))).unwrap_err();
        assert_eq!(err, ParseError("SPS conformance window out of range"));
    }

    #[test]
    fn only_main_and_main10_pictures_are_in_scope() {
        let scope = |chroma, depth_minus8| {
            parse_sps_picture_format(&short_sps(chroma, depth_minus8, None))
                .unwrap()
                .require_main10()
        };
        for (chroma, depth_minus8) in [(1, 0), (0, 0), (1, 2)] {
            assert_eq!(scope(chroma, depth_minus8), Ok(()));
        }
        for (chroma, depth_minus8) in [(2, 0), (3, 0), (1, 4)] {
            assert!(matches!(scope(chroma, depth_minus8), Err(OutOfScope(_))));
        }
    }

    // The parameter sets and the start of the slice of a 130x98 4:2:2 10-bit picture
    // by x265.
    const SPS_422_10: &[u8] = &[
        0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9d, 0x28, 0x00, 0x00, 0x03, 0x00,
        0x00, 0x5a, 0xb0, 0x11, 0x20, 0x69, 0xc9, 0x3b, 0x65, 0xba, 0x92, 0x4e, 0x57, 0x80, 0xb4,
        0x04, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0x05, 0x80, 0x52, 0x18, 0xf8,
        0x00, 0x04, 0xc4, 0xb4, 0x00, 0x02, 0x62, 0x5a, 0x20,
    ];
    const PPS_422_10: &[u8] = &[0x44, 0x01, 0xc1, 0x72, 0xb0, 0x62, 0x40];
    const SLICE_422_10: &[u8] = &[
        0x28, 0x01, 0xaf, 0x74, 0x2f, 0xba, 0xc0, 0x2a, 0xff, 0x7e, 0xff, 0xdd,
    ];

    // The same with range extensions written into them, and with every optional part of
    // the VUI after the colour. FFmpeg's `trace_headers` reads from them the values
    // that the tests below expect.
    const SPS_422_10_EXTENDED: &[u8] = &[
        0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9d, 0x28, 0x00, 0x00, 0x03, 0x00,
        0x00, 0x5a, 0xb0, 0x11, 0x20, 0x69, 0xc9, 0x3b, 0x65, 0xba, 0x92, 0x4e, 0x57, 0x80, 0xb4,
        0xa6, 0x32, 0xa2, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x03, 0x00, 0x5e, 0xd3,
        0x75, 0x94, 0xda, 0xd6, 0xb0, 0x46, 0x38, 0x81, 0x30, 0x2d, 0x81, 0x70, 0x0b, 0xa0, 0x5e,
        0x00, 0x4b, 0x40, 0x25, 0xc0, 0x12, 0xf0, 0x09, 0x80, 0x01, 0xf4, 0x80, 0x3e, 0xa0, 0x07,
        0xd6, 0x00, 0xfb, 0x16, 0x21, 0xa0, 0x80, 0xfc, 0x05, 0x2a,
    ];
    const PPS_422_10_EXTENDED: &[u8] = &[
        0x44, 0x01, 0xc1, 0x76, 0xb0, 0x62, 0xc0, 0x11, 0x4c, 0x32, 0x18, 0x30, 0x98, 0xae,
    ];
    const SLICE_422_10_EXTENDED: &[u8] = &[
        0x28, 0x01, 0xaf, 0x7a, 0x17, 0xdd, 0x60, 0x2a, 0xff, 0x7e, 0xff, 0xdd,
    ];

    /// `nal` with one more bit set, counted without emulation prevention bytes.
    fn with_bit_set(nal: &[u8], bit: usize) -> Vec<u8> {
        let mut rbsp = nal[..2].to_vec();
        rbsp.extend(rbsp_from_nal_payload(&nal[2..]).data);
        let mask = 0x80 >> (bit % 8);
        assert_eq!(rbsp[bit / 8] & mask, 0);
        rbsp[bit / 8] |= mask;
        rbsp
    }

    #[test]
    fn a_422_10_stream_without_extensions_is_read() {
        let sps = parse_sps(SPS_422_10).unwrap();
        assert!(sps.is_422_10());
        assert_eq!(sps.cropped_size(), (130, 98));
        assert_eq!(sps.scaling_lists, Some(ScalingLists::default()));
        assert_eq!(sps.range_extension, SpsRangeExtension::default());
        let pps = parse_pps(PPS_422_10).unwrap();
        assert_eq!(pps.range_extension, PpsRangeExtension::default());
        assert_eq!(require_range_extensions_in_profile(&sps, &pps), Ok(()));
        let slice = parse_slice_header(SLICE_422_10, &sps, &pps, None).unwrap();
        assert!(!slice.cu_chroma_qp_offset_enabled);
        assert_eq!(slice.slice_qp_delta, -1);
        assert_eq!(slice.slice_data_byte_offset, 7);
    }

    #[test]
    fn range_extensions_are_read_from_both_parameter_sets_and_the_slice() {
        let sps = parse_sps(SPS_422_10_EXTENDED).unwrap();
        assert!(sps.is_422_10());
        assert_eq!(
            sps.range_extension,
            SpsRangeExtension {
                transform_skip_rotation_enabled: true,
                implicit_rdpcm_enabled: true,
                intra_smoothing_disabled: true,
                persistent_rice_adaptation_enabled: true,
                ..Default::default()
            }
        );
        let pps = parse_pps(PPS_422_10_EXTENDED).unwrap();
        assert_eq!(
            pps.range_extension,
            PpsRangeExtension {
                log2_max_transform_skip_block_size_minus2: 3,
                cross_component_prediction_enabled: false,
                chroma_qp_offset_list_enabled: true,
                diff_cu_chroma_qp_offset_depth: 1,
                chroma_qp_offset_list_len_minus1: 2,
                cb_qp_offset_list: [-12, 3, 0, 0, 0, 0],
                cr_qp_offset_list: [12, -4, 5, 0, 0, 0],
                log2_sao_offset_scale_luma: 0,
                log2_sao_offset_scale_chroma: 0,
            }
        );
        assert_eq!(require_range_extensions_in_profile(&sps, &pps), Ok(()));
        let slice = parse_slice_header(SLICE_422_10_EXTENDED, &sps, &pps, None).unwrap();
        assert!(slice.cu_chroma_qp_offset_enabled);
        assert_eq!(slice.slice_qp_delta, -1);
        assert!(slice.slice_loop_filter_across_slices_enabled);
        assert_eq!(slice.num_entry_point_offsets, 1);
        assert_eq!(slice.slice_data_byte_offset, 7);
    }

    /// The buffer and sub-layer cases that `SPS_422_10_EXTENDED` does not have.
    #[test]
    fn hrd_parameters_are_skipped_exactly() {
        let skip = |bits: &str, max_sub_layers_minus1| {
            let data = pack(&(bits.to_string() + "11111111"));
            let mut r = BitReader::new(&data);
            skip_hrd_parameters(&mut r, max_sub_layers_minus1).map(|()| r.bit_pos())
        };
        // Neither NAL nor VCL parameters. One layer has a fixed rate within the
        // sequence only, and the other has low delay, and so no buffer count.
        let bits = ["00", "01", &ue(9), &ue(31), "001"].concat();
        assert_eq!(skip(&bits, 1), Ok(bits.len()));
        // VCL parameters only, for two buffers without sub-pictures.
        let buffer = [&ue(70), &ue(3), "1"].concat();
        let lengths = "0".repeat(8 + 15);
        let bits = ["010", &lengths, "1", &ue(0), &ue(1), &buffer, &buffer].concat();
        assert_eq!(skip(&bits, 0), Ok(bits.len()));

        let bits = ["00", "1", &ue(0), &ue(32)].concat();
        assert!(matches!(skip(&bits, 0), Err(ParseError(_))));
    }

    #[test]
    fn malformed_pps_range_extensions_are_refused() {
        let parse = |bits: &[&str]| {
            let data = pack(&(bits.concat() + "11111111"));
            PpsRangeExtension::parse(&mut BitReader::new(&data), true)
        };
        let zero = ue(0);
        assert!(parse(&[&zero, "00", &zero, &zero]).is_ok());
        for bits in [
            &[ue(4).as_str(), "00", &zero, &zero][..], // transform skip block size
            &[&zero, "01", &ue(4), &zero, &zero, &zero, &zero, &zero], // depth
            &[&zero, "01", &zero, &ue(6)],             // list length
            &[&zero, "01", &zero, &zero, &se(13), &zero, &zero, &zero], // offset
            &[&zero, "00", &ue(7), &zero],             // SAO scale
        ] {
            assert!(matches!(parse(bits), Err(ParseError(_))), "{bits:?}");
        }
    }

    /// Main and Main 10 have no range extensions, and a driver has no field for them
    /// there. The picture would come out wrong without a word.
    #[test]
    fn range_extensions_outside_the_profile_are_refused() {
        let plain = parse_sps(SPS_64X64_X265).unwrap();
        let extended = parse_sps(SPS_422_10_EXTENDED).unwrap();
        let main_with_extension = Sps {
            range_extension: extended.range_extension,
            ..plain.clone()
        };
        let no_pps = Pps::default();
        let with_pps = parse_pps(PPS_422_10_EXTENDED).unwrap();
        assert_eq!(require_range_extensions_in_profile(&plain, &no_pps), Ok(()));
        for (sps, pps) in [(&main_with_extension, &no_pps), (&plain, &with_pps)] {
            let error = require_range_extensions_in_profile(sps, pps).unwrap_err();
            assert!(matches!(error, OutOfScope(_)), "{error:?}");
        }

        // extended_precision_processing_flag and cabac_bypass_alignment_enabled_flag.
        for bit in [641, 645] {
            let sps = parse_sps(&with_bit_set(SPS_422_10_EXTENDED, bit)).unwrap();
            let error = require_range_extensions_in_profile(&sps, &no_pps).unwrap_err();
            assert!(matches!(error, OutOfScope(_)), "{error:?}");
        }
        // cross_component_prediction_enabled_flag, which only 4:4:4 may set.
        let pps = parse_pps(&with_bit_set(PPS_422_10_EXTENDED, 62)).unwrap();
        let error = require_range_extensions_in_profile(&extended, &pps).unwrap_err();
        assert!(matches!(error, ParseError(_)), "{error:?}");
    }

    /// The picture parameters of an IDR picture by itself, in surface 7.
    #[cfg(hwdec_backend = "vaapi")]
    fn still_pic_param(sps: &Sps, pps: &Pps) -> sys::VAPictureParameterBufferHEVC {
        let picture = Picture {
            sps: sps.clone(),
            pps: pps.clone(),
            slices: vec![Slice {
                nal: &[],
                header: SliceHeader::default(),
            }],
            nal_type: NAL_IDR_N_LP,
            temporal_id: 0,
        };
        build_pic_param(&picture, &HevcPlan::still(1), &[7], true).unwrap()
    }

    /// The bit positions are those of the fields in `va_dec_hevc.h`.
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn extended_buffers_hold_the_range_extensions() {
        let sps = parse_sps(SPS_422_10_EXTENDED).unwrap();
        let pps = parse_pps(PPS_422_10_EXTENDED).unwrap();
        let nal = SLICE_422_10_EXTENDED;
        let slice = parse_slice_header(nal, &sps, &pps, None).unwrap();
        let base = still_pic_param(&sps, &pps);
        let pic = extend_pic_param(base, &sps, &pps);
        assert_eq!(pic.base.pic_fields & 0b11, 2, "chroma_format_idc");
        assert_eq!(pic.base.CurrPic.picture_id, 7);
        // Rotation, implicit RDPCM, intra smoothing, Rice adaptation, and the QP list.
        assert_eq!(pic.rext.range_extension_pic_fields, 0b100_1010_0101);
        assert_eq!(pic.rext.log2_max_transform_skip_block_size_minus2, 3);
        assert_eq!(pic.rext.diff_cu_chroma_qp_offset_depth, 1);
        assert_eq!(pic.rext.chroma_qp_offset_list_len_minus1, 2);
        assert_eq!(pic.rext.cb_qp_offset_list, [-12, 3, 0, 0, 0, 0]);
        assert_eq!(pic.rext.cr_qp_offset_list, [12, -4, 5, 0, 0, 0]);

        let slice = Slice { nal, header: slice };
        let base = build_slice_param(&slice, &Default::default(), true).unwrap();
        let extended = extend_slice_param(base, &slice.header);
        assert_eq!(extended.base.slice_data_size, nal.len() as u32);
        assert_eq!(extended.rext.slice_ext_flags, 1);
        let off = SliceHeader::default();
        assert_eq!(extend_slice_param(base, &off).rext.slice_ext_flags, 0);
    }

    /// A valid stream this backend does not decode is not a malformed one.
    #[test]
    fn undecoded_features_are_out_of_scope_not_malformed() {
        // pps_scc_extension_flag of a PPS with extensions.
        let pps = with_bit_set(PPS_422_10_EXTENDED, 52);
        let err = parse_pps(&pps).unwrap_err();
        assert!(matches!(err, OutOfScope(_)), "{err:?}");
        // The same flag of the SPS.
        let sps = with_bit_set(SPS_422_10_EXTENDED, 632);
        let err = parse_sps(&sps).unwrap_err();
        assert!(matches!(err, OutOfScope(_)), "{err:?}");
        let err = parse_pps(&PPS_64X64_X265[..4]).unwrap_err();
        assert!(matches!(err, ParseError(_)), "{err:?}");
    }

    #[test]
    fn x265_pps_parses() {
        let pps = parse_pps(PPS_64X64_X265).expect("x265 PPS");
        assert_eq!(pps.pps_id, 0);
        assert_eq!(pps.sps_id, 0);
        assert!(!pps.tiles_enabled);
        assert!(!pps.slice_segment_header_extension_present);
    }

    // Exercises the VAAPI parameter-buffer builders, which only exist in a
    // VAAPI build (the parsers above are shared by every backend).
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn pic_param_packs_bitfields() {
        let sps = parse_sps(SPS_64X64_X265).unwrap();
        let pps = parse_pps(PPS_64X64_X265).unwrap();
        let pic = still_pic_param(&sps, &pps);
        assert_eq!(pic.CurrPic.picture_id, 7);
        assert_eq!(pic.pic_width_in_luma_samples, 64);
        // chroma_format_idc = 1 in bits 0..2.
        assert_eq!(pic.pic_fields & 0b11, 1);
        // NoPicReorderingFlag + NoBiPredFlag set.
        assert_ne!(pic.pic_fields & (1 << 19), 0);
        assert_ne!(pic.pic_fields & (1 << 20), 0);
        // IdrPicFlag + RapPicFlag + IntraPicFlag.
        assert_ne!(pic.slice_parsing_fields & (1 << 11), 0);
        assert_ne!(pic.slice_parsing_fields & (1 << 12), 0);
        assert_ne!(pic.slice_parsing_fields & (1 << 13), 0);
        // All reference frames invalid.
        assert!(
            pic.ReferenceFrames
                .iter()
                .all(|f| f.picture_id == sys::VA_INVALID_SURFACE
                    && f.flags == sys::VA_PICTURE_HEVC_INVALID)
        );
    }

    /// The driver reads the matrices by row, and the stream codes them by diagonal.
    /// The expected values are what x265 was given, which it reads by row too.
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn iq_matrix_holds_the_lists_in_raster_order() {
        fn given<const N: usize>(side: usize, seed: usize) -> [u8; N] {
            std::array::from_fn(|i| {
                let (y, x) = (i / side, i % side);
                (16 + y * 2 + x + seed) as u8
            })
        }
        let sps = parse_sps(SPS_LISTS_EXPLICIT).unwrap();
        let pps = parse_pps(PPS_64X64_X265).unwrap();
        let iq = build_iq_matrix(&sps, &pps).unwrap();
        for (i, seed) in [0, 0, 5, 0, 9, 9].into_iter().enumerate() {
            assert_eq!(iq.ScalingList4x4[i], given(4, seed), "4x4 {i}");
            assert_eq!(iq.ScalingList8x8[i], given(8, seed + 1), "8x8 {i}");
            assert_eq!(iq.ScalingList16x16[i], given(8, seed + 2), "16x16 {i}");
            assert_eq!(usize::from(iq.ScalingListDC16x16[i]), 20 + seed);
        }
        assert_eq!(iq.ScalingList32x32, [given(8, 3), given(8, 8)]);
        assert_eq!(iq.ScalingListDC32x32, [20, 25]);

        let pic = still_pic_param(&sps, &pps);
        assert_ne!(pic.pic_fields & (1 << 4), 0, "scaling_list_enabled_flag");
        // Without scaling lists there is no such buffer.
        let sps = parse_sps(SPS_64X64_X265).unwrap();
        assert!(build_iq_matrix(&sps, &pps).is_none());
        let pic = still_pic_param(&sps, &pps);
        assert_eq!(pic.pic_fields & (1 << 4), 0);
    }

    /// The default matrices by row, as decoders write them down.
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn iq_matrix_of_a_stream_without_lists_of_its_own_is_the_default() {
        #[rustfmt::skip]
        const INTRA: [u8; 64] = [
            16, 16, 16, 16, 17, 18, 21, 24,
            16, 16, 16, 16, 17, 19, 22, 25,
            16, 16, 17, 18, 20, 22, 25, 29,
            16, 16, 18, 21, 24, 27, 31, 36,
            17, 17, 20, 24, 30, 35, 41, 47,
            18, 19, 22, 27, 35, 44, 54, 65,
            21, 22, 25, 31, 41, 54, 70, 88,
            24, 25, 29, 36, 47, 65, 88, 115,
        ];
        #[rustfmt::skip]
        const INTER: [u8; 64] = [
            16, 16, 16, 16, 17, 18, 20, 24,
            16, 16, 16, 17, 18, 20, 24, 25,
            16, 16, 17, 18, 20, 24, 25, 28,
            16, 17, 18, 20, 24, 25, 28, 33,
            17, 18, 20, 24, 25, 28, 33, 41,
            18, 20, 24, 25, 28, 33, 41, 54,
            20, 24, 25, 28, 33, 41, 54, 71,
            24, 25, 28, 33, 41, 54, 71, 91,
        ];
        let sps = parse_sps(SPS_LISTS_DEFAULT).unwrap();
        let iq = build_iq_matrix(&sps, &parse_pps(PPS_64X64_X265).unwrap()).unwrap();
        assert_eq!(iq.ScalingList4x4, [[16; 16]; 6]);
        assert_eq!(
            iq.ScalingList8x8,
            [INTRA, INTRA, INTRA, INTER, INTER, INTER]
        );
        assert_eq!(iq.ScalingList16x16, iq.ScalingList8x8);
        assert_eq!(iq.ScalingList32x32, [INTRA, INTER]);
        assert_eq!(iq.ScalingListDC16x16, [16; 6]);
        assert_eq!(iq.ScalingListDC32x32, [16; 2]);
    }

    // Exercises the VAAPI parameter-buffer builders, which only exist in a
    // VAAPI build (the parsers above are shared by every backend).
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn uniform_tile_partition_covers_exactly() {
        // 10 CTBs into 3 columns: 3+3+4 (spec derivation gives 3,3,4).
        let parts = uniform_partition_minus1(10, 3);
        assert_eq!(parts.iter().map(|&p| u32::from(p) + 1).sum::<u32>(), 10);
        assert_eq!(parts.len(), 3);
        assert!(tile_sizes::<4>(3, 3, true, &[]).is_ok());
        assert!(
            tile_sizes::<4>(2, 3, true, &[]).is_err(),
            "a column of nothing"
        );
    }

    // Exercises the VAAPI parameter-buffer builders, which only exist in a
    // VAAPI build (the parsers above are shared by every backend).
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn slice_param_marks_last_slice_and_i_type() {
        let sh = SliceHeader {
            slice_type: 2,
            slice_data_byte_offset: 7,
            ..SliceHeader::default()
        };
        let slice = Slice {
            nal: &[0; 123],
            header: sh,
        };
        let param = build_slice_param(&slice, &Default::default(), true).unwrap();
        assert_eq!(param.slice_data_size, 123);
        assert_eq!(param.LongSliceFlags & 1, 1, "LastSliceOfPic");
        assert_eq!((param.LongSliceFlags >> 2) & 0x3, 2, "slice_type I");
        assert_eq!(param.slice_data_byte_offset, 7);
        assert!(param.RefPicList.iter().flatten().all(|&i| i == 0xff));
    }

    /// HEVC gives these fields no meaning in an I slice, but Intel's drivers pass
    /// `collocated_from_l0_flag` on to the hardware. They hold what FFmpeg gives the drivers,
    /// in stills and in videos, and not the defaults of the picture parameter set.
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn an_i_slice_fills_the_fields_of_other_slices_as_ffmpeg_does() {
        let (mut sps, mut pps) = full_sets();
        sps.long_term_ref_pics_present = false;
        pps.num_ref_idx_l1_default_active_minus1 = 2;
        // Of a CRA picture, which says whether it has temporal vectors, and an IDR picture.
        let references = |vectors| ["0110", "1", "0", vectors].concat();
        for (nal_type, references, collocated) in [
            (21, references("1"), 0),
            (21, references("0"), 0xff),
            (NAL_IDR_W_RADL, String::new(), 0xff),
        ] {
            let start = ["1", "0", &ue(0), &ue(SLICE_I), "1", &references, "00"].concat();
            let end = [&se(0), &se(0), &se(0), "0", "1"].concat();
            let nal = segment(nal_type, &(start + &end));
            let header = parse_slice_header(&nal, &sps, &pps, None).expect("reads");
            assert_eq!(nal[header.slice_data_byte_offset as usize..], [0xff]);
            let slice = Slice { nal: &nal, header };
            let param = build_slice_param(&slice, &Default::default(), true).unwrap();
            assert_eq!(param.LongSliceFlags >> 12 & 1, 1, "collocated_from_l0_flag");
            assert_eq!(param.collocated_ref_idx, collocated);
            assert_eq!(param.num_ref_idx_l0_active_minus1, 0);
            assert_eq!(param.num_ref_idx_l1_active_minus1, 0);
        }
    }

    #[test]
    fn nal_classification() {
        assert!(is_irap(NAL_IDR_W_RADL));
        assert!(is_irap(21));
        assert!(!is_irap(NAL_SPS));
        assert!(is_idr(NAL_IDR_N_LP));
        assert!(!is_idr(21));
        assert_eq!(nal_type(&[0x42, 0x01]).unwrap(), 33);
        assert!(nal_type(&[0x80, 0x00]).is_err(), "forbidden bit");
    }

    /// The types whose loss does not reach other pictures, those that order counts do not
    /// build on, and those that are no slices.
    #[test]
    fn nal_types_tell_what_others_need() {
        let picture = |nal_type, temporal_id| Picture {
            sps: Sps::default(),
            pps: Pps::default(),
            slices: Vec::new(),
            nal_type,
            temporal_id,
        };
        for nal_type in 0..64 {
            let nal: &[u8] = &[nal_type << 1, 1];
            let is_known = matches!(nal_type, 0..=9 | 16..=21);
            let is_needed = is_known && !matches!(nal_type, 0 | 2 | 4 | 6 | 8 | 9);
            assert_eq!(has_slice(&[nal]), is_known, "{nal_type}");
            assert_eq!(can_be_needed(&[nal]), is_needed, "{nal_type}");
            assert_eq!(
                is_random_access_point(&[nal]),
                nal_type / 16 == 1 && is_known
            );
            let is_anchor = is_needed && nal_type != 7;
            if is_known {
                assert_eq!(picture(nal_type, 0).is_order_anchor(), is_anchor);
                assert!(!picture(nal_type, 1).is_order_anchor());
                assert_eq!(
                    picture(nal_type, 0).is_leading(),
                    (6..=9).contains(&nal_type)
                );
            }
            // Another layer.
            let other: &[u8] = &[nal_type << 1, 1 << 3 | 1];
            assert!(!has_slice(&[other]) && !is_random_access_point(&[other]));
            assert!(!can_be_needed(&[other]));
        }
    }

    #[test]
    fn a_sequence_ends_before_or_after_the_picture() {
        let (slice, end, stream_end): (&[u8], &[u8], &[u8]) = (&[2, 1], &[72, 1], &[74, 1]);
        for (nals, expected) in [
            (&[slice][..], (false, false)),
            (&[end, slice], (true, false)),
            (&[slice, slice, end], (false, true)),
            (&[slice, stream_end], (false, true)),
            // In a packet of its own.
            (&[end], (false, true)),
            // Of another layer.
            (&[slice, &[72, 9]], (false, false)),
        ] {
            assert_eq!(sequence_ends(nals), expected, "{nals:?}");
        }
    }

    /// The deltas of a set, and whether each picture is used.
    fn pairs(set: &ShortTermSet) -> [Vec<(i32, bool)>; 2] {
        [&set.before, &set.after].map(|half| half.iter().map(|r| (r.delta, r.is_used)).collect())
    }

    /// Pictures 1 and 3 before the current one, and 2 after it. The second is for later.
    fn plain_set() -> String {
        let before = [&ue(0), "1", &ue(1), "0"].concat();
        [&ue(2), &ue(1), &before, &ue(1), "1"].concat()
    }

    #[test]
    fn reference_picture_sets_are_predicted_from_earlier_ones() {
        let read = |bits: &str, earlier: &[ShortTermSet], is_in_slice| {
            let bytes = pack(bits);
            parse_st_ref_pic_set(&mut BitReader::new(&bytes), earlier, is_in_slice)
        };
        let first = read(&plain_set(), &[], false).expect("a set");
        assert_eq!(
            pairs(&first),
            [vec![(-1, true), (-3, false)], vec![(2, true)]]
        );

        // Two back. The picture after the current one becomes the current one, and so leaves.
        let moved = ["1", "1", &ue(1), "1", "01", "1", "01"].concat();
        let second = read(&moved, std::slice::from_ref(&first), false).expect("a set");
        let expected = [vec![(-2, false), (-3, true), (-5, false)], vec![]];
        assert_eq!(pairs(&second), expected);
        // Two ahead, without the second one.
        let moved = ["1", "0", &ue(1), "1", "00", "1", "1"].concat();
        let ahead = read(&moved, std::slice::from_ref(&first), false).expect("a set");
        assert_eq!(
            pairs(&ahead),
            [vec![], vec![(1, true), (2, true), (4, true)]]
        );

        // A slice can name any of them. The SPS always takes the last one.
        let sets = [first, second];
        let slice = |back, shift: &str| ["1", &ue(back), shift, "1", "1", "1", "1"].concat();
        let set = read(&slice(1, "11"), &sets, true).expect("a set");
        let expected = [vec![(-1, true), (-2, true), (-4, true)], vec![(1, true)]];
        assert_eq!(pairs(&set), expected);
        let set = read(&slice(0, "11"), &sets, true).expect("a set");
        let expected = [vec![(-1, true), (-3, true), (-4, true), (-6, true)], vec![]];
        assert_eq!(pairs(&set), expected);
        assert!(read(&slice(2, "11"), &sets, true).is_err(), "no such set");
        let not_predicted = ["0", &plain_set()].concat();
        assert_eq!(read(&not_predicted, &sets, false).expect("a set"), sets[0]);

        // 16 pictures are the most that a buffer keeps, however the set is coded.
        let near = [&ue(0), "1"].concat();
        let full = |before, after| {
            let pictures = near.repeat((before + after) as usize);
            read(&[&ue(before), &ue(after), &*pictures].concat(), &[], false)
        };
        let set = full(16, 0).expect("a set");
        assert!(full(8, 8).is_ok());
        assert!(full(17, 0).is_err() && full(9, 8).is_err());
        let one_more = ["1", "1", &ue(0), &"1".repeat(17)].concat();
        assert!(read(&one_more, &[set], false).is_err());
    }

    /// What the slices below use: every optional field that this parser reads.
    fn full_sets() -> (Sps, Pps) {
        let mut sps = parse_sps(SPS_BIG).expect("reads");
        let set = pack(&plain_set());
        sps.short_term_sets = vec![
            ShortTermSet::default(),
            parse_st_ref_pic_set(&mut BitReader::new(&set), &[], false).expect("a set"),
        ];
        sps.log2_max_pic_order_cnt_lsb = 4;
        sps.long_term_ref_pics_present = true;
        sps.long_term_pictures = vec![(3, true), (9, false)];
        sps.sps_temporal_mvp_enabled = true;
        sps.sample_adaptive_offset_enabled = true;
        let pps = Pps {
            dependent_slice_segments_enabled: true,
            output_flag_present: true,
            cabac_init_present: true,
            num_ref_idx_l0_default_active_minus1: 1,
            pps_slice_chroma_qp_offsets_present: true,
            weighted_bipred: true,
            deblocking_filter_override_enabled: true,
            pps_beta_offset_div2: -2,
            pps_tc_offset_div2: 4,
            pps_loop_filter_across_slices_enabled: true,
            lists_modification_present: true,
            ..Pps::default()
        };
        (sps, pps)
    }

    /// A slice segment of `nal_type`, with a stop bit and a byte of data after `bits`.
    fn segment(nal_type: u8, bits: &str) -> Vec<u8> {
        let mut nal = vec![nal_type << 1, 1];
        let mut zeros = 0;
        for byte in pack(&[bits, "1"].concat()).into_iter().chain([0xff]) {
            if zeros >= 2 && byte <= 3 {
                nal.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            nal.push(byte);
        }
        nal
    }

    /// From `slice_type` to the reference pictures: the second set, one long-term picture of
    /// the SPS, and two others.
    fn b_slice_references() -> String {
        [
            &ue(SLICE_B),
            "0",    // pic_output_flag
            "0110", // order count
            "1",
            "1", // the set of the SPS
            &ue(1),
            &ue(2),
            "0",
            "1",
            &ue(1),
            "0101",
            "1",
            "1",
            &ue(2),
            "0111",
            "0",
            "1",
            &ue(1),
        ]
        .concat()
    }

    fn b_slice() -> String {
        let luma = |weight, offset| se(weight) + &se(offset);
        let chroma =
            |[cb, cb_offset, cr, cr_offset]: [i32; 4]| luma(cb, cb_offset) + &luma(cr, cr_offset);
        [
            "1",
            &ue(0),
            &b_slice_references(),
            "1",  // temporal vectors
            "10", // sample adaptive offset
            "1",
            &ue(2),
            &ue(1),    // three and two pictures
            "1110001", // the list 3, 0, 1
            "0",
            "1", // mvd_l1_zero_flag
            "1", // cabac_init_flag
            "0",
            &ue(1), // the second picture of list 1
            &ue(5),
            &se(-1), // weights in 32 and in 16
            "101",
            "010",
            &luma(-7, 20),
            &chroma([3, 30, 0, -5]),
            &luma(1, -2),
            "00",
            "01",
            &chroma([-16, 10, 0, -512]),
            &ue(2),
            &se(-4),
            &se(2),
            &se(-3),
            "1",
            "0",
            &se(3),
            &se(-2),
            "0",
        ]
        .concat()
    }

    #[test]
    fn a_b_slice_is_read_whole() {
        let (sps, pps) = full_sets();
        let nal = segment(1, &b_slice());
        let header = parse_slice_header(&nal, &sps, &pps, None).expect("reads");
        assert_eq!(nal[header.slice_data_byte_offset as usize..], [0xff]);
        assert!(header.first_slice_in_pic && !header.no_output_of_prior_pics);
        assert_eq!((header.slice_type, header.is_output), (SLICE_B, false));
        assert_eq!((header.order_count_lsb, header.st_rps_bits), (6, 0));
        assert_eq!(header.short_term, sps.short_term_sets[1]);
        let long_term = |order_count_lsb, cycle, is_used| LongTermReference {
            order_count_lsb,
            msb_cycle: Some(cycle),
            is_used,
        };
        // The cycles add up, and start again after those of the SPS.
        let expected = [
            long_term(3, 1, true),
            long_term(5, 2, true),
            long_term(7, 3, false),
        ];
        assert_eq!(header.long_term, expected);
        assert_eq!(header.ref_counts, [3, 2]);
        assert_eq!(header.list_entries, [Some(vec![3, 0, 1]), None]);
        assert!(header.mvd_l1_zero && header.cabac_init);
        assert!(header.slice_temporal_mvp_enabled && !header.collocated_from_l0);
        assert_eq!(header.collocated_ref_idx, 1);
        assert!(header.slice_sao_luma && !header.slice_sao_chroma);
        assert_eq!(header.five_minus_max_num_merge_cand, 2);
        let deltas = [header.slice_qp_delta, header.slice_cb_qp_offset];
        assert_eq!(deltas, [-4, 2]);
        assert_eq!(header.slice_cr_qp_offset, -3);
        let deblocking = [header.slice_beta_offset_div2, header.slice_tc_offset_div2];
        assert_eq!(deblocking, [3, -2]);
        assert!(!header.slice_loop_filter_across_slices_enabled);

        let weights = header.weights.as_ref().expect("weights");
        assert_eq!(weights.luma_log2_denominator, 5);
        assert_eq!(weights.delta_chroma_log2_denominator, -1);
        let luma = |delta_luma, luma_offset| Weights {
            delta_luma,
            luma_offset,
            ..Weights::default()
        };
        // 128 + 30 - (128 * 19 >> 4), and 128 - 5 - 128.
        let first = Weights {
            delta_chroma: [3, 0],
            chroma_offset: [6, -5],
            ..Weights::default()
        };
        // Clipped to 8 bits at both ends.
        let second = Weights {
            delta_chroma: [-16, 0],
            chroma_offset: [127, -128],
            ..Weights::default()
        };
        assert_eq!(weights.lists[0], [luma(-7, 20), first, luma(1, -2)]);
        assert_eq!(weights.lists[1], [Weights::default(), second]);

        // A dependent segment has all of it, and only its own place.
        let place = format!("0{}1{:014b}", ue(0), 130);
        let nal = segment(1, &place);
        let dependent = parse_slice_header(&nal, &sps, &pps, Some(&header)).expect("reads");
        assert_eq!(nal[dependent.slice_data_byte_offset as usize..], [0xff]);
        assert!(dependent.dependent_slice_segment && !dependent.first_slice_in_pic);
        assert_eq!(dependent.slice_segment_address, 130);
        assert_eq!(dependent.weights, header.weights);
        assert_eq!(dependent.slice_qp_delta, header.slice_qp_delta);
        assert!(dependent.is_of_same_picture(&header));
        assert!(parse_slice_header(&nal, &sps, &pps, None).is_err());
    }

    #[test]
    fn a_slice_without_its_own_values_has_those_of_the_parameter_sets() {
        let (mut sps, mut pps) = full_sets();
        sps.long_term_ref_pics_present = false;
        pps.weighted_pred = true;
        pps.weighted_bipred = false;
        pps.lists_modification_present = false;
        // A P slice with a set of its own, and default counts.
        let explicit = ["0", "0", &plain_set()].concat();
        let start = ["1", &ue(0), &ue(SLICE_P), "1", "0110", &explicit].concat();
        let end = ["0", "11", "0", "0", &ue(0), &se(0), "00", "00", &ue(0)].concat();
        let qp = [&se(0), &se(0), &se(0), "0", "1"].concat();
        let bits = [&*start, &end, &qp].concat();
        let nal = segment(0, &bits);
        let header = parse_slice_header(&nal, &sps, &pps, None).expect("reads");
        assert_eq!(nal[header.slice_data_byte_offset as usize..], [0xff]);
        assert_eq!(header.short_term, sps.short_term_sets[1]);
        assert_eq!(header.st_rps_bits as usize, explicit.len() - 1);
        assert_eq!(header.ref_counts, [2, 0]);
        assert_eq!(header.list_entries, [None, None]);
        assert!(header.collocated_from_l0 && !header.mvd_l1_zero);
        let deblocking = [header.slice_beta_offset_div2, header.slice_tc_offset_div2];
        assert_eq!(deblocking, [-2, 4], "those of the PPS");
        assert!(header.slice_loop_filter_across_slices_enabled);
        let weights = header.weights.expect("weights");
        assert_eq!(weights.lists, [vec![Weights::default(); 2], vec![]]);
        // No weights in a B slice then.
        let bits = [
            &["1", &ue(0), &ue(SLICE_B), "1", "0110", &explicit].concat(),
            "0",
            "11",
        ];
        let end = ["0", "0", "0", &ue(0), &qp].concat();
        let nal = segment(0, &[&*bits.concat(), &end].concat());
        let header = parse_slice_header(&nal, &sps, &pps, None).expect("reads");
        assert_eq!((header.weights, header.ref_counts), (None, [2, 1]));

        // One picture to choose from, so the slice cannot change the order.
        pps.lists_modification_present = true;
        let one = ["0", "0", &ue(1), &ue(0), &ue(0), "1"].concat();
        let start = ["1", &ue(0), &ue(SLICE_B), "1", "0110", &one, "0", "11"].concat();
        let nal = segment(0, &[&*start, &end].concat());
        let header = parse_slice_header(&nal, &sps, &pps, None).expect("reads");
        assert_eq!(nal[header.slice_data_byte_offset as usize..], [0xff]);
        assert_eq!(header.list_entries, [None, None]);
        assert!(!header.mvd_l1_zero && !header.cabac_init);
    }

    /// Each row changes one part of the slices above.
    #[test]
    fn broken_slice_headers_are_malformed() {
        let (sps, pps) = full_sets();
        let read = |nal_type, bits: &str| {
            let nal = segment(nal_type, &[bits, &"1".repeat(400)].concat());
            match parse_slice_header(&nal, &sps, &pps, None) {
                Err(ParseError(message)) => message,
                other => panic!("{other:?}"),
            }
        };
        let start = ["1", &ue(0), &b_slice_references(), "1", "10"].concat();
        let after = |bits: &[&str]| [&*start, &bits.concat()].concat();
        let lists = after(&["1", &ue(2), &ue(1), "00", "1", "1", "0", &ue(0)]);
        let weights = |bits: &[&str]| [&*lists, &bits.concat()].concat();
        let set = |bits: &[&str]| {
            let bits = bits.concat();
            ["1", &ue(0), &ue(SLICE_B), "1", "0110", &bits].concat()
        };
        for (nal_type, bits, expected) in [
            // A random access point that refers to others.
            (
                21,
                ["1", "0", &ue(0), &ue(SLICE_P)].concat(),
                "random access",
            ),
            (1, ["1", &ue(0), &ue(3)].concat(), "slice_type"),
            (1, ["1", &ue(1)].concat(), "unknown PPS"),
            (
                1,
                format!("0{}0{:014b}", ue(0), 8320),
                "outside the picture",
            ),
            (1, set(&["1", "1", &ue(3)]), "num_long_term_sps"),
            (1, set(&["1", "1", &ue(0), &ue(33)]), "num_long_term_pics"),
            // Neither set names a picture that can be used.
            (
                1,
                set(&["1", "0", &ue(0), &ue(0), "0", "00", "0"]),
                "names none",
            ),
            (1, after(&["1", &ue(15)]), "reference count"),
            // List 1 has two pictures.
            (
                1,
                after(&["1", &ue(2), &ue(1), "00", "1", "1", "0", &ue(2)]),
                "collocated",
            ),
            (1, weights(&[&ue(8)]), "denominator"),
            (1, weights(&[&ue(5), &se(3)]), "denominator"),
            (1, weights(&[&ue(5), &se(-6)]), "denominator"),
            (
                1,
                weights(&[&ue(5), &se(0), "100000", &se(128)]),
                "weight or",
            ),
            (
                1,
                weights(&[&ue(5), &se(0), "100000", &se(0), &se(-129)]),
                "weight or",
            ),
            (
                1,
                weights(&[&ue(5), &se(0), "000100", &se(-129)]),
                "weight or",
            ),
            (
                1,
                weights(&[&ue(5), &se(0), "000100", &se(0), &se(512)]),
                "weight or",
            ),
            (1, weights(&[&ue(5), &se(0), "0000000000", &ue(5)]), "merge"),
        ] {
            let message = read(nal_type, &bits);
            assert!(message.contains(expected), "{message}, not {expected}");
        }

        // Numbers past the ends of tables whose sizes are no powers of two.
        let mut sps = sps;
        sps.short_term_sets.push(ShortTermSet::default());
        sps.long_term_pictures.push((1, true));
        for (bits, expected) in [
            (set(&["1", "11"]), "missing reference picture set"),
            (set(&["1", "01", &ue(1), &ue(0), "11"]), "missing long-term"),
            // Three candidates.
            (
                set(&[
                    "1",
                    "01",
                    &ue(1),
                    &ue(0),
                    "00",
                    "0",
                    "0",
                    "00",
                    "0",
                    "1",
                    "11",
                ]),
                "list entry",
            ),
        ] {
            let nal = segment(1, &[&*bits, &"1".repeat(400)].concat());
            let error = parse_slice_header(&nal, &sps, &pps, None).expect_err("broken");
            assert!(
                matches!(error, ParseError(message) if message.contains(expected)),
                "{error:?}, not {expected}"
            );
        }
    }

    // 2048x1040 with coding tree blocks of 16x16: 8320 of them. By x265, with one picture.
    const SPS_BIG: &[u8] = &[
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x78, 0xa0, 0x01, 0x00, 0x20, 0x04, 0x11, 0x65, 0x95, 0x9a, 0xaf, 0x2b, 0xc0,
        0x5a, 0x02, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x32, 0x10,
    ];
    const PPS_BIG: &[u8] = &[0x44, 0x01, 0xc1, 0x73, 0xd1, 0x89];

    /// A P slice of the picture above, whose order count is `lsb`.
    fn big_slice(sets: &(Sps, Pps), address: u32, lsb: u32) -> String {
        let (sps, pps) = sets;
        assert!(!pps.output_flag_present && !pps.lists_modification_present);
        assert!(!sps.long_term_ref_pics_present && !pps.cabac_init_present);
        let one = |is_there: bool, bits: &'static str| if is_there { bits } else { "" };
        let place = match address {
            0 => "1".to_owned() + &ue(0),
            _ => format!("0{}{address:014b}", ue(0)),
        };
        let bits = sps.log2_max_pic_order_cnt_lsb as usize;
        // One picture before this one.
        let set = [
            "0",
            one(!sps.short_term_sets.is_empty(), "0"),
            &ue(1),
            &ue(0),
            &ue(0),
            "1",
        ];
        let weights = match pps.weighted_pred {
            true => [&*ue(0), &se(0), "00"].concat(),
            false => String::new(),
        };
        [
            &place,
            &ue(SLICE_P),
            &format!("{lsb:0bits$b}"),
            &set.concat(),
            one(sps.sps_temporal_mvp_enabled, "0"),
            one(sps.sample_adaptive_offset_enabled, "11"),
            "1",
            &ue(0), // one picture in the list
            &weights,
            &ue(0),
            &se(0),
            one(pps.pps_slice_chroma_qp_offsets_present, "11"),
            one(pps.deblocking_filter_override_enabled, "0"),
            one(pps.pps_loop_filter_across_slices_enabled, "1"),
            one(pps.entropy_coding_sync_enabled || pps.tiles_enabled, "1"),
        ]
        .concat()
    }

    #[test]
    fn slices_that_do_not_make_one_hevc_picture_are_refused() {
        let mut sets = ParameterSets::default();
        for nal in [SPS_BIG, PPS_BIG] {
            sets.store(nal).expect("a parameter set");
        }
        let active = sets.active(0).expect("both");
        let slice = |address, lsb| segment(1, &big_slice(&active, address, lsb));
        let read = |slices: &[Vec<u8>]| {
            let nals: Vec<_> = slices.iter().map(Vec::as_slice).collect();
            sets.picture(&nals).map(|picture| picture.slices.len())
        };
        assert_eq!(read(&[slice(0, 5), slice(128, 5), slice(300, 5)]), Ok(3));
        // Slices of other layers are left out.
        let mut other = slice(128, 5);
        other[1] |= 8;
        assert_eq!(read(&[slice(0, 5), other]), Ok(1));

        let mut other_type = slice(128, 5);
        other_type[0] = 0;
        for slices in [
            vec![slice(128, 5)],
            vec![slice(0, 5), slice(0, 5)],
            vec![slice(0, 5), slice(300, 5), slice(128, 5)],
            vec![slice(0, 5), slice(128, 5), slice(128, 5)],
            vec![slice(0, 5), slice(128, 6)],
            vec![slice(0, 5), other_type],
        ] {
            let error = read(&slices);
            assert!(
                matches!(error, Err(ParseError(m)) if m.contains("another one")),
                "{error:?}"
            );
        }
        assert!(read(&[]).is_err());

        // Tiles are coded one after the other, so the second of two columns starts above the
        // end of the first one. Each place is there once still.
        let flags = [
            "0000000",
            &ue(0),
            &ue(0),
            &se(0),
            "000",
            &se(0),
            &se(0),
            "0000",
        ]
        .concat();
        let tiles = ["1", "0", &ue(1), &ue(0), "10"].concat();
        let pps = [&ue(0), &ue(0), &*flags, &tiles, "0000", &ue(0), "00", "1"].concat();
        let mut tiled = ParameterSets::default();
        for nal in [SPS_BIG, &[&[0x44, 0x01], &*pack(&pps)].concat()] {
            tiled.store(nal).expect("a parameter set");
        }
        let in_tiles = tiled.active(0).expect("both");
        assert!(in_tiles.1.tiles_enabled && in_tiles.1.num_tile_columns_minus1 == 1);
        let read_tiled = |addresses: &[u32]| {
            let slice = |&address: &u32| segment(1, &big_slice(&in_tiles, address, 5));
            let slices: Vec<_> = addresses.iter().map(slice).collect();
            let nals: Vec<_> = slices.iter().map(Vec::as_slice).collect();
            tiled.picture(&nals).map(|picture| picture.slices.len())
        };
        assert_eq!(read_tiled(&[0, 256, 64, 320]), Ok(4));
        assert!(read_tiled(&[0, 256, 64, 256]).is_err());

        // A header each, but no more than the buffers for them may take.
        let mut slices: Vec<_> = (0..8192).map(|address| slice(address, 5)).collect();
        assert_eq!(read(&slices), Ok(8192));
        slices.push(slice(8192, 5));
        assert!(matches!(read(&slices), Err(OutOfScope(_))));
    }

    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn slice_buffers_hold_lists_and_weights() {
        let (sps, pps) = full_sets();
        let nal = segment(1, &b_slice());
        let header = parse_slice_header(&nal, &sps, &pps, None).expect("reads");
        let mut slice = Slice { nal: &nal, header };
        let lists = [vec![3, 0, 1], vec![2, 4]];
        let buffer = build_slice_param(&slice, &lists, false).expect("fills");
        assert_eq!(buffer.RefPicList[0][..4], [3, 0, 1, 0xff]);
        assert_eq!(buffer.RefPicList[1][..3], [2, 4, 0xff]);
        // Bits 0 to 13 of `LongSliceFlags`: B slice, luma offset, vector difference, table,
        // and temporal vectors, which come from list 1. The type of a B slice is 0.
        assert_eq!(buffer.LongSliceFlags, 0b00_0111_0100_0000);
        assert_eq!(buffer.collocated_ref_idx, 1);
        assert_eq!(buffer.num_ref_idx_l0_active_minus1, 2);
        assert_eq!(buffer.num_ref_idx_l1_active_minus1, 1);
        assert_eq!(buffer.five_minus_max_num_merge_cand, 2);
        assert_eq!((buffer.slice_qp_delta, buffer.slice_cb_qp_offset), (-4, 2));
        assert_eq!(buffer.slice_cr_qp_offset, -3);
        assert_eq!(
            (buffer.slice_beta_offset_div2, buffer.slice_tc_offset_div2),
            (3, -2)
        );
        assert_eq!(buffer.luma_log2_weight_denom, 5);
        assert_eq!(buffer.delta_chroma_log2_weight_denom, -1);
        assert_eq!(buffer.delta_luma_weight_l0[..4], [-7, 0, 1, 0]);
        assert_eq!(buffer.luma_offset_l0[..4], [20, 0, -2, 0]);
        assert_eq!(buffer.delta_chroma_weight_l0[..3], [[0, 0], [3, 0], [0, 0]]);
        assert_eq!(buffer.ChromaOffsetL0[..3], [[0, 0], [6, -5], [0, 0]]);
        assert_eq!(buffer.delta_luma_weight_l1, [0; 15]);
        assert_eq!(buffer.luma_offset_l1, [0; 15]);
        assert_eq!(
            buffer.delta_chroma_weight_l1[..3],
            [[0, 0], [-16, 0], [0, 0]]
        );
        assert_eq!(buffer.ChromaOffsetL1[..3], [[0, 0], [127, -128], [0, 0]]);

        // The wider offsets take the place of those.
        let wide = extend_slice_param(buffer, &slice.header);
        assert_eq!(wide.base.luma_offset_l0, [0; 15]);
        assert_eq!(wide.base.ChromaOffsetL0, [[0; 2]; 15]);
        assert_eq!(wide.base.ChromaOffsetL1, [[0; 2]; 15]);
        assert_eq!(wide.base.delta_luma_weight_l0[0], -7);
        assert_eq!(wide.rext.luma_offset_l0[..3], [20, 0, -2]);
        assert_eq!(wide.rext.luma_offset_l1, [0; 15]);
        assert_eq!(wide.rext.ChromaOffsetL0[1], [6, -5]);
        assert_eq!(wide.rext.ChromaOffsetL1[1], [127, -128]);

        // The other bits, and no temporal vectors.
        let header = &mut slice.header;
        header.slice_type = SLICE_P;
        header.dependent_slice_segment = true;
        header.slice_sao_chroma = true;
        header.slice_deblocking_filter_disabled = true;
        header.collocated_from_l0 = true;
        header.slice_loop_filter_across_slices_enabled = true;
        header.slice_temporal_mvp_enabled = false;
        (header.mvd_l1_zero, header.cabac_init) = (false, false);
        let buffer = build_slice_param(&slice, &lists, true).expect("fills");
        assert_eq!(buffer.LongSliceFlags, 0b11_1000_1100_0111);
        assert_eq!(buffer.collocated_ref_idx, 0xff);
    }

    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn picture_buffers_hold_the_references_with_their_roles() {
        use crate::bitstream::dpb::HevcReference;

        let (mut sps, mut pps) = full_sets();
        sps.sps_max_dec_pic_buffering_minus1 = 5;
        pps.tiles_enabled = true;
        // 128 blocks in columns of 5, 100, and the rest, and 65 rows in halves.
        pps.num_tile_columns_minus1 = 2;
        pps.column_widths_minus1 = vec![4, 99];
        pps.num_tile_rows_minus1 = 1;
        pps.row_heights_minus1 = vec![31];
        let nal = segment(1, &b_slice());
        let mut header =
            parse_slice_header(&segment(1, &b_slice()), &sps, &full_sets().1, None).expect("reads");
        header.st_rps_bits = 17;
        let picture = Picture {
            sps,
            pps,
            slices: vec![Slice { nal: &nal, header }],
            nal_type: 1,
            temporal_id: 0,
        };
        let reference = |surface, order_count, is_long_term, role| HevcReference {
            surface,
            order_count,
            is_long_term,
            role,
        };
        let plan = HevcPlan {
            surfaces: 6,
            surface: 2,
            order_count: 38,
            references: vec![
                reference(4, 37, false, Role::Before),
                reference(0, 40, false, Role::After),
                reference(1, 3, true, Role::LongTerm),
                reference(3, 35, false, Role::Later),
                reference(5, 7, true, Role::Later),
            ],
            lists: Vec::new(),
        };
        let surfaces = [10, 11, 12, 13, 14, 15];
        let buffer = build_pic_param(&picture, &plan, &surfaces, false).expect("fills");
        let entry = |p: &sys::VAPictureHEVC| (p.picture_id, p.pic_order_cnt, p.flags);
        assert_eq!(entry(&buffer.CurrPic), (12, 38, 0));
        // `VA_PICTURE_HEVC_*`: long-term is 8, and the sets are 0x10, 0x20, and 0x40.
        let expected = [
            (14, 37, 0x10),
            (10, 40, 0x20),
            (11, 3, 0x48),
            (13, 35, 0),
            (15, 7, 8),
            (sys::VA_INVALID_SURFACE, 0, 1),
        ];
        assert_eq!(buffer.ReferenceFrames.each_ref().map(entry)[..6], expected);
        assert_eq!(buffer.sps_max_dec_pic_buffering_minus1, 5);
        assert_eq!(buffer.num_short_term_ref_pic_sets, 2);
        assert_eq!(buffer.num_long_term_ref_pic_sps, 2);
        assert_eq!(buffer.num_ref_idx_l0_default_active_minus1, 1);
        assert_eq!(buffer.st_rps_bits, 17);
        assert_eq!(buffer.column_width_minus1[..4], [4, 99, 22, 0]);
        assert_eq!(buffer.row_height_minus1[..3], [31, 32, 0]);
        // Not a random access point, and it can be reordered.
        assert_eq!(buffer.slice_parsing_fields >> 11, 0);
        assert_eq!(buffer.pic_fields >> 19, 0);
        // A surface that is not there, and tiles that do not fit.
        assert!(build_pic_param(&picture, &plan, &surfaces[..5], false).is_err());
        let mut picture = picture;
        for widths in [vec![4, 122], vec![127, 0], vec![u32::MAX, 0]] {
            picture.pps.column_widths_minus1 = widths;
            assert!(build_pic_param(&picture, &plan, &surfaces, false).is_err());
        }
    }
}
