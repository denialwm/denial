//! The tuning editor's grade, baked over a target's base look into the one
//! 3D LUT the renderer already applies. Both work on the scene's encoded
//! values: sRGB primaries, gamma 2.2, SDR white at 1.
//!
//! The grade runs in the order a display's CRTC color stages run, so that a
//! grade without vibrance can be shown by them instead of a table, and look
//! the same: vibrance (a table only), then one 3x3 matrix on the encoded
//! values (white balance, exposure, saturation: the CTM), each result
//! clamped to 0..1, then one curve per channel (contrast, lift, gamma,
//! gain: the gamma LUT).
// Only the Flutter compositor reads displays and applies looks.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::output_color::Lut;

/// Zero everywhere is the identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Grade {
    /// Stops.
    pub exposure: f32,
    /// Log2 of the slope at middle grey; the ends stay put.
    pub contrast: f32,
    /// Added to a saturation factor of one.
    pub saturation: f32,
    /// Saturation that favours dull colors over vivid ones.
    pub vibrance: f32,
    /// Warmer above zero, cooler below.
    pub temperature: f32,
    /// Magenta above zero, green below.
    pub tint: f32,
    /// Shadows: added per channel, fading out towards white.
    pub lift: [f32; 3],
    /// Midtones: log2 of the inverse power per channel.
    pub gamma: [f32; 3],
    /// Highlights: log2 of the multiplier per channel.
    pub gain: [f32; 3],
}

/// Each control's range; the editor's sliders span the same.
const EXPOSURE: f32 = 3.0;
const CONTRAST: f32 = 1.5;
const LIFT: f32 = 0.25;
const GAMMA_GAIN: f32 = 1.5;

/// The size a grade without a base look bakes at.
const GRADE_LUT_SIZE: usize = 33;

/// Middle grey, encoded: the contrast pivot.
const PIVOT: f32 = 0.458_7;

/// Rec. 709 luminance weights: saturation turns around this.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

impl Grade {
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        let scalars = [
            ("exposure", self.exposure, EXPOSURE),
            ("contrast", self.contrast, CONTRAST),
            ("saturation", self.saturation, 1.0),
            ("vibrance", self.vibrance, 1.0),
            ("temperature", self.temperature, 1.0),
            ("tint", self.tint, 1.0),
        ];
        let channels = [
            ("lift", self.lift, LIFT),
            ("gamma", self.gamma, GAMMA_GAIN),
            ("gain", self.gain, GAMMA_GAIN),
        ];
        let values = scalars.into_iter().chain(
            channels
                .into_iter()
                .flat_map(|(name, rgb, range)| rgb.map(|value| (name, value, range))),
        );
        for (name, value, range) in values {
            if !value.is_finite() || value.abs() > range {
                return Err(format!("{name} {value} is outside -{range}..={range}"));
            }
        }
        Ok(())
    }

    /// Whether only a 3D table can show this grade: vibrance weighs each
    /// color by its own chroma, which no matrix or per-channel curve does.
    pub fn needs_table(&self) -> bool {
        self.vibrance != 0.0
    }

    /// Whether the matrix stage is the identity: no white balance,
    /// exposure or saturation.
    pub fn matrix_is_identity(&self) -> bool {
        [self.exposure, self.temperature, self.tint, self.saturation] == [0.0; 4]
    }

    /// Whether the curve stage is the identity: no contrast, lift, gamma or
    /// gain.
    pub fn curves_are_identity(&self) -> bool {
        self.contrast == 0.0 && [self.lift, self.gamma, self.gain] == [[0.0; 3]; 3]
    }

    /// The matrix stage, row-major (`out[r] = Σ m[3r + c] · in[c]`) on
    /// encoded values: white balance and exposure scale each channel, then
    /// saturation turns around luminance.
    pub fn matrix(&self) -> [f32; 9] {
        let balance = white_balance(self.temperature, self.tint);
        let scale = self.exposure.exp2();
        // A gain on light is the same gain to the 1/2.2 on encoded values.
        let channel = balance.map(|gain| (gain * scale).powf(1.0 / 2.2));
        let saturation = 1.0 + self.saturation;
        let mut matrix = [0.0; 9];
        for row in 0..3 {
            for column in 0..3 {
                let identity = if row == column { saturation } else { 0.0 };
                matrix[row * 3 + column] =
                    (identity + (1.0 - saturation) * LUMA[column]) * channel[column];
            }
        }
        matrix
    }

    /// The curve stage: one curve per channel over encoded values in 0..1.
    pub fn curves(&self) -> Curves {
        Curves {
            slope: self.contrast.exp2(),
            lift: self.lift,
            gain: self.gain.map(f32::exp2),
            power: self.gamma.map(|gamma| (-gamma).exp2()),
        }
    }

    /// The grade's constants, worked out once per bake.
    fn prepared(&self) -> Prepared {
        Prepared {
            vibrance: self.vibrance,
            matrix: self.matrix(),
            curves: self.curves(),
        }
    }
}

