//! Lossless JPEG (LJPEG) Decoder
//!
//! This module implements a decoder for Lossless JPEG (ITU-T T.81 Annex H, SOF3:
//! lossless, Huffman) as RAW files use it. Cameras differ in what the components
//! of a stream stand for: [`LjpegDecoder::decode`] places them as Sony ARW does,
//! and [`LjpegDecoder::decode_samples`] returns them in stream order, for formats
//! such as Canon CR2 that lay them out along a row.
//!
//! Lossless JPEG uses spatial prediction rather than DCT, making it fundamentally
//! different from standard JPEG. The predictor modes are:
//! - Mode 1: Ra (left neighbor)
//! - Mode 2: Rb (above neighbor)
//! - Mode 3: Rc (upper-left neighbor)
//! - Mode 4: Ra + Rb - Rc
//! - Mode 5: Ra + (Rb - Rc) / 2
//! - Mode 6: Rb + (Ra - Rc) / 2
//! - Mode 7: (Ra + Rb) / 2

pub mod bit_pump;

use rawshift_image_core::{FormatError, RawError, RawResult};

/// JPEG Markers
#[allow(dead_code)]
mod markers {
    pub const SOI: u16 = 0xFFD8; // Start of Image
    pub const EOI: u16 = 0xFFD9; // End of Image
    pub const SOF3: u16 = 0xFFC3; // Lossless, Huffman
    pub const DHT: u16 = 0xFFC4; // Define Huffman Table
    pub const SOS: u16 = 0xFFDA; // Start of Scan
    pub const DRI: u16 = 0xFFDD; // Define Restart Interval
    pub const RST0: u16 = 0xFFD0; // Restart marker 0
    pub const RST7: u16 = 0xFFD7; // Restart marker 7
    pub const APP0: u16 = 0xFFE0; // Application marker 0
    pub const APP15: u16 = 0xFFEF; // Application marker 15
    pub const COM: u16 = 0xFFFE; // Comment
}

fn malformed(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Decompression(message.into()))
}

/// The marker segment at the start of `data`, with its two length bytes.
fn segment(data: &[u8]) -> RawResult<&[u8]> {
    data.first_chunk::<2>()
        .map(|&length| usize::from(u16::from_be_bytes(length)))
        .filter(|&length| length >= 2)
        .and_then(|length| data.get(..length))
        .ok_or_else(|| malformed("truncated marker segment"))
}

/// Refuses a `scan` too short for `width` x `height` samples. Every sample takes
/// at least one bit, so this bounds the output by the length of the stream.
fn check_scan_length(scan: &[u8], width: u64, height: u64) -> RawResult<()> {
    if u128::from(width) * u128::from(height) > scan.len() as u128 * 8 {
        return Err(malformed("scan is too short for its frame"));
    }
    Ok(())
}

/// Component information from SOF marker
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct Component {
    pub id: u8,
    pub h_samp: u8, // Horizontal sampling factor
    pub v_samp: u8, // Vertical sampling factor
    pub quant_table: u8,
    pub dc_table: u8, // DC Huffman table index (set from SOS)
}

/// Frame information from SOF3 marker
#[derive(Debug, Clone, Default)]
pub struct FrameInfo {
    pub precision: u8, // Bits per sample (typically 12-16 for raw)
    pub height: u16,   // May be dummy value, real from TIFF
    pub width: u16,    // May be dummy value, real from TIFF
    pub components: Vec<Component>,
}

/// Huffman table
#[derive(Debug, Clone)]
pub struct HuffmanTable {
    /// Number of codes of each length (1-16 bits)
    pub bits: [u8; 17],
    /// Symbol values
    pub huffval: Vec<u8>,
    /// Lookup table for fast decoding: (value, bits_consumed)
    /// Index is the next 16 bits of input
    pub lookup: Vec<(i32, u8)>,
    /// Maximum code value for each bit length
    pub maxcode: [i32; 18],
    /// Minimum code value for each bit length
    pub mincode: [i32; 17],
    /// Index into huffval for each bit length
    pub valptr: [i32; 17],
}

impl Default for HuffmanTable {
    fn default() -> Self {
        Self {
            bits: [0; 17],
            huffval: Vec::new(),
            lookup: Vec::new(),
            maxcode: [-1; 18],
            mincode: [0; 17],
            valptr: [0; 17],
        }
    }
}

impl HuffmanTable {
    /// Build the decoding tables from the bits and huffval arrays
    pub fn build_tables(&mut self) {
        // Build maxcode, mincode, valptr tables per JPEG spec
        let mut code = 0i32;
        let mut si = 1usize;
        let mut j = 0usize;

        while si <= 16 {
            if self.bits[si] == 0 {
                self.maxcode[si] = -1;
            } else {
                self.valptr[si] = j as i32;
                self.mincode[si] = code;
                code += self.bits[si] as i32;
                self.maxcode[si] = code - 1;
                j += self.bits[si] as usize;
            }
            code <<= 1;
            si += 1;
        }
        self.maxcode[17] = 0x7FFFFFFF; // Sentinel

        // Build fast lookup table (8-bit for speed)
        self.lookup = vec![(0, 0); 256];
        let mut code = 0u32;
        let mut idx = 0usize;

        for bits in 1..=8 {
            for _ in 0..self.bits[bits] {
                if idx < self.huffval.len() {
                    let symbol = self.huffval[idx] as i32;
                    // Fill all lookup entries that match this code
                    let fill_bits = 8 - bits;
                    let fill_count = 1 << fill_bits;
                    let base = (code << fill_bits) as usize;
                    for f in 0..fill_count {
                        if base + f < 256 {
                            self.lookup[base + f] = (symbol, bits as u8);
                        }
                    }
                    idx += 1;
                }
                code += 1;
            }
            code <<= 1;
        }
    }
}

