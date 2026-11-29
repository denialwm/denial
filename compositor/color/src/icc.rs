//! ICC display profiles, read without a color management module: the
//! matrix/TRC part (colorants and tone curves) and the `vcgt` calibration
//! curves. A profile with only lookup tables gets the same model measured
//! from its device-to-PCS table (`A2B1`, else `A2B0`): each channel's
//! colorant at full drive and its tone curve along its own ramp, as
//! ArgyllCMS and colord approximate one. Denial applies a gamut matrix and
//! per-channel curves, so any interaction between channels that the table
//! holds and that model cannot is left out.
//!
//! The scene is gamma 2.2 encoded with sRGB primaries. A profiled display
//! gets the scene's linear sRGB moved to its colorants (relative
//! colorimetric, as a CMM does through the D50 PCS), then each channel's
//! light encoded through the inverse of its measured tone curve and finally
//! the calibration curve, which the profile was measured through.

use super::color_space::{
    ImageDescription, Matrix, SRGB, TransferFunction, apply, bradford, invert, multiply,
    rgb_to_xyz, tf, xyz,
};

/// The color-management protocol's limit, and far above any display profile.
pub const MAX_PROFILE_BYTES: usize = 32 << 20;
const HEADER_BYTES: usize = 128;
/// Samples a `vcgt` formula is drawn at.
const FORMULA_SAMPLES: usize = 1024;

/// One channel's curve over 0..1.
#[derive(Clone, Debug, PartialEq)]
pub enum Curve {
    /// x^gamma.
    Gamma(f64),
    /// Evenly spaced samples, linearly interpolated.
    Table(Vec<f64>),
    /// An ICC `para` curve: function type 0 to 4, then g, a, b, c, d, e, f.
    Parametric(u16, [f64; 7]),
}

