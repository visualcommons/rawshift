//! HEVC still-picture header parsing shared by hardware backends — **safe
//! Rust only** (no `unsafe`; platform FFI stays in backend modules).
//!
//! ## Scope
//!
//! This parser covers exactly what a HEIF/HEIC still image is (ISO/IEC
//! 23008-12 §7.2: an IRAP intra picture, Main / Main 10 / Main Still
//! Picture / Main 4:2:2 10 profile):
//!
//! - IRAP slices only (`nal_unit_type` 16..=23: BLA/IDR/CRA), I-slice type,
//!   4:2:0 or monochrome chroma at 8 or 10 bits, and 4:2:2 at 10 bits.
//! - Multiple slice segments (including dependent segments), tiles,
//!   wavefronts, scaling lists, and, in 4:2:2, the range extensions are
//!   supported; SCC extensions and `separate_colour_plane_flag` are **not** —
//!   such streams fail with a clear `HwDecodeError::Unavailable` reason rather
//!   than decoding incorrectly.
//!
//! Structures parsed: the `hvcC` HEVCDecoderConfigurationRecord (ISO/IEC
//! 14496-15 §8.3.3.1), SPS/PPS NAL units (ITU-T H.265 §7.3.2), and slice
//! segment headers (§7.3.6) precisely far enough to fill VAAPI's
//! `VAPictureParameterBufferHEVC` + `VAIQMatrixBufferHEVC` +
//! `VASliceParameterBufferHEVC` long-format buffers, including `slice_data_byte_offset` (RBSP byte offset of
//! `slice_data()`) and the emulation-prevention-byte count VAAPI wants.

use super::bits::{BitReader, OutOfScope, PResult, ParseError, Rbsp, rbsp_from_nal_payload};
use crate::VideoSignal;
#[cfg(hwdec_backend = "vaapi")]
use crate::vaapi::sys;

// ── NAL classification ──────────────────────────────────────────────────────

pub const NAL_BLA_W_LP: u8 = 16;
pub const NAL_IDR_W_RADL: u8 = 19;
pub const NAL_IDR_N_LP: u8 = 20;
pub const NAL_RSV_IRAP_VCL23: u8 = 23;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;

/// Whether `nal_type` is an IRAP VCL type (16..=23) — the only coded-slice
/// types in still-picture scope.
pub fn is_irap(nal_type: u8) -> bool {
    (NAL_BLA_W_LP..=NAL_RSV_IRAP_VCL23).contains(&nal_type)
}