// Re-export BitPump for external use
pub use crate::bit_pump::BitPump;

/// Lossless JPEG Decoder.
///
/// Decodes lossless JPEG data (ITU-T T.81 Annex H / SOF3),
/// commonly used in camera raw files like Sony ARW.
///
/// # Construction
///
/// Use the builder pattern for cleaner construction:
/// ```ignore
/// let pixels = LjpegDecoder::builder()
///     .dimensions(6000, 4000)
///     .build()
///     .decode(&data)?;
/// ```
///
/// Or the traditional methods for backward compatibility:
/// ```ignore
/// let mut decoder = LjpegDecoder::new();
/// decoder.set_dimensions(6000, 4000);
/// let pixels = decoder.decode(&data)?;
/// ```
pub struct LjpegDecoder {
    frame: FrameInfo,
    huffman_dc: [HuffmanTable; 4],
    restart_interval: u16,
    predictor: u8,
    point_transform: u8,
    /// Real dimensions (from TIFF metadata, overrides JPEG header)
    real_width: Option<u32>,
    real_height: Option<u32>,
}

/// Builder for [`LjpegDecoder`].
///
/// Provides a fluent API for constructing an LJPEG decoder.
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct LjpegDecoderBuilder {
    width: Option<u32>,
    height: Option<u32>,
}

#[allow(dead_code)]
impl LjpegDecoderBuilder {
    /// Create a new builder with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the output dimensions.
    ///
    /// These override any dimensions specified in the JPEG header.
    /// Required when decoding Sony ARW files that have placeholder dimensions.
    #[must_use]
    pub fn dimensions(mut self, width: u32, height: u32) -> Self {
        self.width = Some(width);
        self.height = Some(height);
        self
    }

    /// Build the decoder.
    #[must_use]
    pub fn build(self) -> LjpegDecoder {
        let mut decoder = LjpegDecoder::new();
        if let (Some(w), Some(h)) = (self.width, self.height) {
            decoder.set_dimensions(w, h);
        }
        decoder
    }

    /// Build the decoder and immediately decode the provided data.
    ///
    /// Convenience method equivalent to `builder.build().decode(data)`.
    pub fn decode(self, data: &[u8]) -> RawResult<Vec<u16>> {
        self.build().decode(data)
    }
}

impl LjpegDecoder {
    /// Create a new decoder with default settings.
    pub fn new() -> Self {
        Self {
            frame: FrameInfo::default(),
            huffman_dc: [
                HuffmanTable::default(),
                HuffmanTable::default(),
                HuffmanTable::default(),
                HuffmanTable::default(),
            ],
            restart_interval: 0,
            predictor: 1,
            point_transform: 0,
            real_width: None,
            real_height: None,
        }
    }

    /// Create a builder for configuring a new decoder.
    #[allow(dead_code)]
    pub fn builder() -> LjpegDecoderBuilder {
        LjpegDecoderBuilder::new()
    }

    /// Set real dimensions from TIFF metadata (Sony uses dummy values in JPEG header).
    pub fn set_dimensions(&mut self, width: u32, height: u32) {
        self.real_width = Some(width);
        self.real_height = Some(height);
    }

    /// Get the frame information (parsed from JPEG header).
    #[allow(dead_code)]
    pub fn frame_info(&self) -> &FrameInfo {
        &self.frame
    }

    /// Decodes a stream laid out as Sony's: one component fills the image row by
    /// row, and four components are the pixels of a 2x2 block.
    ///
    /// The output has the size given to [`set_dimensions`](Self::set_dimensions),
    /// or the size of the JPEG frame without one. For a stream whose components
    /// are neighbouring pixels of a row, use
    /// [`decode_samples`](Self::decode_samples).
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for a component count other than one and four,
    /// and [`RawError::Format`] for malformed headers or a scan that uses a
    /// difference category above 16. A stream too short for the output size is
    /// refused before memory is reserved for it.
    pub fn decode(&mut self, data: &[u8]) -> RawResult<Vec<u16>> {
        let scan = self.parse_headers(data)?;
        self.decode_scan(scan)
    }