impl Curve {
    pub fn eval(&self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        let y = match self {
            Self::Gamma(gamma) => x.powf(*gamma),
            Self::Table(table) => interpolate(table, x),
            Self::Parametric(kind, [g, a, b, c, d, e, f]) => {
                let power = |x: f64| (a * x + b).max(0.0).powf(*g);
                match kind {
                    0 => x.powf(*g),
                    1 if x >= -b / a => power(x),
                    1 => 0.0,
                    2 if x >= -b / a => power(x) + c,
                    2 => *c,
                    3 if x >= *d => power(x),
                    3 => c * x,
                    _ if x >= *d => power(x) + e,
                    _ => c * x + f,
                }
            }
        };
        if y.is_finite() {
            y.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The input that reaches `y`, for a rising curve: the smallest x whose
    /// value is at least `y`. A curve that never reaches it gives 1.
    pub fn invert(&self, y: f64) -> f64 {
        let (mut low, mut high) = (0.0, 1.0);
        if self.eval(low) >= y {
            return low;
        }
        // 2^-40 is far below the 16-bit LUT step.
        for _ in 0..40 {
            let middle = 0.5 * (low + high);
            if self.eval(middle) >= y {
                high = middle;
            } else {
                low = middle;
            }
        }
        high
    }
}

fn interpolate(table: &[f64], x: f64) -> f64 {
    match table {
        [] => x,
        [only] => *only,
        _ => {
            let position = x * (table.len() - 1) as f64;
            let index = (position.floor() as usize).min(table.len() - 2);
            let fraction = position - index as f64;
            table[index] + (table[index + 1] - table[index]) * fraction
        }
    }
}

/// What Denial reads from an ICC profile.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub version: u8,
    pub description: Option<String>,
    /// The red, green and blue colorants as the columns of an RGB-to-XYZ
    /// matrix in the D50 PCS, when the profile has a matrix/TRC part.
    pub colorants: Option<Matrix>,
    /// The tone curve of each channel, device value to relative light.
    pub trc: Option<[Curve; 3]>,
    /// The colorants and tone curves were measured from a lookup table: the
    /// profile has no matrix/TRC part.
    pub from_table: bool,
    /// The calibration curve of each channel, loaded into the video card.
    pub vcgt: Option<[Curve; 3]>,
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn s15f16(data: &[u8], at: usize) -> Option<f64> {
    Some(f64::from(be32(data, at)? as i32) / 65536.0)
}

/// Reads an ICC profile of version 2 or 4 for a three-channel RGB device.
pub fn parse(data: &[u8]) -> Result<Profile, String> {
    let declared = be32(data, 0).ok_or("the file is too short for an ICC profile")? as usize;
    if data.len() < HEADER_BYTES + 4 || data.get(36..40) != Some(b"acsp") {
        return Err("not an ICC profile".into());
    }
    if declared > MAX_PROFILE_BYTES {
        return Err("the profile is larger than 32 MiB".into());
    }
    let data = data
        .get(..declared)
        .filter(|data| data.len() >= HEADER_BYTES + 4)
        .ok_or("the profile is shorter than its header says")?;
    let version = data[8];
    if version != 2 && version != 4 {
        return Err(format!("ICC version {version} is not supported"));
    }
    if &data[16..20] != b"RGB " {
        return Err("only RGB profiles are supported".into());
    }
    let xyz_pcs = &data[20..24] == b"XYZ ";

    let count = be32(data, HEADER_BYTES).unwrap_or(0) as usize;
    if count > (data.len() - HEADER_BYTES - 4) / 12 {
        return Err("the tag table runs past the end of the profile".into());
    }
    let mut tags = Vec::with_capacity(count);
    for index in 0..count {
        let at = HEADER_BYTES + 4 + index * 12;
        let signature = &data[at..at + 4];
        let (offset, size) = (be32(data, at + 4), be32(data, at + 8));
        let body = offset
            .zip(size)
            .and_then(|(offset, size)| {
                let start = offset as usize;
                data.get(start..start.checked_add(size as usize)?)
            })
            .filter(|body| body.len() >= 8)
            .ok_or_else(|| {
                format!(
                    "tag {} lies outside the profile",
                    String::from_utf8_lossy(signature)
                )
            })?;
        tags.push((signature, body));
    }
    let tag = |signature: &[u8; 4]| {
        tags.iter()
            .find(|(name, _)| *name == signature)
            .map(|(_, body)| *body)
    };
    let invalid = |name: &str| format!("the {name} tag is malformed");

    let description = tag(b"desc").and_then(text);
    let colorant = |name: &str| -> Result<Option<[f64; 3]>, String> {
        let signature: [u8; 4] = name.as_bytes().try_into().expect("four-letter tag");
        tag(&signature)
            .map(|body| read_xyz(body).ok_or_else(|| invalid(name)))
            .transpose()
    };
    let colorants = match (colorant("rXYZ")?, colorant("gXYZ")?, colorant("bXYZ")?) {
        (Some(r), Some(g), Some(b)) if xyz_pcs => {
            let columns = [r, g, b];
            Some(std::array::from_fn(|row| {
                std::array::from_fn(|column| columns[column][row])
            }))
        }
        _ => None,
    };
    let curve = |name: &str| -> Result<Option<Curve>, String> {
        let signature: [u8; 4] = name.as_bytes().try_into().expect("four-letter tag");
        tag(&signature)
            .map(|body| read_curve(body).ok_or_else(|| invalid(name)))
            .transpose()
    };
    let trc = match (curve("rTRC")?, curve("gTRC")?, curve("bTRC")?) {
        (Some(r), Some(g), Some(b)) if colorants.is_some() => Some([r, g, b]),
        _ => None,
    };
    let vcgt = tag(b"vcgt")
        .map(|body| read_vcgt(body).ok_or_else(|| invalid("vcgt")))
        .transpose()?;
    // A matrix without its curves, or curves without a matrix, is no
    // matrix/TRC part.
    let mut colorants = colorants.filter(|_| trc.is_some());
    let mut trc = trc;
    let mut from_table = false;
    if colorants.is_none() {
        let pcs = match &data[20..24] {
            b"XYZ " => Some(Pcs::Xyz),
            b"Lab " => Some(Pcs::Lab),
            _ => None,
        };
        for name in ["A2B1", "A2B0"] {
            let signature: [u8; 4] = name.as_bytes().try_into().expect("four-letter tag");
            let Some(body) = tag(&signature) else {
                continue;
            };
            let pcs = pcs.ok_or("the profile connects through neither XYZ nor Lab")?;
            let table = DeviceTable::read(body, pcs).ok_or_else(|| invalid(name))?;
            let (measured, curves) = table
                .measure()
                .ok_or_else(|| format!("the {name} table shows no rising red, green and blue"))?;
            (colorants, trc, from_table) = (Some(measured), Some(curves), true);
            break;
        }
    }
    Ok(Profile {
        version,
        description,
        colorants,
        trc,
        from_table,
        vcgt,
    })
}

/// How a table's output reaches the D50 PCS.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pcs {
    Xyz,
    Lab,
}

/// Samples of a channel's curve drawn from a table for the matrix model.
const MEASURED_SAMPLES: usize = 1024;

/// A device-to-PCS lookup table for three device channels: input curves,
/// a grid, then in `mAB` the M curves and a matrix, then output curves.
struct DeviceTable {
    input: [Curve; 3],
    grid: [usize; 3],
    /// Output triples, the first input channel slowest, over 0..1.
    clut: Vec<[f64; 3]>,
    middle: Option<([Curve; 3], [f64; 12])>,
    output: [Curve; 3],
    /// Maps the output, 0..1 per channel, to D50 XYZ.
    encoding: Encoding,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoding {
    Xyz,
    /// lut16's Lab: 0xff00 is L 100 and a, b 127.
    LegacyLab,
    Lab,
}

impl DeviceTable {
    fn read(body: &[u8], pcs: Pcs) -> Option<Self> {
        let (inputs, outputs) = (*body.get(8)?, *body.get(9)?);
        if inputs != 3 || outputs != 3 {
            return None;
        }
        let kind: &[u8] = &body[..4];
        let encoding = match (pcs, kind) {
            (Pcs::Xyz, _) => Encoding::Xyz,
            (Pcs::Lab, b"mft2") => Encoding::LegacyLab,
            (Pcs::Lab, _) => Encoding::Lab,
        };
        match kind {
            b"mft1" | b"mft2" => {
                // lut8 and lut16: the matrix applies to XYZ input only.
                let points = usize::from(*body.get(10)?);
                let wide = kind == b"mft2";
                let (input_entries, output_entries, mut at) = if wide {
                    (
                        usize::from(be16(body, 48)?),
                        usize::from(be16(body, 50)?),
                        52,
                    )
                } else {
                    (256, 256, 48)
                };
                if points < 2 || input_entries < 2 || output_entries < 2 {
                    return None;
                }
                let sample = |at: usize| -> Option<f64> {
                    Some(if wide {
                        f64::from(be16(body, at)?) / 65535.0
                    } else {
                        f64::from(*body.get(at)?) / 255.0
                    })
                };
                let width = if wide { 2 } else { 1 };
                let table = |at: &mut usize, entries: usize| -> Option<[Curve; 3]> {
                    let mut curves = Vec::with_capacity(3);
                    for _ in 0..3 {
                        let values = (0..entries)
                            .map(|index| sample(*at + index * width))
                            .collect::<Option<Vec<_>>>()?;
                        *at += entries * width;
                        curves.push(Curve::Table(values));
                    }
                    curves.try_into().ok()
                };
                let input = table(&mut at, input_entries)?;
                let nodes = points.checked_pow(3)?;
                let clut = (0..nodes)
                    .map(|node| {
                        let base = at + node * 3 * width;
                        Some([
                            sample(base)?,
                            sample(base + width)?,
                            sample(base + 2 * width)?,
                        ])
                    })
                    .collect::<Option<Vec<_>>>()?;
                at += nodes * 3 * width;
                let output = table(&mut at, output_entries)?;
                Some(Self {
                    input,
                    grid: [points; 3],
                    clut,
                    middle: None,
                    output,
                    encoding,
                })
            }
            b"mAB " => {
                let offset = |at: usize| be32(body, at).map(|offset| offset as usize);
                let (b, matrix, m, clut, a) = (
                    offset(12)?,
                    offset(16)?,
                    offset(20)?,
                    offset(24)?,
                    offset(28)?,
                );
                let identity = || [Curve::Gamma(1.0), Curve::Gamma(1.0), Curve::Gamma(1.0)];
                let curves = |at: usize| -> Option<[Curve; 3]> {
                    let mut at = at;
                    let mut curves = Vec::with_capacity(3);
                    for _ in 0..3 {
                        let (curve, length) = curve_element(body.get(at..)?)?;
                        curves.push(curve);
                        at += length.next_multiple_of(4);
                    }
                    curves.try_into().ok()
                };
                // B curves are required; the rest may be absent.
                let output = curves((b != 0).then_some(b)?)?;
                let input = if a != 0 { curves(a)? } else { identity() };
                let middle = if m != 0 && matrix != 0 {
                    let values: [f64; 12] = (0..12)
                        .map(|index| s15f16(body, matrix + index * 4))
                        .collect::<Option<Vec<_>>>()?
                        .try_into()
                        .ok()?;
                    Some((curves(m)?, values))
                } else {
                    None
                };
                let (grid, clut) = if clut != 0 {
                    let grid = [
                        usize::from(*body.get(clut)?),
                        usize::from(*body.get(clut + 1)?),
                        usize::from(*body.get(clut + 2)?),
                    ];
                    if grid.iter().any(|&points| points < 2) {
                        return None;
                    }
                    let width = usize::from(*body.get(clut + 16)?);
                    if width != 1 && width != 2 {
                        return None;
                    }
                    let sample = |at: usize| -> Option<f64> {
                        Some(if width == 2 {
                            f64::from(be16(body, at)?) / 65535.0
                        } else {
                            f64::from(*body.get(at)?) / 255.0
                        })
                    };
                    let nodes = grid[0].checked_mul(grid[1])?.checked_mul(grid[2])?;
                    let data = clut + 20;
                    let values = (0..nodes)
                        .map(|node| {
                            let base = data + node * 3 * width;
                            Some([
                                sample(base)?,
                                sample(base + width)?,
                                sample(base + 2 * width)?,
                            ])
                        })
                        .collect::<Option<Vec<_>>>()?;
                    (grid, values)
                } else {
                    // No grid: the input passes through.
                    (
                        [2; 3],
                        (0..8)
                            .map(|node| [(node >> 2) & 1, (node >> 1) & 1, node & 1].map(f64::from))
                            .collect(),
                    )
                };
                Some(Self {
                    input,
                    grid,
                    clut,
                    middle,
                    output,
                    encoding,
                })
            }
            _ => None,
        }
    }