/// Whether `nal_type` is IDR (no POC / short-term RPS in the slice header).
pub fn is_idr(nal_type: u8) -> bool {
    nal_type == NAL_IDR_W_RADL || nal_type == NAL_IDR_N_LP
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
#[derive(Debug, Clone, Default)]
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
    pub sps_max_dec_pic_buffering_minus1: u8,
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
    pub num_short_term_ref_pic_sets: u8,
    /// NumDeltaPocs of each SPS short-term RPS (needed to parse a slice
    /// header's explicit `st_ref_pic_set`).
    pub num_delta_pocs: Vec<u32>,
    pub long_term_ref_pics_present: bool,
    pub num_long_term_ref_pics_sps: u32,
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

/// Parse one `st_ref_pic_set(stRpsIdx)` (H.265 §7.3.7), returning the
/// derived `NumDeltaPocs[stRpsIdx]`. `num_delta_pocs` holds the values for
/// all lower-indexed sets; `num_sets` is `num_short_term_ref_pic_sets`.
fn parse_st_ref_pic_set(
    r: &mut BitReader<'_>,
    st_rps_idx: u32,
    num_sets: u32,
    num_delta_pocs: &[u32],
) -> PResult<u32> {
    let inter_pred = if st_rps_idx != 0 { r.flag()? } else { false };
    if inter_pred {
        let delta_idx_minus1 = if st_rps_idx == num_sets { r.ue()? } else { 0 };
        let ref_idx = st_rps_idx
            .checked_sub(delta_idx_minus1 + 1)
            .ok_or(ParseError("st_ref_pic_set delta_idx out of range"))?;
        let _delta_rps_sign = r.bit()?;
        let _abs_delta_rps_minus1 = r.ue()?;
        let ref_num = *num_delta_pocs
            .get(ref_idx as usize)
            .ok_or(ParseError("st_ref_pic_set references an unparsed set"))?;
        let mut derived = 0u32;
        for _ in 0..=ref_num {
            let used_by_curr = r.flag()?;
            let use_delta = if used_by_curr { true } else { r.flag()? };
            if used_by_curr || use_delta {
                derived += 1;
            }
        }
        Ok(derived)
    } else {
        let num_negative = r.ue_max(16, "st_ref_pic_set num_negative_pics too large")?;
        let num_positive = r.ue_max(16, "st_ref_pic_set num_positive_pics too large")?;
        for _ in 0..num_negative + num_positive {
            let _delta_poc_minus1 = r.ue()?;
            let _used_by_curr = r.bit()?;
        }
        Ok(num_negative + num_positive)
    }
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

/// Read an SPS up to and including `bit_depth_chroma_minus8`, returning
/// `sps_max_sub_layers_minus1`.
fn read_sps_picture_format(r: &mut BitReader<'_>, sps: &mut Sps) -> PResult<u32> {
    let _vps_id = r.bits(4)?;
    let max_sub_layers_minus1 = r.bits(3)?;
    if max_sub_layers_minus1 > 6 {
        return Err(ParseError("SPS sps_max_sub_layers_minus1 out of range"));
    }
    let _temporal_id_nesting = r.bit()?;
    skip_profile_tier_level(r, max_sub_layers_minus1)?;

    sps.sps_id = r.ue_max(15, "SPS id out of range")?;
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
        let _max_num_reorder = r.ue()?;
        let _max_latency = r.ue()?;
        if i == max_sub_layers_minus1 {
            sps.sps_max_dec_pic_buffering_minus1 = max_dec_pic_buffering_minus1 as u8;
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
    sps.num_short_term_ref_pic_sets = num_sets as u8;
    for i in 0..num_sets {
        let n = parse_st_ref_pic_set(r, i, num_sets, &sps.num_delta_pocs)?;
        sps.num_delta_pocs.push(n);
    }

    sps.long_term_ref_pics_present = r.flag()?;
    if sps.long_term_ref_pics_present {
        sps.num_long_term_ref_pics_sps = r.ue_max(32, "SPS num_long_term out of range")?;
        for _ in 0..sps.num_long_term_ref_pics_sps {
            r.skip(sps.log2_max_pic_order_cnt_lsb as usize)?; // lt_ref_pic_poc_lsb_sps
            let _used_by_curr = r.bit()?;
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

    pps.pps_id = r.ue_max(63, "PPS id out of range")?;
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

/// The parsed slice-segment-header values VAAPI's long-format slice
/// parameter buffer needs (H.265 §7.3.6.1, I-slices only).
#[derive(Debug, Clone, Default)]
pub struct SliceHeader {
    pub first_slice_in_pic: bool,
    pub dependent_slice_segment: bool,
    pub slice_segment_address: u32,
    pub pps_id: u32,
    /// Always 2 (I) in still-picture scope.
    pub slice_type: u32,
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
    /// Bits of an explicit `st_ref_pic_set` carried by this (CRA) slice
    /// header — VAAPI's `st_rps_bits`.
    pub st_rps_bits: u32,
    /// VAAPI `slice_data_byte_offset`: bytes from the start of the NAL unit
    /// (header included) to `slice_data()`, counted on the de-escaped RBSP.
    pub slice_data_byte_offset: u32,
    /// Emulation-prevention bytes within the slice header span.
    pub num_emu_prevn_bytes: u32,
}

/// Parse the slice segment header of an IRAP I-slice NAL.
// Fields are assigned in the spec's exact syntax order (see parse_pps).
#[allow(clippy::field_reassign_with_default)]
pub fn parse_slice_header(nal: &[u8], sps: &Sps, pps: &Pps) -> PResult<SliceHeader> {
    let nut = nal_type(nal)?;
    if !is_irap(nut) {
        return Err(OutOfScope(
            "HEVC non-IRAP coded slice is outside the still-picture scope",
        ));
    }
    if nal.len() < 3 {
        return Err(ParseError("slice NAL too short"));
    }
    let rbsp: Rbsp = rbsp_from_nal_payload(&nal[2..]);
    let r = &mut BitReader::new(&rbsp.data);
    let mut sh = SliceHeader::default();

    sh.first_slice_in_pic = r.flag()?;
    // IRAP (16..=23): no_output_of_prior_pics_flag.
    let _no_output_of_prior_pics = r.bit()?;
    sh.pps_id = r.ue_max(63, "slice pps id out of range")?;
    if sh.pps_id != pps.pps_id {
        return Err(ParseError("slice references an unknown PPS"));
    }

    if !sh.first_slice_in_pic {
        if pps.dependent_slice_segments_enabled {
            sh.dependent_slice_segment = r.flag()?;
        }
        let (_, _, pic_size_in_ctbs) = sps.pic_size_in_ctbs();
        let addr_bits = ceil_log2(pic_size_in_ctbs);
        sh.slice_segment_address = r.bits(addr_bits)?;
    }

    if !sh.dependent_slice_segment {
        r.skip(usize::from(pps.num_extra_slice_header_bits))?;
        sh.slice_type = r.ue_max(2, "slice_type out of range")?;
        if sh.slice_type != 2 {
            return Err(OutOfScope(
                "HEVC non-I slice is outside the still-picture scope",
            ));
        }
        if pps.output_flag_present {
            let _pic_output_flag = r.bit()?;
        }
        // separate_colour_plane_flag was rejected at SPS parse, so no
        // colour_plane_id here.
        if !is_idr(nut) {
            // CRA/BLA: POC lsb + short-term RPS.
            r.skip(sps.log2_max_pic_order_cnt_lsb as usize)?;
            let sps_rps = r.flag()?;
            if !sps_rps {
                let start = r.bit_pos();
                parse_st_ref_pic_set(
                    r,
                    u32::from(sps.num_short_term_ref_pic_sets),
                    u32::from(sps.num_short_term_ref_pic_sets),
                    &sps.num_delta_pocs,
                )?;
                sh.st_rps_bits = (r.bit_pos() - start) as u32;
            } else if sps.num_short_term_ref_pic_sets > 1 {
                r.skip(ceil_log2(u32::from(sps.num_short_term_ref_pic_sets)) as usize)?;
            }
            if sps.long_term_ref_pics_present {
                let num_long_term_sps = if sps.num_long_term_ref_pics_sps > 0 {
                    r.ue_max(sps.num_long_term_ref_pics_sps, "num_long_term_sps")?
                } else {
                    0
                };
                let num_long_term_pics = r.ue_max(32, "num_long_term_pics")?;
                for i in 0..num_long_term_sps + num_long_term_pics {
                    if i < num_long_term_sps {
                        if sps.num_long_term_ref_pics_sps > 1 {
                            r.skip(ceil_log2(sps.num_long_term_ref_pics_sps) as usize)?;
                        }
                    } else {
                        r.skip(sps.log2_max_pic_order_cnt_lsb as usize)?; // poc_lsb_lt
                        let _used_by_curr_pic_lt = r.bit()?;
                    }
                    if r.flag()? {
                        // delta_poc_msb_present_flag
                        let _delta_poc_msb_cycle_lt = r.ue()?;
                    }
                }
            }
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
        // slice_type == I: no reference-list / prediction-weight syntax.
        sh.slice_qp_delta = clip_i8(r.se()?, "slice_qp_delta out of range")?;
        if pps.pps_slice_chroma_qp_offsets_present {
            sh.slice_cb_qp_offset = clip_i8(r.se()?, "slice_cb_qp_offset")?;
            sh.slice_cr_qp_offset = clip_i8(r.se()?, "slice_cr_qp_offset")?;
        }
        if pps.range_extension.chroma_qp_offset_list_enabled {
            sh.cu_chroma_qp_offset_enabled = r.flag()?;
        }
        let mut deblocking_override = false;
        if pps.deblocking_filter_control_present {
            if pps.deblocking_filter_override_enabled {
                deblocking_override = r.flag()?;
            }
            if deblocking_override {
                sh.slice_deblocking_filter_disabled = r.flag()?;
                if !sh.slice_deblocking_filter_disabled {
                    sh.slice_beta_offset_div2 = clip_i8(r.se()?, "slice_beta_offset")?;
                    sh.slice_tc_offset_div2 = clip_i8(r.se()?, "slice_tc_offset")?;
                }
            } else {
                sh.slice_deblocking_filter_disabled = pps.pps_deblocking_filter_disabled;
            }
        }
        sh.slice_loop_filter_across_slices_enabled = pps.pps_loop_filter_across_slices_enabled;
        if pps.pps_loop_filter_across_slices_enabled
            && (sh.slice_sao_luma || sh.slice_sao_chroma || !sh.slice_deblocking_filter_disabled)
        {
            sh.slice_loop_filter_across_slices_enabled = r.flag()?;
        }
    }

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

/// `Ceil(Log2(x))` for `x >= 1`.
fn ceil_log2(x: u32) -> u32 {
    if x <= 1 {
        0
    } else {
        32 - (x - 1).leading_zeros()
    }
}

// ── VAAPI buffer construction ───────────────────────────────────────────────

/// Uniform tile partition of `total` CTBs into `count` parts, as the
/// `minus1` sizes VAAPI wants (H.265 §6.5.1 derivation).
#[cfg(hwdec_backend = "vaapi")]
fn uniform_partition_minus1(total: u32, count: u32) -> Vec<u16> {
    (0..count)
        .map(|i| (((i + 1) * total) / count - (i * total) / count - 1) as u16)
        .collect()
}

/// Fill `VAPictureParameterBufferHEVC` for a still picture decoded into
/// `surface`. `nut` is the slice NAL type; `st_rps_bits` comes from the
/// first independent slice header.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_pic_param(
    sps: &Sps,
    pps: &Pps,
    nut: u8,
    st_rps_bits: u32,
    surface: sys::VASurfaceID,
) -> PResult<sys::VAPictureParameterBufferHEVC> {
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
    set(19, true); // NoPicReorderingFlag: single still picture
    set(20, true); // NoBiPredFlag: intra only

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
    set(11, (16..=21).contains(&nut)); // RapPicFlag
    set(12, is_idr(nut)); // IdrPicFlag
    set(13, true); // IntraPicFlag

    let mut column_width_minus1 = [0u16; 19];
    let mut row_height_minus1 = [0u16; 21];
    if pps.tiles_enabled {
        let cols = u32::from(pps.num_tile_columns_minus1) + 1;
        let rows = u32::from(pps.num_tile_rows_minus1) + 1;
        if pps.uniform_spacing {
            for (i, w) in uniform_partition_minus1(ctbs_w, cols).iter().enumerate() {
                column_width_minus1[i] = *w;
            }
            for (i, h) in uniform_partition_minus1(ctbs_h, rows).iter().enumerate() {
                row_height_minus1[i] = *h;
            }
        } else {
            let mut used_w = 0u32;
            for (i, w) in pps.column_widths_minus1.iter().enumerate() {
                column_width_minus1[i] = *w as u16;
                used_w += w + 1;
            }
            column_width_minus1[pps.column_widths_minus1.len()] = ctbs_w
                .checked_sub(used_w + 1)
                .ok_or(ParseError("tile column widths exceed the picture"))?
                as u16;
            let mut used_h = 0u32;
            for (i, h) in pps.row_heights_minus1.iter().enumerate() {
                row_height_minus1[i] = *h as u16;
                used_h += h + 1;
            }
            row_height_minus1[pps.row_heights_minus1.len()] = ctbs_h
                .checked_sub(used_h + 1)
                .ok_or(ParseError("tile row heights exceed the picture"))?
                as u16;
        }
    }

    Ok(sys::VAPictureParameterBufferHEVC {
        CurrPic: sys::VAPictureHEVC {
            picture_id: surface,
            pic_order_cnt: 0,
            flags: 0,
            va_reserved: [0; sys::VA_PADDING_LOW],
        },
        ReferenceFrames: [sys::VAPictureHEVC::invalid(); 15],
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
        num_short_term_ref_pic_sets: sps.num_short_term_ref_pic_sets,
        num_long_term_ref_pic_sps: sps.num_long_term_ref_pics_sps as u8,
        num_ref_idx_l0_default_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_default_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
        pps_beta_offset_div2: pps.pps_beta_offset_div2,
        pps_tc_offset_div2: pps.pps_tc_offset_div2,
        num_extra_slice_header_bits: pps.num_extra_slice_header_bits,
        st_rps_bits,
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
    base: sys::VASliceParameterBufferHEVC,
    sh: &SliceHeader,
) -> sys::VASliceParameterBufferHEVCExtension {
    sys::VASliceParameterBufferHEVCExtension {
        base,
        rext: sys::VASliceParameterBufferHEVCRext {
            // Weighted prediction, which I slices do not have.
            luma_offset_l0: [0; 15],
            ChromaOffsetL0: [[0; 2]; 15],
            luma_offset_l1: [0; 15],
            ChromaOffsetL1: [[0; 2]; 15],
            slice_ext_flags: u32::from(sh.cu_chroma_qp_offset_enabled),
            slice_act_y_qp_offset: 0,
            slice_act_cb_qp_offset: 0,
            slice_act_cr_qp_offset: 0,
            padding: 0,
        },
    }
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

/// Fill `VASliceParameterBufferHEVC` for one coded slice NAL of
/// `slice_data_size` bytes at offset 0 of its own data buffer.
#[cfg(hwdec_backend = "vaapi")]
pub fn build_slice_param(
    sh: &SliceHeader,
    pps: &Pps,
    slice_data_size: u32,
    last_slice_of_pic: bool,
) -> sys::VASliceParameterBufferHEVC {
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
    set(8, false); // mvd_l1_zero_flag: N/A for I slices
    set(9, false); // cabac_init_flag: not present in I slices
    set(10, sh.slice_temporal_mvp_enabled);
    set(11, sh.slice_deblocking_filter_disabled);
    set(12, false); // collocated_from_l0_flag
    set(13, sh.slice_loop_filter_across_slices_enabled);

    sys::VASliceParameterBufferHEVC {
        slice_data_size,
        slice_data_offset: 0,
        slice_data_flag: sys::VA_SLICE_DATA_FLAG_ALL,
        slice_data_byte_offset: sh.slice_data_byte_offset,
        slice_segment_address: sh.slice_segment_address,
        RefPicList: [[0xff; 15]; 2],
        LongSliceFlags: flags,
        collocated_ref_idx: 0xff,
        num_ref_idx_l0_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
        slice_qp_delta: sh.slice_qp_delta,
        slice_cb_qp_offset: sh.slice_cb_qp_offset,
        slice_cr_qp_offset: sh.slice_cr_qp_offset,
        slice_beta_offset_div2: sh.slice_beta_offset_div2,
        slice_tc_offset_div2: sh.slice_tc_offset_div2,
        luma_log2_weight_denom: 0,
        delta_chroma_log2_weight_denom: 0,
        delta_luma_weight_l0: [0; 15],
        luma_offset_l0: [0; 15],
        delta_chroma_weight_l0: [[0; 2]; 15],
        ChromaOffsetL0: [[0; 2]; 15],
        delta_luma_weight_l1: [0; 15],
        luma_offset_l1: [0; 15],
        delta_chroma_weight_l1: [[0; 2]; 15],
        ChromaOffsetL1: [[0; 2]; 15],
        five_minus_max_num_merge_cand: 0,
        num_entry_point_offsets: sh.num_entry_point_offsets as u16,
        entry_offset_to_subset_array: 0,
        slice_data_num_emu_prevn_bytes: sh.num_emu_prevn_bytes as u16,
        va_reserved: [0; sys::VA_PADDING_LOW - 2],
    }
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
        assert_eq!(sps.num_short_term_ref_pic_sets, 0);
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
        let slice = parse_slice_header(SLICE_422_10, &sps, &pps).unwrap();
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
        let slice = parse_slice_header(SLICE_422_10_EXTENDED, &sps, &pps).unwrap();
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

    /// The bit positions are those of the fields in `va_dec_hevc.h`.
    #[cfg(hwdec_backend = "vaapi")]
    #[test]
    fn extended_buffers_hold_the_range_extensions() {
        let sps = parse_sps(SPS_422_10_EXTENDED).unwrap();
        let pps = parse_pps(PPS_422_10_EXTENDED).unwrap();
        let slice = parse_slice_header(SLICE_422_10_EXTENDED, &sps, &pps).unwrap();
        let base = build_pic_param(&sps, &pps, NAL_IDR_N_LP, 0, 7).unwrap();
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

        let base = build_slice_param(&slice, &pps, 99, true);
        let extended = extend_slice_param(base, &slice);
        assert_eq!(extended.base.slice_data_size, 99);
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
        let pic = build_pic_param(&sps, &pps, NAL_IDR_N_LP, 0, 7).unwrap();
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

        let pic = build_pic_param(&sps, &pps, NAL_IDR_N_LP, 0, 7).unwrap();
        assert_ne!(pic.pic_fields & (1 << 4), 0, "scaling_list_enabled_flag");
        // Without scaling lists there is no such buffer.
        let sps = parse_sps(SPS_64X64_X265).unwrap();
        assert!(build_iq_matrix(&sps, &pps).is_none());
        let pic = build_pic_param(&sps, &pps, NAL_IDR_N_LP, 0, 7).unwrap();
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
        let pps = Pps::default();
        let param = build_slice_param(&sh, &pps, 123, true);
        assert_eq!(param.slice_data_size, 123);
        assert_eq!(param.LongSliceFlags & 1, 1, "LastSliceOfPic");
        assert_eq!((param.LongSliceFlags >> 2) & 0x3, 2, "slice_type I");
        assert_eq!(param.slice_data_byte_offset, 7);
        assert!(param.RefPicList.iter().flatten().all(|&i| i == 0xff));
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
}