    /// Decodes the samples in the order the stream codes them: line by line, and
    /// within a line one sample of each component in turn.
    ///
    /// The output holds `width x components x height` samples of the JPEG frame,
    /// and ignores [`set_dimensions`](Self::set_dimensions). Prediction follows
    /// ITU-T T.81 Annex H, each component from its own samples.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for subsampled components and restart
    /// intervals, and [`RawError::Format`] for a malformed or truncated stream.
    /// A stream too short for the frame it declares is refused before memory is
    /// reserved for that frame.
    pub fn decode_samples(&mut self, data: &[u8]) -> RawResult<Vec<u16>> {
        let scan = self.parse_headers(data)?;
        let frame = &self.frame;
        let count = frame.components.len();
        if frame
            .components
            .iter()
            .any(|component| (component.h_samp, component.v_samp) != (1, 1))
        {
            return Err(RawError::Unsupported(
                "lossless JPEG with subsampled components".into(),
            ));
        }
        if self.restart_interval != 0 {
            return Err(RawError::Unsupported(
                "lossless JPEG with restart intervals".into(),
            ));
        }
        if !(1..=7).contains(&self.predictor) {
            return Err(malformed(format!("invalid predictor {}", self.predictor)));
        }
        let line = usize::from(frame.width) * count;
        let height = usize::from(frame.height);
        if line == 0 || height == 0 {
            return Err(malformed("empty frame"));
        }
        check_scan_length(scan, line as u64, height as u64)?;

        let tables = frame
            .components
            .iter()
            .map(|component| self.huffman_dc.get(usize::from(component.dc_table)))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| malformed("invalid Huffman table selector"))?;
        let initial = 1i32 << (frame.precision - self.point_transform - 1);
        let mut pump = BitPump::new(scan);
        let mut output = vec![0u16; line * height];

        for y in 0..height {
            let (above, rest) = output.split_at_mut(y * line);
            let row = &mut rest[..line];
            let above = y.checked_sub(1).map(|previous| &above[previous * line..]);
            for x in (0..line).step_by(count) {
                for (c, table) in tables.iter().enumerate() {
                    let i = x + c;
                    let left = x.checked_sub(count).map(|start| i32::from(row[start + c]));
                    let predicted = match (left, above) {
                        (None, None) => initial,
                        (Some(ra), None) => ra,
                        (None, Some(above)) => i32::from(above[i]),
                        (Some(ra), Some(above)) => {
                            self.predict(ra, i32::from(above[i]), i32::from(above[i - count]))
                        }
                    };
                    let diff = self.decode_difference(&mut pump, table)?;
                    // The sum is taken modulo 2^16 (T.81 H.1.2.1).
                    row[i] = (predicted + diff) as u16;
                }
            }
            if pump.overrun() {
                return Err(malformed("scan ends before its frame is complete"));
            }
        }