    /// The D50 XYZ that device values `rgb` show.
    fn eval(&self, rgb: [f64; 3]) -> [f64; 3] {
        let input: [f64; 3] = std::array::from_fn(|channel| self.input[channel].eval(rgb[channel]));
        let mut value = self.lookup(input);
        if let Some((curves, matrix)) = &self.middle {
            let curved: [f64; 3] =
                std::array::from_fn(|channel| curves[channel].eval(value[channel]));
            value = std::array::from_fn(|row| {
                (0..3)
                    .map(|column| matrix[row * 3 + column] * curved[column])
                    .sum::<f64>()
                    + matrix[9 + row]
            });
        }
        let out: [f64; 3] =
            std::array::from_fn(|channel| self.output[channel].eval(value[channel]));
        match self.encoding {
            Encoding::Xyz => out.map(|value| value * 65535.0 / 32768.0),
            Encoding::LegacyLab => lab_to_xyz(out.map(|value| value * 65535.0 / 65280.0)),
            Encoding::Lab => lab_to_xyz(out),
        }
    }

    /// The grid, trilinearly interpolated.
    fn lookup(&self, input: [f64; 3]) -> [f64; 3] {
        let mut low = [0usize; 3];
        let mut fraction = [0.0f64; 3];
        for channel in 0..3 {
            let position = input[channel].clamp(0.0, 1.0) * (self.grid[channel] - 1) as f64;
            low[channel] = (position.floor() as usize).min(self.grid[channel] - 2);
            fraction[channel] = position - low[channel] as f64;
        }
        let mut value = [0.0; 3];
        for corner in 0..8 {
            let step = [(corner >> 2) & 1, (corner >> 1) & 1, corner & 1];
            let weight: f64 = (0..3)
                .map(|channel| {
                    if step[channel] == 1 {
                        fraction[channel]
                    } else {
                        1.0 - fraction[channel]
                    }
                })
                .product();
            if weight == 0.0 {
                continue;
            }
            let node = ((low[0] + step[0]) * self.grid[1] + low[1] + step[1]) * self.grid[2]
                + low[2]
                + step[2];
            for (sum, sample) in value.iter_mut().zip(self.clut[node]) {
                *sum += weight * sample;
            }
        }
        value
    }

    /// The matrix model of the table: each channel's colorant at full drive
    /// above black, as the columns of an RGB-to-XYZ matrix, and its tone
    /// curve as its light along that colorant. None when a channel adds no
    /// light.
    fn measure(&self) -> Option<(Matrix, [Curve; 3])> {
        let black = self.eval([0.0; 3]);
        let above = |rgb: [f64; 3]| -> [f64; 3] {
            let xyz = self.eval(rgb);
            std::array::from_fn(|index| xyz[index] - black[index])
        };
        let mut columns = [[0.0; 3]; 3];
        let mut curves = Vec::with_capacity(3);
        for channel in 0..3 {
            let mut full = [0.0; 3];
            full[channel] = 1.0;
            let colorant = above(full);
            let length = colorant.iter().map(|value| value * value).sum::<f64>();
            if !(length.is_finite() && length > 1e-8 && colorant[1] > 0.0) {
                return None;
            }
            columns[channel] = colorant;
            let mut highest = 0.0f64;
            let table = (0..MEASURED_SAMPLES)
                .map(|index| {
                    let mut drive = [0.0; 3];
                    drive[channel] = index as f64 / (MEASURED_SAMPLES - 1) as f64;
                    let light = above(drive);
                    let along =
                        (0..3).map(|axis| light[axis] * colorant[axis]).sum::<f64>() / length;
                    // A running maximum keeps the inverse well defined.
                    highest = highest.max(along.clamp(0.0, 1.0));
                    highest
                })
                .collect();
            curves.push(Curve::Table(table));
        }
        let matrix = std::array::from_fn(|row| std::array::from_fn(|column| columns[column][row]));
        Some((matrix, curves.try_into().ok()?))
    }
}

/// CIE Lab, encoded over 0..1 per channel (L 0..100, a and b -128..127),
/// to XYZ with the D50 white.
fn lab_to_xyz(encoded: [f64; 3]) -> [f64; 3] {
    const WHITE: [f64; 3] = [0.9642, 1.0, 0.8249];
    let l = encoded[0] * 100.0;
    let (a, b) = (encoded[1] * 255.0 - 128.0, encoded[2] * 255.0 - 128.0);
    let fy = (l + 16.0) / 116.0;
    let f = [fy + a / 500.0, fy, fy - b / 200.0];
    let inverse = |t: f64| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            3.0 * (6.0f64 / 29.0).powi(2) * (t - 4.0 / 29.0)
        }
    };
    std::array::from_fn(|index| WHITE[index] * inverse(f[index]))
}