/// The grade's per-channel curves: contrast around middle grey, then lift,
/// gain and gamma.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curves {
    slope: f32,
    lift: [f32; 3],
    gain: [f32; 3],
    power: [f32; 3],
}

impl Curves {
    /// `channel`'s curve at the encoded value `v`, both in 0..1.
    pub fn apply(&self, channel: usize, v: f32) -> f32 {
        let v = contrast_curve(v.clamp(0.0, 1.0), self.slope);
        let lifted = v + self.lift[channel] * (1.0 - v);
        (lifted * self.gain[channel])
            .max(0.0)
            .powf(self.power[channel])
            .min(1.0)
    }
}

struct Prepared {
    vibrance: f32,
    matrix: [f32; 9],
    curves: Curves,
}

impl Prepared {
    /// One encoded color through the grade.
    fn apply(&self, encoded: [f32; 3]) -> [f32; 3] {
        let decode = |v: f32| v.max(0.0).powf(2.2);
        let encode = |v: f32| v.max(0.0).powf(1.0 / 2.2);
        // Vibrance acts on light around its luminance, more on dull colors.
        let encoded = if self.vibrance == 0.0 {
            encoded.map(|v| v.clamp(0.0, 1.0))
        } else {
            let light = encoded.map(decode);
            let luma = LUMA[0] * light[0] + LUMA[1] * light[1] + LUMA[2] * light[2];
            let high = light[0].max(light[1]).max(light[2]);
            let low = light[0].min(light[1]).min(light[2]);
            let chroma = if high > 0.0 { (high - low) / high } else { 0.0 };
            let factor = (1.0 + self.vibrance * (1.0 - chroma)).max(0.0);
            light.map(|v| encode(luma + (v - luma) * factor).min(1.0))
        };
        let m = &self.matrix;
        let mixed = [0, 1, 2].map(|row| {
            (m[row * 3] * encoded[0] + m[row * 3 + 1] * encoded[1] + m[row * 3 + 2] * encoded[2])
                .clamp(0.0, 1.0)
        });
        [0, 1, 2].map(|channel| self.curves.apply(channel, mixed[channel]))
    }
}

/// Channel gains that move white along warm-cool and green-magenta while
/// keeping its luminance.
fn white_balance(temperature: f32, tint: f32) -> [f32; 3] {
    let gains = [
        (0.25 * temperature).exp2(),
        (-0.2 * tint).exp2(),
        (-0.25 * temperature).exp2(),
    ];
    let luma = LUMA[0] * gains[0] + LUMA[1] * gains[1] + LUMA[2] * gains[2];
    gains.map(|gain| gain / luma)
}

/// An S-curve with `slope` at the pivot that keeps black and white.
fn contrast_curve(v: f32, slope: f32) -> f32 {
    if v <= PIVOT {
        PIVOT * (v / PIVOT).powf(slope)
    } else {
        1.0 - (1.0 - PIVOT) * ((1.0 - v) / (1.0 - PIVOT)).powf(slope)
    }
}