        if self.point_transform > 0 {
            for sample in &mut output {
                *sample <<= self.point_transform;
            }
        }
        Ok(output)
    }

    /// Reads the frame header of a lossless JPEG stream, decoding nothing.
    ///
    /// `data` may end anywhere after the frame header.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for a JPEG that is not lossless, and
    /// [`RawError::Format`] when no frame header is found.
    pub fn read_frame(data: &[u8]) -> RawResult<FrameInfo> {
        let mut decoder = Self::new();
        decoder.parse_markers(data, true)?;
        Ok(decoder.frame)
    }

    /// Parses every marker up to the scan, and returns the entropy-coded data.
    fn parse_headers<'a>(&mut self, data: &'a [u8]) -> RawResult<&'a [u8]> {
        let start = self.parse_markers(data, false)?;
        if self.frame.components.is_empty() {
            return Err(malformed("scan without a frame header"));
        }
        if self.point_transform >= self.frame.precision {
            return Err(malformed("point transform exceeds the precision"));
        }
        let scan = &data[start..];
        // The scan runs to the next marker, other than a restart marker.
        let end = scan
            .windows(2)
            .position(|pair| pair[0] == 0xFF && !matches!(pair[1], 0x00 | 0xD0..=0xD7))
            .unwrap_or(scan.len());
        Ok(&scan[..end])
    }

    /// Parses markers up to the frame header if `frame_only`, or else up to the
    /// scan, and returns the position after the last one.
    fn parse_markers(&mut self, data: &[u8], frame_only: bool) -> RawResult<usize> {
        if !data.starts_with(&[0xFF, 0xD8]) {
            return Err(malformed("Missing JPEG SOI marker"));
        }
        let mut pos = 2;
        let mut has_frame = false;
        while let Some(&[first, second]) = data.get(pos..pos + 2) {
            if first != 0xFF || second == 0xFF {
                pos += 1;
                continue;
            }
            pos += 2;
            let marker = u16::from_be_bytes([first, second]);
            if marker == markers::EOI {
                break;
            }
            let segment = segment(&data[pos..])?;
            pos += segment.len();
            match marker {
                markers::SOF3 => {
                    // `read_frame` stops at the first header, so a second one
                    // would decode to another size than callers checked.
                    if std::mem::replace(&mut has_frame, true) {
                        return Err(malformed("more than one frame header"));
                    }
                    self.parse_sof3(segment)?;
                    if frame_only {
                        return Ok(pos);
                    }
                }
                markers::DHT => self.parse_dht(segment)?,
                markers::DRI => {
                    if let Some(&[high, low]) = segment.get(2..4) {
                        self.restart_interval = u16::from_be_bytes([high, low]);
                    }
                }
                markers::SOS => {
                    self.parse_sos(segment)?;
                    return Ok(pos);
                }
                // The other frame headers. JPG (C8) and DAC (CC) are not ones.
                0xFFC0..=0xFFCF if !matches!(marker, 0xFFC8 | 0xFFCC) => {
                    return Err(RawError::Unsupported(format!(
                        "JPEG process SOF{} is not lossless Huffman",
                        marker & 0x0F
                    )));
                }
                // APPn, comments, and anything else that carries a length.
                _ => {}
            }
        }
        Err(malformed("stream ends before its image data"))
    }

    /// Parse SOF3 (Start of Frame, Lossless)
    fn parse_sof3(&mut self, data: &[u8]) -> RawResult<()> {
        if data.len() < 8 {
            return Err(RawError::Format(FormatError::Decompression(
                "SOF3 too short".into(),
            )));
        }

        self.frame.precision = data[2];
        if !(2..=16).contains(&self.frame.precision) {
            return Err(malformed(format!(
                "invalid precision {}",
                self.frame.precision
            )));
        }
        self.frame.height = u16::from_be_bytes([data[3], data[4]]);
        self.frame.width = u16::from_be_bytes([data[5], data[6]]);
        let num_components = data[7] as usize;

        if data.len() < 8 + num_components * 3 {
            return Err(RawError::Format(FormatError::Decompression(
                "SOF3 component data too short".into(),
            )));
        }

        self.frame.components.clear();
        for i in 0..num_components {
            let offset = 8 + i * 3;
            let comp = Component {
                id: data[offset],
                h_samp: (data[offset + 1] >> 4) & 0x0F,
                v_samp: data[offset + 1] & 0x0F,
                quant_table: data[offset + 2],
                dc_table: 0, // Set later from SOS
            };
            self.frame.components.push(comp);
        }

        Ok(())
    }

    /// Parse DHT (Define Huffman Table)
    fn parse_dht(&mut self, data: &[u8]) -> RawResult<()> {
        let len = u16::from_be_bytes([data[0], data[1]]) as usize;
        let mut pos = 2;

        while pos < len {
            let info = data[pos];
            let table_class = (info >> 4) & 0x0F; // 0 = DC, 1 = AC (not used in lossless)
            let table_id = (info & 0x0F) as usize;
            pos += 1;

            if table_id >= 4 {
                return Err(RawError::Format(FormatError::Decompression(format!(
                    "Invalid Huffman table ID: {}",
                    table_id
                ))));
            }

            // Read BITS (number of codes of each length 1-16)
            let mut table = HuffmanTable::default();
            let mut total_codes = 0usize;
            for count in &mut table.bits[1..=16] {
                if pos >= len {
                    return Err(RawError::Format(FormatError::Decompression(
                        "DHT truncated".into(),
                    )));
                }
                *count = data[pos];
                total_codes += data[pos] as usize;
                pos += 1;
            }

            // Read HUFFVAL (symbol values)
            if pos + total_codes > len {
                return Err(RawError::Format(FormatError::Decompression(
                    "DHT HUFFVAL truncated".into(),
                )));
            }
            table.huffval = data[pos..pos + total_codes].to_vec();
            pos += total_codes;

            // Build decoding tables
            table.build_tables();

            // Store in appropriate slot (only DC tables used in lossless JPEG)
            if table_class == 0 {
                self.huffman_dc[table_id] = table;
            }
        }

        Ok(())
    }

    /// Parse SOS (Start of Scan)
    fn parse_sos(&mut self, data: &[u8]) -> RawResult<()> {
        if data.len() < 3 {
            return Err(RawError::Format(FormatError::Decompression(
                "SOS too short".into(),
            )));
        }

        let _len = u16::from_be_bytes([data[0], data[1]]);
        let num_components = data[2] as usize;

        if data.len() < 3 + num_components * 2 + 3 {
            return Err(RawError::Format(FormatError::Decompression(
                "SOS data too short".into(),
            )));
        }

        // Parse component selectors
        for i in 0..num_components {
            let offset = 3 + i * 2;
            let comp_id = data[offset];
            let tables = data[offset + 1];
            let dc_table = (tables >> 4) & 0x0F;

            // Find and update the component
            for comp in &mut self.frame.components {
                if comp.id == comp_id {
                    comp.dc_table = dc_table;
                    break;
                }
            }
        }

        // Spectral selection (Ss = predictor, Se = 0, Ah/Al = point transform)
        let ss_offset = 3 + num_components * 2;
        self.predictor = data[ss_offset];
        // Se should be 0 for lossless
        self.point_transform = data[ss_offset + 2] & 0x0F;

        Ok(())
    }

    /// Decode a Huffman-coded value, taking an invalid code for zero.
    #[inline]
    fn decode_huffman(&self, pump: &mut BitPump, table: &HuffmanTable) -> i32 {
        Self::huffman_symbol(pump, table).unwrap_or(0)
    }

    /// Decodes one coded difference (T.81 H.1.2.2).
    #[inline]
    fn decode_difference(&self, pump: &mut BitPump, table: &HuffmanTable) -> RawResult<i32> {
        let category =
            Self::huffman_symbol(pump, table).ok_or_else(|| malformed("invalid Huffman code"))?;
        Self::difference(pump, category)
    }

    /// Reads the difference of a `category`. The table comes from the file, so
    /// the category can be any byte, of which T.81 defines 0 to 16.
    #[inline]
    fn difference(pump: &mut BitPump, category: i32) -> RawResult<i32> {
        match category {
            0 => Ok(0),
            1..=15 => Ok(Self::extend(Self::bits(pump, category as u32), category)),
            // Category 16 has a single value and no further bits.
            16 => Ok(32768),
            _ => Err(malformed(format!("invalid difference category {category}"))),
        }
    }

    /// Reads `n` bits, up to 16, with those past the end of the data as zeros.
    #[inline]
    fn bits(pump: &mut BitPump, n: u32) -> i32 {
        // Past the end, the pump leaves bits it has already returned above the
        // lowest `n`.
        (pump.get_bits(n) & ((1 << n) - 1)) as i32
    }

    /// Decodes the next Huffman symbol, or `None` for an invalid code.
    #[inline]
    fn huffman_symbol(pump: &mut BitPump, table: &HuffmanTable) -> Option<i32> {
        // Fast path: use 8-bit lookup
        let peek8 = (pump.peek(8) & 0xFF) as usize;

        if peek8 < table.lookup.len() {
            let (symbol, bits) = table.lookup[peek8];
            if bits > 0 {
                pump.consume(bits as u32);
                return Some(symbol);
            }
        }

        // Slow path: full decode
        let mut code = 0i32;
        for bits in 1..=16 {
            code = (code << 1) | Self::bits(pump, 1);
            if code <= table.maxcode[bits] {
                let idx = (table.valptr[bits] + code - table.mincode[bits]) as usize;
                if idx < table.huffval.len() {
                    return Some(table.huffval[idx] as i32);
                }
            }
        }

        None
    }

    /// Extend a value to its full signed representation
    #[inline]
    fn extend(v: i32, t: i32) -> i32 {
        if t == 0 {
            return 0;
        }
        let vt = 1 << (t - 1);
        if v < vt { v + (-1 << t) + 1 } else { v }
    }

    /// Get the predictor value
    #[inline]
    fn predict(&self, ra: i32, rb: i32, rc: i32) -> i32 {
        match self.predictor {
            0 => 0,                     // No prediction (first row/col)
            1 => ra,                    // Left
            2 => rb,                    // Above
            3 => rc,                    // Upper-left
            4 => ra + rb - rc,          // Ra + Rb - Rc
            5 => ra + ((rb - rc) >> 1), // Ra + (Rb - Rc) / 2
            6 => rb + ((ra - rc) >> 1), // Rb + (Ra - Rc) / 2
            7 => (ra + rb) >> 1,        // (Ra + Rb) / 2
            _ => ra,                    // Default to left
        }
    }

    /// Decode the scan data
    fn decode_scan(&mut self, scan_data: &[u8]) -> RawResult<Vec<u16>> {
        let out_width = self.real_width.unwrap_or(self.frame.width as u32) as usize;
        let out_height = self.real_height.unwrap_or(self.frame.height as u32) as usize;
        let num_components = self.frame.components.len();
        if !matches!(num_components, 1 | 4) {
            return Err(RawError::Unsupported(format!(
                "lossless JPEG with {num_components} components in a Sony layout"
            )));
        }
        check_scan_length(scan_data, out_width as u64, out_height as u64)?;

        let total_pixels = out_width * out_height;
        let mut output: Vec<u16> = vec![0; total_pixels];

        let mut pump = BitPump::new(scan_data);

        // Initial predictor value (1 << (precision - point_transform - 1))
        let initial = 1i32
            << (self
                .frame
                .precision
                .saturating_sub(self.point_transform)
                .saturating_sub(1));
        let max_val = (1u32 << self.frame.precision) - 1;

        // Sony ARW with 4 components:
        // The JPEG frame dimensions (e.g., 256x256) are placeholders.
        // The actual dimensions come from TIFF metadata (e.g., 6656x4608).
        // With 4 components, we decode super-pixels: each iteration produces 4 values
        // for a 2x2 block in the Bayer pattern.
        if num_components == 4 {
            // Decode dimensions: we need (out_width/2) * (out_height/2) super-pixels
            let super_width = out_width / 2;
            let super_height = out_height / 2;

            // Previous values for each component for prediction (DPCM)
            let mut prev = [initial; 4];
            // Previous row values for column 0 (for "Above" prediction at start of line)
            let mut col0_prev = [initial; 4];

            for sy in 0..super_height {
                for sx in 0..super_width {
                    for c in 0..4 {
                        let table_idx = self.frame.components[c].dc_table as usize;
                        let table = &self.huffman_dc[table_idx.min(3)];

                        // Decode the DPCM difference
                        let category = self.decode_huffman(&mut pump, table);
                        let diff = Self::difference(&mut pump, category)?;

                        // DPCM prediction:
                        // First pixel of first line: initial
                        // First pixel of other lines: from above (col0_prev)
                        // Other pixels: from left (prev)
                        let predicted = if sx == 0 {
                            if sy == 0 { initial } else { col0_prev[c] }
                        } else {
                            prev[c]
                        };

                        let value = (predicted + diff).clamp(0, max_val as i32) as u16;
                        prev[c] = value as i32;
                        if sx == 0 {
                            col0_prev[c] = value as i32;
                        }

                        // Map component to output position in Bayer pattern
                        // Component 0: top-left (even x, even y)
                        // Component 1: top-right (odd x, even y)
                        // Component 2: bottom-left (even x, odd y)
                        // Component 3: bottom-right (odd x, odd y)
                        let (dx, dy) = match c {
                            0 => (0, 0),
                            1 => (1, 0),
                            2 => (0, 1),
                            3 => (1, 1),
                            _ => (0, 0),
                        };

                        let x = sx * 2 + dx;
                        let y = sy * 2 + dy;

                        if x < out_width && y < out_height {
                            output[y * out_width + x] = value;
                        }
                    }
                }
            }
        } else {
            // Single component mode
            let table = &self.huffman_dc[usize::from(self.frame.components[0].dc_table).min(3)];

            for y in 0..out_height {
                for x in 0..out_width {
                    // Get prediction value
                    let ra = if x > 0 {
                        output[y * out_width + x - 1] as i32
                    } else {
                        initial
                    };
                    let rb = if y > 0 {
                        output[(y - 1) * out_width + x] as i32
                    } else {
                        initial
                    };
                    let rc = if x > 0 && y > 0 {
                        output[(y - 1) * out_width + x - 1] as i32
                    } else {
                        initial
                    };

                    let predicted = if x == 0 && y == 0 {
                        initial
                    } else if y == 0 {
                        ra
                    } else if x == 0 {
                        rb
                    } else {
                        self.predict(ra, rb, rc)
                    };

                    // Decode difference
                    let category = self.decode_huffman(&mut pump, table);
                    let diff = Self::difference(&mut pump, category)?;

                    let value = ((predicted + diff) as u32).min(max_val) as u16;
                    output[y * out_width + x] = value;
                }
            }
        }

        // Apply point transform
        if self.point_transform > 0 {
            for pixel in output.iter_mut() {
                *pixel <<= self.point_transform;
            }
        }

        Ok(output)
    }
}

