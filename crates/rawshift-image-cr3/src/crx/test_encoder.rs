//! Writes CRX data for the tests. It is the reverse of the decoder, and not a picture of
//! what a camera writes: the camera files in the fixtures show that.

use super::entropy::{COEFFICIENT_ESCAPE, Codes, MAX_COEFFICIENT_PARAMETER, blend, run_bits};
use super::entropy::{MAX_QUANTISER_PARAMETER, QUANTISER_ESCAPE, predict};
use super::layout::Level;
use super::{Config, PLANES};

/// Codes, written with the state of the ones that are read.
struct Writer {
    bits: Vec<bool>,
    state: Codes<'static>,
}

impl Writer {
    fn new(quantisers: bool) -> Self {
        let state = if quantisers {
            Codes::new(&[], MAX_QUANTISER_PARAMETER, QUANTISER_ESCAPE)
        } else {
            Codes::new(&[], MAX_COEFFICIENT_PARAMETER, COEFFICIENT_ESCAPE)
        };
        Self {
            bits: Vec::new(),
            state,
        }
    }

    fn put(&mut self, value: u32, bits: u32) {
        self.bits
            .extend((0..bits).rev().map(|bit| value >> bit & 1 == 1));
    }

    fn code(&mut self, code: u32) {
        let (parameter, escape) = (self.state.parameter, self.state.escape);
        let zeros = (code >> parameter).min(escape.zeros);
        self.bits.extend((0..zeros).map(|_| false));
        self.bits.push(true);
        if zeros == escape.zeros {
            self.put(code, escape.bits);
        } else {
            self.put(code, parameter);
        }
    }

    fn run(&mut self, run: usize, left: usize) {
        self.bits.push(run > 0);
        let mut written = 1;
        while run > 0 && written < left {
            let bits = run_bits(self.state.run_state);
            let more = written + (1 << bits);
            self.bits.push(more <= run || run == left);
            if more > left && run == left {
                return;
            }
            if more > run {
                self.put((run - written) as u32, bits);
                self.state.run_state = self.state.run_state.saturating_sub(1);
                return;
            }
            written = more;
            self.state.run_state = (self.state.run_state + 1).min(31);
        }
    }

    fn bytes(self) -> Vec<u8> {
        self.bits
            .chunks(8)
            .map(|byte| {
                (byte.iter().enumerate()).fold(0, |all, (at, bit)| all | u8::from(*bit) << (7 - at))
            })
            .collect()
    }
}

fn unsigned(value: i32) -> u32 {
    (value << 1 ^ value >> 31) as u32
}

/// Encodes rows as differences. `runs` tells coefficients from quantisers.
pub fn predicted(rows: &[Vec<i32>], runs: bool) -> Vec<u8> {
    let mut writer = Writer::new(!runs);
    let width = rows[0].len();
    let mut above = vec![0; width + 1];
    for (y, values) in rows.iter().enumerate() {
        let mut row = vec![above[1]];
        row.extend(values);
        let mut x = 0;
        while x < width {
            let mut prediction = predict(row[x], above[x + 1], above[x]);
            if runs && row[x] == above[x + 1] && above.get(x + 2) == Some(&row[x]) {
                let left = row[x];
                let run = row[x + 1..].iter().take_while(|v| **v == left).count();
                writer.run(run, width - x);
                x += run;
                if x == width {
                    break;
                }
                prediction = above[x + 1];
            }
            let code = unsigned(row[x + 1] - prediction);
            writer.code(code);
            writer.state.adapt(match above.get(x + 2) {
                Some(&next) if y > 0 => blend(code, above[x + 1], next),
                _ => code,
            });
            x += 1;
        }
        above = row;
    }
    writer.bytes()
}

/// Encodes rows of a subband without prediction.
pub fn plain(rows: &[Vec<i32>]) -> Vec<u8> {
    let mut writer = Writer::new(false);
    let width = rows[0].len();
    let mut above = vec![0; width];
    let mut parameters = vec![0; width];
    for row in rows {
        let mut x = 0;
        while x < width {
            let mut after_run = 0;
            let left = if x > 0 { row[x - 1] } else { 0 };
            if left == 0 && above[x] == 0 && above.get(x + 1) == Some(&0) {
                let run = row[x..].iter().take_while(|v| **v == 0).count();
                writer.run(run, width - x);
                parameters[x..x + run].fill(0);
                x += run;
                if x == width {
                    break;
                }
                after_run = 1;
            }
            let code = unsigned(row[x]) - after_run;
            writer.code(code);
            writer.state.adapt(code);
            if parameters.get(x + 1).copied().unwrap_or(0) > writer.state.parameter + 1 {
                writer.state.parameter += 1;
            }
            parameters[x] = writer.state.parameter;
            x += 1;
        }
        above.clone_from(row);
    }
    writer.bytes()
}