fn read_xyz(body: &[u8]) -> Option<[f64; 3]> {
    if &body[..4] != b"XYZ " {
        return None;
    }
    Some([s15f16(body, 8)?, s15f16(body, 12)?, s15f16(body, 16)?])
}

fn read_curve(body: &[u8]) -> Option<Curve> {
    match curve_element(body)?.0 {
        // Measured curves can wobble; a running maximum keeps the inverse
        // well defined.
        Curve::Table(table) => {
            let mut highest = 0.0f64;
            Some(Curve::Table(
                table
                    .into_iter()
                    .map(|value| {
                        highest = highest.max(value);
                        highest
                    })
                    .collect(),
            ))
        }
        curve => Some(curve),
    }
}

/// A `curv` or `para` element as stored, and the bytes it takes before its
/// padding.
fn curve_element(body: &[u8]) -> Option<(Curve, usize)> {
    match body.get(..4)? {
        b"curv" => {
            let count = be32(body, 8)? as usize;
            let length = count.checked_mul(2)?.checked_add(12)?;
            let curve = match count {
                0 => Curve::Gamma(1.0),
                1 => Curve::Gamma(f64::from(be16(body, 12)?) / 256.0),
                _ => Curve::Table(
                    (0..count)
                        .map(|index| Some(f64::from(be16(body, 12 + index * 2)?) / 65535.0))
                        .collect::<Option<Vec<_>>>()?,
                ),
            };
            Some((curve, length))
        }
        b"para" => {
            let kind = be16(body, 8)?;
            let used = *[1, 3, 4, 5, 7].get(usize::from(kind))?;
            let mut params = [0.0; 7];
            for (index, param) in params.iter_mut().take(used).enumerate() {
                *param = s15f16(body, 12 + index * 4)?;
            }
            let [g, a, ..] = params;
            // Every type raises to g; types 1 and 2 divide by a.
            let divides_by_a = kind == 1 || kind == 2;
            if !(g.is_finite() && g > 0.0) || (divides_by_a && a == 0.0) {
                return None;
            }
            Some((Curve::Parametric(kind, params), 12 + used * 4))
        }
        _ => None,
    }
}