impl Default for LjpegDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_huffman_extend() {
        // Test the extend function
        assert_eq!(LjpegDecoder::extend(0, 0), 0);
        assert_eq!(LjpegDecoder::extend(0, 1), -1);
        assert_eq!(LjpegDecoder::extend(1, 1), 1);
        assert_eq!(LjpegDecoder::extend(0, 2), -3);
        assert_eq!(LjpegDecoder::extend(1, 2), -2);
        assert_eq!(LjpegDecoder::extend(2, 2), 2);
        assert_eq!(LjpegDecoder::extend(3, 2), 3);
    }

    #[test]
    fn test_huffman_table_build() {
        // Simple Huffman table: 2 symbols with codes 0 and 1
        let mut table = HuffmanTable::default();
        table.bits[1] = 2; // Two 1-bit codes
        table.huffval = vec![0, 1];
        table.build_tables();

        assert_eq!(table.maxcode[1], 1);
        assert_eq!(table.mincode[1], 0);
    }

    /// Packs `(value, length)` codes MSB-first, padding with ones and stuffing a
    /// zero after each `0xFF`.
    fn pack(codes: &[(u32, u32)]) -> Vec<u8> {
        let mut bits: Vec<bool> = codes
            .iter()
            .flat_map(|&(value, length)| (0..length).rev().map(move |i| value >> i & 1 == 1))
            .collect();
        bits.resize(bits.len().next_multiple_of(8), true);
        let mut bytes = Vec::new();
        for chunk in bits.chunks(8) {
            let byte = chunk.iter().fold(0, |byte, &bit| byte << 1 | u8::from(bit));
            bytes.push(byte);
            if byte == 0xFF {
                bytes.push(0);
            }
        }
        bytes
    }

    /// A lossless JPEG of `lines`, each `width x components` samples, coded with
    /// `predictor`. Every category has the 5-bit code of its own number.
    fn encode(components: usize, precision: u8, predictor: u8, lines: &[&[u16]]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xC4, 0, 19 + 17, 0];
        out.extend((1..=16).map(|length| if length == 5 { 17 } else { 0 }));
        out.extend(0..17u8);
        out.extend([0xFF, 0xC3, 0, 8 + 3 * components as u8, precision]);
        out.extend((lines.len() as u16).to_be_bytes());
        out.extend(((lines[0].len() / components) as u16).to_be_bytes());
        out.push(components as u8);
        out.extend((1..=components as u8).flat_map(|id| [id, 0x11, 0]));
        out.extend([0xFF, 0xDA, 0, 6 + 2 * components as u8, components as u8]);
        out.extend((1..=components as u8).flat_map(|id| [id, 0]));
        out.extend([predictor, 0, 0]);

        let at = |y: usize, x: usize| i32::from(lines[y][x]);
        let mut codes = Vec::new();
        for (y, line) in lines.iter().enumerate() {
            for x in 0..line.len() {
                let predicted = match (x >= components, y > 0) {
                    (false, false) => 1 << (precision - 1),
                    (true, false) => at(y, x - components),
                    (false, true) => at(y - 1, x),
                    (true, true) => {
                        let (a, b) = (at(y, x - components), at(y - 1, x));
                        let c = at(y - 1, x - components);
                        match predictor {
                            1 => a,
                            4 => a + b - c,
                            7 => (a + b) >> 1,
                            _ => unreachable!("predictor not used by these tests"),
                        }
                    }
                };
                // The one difference of category 16 is its own negative.
                let diff = i32::from((at(y, x) - predicted) as i16);
                let category = 32 - diff.unsigned_abs().leading_zeros();
                codes.push((category, 5));
                if (1..16).contains(&category) {
                    let bits = if diff < 0 { diff - 1 } else { diff };
                    codes.push((bits as u32 & ((1 << category) - 1), category));
                }
            }
        }
        out.extend(pack(&codes));
        out.extend([0xFF, 0xD9]);
        out
    }

    #[test]
    fn samples_come_out_in_stream_order_for_any_component_count() {
        let lines: [&[u16]; 3] = [
            &[8000, 100, 8010, 120, 7990, 90, 16383, 0],
            &[8100, 110, 8020, 130, 7980, 80, 0, 16383],
            &[1, 2, 3, 4, 5, 6, 7, 8],
        ];
        for components in [1, 2, 4] {
            for predictor in [1, 4, 7] {
                let jpeg = encode(components, 14, predictor, &lines);
                assert_eq!(
                    LjpegDecoder::new().decode_samples(&jpeg).unwrap(),
                    lines.concat(),
                    "{components} components, predictor {predictor}"
                );
            }
        }
    }

    #[test]
    fn differences_wrap_at_sixteen_bits() {
        // From the initial 32768: down by 32768 (category 16), and up past 65535.
        let lines: [&[u16]; 1] = [&[0, 32768, 0, 65535]];
        let jpeg = encode(1, 16, 1, &lines);
        let samples = LjpegDecoder::new().decode_samples(&jpeg).unwrap();
        assert_eq!(samples, lines[0]);
    }

    #[test]
    fn four_components_are_a_block_for_sony_only() {
        let jpeg = encode(4, 14, 1, &[&[1, 2, 3, 4, 5, 6, 7, 8]]);
        let mut decoder = LjpegDecoder::new();
        decoder.set_dimensions(4, 2);
        assert_eq!(decoder.decode(&jpeg).unwrap(), [1, 2, 5, 6, 3, 4, 7, 8]);
        assert_eq!(
            decoder.decode_samples(&jpeg).unwrap(),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn read_frame_needs_only_the_frame_header() {
        let jpeg = encode(2, 12, 1, &[&[1, 2, 3, 4, 5, 6]]);
        let scan = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        let frame = LjpegDecoder::read_frame(&jpeg[..scan]).unwrap();
        assert_eq!((frame.width, frame.height, frame.precision), (3, 1, 12));
        assert_eq!(frame.components.len(), 2);
    }

    #[test]
    fn streams_it_does_not_decode_are_unsupported() {
        let jpeg = encode(2, 14, 1, &[&[1, 2, 3, 4]]);
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC3]).unwrap();
        let mut baseline = jpeg.clone();
        baseline[sof + 1] = 0xC0;
        let mut subsampled = jpeg.clone();
        subsampled[sof + 11] = 0x21;
        let mut restarting = jpeg.clone();
        restarting.splice(sof..sof, [0xFF, 0xDD, 0, 4, 0, 1]);
        for data in [baseline, subsampled, restarting] {
            let error = LjpegDecoder::new().decode_samples(&data).unwrap_err();
            assert!(error.is_unsupported(), "got: {error}");
        }
    }

    #[test]
    fn a_sony_layout_has_one_or_four_components() {
        for components in [2, 3] {
            let line: Vec<u16> = (0..4 * components as u16).collect();
            let jpeg = encode(components, 14, 1, &[&line]);
            let error = LjpegDecoder::new().decode(&jpeg).unwrap_err();
            assert!(matches!(error, RawError::Unsupported(_)), "got: {error}");
        }
    }

    #[test]
    fn truncated_streams_are_malformed() {
        let line: Vec<u16> = (0..64).map(|i| i * 200).collect();
        let jpeg = encode(2, 14, 1, &[&line, &line]);
        assert!(LjpegDecoder::new().decode_samples(&jpeg).is_ok());
        for length in 0..jpeg.len() - 2 {
            let result = LjpegDecoder::new().decode_samples(&jpeg[..length]);
            assert!(
                matches!(result, Err(RawError::Format(_))),
                "{length} of {} bytes: {result:?}",
                jpeg.len()
            );
        }
    }

    /// A frame of 65535 x 65535 x 4 samples in a stream of a few bytes.
    #[test]
    fn a_frame_larger_than_its_stream_is_refused() {
        let mut jpeg = encode(4, 14, 1, &[&[1, 2, 3, 4]]);
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC3]).unwrap();
        jpeg[sof + 5..sof + 9].fill(0xFF);
        let result = LjpegDecoder::new().decode_samples(&jpeg);
        assert!(matches!(result, Err(RawError::Format(_))));
    }

    #[test]
    fn a_stated_size_larger_than_the_stream_is_refused() {
        for (components, line) in [(1, &[1u16, 2, 3, 4][..]), (4, &[1, 2, 3, 4])] {
            let jpeg = encode(components, 14, 1, &[line]);
            // One sample per bit is the most a scan can hold.
            let scan = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
            let bits = (jpeg.len() - 2 - (scan + 8 + 2 * components)) as u32 * 8;
            let decode = |width, height| {
                let decoder = LjpegDecoder::builder().dimensions(width, height);
                decoder.decode(&jpeg)
            };
            assert_eq!(decode(bits / 2, 2).unwrap().len(), bits as usize);
            for (width, height) in [(bits + 1, 1), (1, bits + 1), (u32::MAX, u32::MAX)] {
                let result = decode(width, height);
                assert!(
                    matches!(result, Err(RawError::Format(_))),
                    "{components} components, {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn a_second_frame_header_is_refused() {
        let jpeg = encode(1, 14, 1, &[&[1, 2, 3, 4]]);
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC3]).unwrap();
        let mut twice = jpeg.clone();
        twice.splice(sof..sof, jpeg[sof..sof + 13].to_vec());
        assert!(LjpegDecoder::read_frame(&twice).is_ok());
        for result in [
            LjpegDecoder::new().decode(&twice),
            LjpegDecoder::new().decode_samples(&twice),
        ] {
            assert!(matches!(result, Err(RawError::Format(_))));
        }
    }

    /// Every way to read a stream: both layouts, and the frame header alone.
    fn read_all(data: &[u8]) -> [RawResult<()>; 3] {
        [
            LjpegDecoder::new().decode(data).map(drop),
            LjpegDecoder::new().decode_samples(data).map(drop),
            LjpegDecoder::read_frame(data).map(drop),
        ]
    }

    #[test]
    fn a_segment_past_the_end_is_malformed() {
        // SOF3, DHT, SOS, DRI, APP0, APP15, and COM.
        for marker in [0xC3, 0xC4, 0xDA, 0xDD, 0xE0, 0xEF, 0xFE] {
            // No length, half of one, one below its own size, and one past the end.
            for rest in [&[][..], &[0], &[0, 0], &[0, 1], &[0, 3], &[0xFF, 0xFF]] {
                let data = [&[0xFF, 0xD8, 0xFF, marker], rest].concat();
                for result in read_all(&data) {
                    assert!(
                        matches!(result, Err(RawError::Format(FormatError::Decompression(_)))),
                        "{data:02X?}: {result:?}"
                    );
                }
            }
        }
    }

    /// `decode` reads missing bits as zeros once the scan is long enough to hold
    /// its samples, so only a cut before that point is an error.
    #[test]
    fn a_sony_stream_cut_at_any_byte_does_not_panic() {
        let line: Vec<u16> = (0..64).map(|i| i * 200).collect();
        for components in [1, 4] {
            let jpeg = encode(components, 14, 1, &[&line, &line]);
            assert!(LjpegDecoder::new().decode(&jpeg).is_ok());
            let sos = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
            let scan = sos + 8 + 2 * components;
            for length in 0..jpeg.len() {
                let result = LjpegDecoder::new().decode(&jpeg[..length]);
                if length <= scan {
                    assert!(
                        matches!(result, Err(RawError::Format(_))),
                        "{components} components, {length} bytes: {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn any_table_selector_and_precision_do_not_panic() {
        let jpeg = encode(1, 14, 1, &[&[1, 2, 3, 4]]);
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC3]).unwrap();
        let sos = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        for value in 0..=u8::MAX {
            let mut selector = jpeg.clone();
            selector[sos + 6] = value;
            let [_, samples, _] = read_all(&selector);
            assert!(value < 0x40 || matches!(samples, Err(RawError::Format(_))));

            let mut precision = jpeg.clone();
            precision[sof + 4] = value;
            for result in read_all(&precision) {
                assert_eq!(result.is_ok(), (2..=16).contains(&value), "{value}");
            }
        }
    }

    /// Every difference category, with scans that end inside a difference. The
    /// table has the one-bit code `0` for the category, and no other code.
    #[test]
    fn any_difference_category_and_scan_do_not_panic() {
        let equal = (0..=u8::MAX).map(|byte| [byte; 9]);
        // The bits left in the pump past the end of the scan are not data.
        let one_bit = (0..72).map(|bit| {
            let mut scan = [0; 9];
            scan[bit / 8] = 0x80 >> (bit % 8);
            scan
        });
        let scans: Vec<[u8; 9]> = equal.chain(one_bit).collect();
        for components in [1u8, 4] {
            for category in 0..=u8::MAX {
                let mut head = vec![0xFF, 0xD8, 0xFF, 0xC4, 0, 20, 0, 1];
                head.extend([0; 15]);
                head.push(category);
                head.extend([0xFF, 0xC3, 0, 8 + 3 * components, 16, 0, 2, 0, 8]);
                head.push(components);
                head.extend((1..=components).flat_map(|id| [id, 0x11, 0]));
                head.extend([0xFF, 0xDA, 0, 6 + 2 * components, components]);
                head.extend((1..=components).flat_map(|id| [id, 0]));
                head.extend([1, 0, 0]);
                for scan in &scans {
                    let [sony, samples, _] = read_all(&[&head[..], scan].concat());
                    if category > 16 && scan[0] < 0x80 {
                        for result in [sony, samples] {
                            assert!(
                                matches!(result, Err(RawError::Format(_))),
                                "category {category}, scan {scan:02X?}: {result:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Codes longer than the eight-bit lookup are read one bit at a time, and
    /// this scan ends inside one.
    #[test]
    fn a_scan_that_ends_inside_a_long_code_does_not_panic() {
        // 255 codes of nine bits and 255 of ten, all for category 0.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC4, 0x02, 0x11, 0];
        jpeg.extend((1..=16).map(|length| if matches!(length, 9 | 10) { 255 } else { 0 }));
        jpeg.extend([0; 510]);
        // 40 x 1 samples of 14 bits, one component, predictor 1.
        jpeg.extend([0xFF, 0xC3, 0, 11, 14, 0, 1, 0, 40, 1, 1, 0x11, 0]);
        jpeg.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 1, 0, 0]);
        jpeg.extend([0x00, 0x40, 0x00, 0x00, 0x00]);
        let [sony, samples, _] = read_all(&jpeg);
        assert!(sony.is_ok(), "{sony:?}");
        assert!(matches!(samples, Err(RawError::Format(_))), "{samples:?}");
    }
}