/// `lut` at `color`, filtered as GL filters a look texture: trilinear
/// between nodes, input clamped to the unit cube.
pub fn sample(lut: &Lut, color: [f32; 3]) -> [f32; 3] {
    let last = (lut.size - 1) as f32;
    let at = color.map(|v| v.clamp(0.0, 1.0) * last);
    let low = at.map(|v| (v.floor() as usize).min(lut.size - 2));
    let weight = [0, 1, 2].map(|c| at[c] - low[c] as f32);
    let texel = |r: usize, g: usize, b: usize| {
        let index = ((b * lut.size + g) * lut.size + r) * 4;
        [
            lut.texels[index],
            lut.texels[index + 1],
            lut.texels[index + 2],
        ]
    };
    let mut out = [0.0; 3];
    for corner in 0..8 {
        let pick = [corner & 1, (corner >> 1) & 1, (corner >> 2) & 1];
        let share: f32 = (0..3)
            .map(|c| {
                if pick[c] == 1 {
                    weight[c]
                } else {
                    1.0 - weight[c]
                }
            })
            .product();
        if share == 0.0 {
            continue;
        }
        let value = texel(low[0] + pick[0], low[1] + pick[1], low[2] + pick[2]);
        for c in 0..3 {
            out[c] += share * value[c];
        }
    }
    out
}

/// `grade` over `base`, at the base's size. Larger grids (such as 65^3) split
/// blue slices across up to 4 worker threads; 33^3 bakes directly in-place
/// without spawning short-lived threads on every slider movement.
pub fn bake(base: Option<&Lut>, grade: &Grade) -> Lut {
    let size = base.map_or(GRADE_LUT_SIZE, |base| base.size.max(2));
    let last = (size - 1) as f32;
    let grade = grade.prepared();
    let slice = size * size * 4;
    let mut texels = vec![0.0; size * slice];
    let bake_chunk = |chunk: usize, slices_per_worker: usize, slices: &mut [f32]| {
        for (offset, texel) in slices.chunks_exact_mut(4).enumerate() {
            let index = chunk * slices_per_worker * size * size + offset;
            let (r, g, b) = (index % size, index / size % size, index / (size * size));
            let color = [r as f32 / last, g as f32 / last, b as f32 / last];
            let color = base.map_or(color, |base| sample(base, color));
            let [r, g, b] = grade.apply(color);
            texel.copy_from_slice(&[r, g, b, 1.0]);
        }
    };
    let workers = if size <= GRADE_LUT_SIZE {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, 4)
    };
    if workers <= 1 {
        bake_chunk(0, size, &mut texels);
    } else {
        let slices_per_worker = size.div_ceil(workers.min(size));
        std::thread::scope(|scope| {
            for (chunk, slices) in texels.chunks_mut(slices_per_worker * slice).enumerate() {
                scope.spawn(move || bake_chunk(chunk, slices_per_worker, slices));
            }
        });
    }
    let title = match base.and_then(|base| base.title.as_deref()) {
        Some(title) => format!("{title}, graded"),
        None => "Graded".to_owned(),
    };
    Lut {
        size,
        title: Some(title),
        texels,
    }
}

/// What a target shows: a base look from a `.cube` file and a grade over it.
#[derive(Clone, Default)]
pub struct Look {
    pub base: Option<Arc<Lut>>,
    pub grade: Grade,
}

impl Look {
    /// Whether baking this look requires running the 3D LUT generator rather
    /// than reusing `base` directly (or clearing it).
    pub fn needs_bake(&self, keep: bool) -> bool {
        !self.grade.is_neutral() || keep
    }

    /// The LUT to apply: none for a neutral look without a base, unless the
    /// target must keep one (`keep`).
    pub fn baked(&self, keep: bool) -> Option<Lut> {
        if !self.needs_bake(keep) {
            return self.base.as_deref().cloned();
        }
        Some(bake(self.base.as_deref(), &self.grade))
    }

    /// Like [`Self::baked`], reusing the `Arc<Lut>` directly without cloning
    /// texels when the grade is neutral and no forced identity LUT is required.
    pub fn baked_arc(&self, keep: bool) -> Option<Arc<Lut>> {
        if !self.needs_bake(keep) {
            return self.base.clone();
        }
        Some(Arc::new(bake(self.base.as_deref(), &self.grade)))
    }
}