/// Values with a sample `origin`, which is the first one of a tile.
#[derive(Clone)]
struct Signal {
    values: Vec<i32>,
    origin: isize,
}

impl Signal {
    /// The value at `x` from the origin, mirrored at the ends.
    fn at(&self, x: isize) -> i32 {
        let last = self.values.len() as isize - 1;
        let x = (x + self.origin).abs();
        self.values[(if x > last { 2 * last - x } else { x }) as usize]
    }

    /// The low and the high frequencies: the forward 5/3 filter of T.800, F.4.
    fn split(&self) -> (Self, Self) {
        let high = |x: isize| self.at(2 * x + 1) - ((self.at(2 * x) + self.at(2 * x + 2)) >> 1);
        let low = |x: isize| self.at(2 * x) + ((high(x - 1) + high(x) + 2) >> 2);
        let (start, end) = (-self.origin, self.values.len() as isize - self.origin);
        // Those whose sample, 2x or 2x + 1, is one of the values.
        let first_low = start.div_euclid(2) + start.rem_euclid(2);
        let first_high = start.div_euclid(2);
        let signal = |first: isize, end: isize, value: &dyn Fn(isize) -> i32| Self {
            values: (first..end).map(value).collect(),
            origin: -first,
        };
        (
            signal(first_low, (end + 1).div_euclid(2), &low),
            signal(first_high, end.div_euclid(2), &high),
        )
    }

    fn take(&self, first: isize, count: usize) -> Vec<i32> {
        let first = (first + self.origin) as usize;
        self.values[first..first + count].to_vec()
    }
}

fn transpose(rows: &[Vec<i32>]) -> Vec<Vec<i32>> {
    (0..rows[0].len())
        .map(|x| rows.iter().map(|row| row[x]).collect())
        .collect()
}

/// Splits `rows` into the ones of low and of high vertical frequencies.
fn split_columns(rows: &[Vec<i32>]) -> (Vec<Vec<i32>>, Vec<Vec<i32>>) {
    let (low, high): (Vec<_>, Vec<_>) = transpose(rows)
        .into_iter()
        .map(|values| {
            let (low, high) = Signal { values, origin: 0 }.split();
            (low.values, high.values)
        })
        .unzip();
    (transpose(&low), transpose(&high))
}

/// The subbands of a tile that starts at the column `x` of `plane`, from the lowest one.
fn transform(plane: &[Vec<i32>], x: usize, levels: &[Level]) -> Vec<Vec<Vec<i32>>> {
    let mut rows = plane.to_vec();
    let mut origin = x as isize;
    let mut subbands = Vec::new();
    for level in levels.iter().rev() {
        let (low_rows, high_rows) = split_columns(&rows);
        let split = |rows: Vec<Vec<i32>>| -> (Vec<Signal>, Vec<Signal>) {
            rows.into_iter()
                .map(|values| Signal { values, origin }.split())
                .unzip()
        };
        let (low_low, high_low) = split(low_rows);
        let (low_high, high_high) = split(high_rows);
        let low = |rows: &[Signal]| -> Vec<_> {
            rows.iter()
                .map(|row| row.take(0, level.low_width))
                .collect()
        };
        let first = -isize::from(level.starts_early);
        let high = |rows: &[Signal]| -> Vec<_> {
            rows.iter()
                .map(|row| row.take(first, level.high_width))
                .collect()
        };
        subbands.splice(
            0..0,
            [
                low(&low_low),
                high(&high_low),
                low(&low_high),
                high(&high_high),
            ],
        );
        // The next level replaces the lowest subband of this one.
        if subbands.len() > 4 {
            subbands.remove(4);
        }
        origin = low_low[0].origin;
        rows = low_low.into_iter().map(|row| row.values).collect();
    }
    subbands
}

impl Config {
    /// The configuration of an image of 14 bits in tiles of `tile_width`.
    pub fn test(version: u16, levels: u8, width: u32, height: u32, tile_width: u32) -> Self {
        Self {
            version,
            width,
            height,
            tile_width,
            tile_height: height,
            bit_depth: 14,
            planes: 4,
            cfa: 0,
            encoding: 0,
            levels,
            header_size: 0,
        }
    }