fn read_vcgt(body: &[u8]) -> Option<[Curve; 3]> {
    if &body[..4] != b"vcgt" {
        return None;
    }
    match be32(body, 8)? {
        // A table: channels, entries per channel, bytes per entry, then each
        // channel's entries in turn.
        0 => {
            let (channels, entries, width) = (
                usize::from(be16(body, 12)?),
                usize::from(be16(body, 14)?),
                usize::from(be16(body, 16)?),
            );
            if !matches!(channels, 1 | 3) || entries < 2 || !matches!(width, 1 | 2) {
                return None;
            }
            let channel = |channel: usize| -> Option<Curve> {
                let start = 18 + channel * entries * width;
                (0..entries)
                    .map(|index| {
                        let at = start + index * width;
                        Some(match width {
                            1 => f64::from(*body.get(at)?) / 255.0,
                            _ => f64::from(be16(body, at)?) / 65535.0,
                        })
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(Curve::Table)
            };
            let first = channel(0)?;
            if channels == 1 {
                return Some([first.clone(), first.clone(), first]);
            }
            Some([first, channel(1)?, channel(2)?])
        }
        // A formula per channel: minimum + (maximum - minimum) * x^gamma.
        1 => {
            let channel = |channel: usize| -> Option<Curve> {
                let at = 12 + channel * 12;
                let (gamma, low, high) = (
                    s15f16(body, at)?,
                    s15f16(body, at + 4)?,
                    s15f16(body, at + 8)?,
                );
                (gamma.is_finite() && gamma > 0.0).then(|| {
                    Curve::Table(
                        (0..FORMULA_SAMPLES)
                            .map(|index| {
                                let x = index as f64 / (FORMULA_SAMPLES - 1) as f64;
                                low + (high - low) * x.powf(gamma)
                            })
                            .collect(),
                    )
                })
            };
            Some([channel(0)?, channel(1)?, channel(2)?])
        }
        _ => None,
    }
}

/// A `desc` (version 2) or `mluc` (version 4) text, English when it has it.
fn text(body: &[u8]) -> Option<String> {
    let text = match &body[..4] {
        b"desc" => {
            let length = be32(body, 8)? as usize;
            let ascii = body.get(12..12 + length)?;
            let end = ascii.iter().position(|&b| b == 0).unwrap_or(ascii.len());
            String::from_utf8_lossy(&ascii[..end]).into_owned()
        }
        b"mluc" => {
            let (records, record_size) = (be32(body, 8)? as usize, be32(body, 12)? as usize);
            if record_size < 12 {
                return None;
            }
            let record = |index: usize| {
                let at = 16 + index * record_size;
                Some((
                    body.get(at..at + 2)?,
                    be32(body, at + 4)?,
                    be32(body, at + 8)?,
                ))
            };
            let (_, length, offset) = (0..records.min(256))
                .filter_map(record)
                .find(|(language, ..)| *language == b"en")
                .or_else(|| record(0))?;
            let start = offset as usize;
            let units = body
                .get(start..start.checked_add(length as usize)?)?
                .chunks_exact(2)
                .map(|unit| u16::from_be_bytes([unit[0], unit[1]]))
                .collect::<Vec<_>>();
            String::from_utf16_lossy(&units)
        }
        _ => return None,
    };
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!text.is_empty()).then(|| text.chars().take(200).collect())
}

/// How far, in relative light, a tone curve may stray from the transfer
/// function it is named as: a few steps of an 8-bit signal.
const CURVE_TOLERANCE: f64 = 0.004;

/// The image description an application's ICC profile stands for, as
/// `wp_image_description_creator_icc_v1` hands it over: its primaries,
/// adapted to D65 as relative colorimetric intent does, and its tone curve
/// as the transfer function it matches. A profile whose three curves differ,
/// or follow none of a pure power, the sRGB curve or BT.1886, is refused.
pub fn client_description(data: &[u8]) -> Result<ImageDescription, String> {
    if !matches!(data.get(12..16), Some(b"mntr" | b"spac")) {
        return Err("only display and color space profiles describe pixels".into());
    }
    let profile = parse(data)?;
    let (Some(colorants), Some(trc)) = (profile.colorants, profile.trc.as_ref()) else {
        return Err("the profile has neither a matrix/TRC part nor a device-to-PCS table".into());
    };
    let tf = transfer_function(trc)
        .ok_or("the profile's tone curves follow no transfer function Denial can show")?;
    let white = apply(colorants, [1.0; 3]);
    let to_d65 = multiply(
        bradford(white, xyz(SRGB[3])).ok_or("the profile has no usable white")?,
        colorants,
    );
    let mut primaries = [SRGB[3]; 4];
    for (channel, primary) in primaries.iter_mut().take(3).enumerate() {
        let column = [to_d65[0][channel], to_d65[1][channel], to_d65[2][channel]];
        let sum: f64 = column.iter().sum();
        if !(sum.is_finite() && sum > 0.0) {
            return Err("a colorant of the profile holds no light".into());
        }
        // In millionths, as clients send primaries; the profile's 16.16
        // fixed point can put a primary on the spectrum's edge a hair past
        // it.
        let x = (column[0] / sum * 1e6).round() / 1e6;
        let y = (column[1] / sum * 1e6).round() / 1e6;
        *primary = (x, y.min(1.0 - x));
    }
    let luminances = tf.default_luminances();
    let description = ImageDescription {
        tf,
        primaries,
        primaries_named: None,
        luminances,
        target_primaries: primaries,
        target_luminance: (luminances.min, luminances.max),
        max_cll: None,
        max_fall: None,
    };
    if description.supported() {
        Ok(description)
    } else {
        Err("the profile's primaries do not describe a color space".into())
    }
}

/// The transfer function three tone curves follow, when they are one curve:
/// the sRGB curve or the pure power through the curve's middle, whichever
/// lies closer (they differ by little more than the tolerance). BT.1886 on
/// a display with a true black is the power 2.4.
fn transfer_function(trc: &[Curve; 3]) -> Option<TransferFunction> {
    let samples = || (1..=64).map(|index| f64::from(index) / 64.0);
    let distance = |f: &dyn Fn(f64) -> f64| {
        samples()
            .map(|x| (trc[0].eval(x) - f(x)).abs())
            .fold(0.0, f64::max)
    };
    let same = samples().all(|x| {
        let red = trc[0].eval(x);
        (trc[1].eval(x) - red).abs() <= CURVE_TOLERANCE
            && (trc[2].eval(x) - red).abs() <= CURVE_TOLERANCE
    });
    if !same {
        return None;
    }
    let srgb = distance(&|x: f64| {
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    });
    let middle = trc[0].eval(0.5);
    let power = (middle > 0.0 && middle < 1.0)
        .then(|| (middle.ln() / 0.5f64.ln() * 10_000.0).round())
        .filter(|exponent| (10_000.0..=100_000.0).contains(exponent))
        .map(|exponent| {
            let gamma = exponent / 10_000.0;
            (exponent as u32, distance(&|x: f64| x.powf(gamma)))
        });
    match power {
        Some((exponent, error)) if error <= CURVE_TOLERANCE && error < srgb => {
            Some(TransferFunction::Power(exponent))
        }
        _ if srgb <= CURVE_TOLERANCE => Some(TransferFunction::Named(tf::COMPOUND_POWER_2_4)),
        _ => None,
    }
}

impl Profile {
    /// Linear sRGB to the display's linear RGB, relative colorimetric: sRGB
    /// white lands on the profile's white. None without a matrix/TRC part.
    pub fn srgb_to_display(&self) -> Option<Matrix> {
        let colorants = self.colorants?;
        let white = apply(colorants, [1.0, 1.0, 1.0]);
        let adapt = bradford(xyz(SRGB[3]), white)?;
        Some(multiply(
            invert(colorants)?,
            multiply(adapt, rgb_to_xyz(SRGB)?),
        ))
    }

    /// The display's `GAMMA_LUT` for a gamma 2.2 encoded signal: each
    /// channel's light through the inverse of its tone curve, then through
    /// the calibration curve. Red, then green, then blue, `size` entries
    /// each. None when the profile has neither curve.
    pub fn output_ramp(&self, size: usize) -> Option<Vec<u16>> {
        if (self.trc.is_none() && self.vcgt.is_none()) || size < 2 {
            return None;
        }
        let mut ramp = Vec::with_capacity(size * 3);
        for channel in 0..3 {
            for index in 0..size {
                let signal = index as f64 / (size - 1) as f64;
                let device = self
                    .trc
                    .as_ref()
                    .map_or(signal, |trc| trc[channel].invert(signal.powf(2.2)));
                let value = self
                    .vcgt
                    .as_ref()
                    .map_or(device, |vcgt| vcgt[channel].eval(device));
                ramp.push((value.clamp(0.0, 1.0) * 65535.0).round() as u16);
            }
        }
        Some(ramp)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

    fn fixed(value: f64) -> [u8; 4] {
        ((value * 65536.0).round() as i32).to_be_bytes()
    }

    fn xyz_tag(v: [f64; 3]) -> Vec<u8> {
        let mut body = b"XYZ \0\0\0\0".to_vec();
        for value in v {
            body.extend_from_slice(&fixed(value));
        }
        body
    }

    pub(crate) fn gamma_tag(gamma: f64) -> Vec<u8> {
        let mut body = b"curv\0\0\0\0".to_vec();
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&((gamma * 256.0).round() as u16).to_be_bytes());
        body
    }

    fn desc_tag(text: &str) -> Vec<u8> {
        let mut body = b"desc\0\0\0\0".to_vec();
        body.extend_from_slice(&(text.len() as u32 + 1).to_be_bytes());
        body.extend_from_slice(text.as_bytes());
        body.push(0);
        body
    }

    /// A 16-bit, three-channel `vcgt` table built from one function.
    fn vcgt_tag(entries: u16, f: impl Fn(usize, f64) -> f64) -> Vec<u8> {
        let mut body = b"vcgt\0\0\0\0".to_vec();
        body.extend_from_slice(&0u32.to_be_bytes());
        for value in [3u16, entries, 2] {
            body.extend_from_slice(&value.to_be_bytes());
        }
        for channel in 0..3 {
            for index in 0..entries {
                let x = f64::from(index) / f64::from(entries - 1);
                let value = (f(channel, x).clamp(0.0, 1.0) * 65535.0).round() as u16;
                body.extend_from_slice(&value.to_be_bytes());
            }
        }
        body
    }

    /// A profile file from its tags, each padded to four bytes.
    pub(crate) fn profile_bytes(version: u8, tags: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut data = vec![0u8; HEADER_BYTES];
        data[8] = version;
        data[12..16].copy_from_slice(b"mntr");
        data[16..20].copy_from_slice(b"RGB ");
        data[20..24].copy_from_slice(b"XYZ ");
        data[36..40].copy_from_slice(b"acsp");
        data.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut offset = HEADER_BYTES + 4 + tags.len() * 12;
        let mut bodies = Vec::new();
        for (signature, body) in tags {
            data.extend_from_slice(*signature);
            data.extend_from_slice(&(offset as u32).to_be_bytes());
            data.extend_from_slice(&(body.len() as u32).to_be_bytes());
            let mut body = body.clone();
            body.resize(body.len().next_multiple_of(4), 0);
            offset += body.len();
            bodies.extend(body);
        }
        data.extend(bodies);
        let size = data.len() as u32;
        data[..4].copy_from_slice(&size.to_be_bytes());
        data
    }

    /// The colorants of `primaries` adapted to D50, as a profile stores them.
    fn colorants(primaries: super::super::color_space::Chromaticities) -> [[f64; 3]; 3] {
        let matrix = multiply(
            bradford(xyz(primaries[3]), D50).unwrap(),
            rgb_to_xyz(primaries).unwrap(),
        );
        std::array::from_fn(|column| std::array::from_fn(|row| matrix[row][column]))
    }

    pub(crate) fn matrix_profile(
        primaries: super::super::color_space::Chromaticities,
        trc: Vec<u8>,
        extra: Vec<(&'static [u8; 4], Vec<u8>)>,
    ) -> Vec<u8> {
        let [r, g, b] = colorants(primaries);
        let mut tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
            (b"desc", desc_tag("Test display")),
            (b"rXYZ", xyz_tag(r)),
            (b"gXYZ", xyz_tag(g)),
            (b"bXYZ", xyz_tag(b)),
            (b"rTRC", trc.clone()),
            (b"gTRC", trc.clone()),
            (b"bTRC", trc),
        ];
        tags.extend(extra);
        profile_bytes(2, &tags)
    }

    const DISPLAY_P3: super::super::color_space::Chromaticities = [
        (0.680, 0.320),
        (0.265, 0.690),
        (0.150, 0.060),
        (0.3127, 0.3290),
    ];

    #[test]
    fn a_matrix_profile_reads_its_parts() {
        let profile = parse(&matrix_profile(SRGB, gamma_tag(2.2), vec![])).unwrap();
        assert_eq!(profile.version, 2);
        assert_eq!(profile.description.as_deref(), Some("Test display"));
        assert!(profile.vcgt.is_none());
        let trc = profile.trc.as_ref().expect("tone curves");
        assert!(matches!(trc[0], Curve::Gamma(g) if (g - 2.199).abs() < 0.01));
        let white = apply(profile.colorants.unwrap(), [1.0; 3]);
        for (a, b) in white.iter().zip(D50) {
            assert!((a - b).abs() < 1e-3, "{white:?}");
        }
    }

    #[test]
    fn an_srgb_profile_needs_no_gamut_change() {
        let profile = parse(&matrix_profile(SRGB, gamma_tag(2.2), vec![])).unwrap();
        let matrix = profile.srgb_to_display().unwrap();
        for (row, values) in matrix.iter().enumerate() {
            for (column, value) in values.iter().enumerate() {
                let expected = if row == column { 1.0 } else { 0.0 };
                assert!((value - expected).abs() < 1e-3, "{matrix:?}");
            }
        }
    }

    #[test]
    fn a_wide_gamut_profile_keeps_white_and_narrows_srgb() {
        let profile = parse(&matrix_profile(DISPLAY_P3, gamma_tag(2.2), vec![])).unwrap();
        let matrix = profile.srgb_to_display().unwrap();
        let white = apply(matrix, [1.0; 3]);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 1e-3), "{white:?}");
        // sRGB red in Display P3 (linear): about 0.822, 0.033, 0.017.
        let red = apply(matrix, [1.0, 0.0, 0.0]);
        assert!(
            (red[0] - 0.822).abs() < 0.003 && (red[1] - 0.033).abs() < 0.003,
            "{red:?}"
        );
    }

    #[test]
    fn a_gamma_22_display_without_calibration_has_an_identity_ramp() {
        let profile = parse(&matrix_profile(SRGB, gamma_tag(2.2), vec![])).unwrap();
        let ramp = profile.output_ramp(256).unwrap();
        // The tag stores 2.19921875; that differs from 2.2 by under 0.1 %.
        for (index, value) in ramp.iter().enumerate() {
            let expected = (index % 256) as f64 / 255.0 * 65535.0;
            assert!(
                (f64::from(*value) - expected).abs() < 40.0,
                "{index}: {value}"
            );
        }
    }

    #[test]
    fn the_ramp_inverts_the_tone_curve_and_then_calibrates() {
        let vcgt = vcgt_tag(256, |channel, x| x * [1.0, 0.9, 0.8][channel]);
        let profile = parse(&matrix_profile(SRGB, gamma_tag(2.4), vec![(b"vcgt", vcgt)])).unwrap();
        let ramp = profile.output_ramp(1024).unwrap();
        for channel in 0..3 {
            for index in [0, 100, 512, 1023] {
                let signal = index as f64 / 1023.0;
                let device = signal.powf(2.2 / (614.0 / 256.0));
                let expected = device * [1.0, 0.9, 0.8][channel] * 65535.0;
                let value = f64::from(ramp[channel * 1024 + index]);
                assert!(
                    (value - expected).abs() < 2.0,
                    "{channel} {index}: {value} {expected}"
                );
            }
        }
    }

    #[test]
    fn calibration_alone_loads_as_is() {
        let vcgt = vcgt_tag(16, |_, x| x * x);
        let profile = parse(&profile_bytes(4, &[(b"vcgt", vcgt)])).unwrap();
        assert!(profile.colorants.is_none() && profile.trc.is_none());
        assert!(profile.srgb_to_display().is_none());
        let ramp = profile.output_ramp(4).unwrap();
        assert_eq!(ramp[..4], [0, 7282, 29127, 65535]);
        assert_eq!(ramp[4..8], ramp[..4]);
    }

    #[test]
    fn a_vcgt_formula_is_sampled() {
        let mut body = b"vcgt\0\0\0\0".to_vec();
        body.extend_from_slice(&1u32.to_be_bytes());
        for (gamma, low, high) in [(1.0, 0.0, 1.0), (2.0, 0.0, 1.0), (1.0, 0.1, 0.9)] {
            for value in [gamma, low, high] {
                body.extend_from_slice(&fixed(value));
            }
        }
        let vcgt = read_vcgt(&body).unwrap();
        assert!((vcgt[0].eval(0.5) - 0.5).abs() < 1e-4);
        assert!((vcgt[1].eval(0.5) - 0.25).abs() < 1e-3);
        assert!((vcgt[2].eval(0.0) - 0.1).abs() < 1e-4 && (vcgt[2].eval(1.0) - 0.9).abs() < 1e-4);
    }

    #[test]
    fn parametric_curves_match_their_formulas_and_invert() {
        // The sRGB curve as ICC type 3.
        let srgb = Curve::Parametric(
            3,
            [
                2.4,
                1.0 / 1.055,
                0.055 / 1.055,
                1.0 / 12.92,
                0.04045,
                0.0,
                0.0,
            ],
        );
        for x in [0.0, 0.02, 0.04045, 0.2, 0.5, 1.0] {
            let expected = if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055f64).powf(2.4)
            };
            assert!((srgb.eval(x) - expected).abs() < 1e-7, "{x}");
            assert!((srgb.invert(expected) - x).abs() < 1e-6, "{x}");
        }
        let offset = Curve::Parametric(4, [2.0, 1.0, 0.0, 0.5, 0.1, 0.05, 0.01]);
        assert!((offset.eval(0.05) - 0.035).abs() < 1e-12);
        assert!((offset.eval(0.5) - 0.3).abs() < 1e-12);
        assert_eq!(Curve::Gamma(2.0).invert(2.0), 1.0);
    }

    #[test]
    fn a_measured_table_is_kept_rising() {
        let mut body = b"curv\0\0\0\0".to_vec();
        body.extend_from_slice(&4u32.to_be_bytes());
        for value in [0u16, 30000, 20000, 65535] {
            body.extend_from_slice(&value.to_be_bytes());
        }
        let Some(Curve::Table(table)) = read_curve(&body) else {
            panic!("a table");
        };
        assert_eq!(table[2], table[1]);
    }

    #[test]
    fn a_version_4_description_is_read_in_english() {
        let mut body = b"mluc\0\0\0\0".to_vec();
        body.extend_from_slice(&2u32.to_be_bytes());
        body.extend_from_slice(&12u32.to_be_bytes());
        let (de, en) = ("Anzeige", "Display");
        body.extend_from_slice(b"deDE");
        body.extend_from_slice(&(de.len() as u32 * 2).to_be_bytes());
        body.extend_from_slice(&40u32.to_be_bytes());
        body.extend_from_slice(b"enUS");
        body.extend_from_slice(&(en.len() as u32 * 2).to_be_bytes());
        body.extend_from_slice(&(40 + de.len() as u32 * 2).to_be_bytes());
        for unit in de.encode_utf16().chain(en.encode_utf16()) {
            body.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(text(&body).as_deref(), Some("Display"));
    }

    /// XYZ (D50) to Lab, encoded over 0..1 as v4 stores it.
    fn xyz_to_lab(xyz: [f64; 3]) -> [f64; 3] {
        let f = |t: f64| {
            if t > (6.0f64 / 29.0).powi(3) {
                t.cbrt()
            } else {
                t / (3.0 * (6.0f64 / 29.0).powi(2)) + 4.0 / 29.0
            }
        };
        let [fx, fy, fz] = std::array::from_fn(|index| f(xyz[index] / D50[index]));
        [
            (116.0 * fy - 16.0) / 100.0,
            (500.0 * (fx - fy) + 128.0) / 255.0,
            (200.0 * (fy - fz) + 128.0) / 255.0,
        ]
    }

    /// The light a Display P3 panel with gamma `gamma` shows, in D50 XYZ.
    fn panel(gamma: f64) -> impl Fn([f64; 3]) -> [f64; 3] {
        let [r, g, b] = colorants(DISPLAY_P3);
        move |rgb| {
            let light = rgb.map(|value| value.powf(gamma));
            std::array::from_fn(|row| r[row] * light[0] + g[row] * light[1] + b[row] * light[2])
        }
    }

    /// The grid of `light` at `points` nodes, the first channel slowest.
    fn grid(points: usize, light: impl Fn([f64; 3]) -> [f64; 3]) -> Vec<[f64; 3]> {
        let last = (points - 1) as f64;
        let mut nodes = Vec::new();
        for r in 0..points {
            for g in 0..points {
                for b in 0..points {
                    nodes.push(light([r as f64 / last, g as f64 / last, b as f64 / last]));
                }
            }
        }
        nodes
    }

    fn u16s(values: impl IntoIterator<Item = f64>) -> Vec<u8> {
        values
            .into_iter()
            .flat_map(|value| ((value.clamp(0.0, 1.0) * 65535.0).round() as u16).to_be_bytes())
            .collect()
    }

    /// Checks the measured model against the panel the table was drawn
    /// from: the P3 gamut matrix and a gamma 2.2 tone curve.
    fn matches_the_panel(profile: &Profile) {
        assert!(profile.from_table);
        let reference = parse(&matrix_profile(DISPLAY_P3, gamma_tag(2.2), vec![])).unwrap();
        let (measured, expected) = (
            profile.srgb_to_display().unwrap(),
            reference.srgb_to_display().unwrap(),
        );
        for row in 0..3 {
            for column in 0..3 {
                assert!(
                    (measured[row][column] - expected[row][column]).abs() < 0.01,
                    "{measured:?} {expected:?}"
                );
            }
        }
        let trc = profile.trc.as_ref().unwrap();
        for channel in 0..3 {
            for x in [0.1, 0.25, 0.5, 0.8] {
                let light = trc[channel].eval(x);
                assert!((light - x.powf(2.2)).abs() < 0.01, "{channel} {x}: {light}");
            }
        }
    }

    #[test]
    fn a_lut16_lab_profile_is_measured_into_the_matrix_model() {
        // Linear input curves and a 33-point grid of the gamma 2.2 panel in
        // lut16's legacy Lab.
        let points = 33;
        let light = panel(2.2);
        let mut body = b"mft2\0\0\0\0".to_vec();
        body.extend_from_slice(&[3, 3, points as u8, 0]);
        for row in 0..3 {
            for column in 0..3 {
                body.extend_from_slice(&fixed(if row == column { 1.0 } else { 0.0 }));
            }
        }
        body.extend_from_slice(&2u16.to_be_bytes());
        body.extend_from_slice(&2u16.to_be_bytes());
        for _ in 0..3 {
            body.extend(u16s([0.0, 1.0]));
        }
        for node in grid(points, light) {
            body.extend(u16s(
                xyz_to_lab(node).map(|value| value * 65280.0 / 65535.0),
            ));
        }
        for _ in 0..3 {
            body.extend(u16s([0.0, 1.0]));
        }
        let mut data = profile_bytes(2, &[(b"A2B0", body)]);
        data[20..24].copy_from_slice(b"Lab ");
        matches_the_panel(&parse(&data).unwrap());
    }

    #[test]
    fn an_mab_xyz_profile_with_curves_is_measured_into_the_matrix_model() {
        // The tone curve as the A curves, the gamut in a linear grid.
        let mut body = b"mAB \0\0\0\0".to_vec();
        body.extend_from_slice(&[3, 3, 0, 0]);
        let curve = |gamma: f64| {
            let mut element = b"para\0\0\0\0\0\0\0\0".to_vec();
            element.extend_from_slice(&fixed(gamma));
            element
        };
        let points = 2;
        let mut clut = vec![points as u8; 3];
        clut.resize(16, 0);
        clut.extend_from_slice(&[2, 0, 0, 0]);
        for node in grid(points, panel(1.0)) {
            clut.extend(u16s(node.map(|value| value * 32768.0 / 65535.0)));
        }
        let b_curves: Vec<u8> = (0..3).flat_map(|_| curve(1.0)).collect();
        let a_curves: Vec<u8> = (0..3).flat_map(|_| curve(2.2)).collect();
        let b_at = 32;
        let clut_at = b_at + b_curves.len();
        let a_at = clut_at + clut.len().next_multiple_of(4);
        for offset in [b_at, 0, 0, clut_at, a_at] {
            body.extend_from_slice(&(offset as u32).to_be_bytes());
        }
        body.extend(b_curves);
        clut.resize(clut.len().next_multiple_of(4), 0);
        body.extend(clut);
        body.extend(a_curves);
        matches_the_panel(&parse(&profile_bytes(4, &[(b"A2B1", body)])).unwrap());
    }

    #[test]
    fn a_matrix_profile_keeps_its_matrix_beside_a_table() {
        let mut table = b"mft2\0\0\0\0".to_vec();
        table.extend_from_slice(&[1, 3, 2, 0]);
        let profile = parse(&matrix_profile(
            SRGB,
            gamma_tag(2.2),
            vec![(b"A2B0", table)],
        ))
        .unwrap();
        assert!(!profile.from_table && profile.colorants.is_some());
    }

    #[test]
    fn a_client_profile_becomes_its_primaries_and_transfer_function() {
        let p3 = client_description(&matrix_profile(DISPLAY_P3, gamma_tag(2.2), vec![])).unwrap();
        assert_eq!(p3.tf, TransferFunction::Power(21992));
        for (got, want) in p3.primaries.iter().zip(DISPLAY_P3) {
            assert!(
                (got.0 - want.0).abs() < 1e-3 && (got.1 - want.1).abs() < 1e-3,
                "{got:?} {want:?}"
            );
        }
        let srgb_curve = {
            let mut body = b"para\0\0\0\0\0\x03\0\0".to_vec();
            for value in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
                body.extend_from_slice(&fixed(value));
            }
            body
        };
        let srgb = client_description(&matrix_profile(SRGB, srgb_curve, vec![])).unwrap();
        assert_eq!(srgb.tf, TransferFunction::Named(tf::COMPOUND_POWER_2_4));
    }

    #[test]
    fn client_profiles_that_cannot_be_shown_are_refused() {
        // Red with a different curve from green and blue.
        let mut mixed = matrix_profile(SRGB, gamma_tag(2.2), vec![]);
        let at = mixed
            .windows(4)
            .position(|window| window == b"curv")
            .unwrap();
        mixed[at + 12..at + 14].copy_from_slice(&((1.8f64 * 256.0) as u16).to_be_bytes());
        assert!(
            client_description(&mixed)
                .unwrap_err()
                .contains("transfer function")
        );
        // An input profile describes a camera, not pixels.
        let mut input = matrix_profile(SRGB, gamma_tag(2.2), vec![]);
        input[12..16].copy_from_slice(b"scnr");
        assert!(client_description(&input).is_err());
    }

    #[test]
    fn malformed_profiles_are_refused() {
        let good = matrix_profile(SRGB, gamma_tag(2.2), vec![]);
        assert!(parse(&good).is_ok());
        assert!(parse(&good[..100]).is_err());
        assert!(
            parse(&good[..good.len() - 8]).is_err(),
            "shorter than declared"
        );
        let mut wrong = good.clone();
        wrong[36] = b'x';
        assert!(parse(&wrong).unwrap_err().contains("not an ICC"));
        let mut wrong = good.clone();
        wrong[8] = 5;
        assert!(parse(&wrong).unwrap_err().contains("version 5"));
        let mut wrong = good.clone();
        wrong[16..20].copy_from_slice(b"CMYK");
        assert!(parse(&wrong).is_err());
        let mut wrong = good.clone();
        wrong[HEADER_BYTES..HEADER_BYTES + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(parse(&wrong).unwrap_err().contains("tag table"));
        let mut wrong = good.clone();
        // The first tag's offset, far past the end.
        wrong[HEADER_BYTES + 8..HEADER_BYTES + 12].copy_from_slice(&0x00ff_0000u32.to_be_bytes());
        assert!(parse(&wrong).unwrap_err().contains("outside"));
        let broken = matrix_profile(SRGB, b"curv\0\0\0\0\0\0\0\x09".to_vec(), vec![]);
        assert!(parse(&broken).unwrap_err().contains("rTRC"));
        let zero = matrix_profile(
            SRGB,
            {
                let mut body = b"para\0\0\0\0\0\x01\0\0".to_vec();
                for value in [2.2, 0.0, 0.0] {
                    body.extend_from_slice(&fixed(value));
                }
                body
            },
            vec![],
        );
        assert!(parse(&zero).is_err(), "type 1 with a = 0 divides by zero");
    }
}