static DESKTOP: Mutex<Option<Look>> = Mutex::new(None);
static DESKTOP_GENERATION: AtomicU64 = AtomicU64::new(0);
static APPS: Mutex<BTreeMap<String, Look>> = Mutex::new(BTreeMap::new());
static APP_GENERATIONS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

/// Set once the editor opened: gaining or losing the desktop look restarts
/// the shell, so from then on the desktop keeps one until Denial restarts.
static KEEP_DESKTOP_LOOK: AtomicBool = AtomicBool::new(false);

pub fn keep_desktop_look() {
    KEEP_DESKTOP_LOOK.store(true, Ordering::Relaxed);
}

pub fn keeps_desktop_look() -> bool {
    KEEP_DESKTOP_LOOK.load(Ordering::Relaxed)
}

pub fn desktop_look() -> Look {
    DESKTOP
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}

pub fn desktop_look_generation() -> u64 {
    DESKTOP_GENERATION.load(Ordering::Acquire)
}

/// Updates the desktop look under its lock without baking, returning a cloned
/// snapshot, `keep`, and a monotonically increasing generation for off-thread
/// baking and stale-result rejection.
pub fn update_desktop_look(change: impl FnOnce(&mut Look)) -> (Look, bool, u64) {
    let mut desktop = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let look = desktop.get_or_insert_with(Look::default);
    change(look);
    let generation = DESKTOP_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    (look.clone(), keeps_desktop_look(), generation)
}

/// Edits the desktop's look and hands its LUT to `install`, all under one
/// lock, so concurrent edits never install an older bake last.
pub fn change_desktop_look(
    change: impl FnOnce(&mut Look),
    install: impl FnOnce(Option<Lut>),
) {
    let mut desktop = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let look = desktop.get_or_insert_with(Look::default);
    change(look);
    DESKTOP_GENERATION.fetch_add(1, Ordering::AcqRel);
    install(look.baked(keeps_desktop_look()));
}

pub fn app_look(app_id: &str) -> Look {
    APPS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(app_id)
        .cloned()
        .unwrap_or_default()
}

pub fn app_look_generation(app_id: &str) -> u64 {
    APP_GENERATIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(app_id)
        .copied()
        .unwrap_or(0)
}

/// Updates one app's look under its lock without baking, returning a cloned
/// snapshot and generation for off-thread baking and stale-result rejection.
pub fn update_app_look(app_id: &str, change: impl FnOnce(&mut Look)) -> (Look, u64) {
    let mut apps = APPS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut look = apps.remove(app_id).unwrap_or_default();
    change(&mut look);
    let snapshot = look.clone();
    if look.base.is_some() || !look.grade.is_neutral() {
        apps.insert(app_id.to_owned(), look);
    }
    let mut generations = APP_GENERATIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let entry = generations.entry(app_id.to_owned()).or_insert(0);
    *entry = entry.wrapping_add(1);
    (snapshot, *entry)
}