    /// The `CMP1` body that states this configuration.
    pub fn cmp1(&self) -> Vec<u8> {
        let mut body = vec![0xFF, 0xFF, 0, 0x30];
        body.extend(self.version.to_be_bytes());
        body.extend([0; 2]);
        for side in [self.width, self.height, self.tile_width, self.tile_height] {
            body.extend(side.to_be_bytes());
        }
        body.push(self.bit_depth);
        body.push(self.planes << 4 | self.cfa);
        body.push(self.encoding << 4 | self.levels);
        body.push(0);
        body.extend(self.header_size.to_be_bytes());
        body.resize(52, 0);
        body
    }
}

/// Encodes `samples` without loss, whatever `config` says, and sets its header size.
pub fn encode(config: &mut Config, samples: &[u16]) -> Vec<u8> {
    let v2 = config.version == 0x200;
    let (width, height) = (config.width as usize, config.height as usize);
    let middle = 1 << (config.bit_depth - 1);
    let (mut header, mut data) = (Vec::new(), Vec::new());
    let record = |header: &mut Vec<u8>, kind: u16, size: usize, fields: &[u8]| {
        let marker = if v2 { 0xFF10 } else { 0xFF00 } | kind;
        header.extend(marker.to_be_bytes());
        header.extend((4 + fields.len() as u16).to_be_bytes());
        header.extend((size as u32).to_be_bytes());
        header.extend(fields);
    };
    let count = config.width.div_ceil(config.tile_width) as usize;
    let tile_width = config.tile_width as usize / 2;
    for tile in 0..count {
        let x = tile * tile_width;
        let tile_width = tile_width.min(width / 2 - x);
        let levels = Level::all(
            tile_width,
            height / 2,
            config.levels,
            tile > 0,
            tile + 1 < count,
        );
        let (mut planes, mut tile_data) = (Vec::new(), Vec::new());
        let mut map_size = 0;
        if v2 {
            // Any map does, because the subbands ignore it.
            let map = vec![vec![3; tile_width.div_ceil(8)]; height.div_ceil(4)];
            tile_data = predicted(&map, false);
            map_size = tile_data.len();
            tile_data.extend([0; 3]);
        }
        for plane in 0..PLANES {
            let (dx, dy) = config.position(plane);
            let rows: Vec<Vec<i32>> = samples
                .chunks(width)
                .skip(dy)
                .step_by(2)
                .map(|row| {
                    row[dx..]
                        .iter()
                        .step_by(2)
                        .map(|v| i32::from(*v) - middle)
                        .collect()
                })
                .collect();
            let subbands = if levels.is_empty() {
                vec![
                    rows.iter()
                        .map(|row| row[x..x + tile_width].to_vec())
                        .collect(),
                ]
            } else {
                transform(&rows, x, &levels)
            };
            let (mut records, mut plane_data) = (Vec::new(), Vec::new());
            for (index, rows) in subbands.iter().enumerate() {
                let mut bytes = if index == 0 {
                    predicted(rows, true)
                } else {
                    plain(rows)
                };
                let unused = bytes.len().next_multiple_of(8) - bytes.len();
                bytes.resize(bytes.len() + unused, 0);
                let fields = if v2 {
                    // A factor of 0 and a base of 1.
                    let unused = [0, unused as u8, 0, 0];
                    [&[(index as u8) << 4, 0, 0, 0, 0, 0, 0, 1], &unused[..]].concat()
                } else {
                    // The quantiser 4, whose step is 1.
                    let fields = (index as u32) << 28 | 4 << 19 | unused as u32;
                    fields.to_be_bytes().to_vec()
                };
                record(&mut records, 3, bytes.len(), &fields);
                plane_data.extend(bytes);
            }
            let fields = ((plane as u32) << 28 | 1 << 27).to_be_bytes();
            record(&mut planes, 2, plane_data.len(), &fields);
            planes.extend(records);
            tile_data.extend(plane_data);
        }
        let mut fields = vec![0, tile as u8, 0, 0];
        if v2 {
            fields[2] = 0x40;
            fields.extend((map_size as u32).to_be_bytes());
            fields.extend([0, 3, 0, 0]);
        }
        record(&mut header, 1, tile_data.len(), &fields);
        header.extend(planes);
        data.extend(tile_data);
    }
    header.extend([0; 4]);
    config.header_size = header.len() as u32;
    header.extend(data);
    header
}

/// Samples of 14 bits with noise, slopes, and flat areas, which exercise every kind of code.
pub fn picture(width: usize, height: usize) -> Vec<u16> {
    let mut state = 1u32;
    (0..width * height)
        .map(|at| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (x, y) = (at % width, at / width);
            let noise = state >> 16;
            match (x / 24 + y / 8) % 4 {
                0 => 512,
                1 => 2000 + (x * 7 + y * 3) as u16,
                2 => 4000 + (noise % 16) as u16,
                _ => (noise % 16384) as u16,
            }
        })
        .collect()
}