/// As [change_desktop_look], for one app's look.
pub fn change_app_look(
    app_id: &str,
    change: impl FnOnce(&mut Look),
    install: impl FnOnce(Option<Lut>),
) {
    let mut apps = APPS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut look = apps.remove(app_id).unwrap_or_default();
    change(&mut look);
    {
        let mut generations = APP_GENERATIONS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = generations.entry(app_id.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
    }
    install(look.baked(false));
    if look.base.is_some() || !look.grade.is_neutral() {
        apps.insert(app_id.to_owned(), look);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3], tolerance: f32) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() <= tolerance)
    }

    #[test]
    fn a_neutral_grade_bakes_the_identity() {
        let lut = bake(None, &Grade::default());
        assert_eq!(lut.size, GRADE_LUT_SIZE);
        for color in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.25, 0.5, 0.75]] {
            let out = sample(&lut, color);
            assert!(close(out, color, 1e-4), "{color:?} -> {out:?}");
        }
    }

    #[test]
    fn a_neutral_grade_keeps_its_base() {
        let warm = bake(
            None,
            &Grade {
                temperature: 0.8,
                ..Grade::default()
            },
        );
        let again = bake(Some(&warm), &Grade::default());
        for color in [[0.2, 0.4, 0.6], [0.9, 0.1, 0.5]] {
            assert!(close(sample(&again, color), sample(&warm, color), 1e-3));
        }
    }

    #[test]
    fn controls_move_colors_the_expected_way() {
        let grey = [PIVOT; 3];
        let brighter = Grade {
            exposure: 1.0,
            ..Grade::default()
        }
        .prepared()
        .apply(grey);
        assert!(brighter[1] > grey[1] + 0.1);
        let warm = Grade {
            temperature: 1.0,
            ..Grade::default()
        }
        .prepared()
        .apply(grey);
        assert!(warm[0] > warm[1] && warm[1] > warm[2], "{warm:?}");
        let contrast = Grade {
            contrast: 1.0,
            ..Grade::default()
        }
        .prepared();
        assert!(close(contrast.apply(grey), grey, 1e-4));
        assert!(contrast.apply([0.2; 3])[0] < 0.2);
        assert!(contrast.apply([0.8; 3])[0] > 0.8);
        assert!(close(contrast.apply([1.0; 3]), [1.0; 3], 1e-5));
        let grey_out = Grade {
            saturation: -1.0,
            ..Grade::default()
        }
        .prepared()
        .apply([0.8, 0.2, 0.2]);
        assert!(close(grey_out, [grey_out[0]; 3], 1e-4), "{grey_out:?}");
        let lifted = Grade {
            lift: [0.1, 0.0, 0.0],
            ..Grade::default()
        }
        .prepared()
        .apply([0.0; 3]);
        assert!(lifted[0] > 0.05 && lifted[1] == 0.0);
    }

    #[test]
    fn the_matrix_and_curves_are_the_whole_grade_without_vibrance() {
        let grade = Grade {
            exposure: 0.4,
            contrast: 0.6,
            saturation: 0.5,
            temperature: -0.3,
            tint: 0.2,
            lift: [0.02, -0.01, 0.0],
            gamma: [0.1, 0.0, -0.2],
            gain: [0.0, 0.2, 0.1],
            ..Grade::default()
        };
        assert!(!grade.needs_table());
        let (matrix, curves) = (grade.matrix(), grade.curves());
        for color in [[0.1, 0.5, 0.9], [0.8, 0.2, 0.3], [1.0, 1.0, 1.0], [0.0; 3]] {
            let mixed = [0, 1, 2].map(|r| {
                (0..3)
                    .map(|c| matrix[r * 3 + c] * color[c])
                    .sum::<f32>()
                    .clamp(0.0, 1.0)
            });
            let hardware = [0, 1, 2].map(|c| curves.apply(c, mixed[c]));
            let table = grade.prepared().apply(color);
            assert!(close(hardware, table, 1e-6), "{hardware:?} {table:?}");
        }
        let vivid = Grade {
            vibrance: 0.3,
            ..Grade::default()
        };
        assert!(vivid.needs_table());
    }

    #[test]
    fn more_saturation_needs_negative_matrix_terms() {
        let matrix = Grade {
            saturation: 0.5,
            ..Grade::default()
        }
        .matrix();
        assert!(matrix[1] < 0.0 && matrix[3] < 0.0);
        // Rows keep grey: each sums to one without white balance.
        for row in 0..3 {
            let sum: f32 = matrix[row * 3..row * 3 + 3].iter().sum();
            assert!((sum - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn out_of_range_grades_are_refused() {
        assert!(Grade::default().validate().is_ok());
        let wild = Grade {
            gain: [0.0, 9.0, 0.0],
            ..Grade::default()
        };
        assert!(wild.validate().is_err());
        let broken = Grade {
            tint: f32::NAN,
            ..Grade::default()
        };
        assert!(broken.validate().is_err());
    }

    #[test]
    fn baked_arc_reuses_base_without_cloning_when_neutral() {
        let base = Arc::new(bake(None, &Grade::default()));
        let look = Look {
            base: Some(Arc::clone(&base)),
            grade: Grade::default(),
        };
        assert!(!look.needs_bake(false));
        let baked = look.baked_arc(false).expect("neutral look keeps base");
        assert!(Arc::ptr_eq(&baked, &base));
    }
}
