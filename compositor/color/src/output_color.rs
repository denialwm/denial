//! Output color: the sRGB scene converted to a display's own primaries, or
//! to BT.2100 PQ for a display in HDR, applied after composition so captures
//! keep the scene.
// Only the Flutter compositor reads displays and applies looks.

use super::color_space::{
    BT2020, Matrix, SRGB, SceneEncoding, Xy, bradford, invert, multiply, rgb_to_xyz, xyz,
};
use super::icc;
use denial_core::topology::OutputId;
use smithay::backend::drm::DrmDeviceFd;
use smithay::reexports::drm::control::{Device, connector};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Displays this close to sRGB in every chromaticity are left untouched.
const SRGB_TOLERANCE: f64 = 0.004;
/// A profile whose gamut matrix is this close to identity is left untouched.
const IDENTITY_TOLERANCE: f64 = 0.002;

/// Linear-light sRGB-to-output matrix, column-major for a GLSL `mat3`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputColor {
    pub matrix: [f32; 9],
    /// SDR white in cd/m² when the output reads PQ (the matrix then goes to
    /// the signal's primaries); 0 for an SDR output.
    pub pq_white: f32,
}

impl OutputColor {
    /// The same linear-light gamut matrix in row-major order (`out[r] = sum_c m[3r + c] * in[c]`),
    /// as DRM `CTM` expects.
    pub fn row_major_matrix(self) -> [f32; 9] {
        let m = self.matrix;
        [m[0], m[3], m[6], m[1], m[4], m[7], m[2], m[5], m[8]]
    }
}

/// Minimum `DEGAMMA_LUT_SIZE` needed to decode sRGB to linear light with
/// sub-half-LSB accuracy across 8-bit tones.
pub const MIN_CRTC_DEGAMMA_LUT_SIZE: u32 = 33;
/// Minimum `GAMMA_LUT_SIZE` needed to encode linear light back to sRGB without
/// shadow banding (uniformly spaced hardware LUTs).
pub const MIN_CRTC_GAMMA_LUT_SIZE_FOR_GAMUT: u32 = 256;

/// IEC 61966-2-1 sRGB EOTF (encoded 0..=1 to linear light 0..=1).
/// The linear toe near zero has finite slope, keeping linear hardware LUT
/// interpolation accurate to < 0.5/255 even at 256-512 entries.
pub fn srgb_to_linear(value: f64) -> f64 {
    let v = value.clamp(0.0, 1.0);
    if v >= 1.0 {
        1.0
    } else if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// IEC 61966-2-1 sRGB OETF (linear light 0..=1 to encoded 0..=1).
pub fn linear_to_srgb(value: f64) -> f64 {
    let v = value.clamp(0.0, 1.0);
    if v >= 1.0 {
        1.0
    } else if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// What a display's EDID, and the ICC profile assigned to it, say about its
/// color.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayColor {
    /// From the profile's matrix when it has one, otherwise from the EDID.
    pub correction: Option<OutputColor>,
    pub hdr: Option<HdrCapability>,
    /// The EDID make, model and serial number (`display_identity`).
    pub identity: Option<String>,
    pub profile: Option<Arc<DisplayProfile>>,
}

/// A display that accepts BT.2100 PQ (CTA-861 HDR static metadata).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrCapability {
    pub primaries: [Xy; 4],
    /// cd/m².
    pub max_luminance: f64,
    pub max_frame_average: f64,
    pub min_luminance: f64,
}

/// How an output shows HDR: the SDR white it puts the desktop at and the
/// primaries its PQ signal carries.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HdrMode {
    pub white: f64,
    #[serde(default)]
    pub primaries: SignalPrimaries,
}

/// The primaries the PQ values are in. The connector states BT.2020 either
/// way: BT.2020 is BT.2100's own, sRGB is for displays that show a PQ signal
/// stated as BT.2020 with sRGB primaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalPrimaries {
    #[default]
    Bt2020,
    Srgb,
}

impl SignalPrimaries {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bt2020 => "bt2020",
            Self::Srgb => "srgb",
        }
    }
}

/// An output showing HDR: its display and how it shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrOutput {
    pub display: HdrCapability,
    pub white: f64,
    pub primaries: SignalPrimaries,
}

/// BT.2408's reference white, where SDR content sits in an HDR signal.
pub const DEFAULT_SDR_WHITE: f64 = 203.0;
pub const SDR_WHITE_RANGE: std::ops::RangeInclusive<f64> = 80.0..=1000.0;

impl HdrOutput {
    /// How far above SDR white the display reaches.
    pub fn headroom(self) -> f64 {
        (self.display.max_luminance / self.white).max(1.0)
    }

    pub fn new(display: HdrCapability, mode: HdrMode) -> Self {
        Self {
            display,
            white: mode.white,
            primaries: mode.primaries,
        }
    }

    pub fn mode(self) -> HdrMode {
        HdrMode {
            white: self.white,
            primaries: self.primaries,
        }
    }

    pub fn output_color(self) -> OutputColor {
        // Both share D65, so this is only the change of primaries.
        let matrix = match self.primaries {
            SignalPrimaries::Bt2020 => rgb_to_xyz(BT2020)
                .and_then(invert)
                .zip(rgb_to_xyz(SRGB))
                .map(|(to_bt2020, from_srgb)| multiply(to_bt2020, from_srgb))
                .expect("sRGB and BT.2020 are valid primaries"),
            SignalPrimaries::Srgb => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        };
        OutputColor {
            matrix: column_major(matrix),
            pq_white: self.white as f32,
        }
    }
}

/// The mode per connector name for every output asked to show HDR.
static HDR_REQUESTS: Mutex<BTreeMap<String, HdrMode>> = Mutex::new(BTreeMap::new());

pub fn hdr_request(output: &str) -> Option<HdrMode> {
    HDR_REQUESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(output)
        .copied()
}

/// Forgets every HDR request; true when there was one.
pub fn clear_hdr_requests() -> bool {
    let mut requests = HDR_REQUESTS.lock().unwrap_or_else(PoisonError::into_inner);
    let any = !requests.is_empty();
    requests.clear();
    any
}

pub fn set_hdr_request(output: &str, mode: Option<HdrMode>) {
    let mut requests = HDR_REQUESTS.lock().unwrap_or_else(PoisonError::into_inner);
    match mode {
        Some(mode) => requests.insert(output.to_owned(), mode),
        None => requests.remove(output),
    };
}

/// One output as the output pools were last built.
#[derive(Clone, Debug, PartialEq)]
pub struct HdrDisplay {
    pub id: OutputId,
    pub name: String,
    pub display: HdrCapability,
    /// How it shows HDR, or `None` while it shows SDR.
    pub active: Option<HdrMode>,
}

static HDR_DISPLAYS: Mutex<Vec<HdrDisplay>> = Mutex::new(Vec::new());
/// Bumped on every `set_hdr_displays` call; zero until HDR displays are set.
static HDR_GENERATION: AtomicU64 = AtomicU64::new(0);
/// The scene's headroom as `f64` bits; zero while every output is SDR.
static SCENE_HEADROOM: AtomicU64 = AtomicU64::new(0);

pub fn hdr_generation() -> u64 {
    HDR_GENERATION.load(Ordering::Acquire)
}

pub fn hdr_displays() -> Vec<HdrDisplay> {
    HDR_DISPLAYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

pub fn set_hdr_displays(displays: Vec<HdrDisplay>) {
    let headroom = displays
        .iter()
        .filter_map(|display| {
            display
                .active
                .map(|mode| HdrOutput::new(display.display, mode).headroom())
        })
        .reduce(f64::max);
    *HDR_DISPLAYS.lock().unwrap_or_else(PoisonError::into_inner) = displays;
    SCENE_HEADROOM.store(headroom.map_or(0, f64::to_bits), Ordering::Release);
    HDR_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn hdr_output(id: OutputId) -> Option<HdrOutput> {
    if SCENE_HEADROOM.load(Ordering::Acquire) == 0 {
        return None;
    }
    HDR_DISPLAYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|display| display.id == id)
        .and_then(|display| {
            display
                .active
                .map(|mode| HdrOutput::new(display.display, mode))
        })
}

/// How the scene stores color. With an output in HDR it is extended: SDR
/// white stays 1.0 and highlights reach the brightest HDR display's headroom.
pub fn scene_encoding() -> SceneEncoding {
    match SCENE_HEADROOM.load(Ordering::Acquire) {
        0 => SceneEncoding::SDR,
        bits => SceneEncoding {
            headroom: f64::from_bits(bits),
            extended: true,
        },
    }
}

/// Off shows every display's own response, to compare it with the correction.
static CORRECTION: AtomicBool = AtomicBool::new(true);

pub fn correction_enabled() -> bool {
    CORRECTION.load(Ordering::Relaxed)
}

pub fn set_correction(enabled: bool) {
    CORRECTION.store(enabled, Ordering::Relaxed);
}

/// A look: a 3D LUT over sRGB-encoded color. The desktop look grades the
/// whole scene before any display correction, so it reads the same on every
/// display and never in captures; an app look grades one app's windows and
/// is part of the scene.
#[derive(Clone, Debug, PartialEq)]
pub struct Lut {
    pub size: usize,
    pub title: Option<String>,
    /// RGBA texels, red fastest, then green, then blue (the `.cube` order).
    pub texels: Vec<f32>,
}

const LARGEST_LUT: usize = 65;

static DESKTOP_LUT: Mutex<Option<Arc<Lut>>> = Mutex::new(None);
/// Bumped on every change; zero means no look was ever loaded.
static DESKTOP_LUT_GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn desktop_lut_generation() -> u64 {
    DESKTOP_LUT_GENERATION.load(Ordering::Acquire)
}

pub fn desktop_lut() -> Option<Arc<Lut>> {
    if !desktop_look_present() {
        return None;
    }
    DESKTOP_LUT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Whether a desktop look is loaded, without taking its lock.
static DESKTOP_LOOK: AtomicBool = AtomicBool::new(false);

pub fn desktop_look_present() -> bool {
    DESKTOP_LOOK.load(Ordering::Acquire)
}

pub fn set_desktop_lut(lut: Option<Lut>) {
    set_desktop_lut_arc(lut.map(Arc::new));
}

pub fn set_desktop_lut_arc(lut: Option<Arc<Lut>>) {
    let present = lut.is_some();
    *DESKTOP_LUT.lock().unwrap_or_else(PoisonError::into_inner) = lut;
    DESKTOP_LOOK.store(present, Ordering::Release);
    DESKTOP_LUT_GENERATION.fetch_add(1, Ordering::AcqRel);
}

static APP_LUTS: Mutex<BTreeMap<String, Arc<Lut>>> = Mutex::new(BTreeMap::new());
static APP_LUTS_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether any app has a look: lets every other texture skip the lookup.
pub fn app_luts_active() -> bool {
    APP_LUTS_ACTIVE.load(Ordering::Acquire)
}

pub fn app_lut(app_id: &str) -> Option<Arc<Lut>> {
    APP_LUTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(app_id)
        .cloned()
}

pub fn app_luts() -> Vec<(String, Arc<Lut>)> {
    APP_LUTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(app_id, lut)| (app_id.clone(), Arc::clone(lut)))
        .collect()
}

pub fn set_app_lut(app_id: &str, lut: Option<Lut>) {
    set_app_lut_arc(app_id, lut.map(Arc::new));
}

pub fn set_app_lut_arc(app_id: &str, lut: Option<Arc<Lut>>) {
    let mut luts = APP_LUTS.lock().unwrap_or_else(PoisonError::into_inner);
    match lut {
        Some(lut) => {
            luts.insert(app_id.to_owned(), lut);
        }
        None => {
            luts.remove(app_id);
        }
    }
    APP_LUTS_ACTIVE.store(!luts.is_empty(), Ordering::Release);
}

/// Parse an Adobe/Resolve `.cube` 3D LUT over the 0..1 domain.
pub fn parse_cube(text: &str) -> Result<Lut, String> {
    let mut size = None;
    let mut title = None;
    let mut texels = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (keyword, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let numbers = || -> Result<Vec<f32>, String> {
            rest.split_whitespace()
                .map(|word| word.parse::<f32>().ok().filter(|v| v.is_finite()))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| format!("line {}: expected numbers", index + 1))
        };
        match keyword {
            "TITLE" => title = Some(rest.trim_matches('"').to_owned()),
            "LUT_3D_SIZE" => {
                let n = rest
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (2..=LARGEST_LUT).contains(n))
                    .ok_or_else(|| format!("LUT_3D_SIZE must be 2 to {LARGEST_LUT}"))?;
                size = Some(n);
                texels.reserve(n * n * n * 4);
            }
            "LUT_1D_SIZE" => return Err("1D LUTs are not supported; use a 3D LUT".into()),
            "DOMAIN_MIN" if numbers()? == [0.0; 3] => {}
            "DOMAIN_MAX" if numbers()? == [1.0; 3] => {}
            "LUT_3D_INPUT_RANGE" if numbers()? == [0.0, 1.0] => {}
            "DOMAIN_MIN" | "DOMAIN_MAX" | "LUT_3D_INPUT_RANGE" => {
                return Err("only LUTs over the 0..1 domain are supported".into());
            }
            _ if keyword.starts_with(|c: char| c.is_ascii_alphabetic()) => {}
            _ => {
                let rgb = numbers().map(|mut values| {
                    values.insert(0, keyword.parse().unwrap_or(f32::NAN));
                    values
                })?;
                if rgb.len() != 3 || !rgb.iter().all(|v| v.is_finite()) {
                    return Err(format!("line {}: expected three numbers", index + 1));
                }
                texels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 1.0]);
            }
        }
    }
    let size = size.ok_or("the file has no LUT_3D_SIZE")?;
    let expected = size * size * size;
    if texels.len() != expected * 4 {
        return Err(format!(
            "LUT_3D_SIZE {size} needs {expected} entries, the file has {}",
            texels.len() / 4
        ));
    }
    Ok(Lut {
        size,
        title: title.filter(|title| !title.is_empty()),
        texels,
    })
}

/// The connector's EDID blob.
fn connector_edid(drm: &DrmDeviceFd, id: OutputId) -> Option<Vec<u8>> {
    let handle = u32::try_from(id.0)
        .ok()
        .and_then(std::num::NonZeroU32::new)
        .map(connector::Handle::from)?;
    for (property, value) in drm.get_properties(handle).ok()? {
        let property = drm.get_property(property).ok()?;
        if property.name().to_str() == Ok("EDID") {
            let blob = property.value_type().convert_value(value).as_blob()?;
            return (blob != 0)
                .then(|| drm.get_property_blob(blob).ok())
                .flatten();
        }
    }
    None
}

/// Read the output's EDID: its correction, if it needs one, its HDR and the
/// ICC profile assigned to the display. A profile's matrix replaces the
/// EDID's primaries.
pub fn read(drm: &DrmDeviceFd, id: OutputId) -> DisplayColor {
    let Some(edid) = connector_edid(drm, id) else {
        return DisplayColor::default();
    };
    let mut color = from_edid(&edid);
    color.identity = display_identity(&edid);
    color.profile = color.identity.as_deref().and_then(display_profile);
    if let Some(profile) = color.profile.as_deref()
        && profile.profile.colorants.is_some()
    {
        color.correction = profile.correction;
    }
    color
}

/// The display's EDID make, model and serial number, joined by `/`, as
/// `wl_output` names them: the key a profile follows from connector to
/// connector. Two monitors of one model without serial numbers share it.
pub fn display_identity(edid: &[u8]) -> Option<String> {
    if edid.len() < 128 || edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0] {
        return None;
    }
    let vendor = u16::from_be_bytes([edid[8], edid[9]]);
    let letters = [(vendor >> 10) & 31, (vendor >> 5) & 31, vendor & 31];
    let make = if vendor & 0x8000 == 0 && letters.iter().all(|letter| (1..=26).contains(letter)) {
        letters
            .iter()
            .map(|letter| char::from(b'A' + *letter as u8 - 1))
            .collect()
    } else {
        format!("{vendor:04X}")
    };
    let mut model = format!("{:04X}", u16::from_le_bytes([edid[10], edid[11]]));
    let number = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);
    let mut serial = (number != 0 && number != u32::MAX).then(|| number.to_string());
    for descriptor in edid[54..126].chunks_exact(18) {
        if descriptor[..3] != [0, 0, 0] || descriptor[4] != 0 {
            continue;
        }
        let text = &descriptor[5..18];
        let text = &text[..text.iter().position(|&b| b == b'\n').unwrap_or(text.len())];
        let Some(text) = std::str::from_utf8(text)
            .ok()
            .filter(|text| text.bytes().all(|b| (0x20..=0x7e).contains(&b)))
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        match descriptor[3] {
            0xfc => model = text.to_owned(),
            0xff => serial = Some(text.to_owned()),
            _ => {}
        }
    }
    Some(match serial {
        Some(serial) => format!("{make}/{model}/{serial}"),
        None => format!("{make}/{model}"),
    })
}

/// An ICC profile assigned to a display.
#[derive(Debug, PartialEq)]
pub struct DisplayProfile {
    /// The file it was read from, as saved.
    pub path: PathBuf,
    pub profile: icc::Profile,
    /// The gamut change its matrix asks for; None without a matrix or when
    /// the display matches sRGB.
    pub correction: Option<OutputColor>,
}

impl DisplayProfile {
    pub fn new(path: PathBuf, profile: icc::Profile) -> Self {
        let correction = profile
            .srgb_to_display()
            .filter(|matrix| {
                (0..3).any(|row| {
                    (0..3).any(|column| {
                        let identity = if row == column { 1.0 } else { 0.0 };
                        (matrix[row][column] - identity).abs() > IDENTITY_TOLERANCE
                    })
                })
            })
            .map(|matrix| OutputColor {
                matrix: column_major(matrix),
                pq_white: 0.0,
            });
        Self {
            path,
            profile,
            correction,
        }
    }
}

/// Assigned profiles by display identity.
static PROFILES: Mutex<BTreeMap<String, Arc<DisplayProfile>>> = Mutex::new(BTreeMap::new());

pub fn display_profile(identity: &str) -> Option<Arc<DisplayProfile>> {
    PROFILES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(identity)
        .cloned()
}

pub fn set_display_profile(identity: &str, profile: Option<DisplayProfile>) {
    let mut profiles = PROFILES.lock().unwrap_or_else(PoisonError::into_inner);
    match profile {
        Some(profile) => profiles.insert(identity.to_owned(), Arc::new(profile)),
        None => profiles.remove(identity),
    };
}

/// One output as the output pools were last built, with its display's
/// identity and profile.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfiledDisplay {
    pub id: OutputId,
    pub name: String,
    pub identity: Option<String>,
    pub profile: Option<Arc<DisplayProfile>>,
    /// Where the desktop look is done on this output.
    pub look: LookPlacement,
    /// The CRTC color stages it can show a grade in, when nothing else makes
    /// it copy its scene.
    pub crtc: CrtcStages,
}

/// The color stages of a CRTC a grade without a table, or SDR gamut
/// correction, can use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrtcStages {
    /// `DEGAMMA_LUT` (size >= 33): sRGB decode before `CTM`.
    pub degamma: bool,
    /// `CTM`: white balance, exposure, saturation, or linear gamut matrix.
    pub matrix: bool,
    /// `GAMMA_LUT`: contrast, lift, gamma, gain, or sRGB encode.
    pub curves: bool,
    /// `GAMMA_LUT_SIZE >= 256`: enough resolution to encode linear->sRGB cleanly.
    pub curves_precise: bool,
}

impl CrtcStages {
    pub fn any(self) -> bool {
        self.matrix || self.curves
    }

    /// Whether these stages can apply SDR display gamut correction in hardware
    /// (`DEGAMMA_LUT` sRGB EOTF -> `CTM` linear matrix -> `GAMMA_LUT` sRGB OETF).
    pub fn can_correct_gamut(self) -> bool {
        self.degamma && self.matrix && self.curves && self.curves_precise
    }

    /// Whether these stages alone show `look`.
    pub fn show(self, look: &super::color_grade::Look) -> bool {
        let grade = &look.grade;
        look.base.is_none()
            && !grade.needs_table()
            && (self.matrix || grade.matrix_is_identity())
            && (self.curves || grade.curves_are_identity())
    }
}

static CRTC_GRADE_REFUSED: Mutex<Vec<OutputId>> = Mutex::new(Vec::new());
/// The outputs whose CRTC shows the desktop grade, with their stages, and
/// the desktop look generation they were last given.
static CRTC_GRADED: Mutex<(Vec<(OutputId, CrtcStages)>, u64)> = Mutex::new((Vec::new(), 0));
static CRTC_GAMUT_REFUSED: Mutex<Vec<OutputId>> = Mutex::new(Vec::new());
/// The outputs whose CRTC shows SDR display gamut correction (row-major linear
/// 3x3 matrix in `CTM`, with sRGB EOTF in `DEGAMMA_LUT` and OETF in `GAMMA_LUT`).
static CRTC_GAMUTS: Mutex<Vec<(OutputId, [f32; 9])>> = Mutex::new(Vec::new());

/// The driver refused a grade in `id`'s CRTC: its pools copy from now on.
pub fn refuse_crtc_grade(id: OutputId) {
    let mut refused = CRTC_GRADE_REFUSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !refused.contains(&id) {
        refused.push(id);
    }
}

pub fn crtc_grade_refused(id: OutputId) -> bool {
    CRTC_GRADE_REFUSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&id)
}

/// The driver refused CRTC gamut correction (`DEGAMMA_LUT + CTM + GAMMA_LUT`)
/// on `id`: its pools copy on the GPU from now on.
pub fn refuse_crtc_gamut(id: OutputId) {
    let mut refused = CRTC_GAMUT_REFUSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !refused.contains(&id) {
        refused.push(id);
    }
}

pub fn crtc_gamut_refused(id: OutputId) -> bool {
    CRTC_GAMUT_REFUSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&id)
}

/// The outputs whose CRTC shows SDR gamut correction now. Returns true when
/// the set or any matrix changed since the last call.
pub fn set_crtc_gamuts(outputs: Vec<(OutputId, [f32; 9])>) -> bool {
    let mut gamuts = CRTC_GAMUTS.lock().unwrap_or_else(PoisonError::into_inner);
    let changed = *gamuts != outputs;
    *gamuts = outputs;
    changed
}

/// The row-major linear gamut correction matrix output `id`'s CRTC should show,
/// or `None` while correction is off, refused, or handled elsewhere.
pub fn crtc_gamut(id: OutputId) -> Option<[f32; 9]> {
    if !correction_enabled() || crtc_gamut_refused(id) || hdr_output(id).is_some() {
        return None;
    }
    CRTC_GAMUTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(output, _)| *output == id)
        .map(|&(_, matrix)| matrix)
}

/// Whether output `id` copies its scene for the desktop look, given the
/// CRTC stages its pools were built to grade in.
pub fn look_would_copy(id: OutputId, stages: CrtcStages) -> bool {
    !(stages.any() && !crtc_grade_refused(id) && stages.show(&super::color_grade::desktop_look()))
}

/// The outputs whose CRTC shows the desktop grade now. Whether they or the
/// desktop look changed since the last call: the CRTCs need the grade again.
pub fn set_crtc_graded(outputs: Vec<(OutputId, CrtcStages)>) -> bool {
    let state = (outputs, super::color_grade::desktop_look_generation());
    let mut graded = CRTC_GRADED.lock().unwrap_or_else(PoisonError::into_inner);
    let changed = *graded != state;
    *graded = state;
    changed
}

/// The grade output `id`'s CRTC shows: the desktop's, when the output
/// grades there, its stages show it and it is not the identity.
pub fn crtc_grade(id: OutputId) -> Option<super::color_grade::Grade> {
    let stages = CRTC_GRADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .0
        .iter()
        .find(|(output, _)| *output == id)
        .map(|&(_, stages)| stages)?;
    let look = super::color_grade::desktop_look();
    (!crtc_grade_refused(id) && stages.show(&look) && !look.grade.is_neutral())
        .then_some(look.grade)
}

/// Where an output's desktop look and grade are done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LookPlacement {
    /// The display engine applies it: no copy, no GPU work.
    Display,
    /// The GPU copies the whole scene through it on every frame shown.
    Gpu(GpuLookReason),
    /// The output cannot show it (`GpuLookReason::GpuTransfer`).
    #[default]
    Unavailable,
}

/// Why an output's look takes the GPU copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuLookReason {
    /// Its primary plane has no color pipeline with a 3D LUT.
    NoColorPipeline,
    /// The driver refused the plane's table this session.
    Refused,
    /// It shows HDR, which the copy encodes.
    Hdr,
    /// `--flutter-offscreen-blit` copies every output.
    OffscreenBlit,
}

impl LookPlacement {
    pub fn name(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Gpu(_) => "gpu",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Display => None,
            Self::Gpu(GpuLookReason::NoColorPipeline) => Some("no_color_pipeline"),
            Self::Gpu(GpuLookReason::Refused) => Some("refused"),
            Self::Gpu(GpuLookReason::Hdr) => Some("hdr"),
            Self::Gpu(GpuLookReason::OffscreenBlit) => Some("offscreen_blit"),
            Self::Unavailable => Some("gpu_transfer"),
        }
    }
}

static DISPLAYS: Mutex<Vec<ProfiledDisplay>> = Mutex::new(Vec::new());

pub fn displays() -> Vec<ProfiledDisplay> {
    DISPLAYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

pub fn set_displays(displays: Vec<ProfiledDisplay>) {
    *DISPLAYS.lock().unwrap_or_else(PoisonError::into_inner) = displays;
}

/// Where a display's calibration curves went, as the gamma controller last
/// applied them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationStatus {
    /// In the output's `GAMMA_LUT`.
    GammaLut,
    /// The driver refused the table.
    Refused,
    /// The output's CRTC has no `GAMMA_LUT`.
    NoGammaLut,
}

impl CalibrationStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::GammaLut => "gamma_lut",
            Self::Refused => "refused",
            Self::NoGammaLut => "no_gamma_lut",
        }
    }
}

static CALIBRATION_STATUS: Mutex<Vec<(OutputId, CalibrationStatus)>> = Mutex::new(Vec::new());

pub fn set_calibration_status(status: Vec<(OutputId, CalibrationStatus)>) {
    *CALIBRATION_STATUS
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = status;
}

pub fn calibration_status(id: OutputId) -> Option<CalibrationStatus> {
    CALIBRATION_STATUS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(output, _)| *output == id)
        .map(|&(_, status)| status)
}

/// The profile whose curves the output's `GAMMA_LUT` carries: its display's,
/// while correction is on and the output shows SDR.
pub fn calibration(id: OutputId) -> Option<Arc<DisplayProfile>> {
    if !correction_enabled() || hdr_output(id).is_some() {
        return None;
    }
    DISPLAYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|display| display.id == id)
        .and_then(|display| display.profile.clone())
}

/// The lowest refresh rate the panel's EDID range limits allow, in Hz: the
/// longest a variable refresh panel waits for a frame.
pub fn minimum_refresh(drm: &DrmDeviceFd, id: OutputId) -> Option<u32> {
    edid_minimum_refresh(&connector_edid(drm, id)?)
}

fn edid_minimum_refresh(edid: &[u8]) -> Option<u32> {
    if edid.len() < 128 || edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0] {
        return None;
    }
    // A display range limits descriptor among the four 18-byte descriptors.
    edid[54..126]
        .chunks_exact(18)
        .find_map(|descriptor| {
            (descriptor[..3] == [0, 0, 0] && descriptor[3] == 0xfd).then(|| {
                // Byte 4 bit 0: the minimum vertical rate is offset by 255.
                let offset = if descriptor[4] & 1 != 0 { 255 } else { 0 };
                u32::from(descriptor[5]) + offset
            })
        })
        .filter(|&hz| hz > 0)
}

fn from_edid(edid: &[u8]) -> DisplayColor {
    if edid.len() < 128 || edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0] {
        return DisplayColor::default();
    }
    let primaries = edid_chromaticities(edid);
    if primaries
        .iter()
        .any(|&(x, y)| !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) || y == 0.0)
    {
        return DisplayColor::default();
    }
    let near_srgb = primaries
        .iter()
        .zip(SRGB)
        .all(|(a, b)| (a.0 - b.0).abs() <= SRGB_TOLERANCE && (a.1 - b.1).abs() <= SRGB_TOLERANCE);
    let correction = (!near_srgb)
        .then(|| srgb_to(primaries))
        .flatten()
        .map(|matrix| OutputColor {
            matrix: column_major(matrix),
            pq_white: 0.0,
        });
    let hdr = hdr_static_metadata(edid).map(|(max, average, min)| HdrCapability {
        primaries,
        max_luminance: max,
        max_frame_average: average,
        min_luminance: min,
    });
    DisplayColor {
        correction,
        hdr,
        ..DisplayColor::default()
    }
}

fn column_major(matrix: Matrix) -> [f32; 9] {
    std::array::from_fn(|index| matrix[index % 3][index / 3] as f32)
}

/// The CTA-861 HDR static metadata block of a PQ display: its desired
/// maximum, frame-average maximum and minimum luminance in cd/m².
fn hdr_static_metadata(edid: &[u8]) -> Option<(f64, f64, f64)> {
    const PQ: u8 = 1 << 2;
    let extensions = usize::from(edid[126]);
    for block in edid[128..].chunks_exact(128).take(extensions) {
        // A CTA extension; its data blocks run from byte 4 to the DTD offset.
        if block[0] != 0x02 || block[2] < 4 {
            continue;
        }
        let end = usize::from(block[2]).min(127);
        let mut at = 4;
        while at < end {
            let (tag, length) = (block[at] >> 5, usize::from(block[at] & 31));
            let data = block.get(at + 1..at + 1 + length)?;
            at += 1 + length;
            // Extended tag 6: HDR static metadata.
            if tag != 7 || data.first() != Some(&6) || data.len() < 3 || data[1] & PQ == 0 {
                continue;
            }
            let code = |index: usize| data.get(index).copied().filter(|&code| code != 0);
            let max = code(3).map_or(1000.0, |code| 50.0 * 2f64.powf(f64::from(code) / 32.0));
            let average = code(4).map_or(max, |code| 50.0 * 2f64.powf(f64::from(code) / 32.0));
            let min = code(5).map_or(0.005, |code| {
                max * (f64::from(code) / 255.0).powi(2) / 100.0
            });
            return Some((max, average.min(max), min));
        }
    }
    None
}

/// Red, green, blue and white, each 10 bits split over bytes 25..=34.
fn edid_chromaticities(edid: &[u8]) -> [Xy; 4] {
    let low = |byte: u8, shift: u8| u16::from((byte >> shift) & 3);
    let value = |high: u8, low: u16| f64::from((u16::from(high) << 2) | low) / 1024.0;
    let (rg, bw) = (edid[25], edid[26]);
    [
        (value(edid[27], low(rg, 6)), value(edid[28], low(rg, 4))),
        (value(edid[29], low(rg, 2)), value(edid[30], low(rg, 0))),
        (value(edid[31], low(bw, 6)), value(edid[32], low(bw, 4))),
        (value(edid[33], low(bw, 2)), value(edid[34], low(bw, 0))),
    ]
}

/// Relative colorimetric: sRGB white maps to the output's white (Bradford).
fn srgb_to(output: [Xy; 4]) -> Option<Matrix> {
    let source = rgb_to_xyz(SRGB)?;
    let destination = invert(rgb_to_xyz(output)?)?;
    let adapt = bradford(xyz(SRGB[3]), xyz(output[3]))?;
    Some(multiply(destination, multiply(adapt, source)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edid_with(primaries: [Xy; 4]) -> Vec<u8> {
        let mut edid = vec![0; 128];
        edid[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        let code = |v: f64| (v * 1024.0).round() as u16;
        let [r, g, b, w] = primaries.map(|(x, y)| (code(x), code(y)));
        let low = |v: u16| (v & 3) as u8;
        edid[25] = low(r.0) << 6 | low(r.1) << 4 | low(g.0) << 2 | low(g.1);
        edid[26] = low(b.0) << 6 | low(b.1) << 4 | low(w.0) << 2 | low(w.1);
        for (index, v) in [r.0, r.1, g.0, g.1, b.0, b.1, w.0, w.1]
            .into_iter()
            .enumerate()
        {
            edid[27 + index] = (v >> 2) as u8;
        }
        edid
    }

    fn column_major_apply(color: OutputColor, v: [f64; 3]) -> [f64; 3] {
        let m = color.matrix.map(f64::from);
        std::array::from_fn(|row| (0..3).map(|column| m[column * 3 + row] * v[column]).sum())
    }

    /// AOC AG276QZD2 (QD-OLED) as read from its EDID on iceland's DP-1.
    const QD_OLED: [Xy; 4] = [
        (0.6855, 0.3037),
        (0.2402, 0.7119),
        (0.1435, 0.0576),
        (0.3134, 0.3291),
    ];

    #[test]
    fn edid_chromaticities_round_trip_at_ten_bits() {
        let parsed = edid_chromaticities(&edid_with(QD_OLED));
        for (a, b) in parsed.iter().zip(QD_OLED) {
            assert!((a.0 - b.0).abs() < 0.001 && (a.1 - b.1).abs() < 0.001);
        }
    }

    #[test]
    fn a_wide_gamut_display_keeps_white_and_narrows_srgb_primaries() {
        let color = from_edid(&edid_with(QD_OLED))
            .correction
            .expect("wide gamut needs correction");
        let white = column_major_apply(color, [1.0, 1.0, 1.0]);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 1e-3), "{white:?}");
        for primary in 0..3 {
            let mut input = [0.0; 3];
            input[primary] = 1.0;
            let out = column_major_apply(color, input);
            // sRGB lies inside this gamut except a sliver of blue (its blue
            // primary sits just outside); the shader clamps that sliver.
            assert!(
                out.iter().all(|v| (-0.005..=1.0 + 1e-6).contains(v)),
                "{out:?}"
            );
            assert!(out[primary] > 0.6 && out[primary] < 1.0, "{out:?}");
        }
    }

    fn identity_cube(size: usize) -> String {
        let mut text =
            format!("# test\nTITLE \"Identity\"\nLUT_3D_SIZE {size}\nDOMAIN_MIN 0 0 0\n");
        let step = |i: usize| i as f32 / (size - 1) as f32;
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    text += &format!("{} {} {}\n", step(r), step(g), step(b));
                }
            }
        }
        text
    }

    #[test]
    fn a_cube_file_reads_red_fastest() {
        let lut = parse_cube(&identity_cube(3)).expect("valid cube");
        assert_eq!((lut.size, lut.title.as_deref()), (3, Some("Identity")));
        // Second entry: red has moved one step, green and blue have not.
        assert_eq!(&lut.texels[4..8], &[0.5, 0.0, 0.0, 1.0]);
        // Last entry is white.
        assert_eq!(&lut.texels[lut.texels.len() - 4..], &[1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn malformed_cube_files_are_refused() {
        let short = identity_cube(3)
            .lines()
            .take(20)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(parse_cube(&short).unwrap_err().contains("needs 27 entries"));
        assert!(parse_cube("LUT_1D_SIZE 4\n0 0 0\n").is_err());
        assert!(parse_cube("LUT_3D_SIZE 2\nDOMAIN_MAX 2 2 2\n").is_err());
        assert!(parse_cube("LUT_3D_SIZE 99\n").is_err());
        assert!(parse_cube("0 0 0\n").is_err());
        assert!(parse_cube(&identity_cube(2).replace("1 1 1", "1 nan 1")).is_err());
    }

    #[test]
    fn minimum_refresh_comes_from_the_range_limits_descriptor() {
        let mut edid = vec![0u8; 128];
        edid[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        assert_eq!(edid_minimum_refresh(&edid), None);
        // Second descriptor: range limits 48-180 Hz.
        edid[72..80].copy_from_slice(&[0, 0, 0, 0xfd, 0, 48, 180, 30]);
        assert_eq!(edid_minimum_refresh(&edid), Some(48));
        edid[76] = 1;
        assert_eq!(edid_minimum_refresh(&edid), Some(303));
        assert_eq!(edid_minimum_refresh(&edid[..100]), None);
    }

    #[test]
    fn a_display_is_known_by_make_model_and_serial() {
        let mut edid = edid_with(QD_OLED);
        // "AOC", product 0x2770, serial number 4660.
        edid[8..16].copy_from_slice(&[0x05, 0xe3, 0x70, 0x27, 0x34, 0x12, 0, 0]);
        assert_eq!(display_identity(&edid).as_deref(), Some("AOC/2770/4660"));
        let mut name = [0u8; 18];
        name[3] = 0xfc;
        name[5..18].copy_from_slice(b"AG276QZD2\n   ");
        edid[54..72].copy_from_slice(&name);
        let mut serial = [0u8; 18];
        serial[3] = 0xff;
        serial[5..18].copy_from_slice(b"QZD2401000123");
        edid[72..90].copy_from_slice(&serial);
        assert_eq!(
            display_identity(&edid).as_deref(),
            Some("AOC/AG276QZD2/QZD2401000123")
        );
        edid[12..16].fill(0);
        edid[72..90].fill(0);
        assert_eq!(display_identity(&edid).as_deref(), Some("AOC/AG276QZD2"));
        assert_eq!(display_identity(&edid[..100]), None);
    }

    #[test]
    fn a_profile_matrix_corrects_only_a_display_that_differs_from_srgb() {
        use crate::icc::tests::{gamma_tag, matrix_profile};
        let profile = |primaries| {
            let data = matrix_profile(primaries, gamma_tag(2.2), Vec::new());
            DisplayProfile::new("/test.icc".into(), icc::parse(&data).unwrap())
        };
        assert_eq!(profile(SRGB).correction, None);
        let wide = profile(QD_OLED)
            .correction
            .expect("wide gamut needs correction");
        let edid = from_edid(&edid_with(QD_OLED)).correction.unwrap();
        // The profile and the EDID describe the same display.
        for (a, b) in wide.matrix.iter().zip(edid.matrix) {
            assert!((a - b).abs() < 2e-3, "{wide:?} {edid:?}");
        }
    }

    #[test]
    fn calibration_follows_the_output_it_was_built_for() {
        use crate::icc::tests::{gamma_tag, matrix_profile};
        let data = matrix_profile(SRGB, gamma_tag(2.4), Vec::new());
        let profile = Arc::new(DisplayProfile::new(
            "/test.icc".into(),
            icc::parse(&data).unwrap(),
        ));
        let output = OutputId(91);
        set_displays(vec![ProfiledDisplay {
            id: output,
            name: "DP-9".into(),
            identity: Some("AOC/2770".into()),
            profile: Some(Arc::clone(&profile)),
            look: LookPlacement::Display,
            crtc: CrtcStages::default(),
        }]);
        assert!(calibration(output).is_some_and(|found| Arc::ptr_eq(&found, &profile)));
        assert!(calibration(OutputId(92)).is_none());
        set_displays(Vec::new());
        assert!(calibration(output).is_none());
    }

    #[test]
    fn srgb_displays_and_bad_edids_are_left_alone() {
        assert_eq!(from_edid(&edid_with(SRGB)), DisplayColor::default());
        assert_eq!(
            from_edid(&edid_with([(0.0, 0.0); 4])),
            DisplayColor::default()
        );
        assert_eq!(from_edid(&[0; 64]), DisplayColor::default());
    }

    /// A base block plus one CTA extension holding an HDR static metadata
    /// block with the given EOTF bits and luminance codes.
    fn hdr_edid(eotf: u8, codes: &[u8]) -> Vec<u8> {
        let mut edid = edid_with(QD_OLED);
        edid[126] = 1;
        let mut cta = vec![0; 128];
        cta[0] = 0x02;
        cta[1] = 3;
        let mut block = vec![(7 << 5) | (3 + codes.len() as u8), 6, eotf, 1];
        block.extend_from_slice(codes);
        cta[4..4 + block.len()].copy_from_slice(&block);
        cta[2] = (4 + block.len()) as u8;
        edid.extend_from_slice(&cta);
        edid
    }

    #[test]
    fn a_pq_display_reports_its_luminance() {
        // The codes an AOC AG276QZD2 reports: about 455, 254 and 0.0003 cd/m².
        let hdr = from_edid(&hdr_edid(0b111, &[102, 75, 2]))
            .hdr
            .expect("PQ display");
        assert!((hdr.max_luminance - 455.5).abs() < 0.1, "{hdr:?}");
        assert!((hdr.max_frame_average - 253.8).abs() < 0.1, "{hdr:?}");
        assert!(
            hdr.min_luminance > 0.0 && hdr.min_luminance < 0.001,
            "{hdr:?}"
        );
        assert_eq!(hdr.primaries, edid_chromaticities(&edid_with(QD_OLED)));
    }

    #[test]
    fn only_pq_displays_offer_hdr() {
        assert!(from_edid(&hdr_edid(0b011, &[102])).hdr.is_none());
        assert!(from_edid(&edid_with(QD_OLED)).hdr.is_none());
        let unknown = from_edid(&hdr_edid(0b100, &[])).hdr.expect("PQ display");
        assert_eq!(unknown.max_luminance, 1000.0);
    }

    #[test]
    fn an_hdr_output_keeps_white_and_states_its_headroom() {
        let display = from_edid(&hdr_edid(0b111, &[102, 75, 2])).hdr.unwrap();
        let output = HdrOutput {
            display,
            white: DEFAULT_SDR_WHITE,
            primaries: SignalPrimaries::Bt2020,
        };
        assert!((output.headroom() - 455.5 / 203.0).abs() < 1e-3);
        let color = output.output_color();
        assert_eq!(color.pq_white, 203.0);
        let white = column_major_apply(color, [1.0, 1.0, 1.0]);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 1e-4), "{white:?}");
        // sRGB red sits well inside BT.2020.
        let red = column_major_apply(color, [1.0, 0.0, 0.0]);
        assert!(red[0] > 0.6 && red[0] < 0.65 && red[1] > 0.0, "{red:?}");
        let dim = HdrOutput {
            display,
            white: 600.0,
            primaries: SignalPrimaries::Bt2020,
        };
        assert_eq!(dim.headroom(), 1.0);
        let srgb = HdrOutput {
            primaries: SignalPrimaries::Srgb,
            ..output
        };
        let red = column_major_apply(srgb.output_color(), [1.0, 0.0, 0.0]);
        assert_eq!(red, [1.0, 0.0, 0.0]);
    }

    #[test]
    fn the_scene_turns_extended_with_an_hdr_output() {
        let display = from_edid(&hdr_edid(0b111, &[102, 75, 2])).hdr.unwrap();
        let entry = |white: Option<f64>| HdrDisplay {
            id: OutputId(7),
            name: "DP-4".into(),
            display,
            active: white.map(|white| HdrMode {
                white,
                primaries: SignalPrimaries::Bt2020,
            }),
        };
        let g0 = hdr_generation();
        set_hdr_displays(vec![entry(None)]);
        let g1 = hdr_generation();
        assert!(g1 > g0);
        assert_eq!(scene_encoding(), SceneEncoding::SDR);
        set_hdr_displays(vec![entry(Some(203.0))]);
        let g2 = hdr_generation();
        assert!(g2 > g1);
        let scene = scene_encoding();
        assert!(scene.extended && (scene.headroom - 455.5 / 203.0).abs() < 1e-3);
        assert_eq!(
            hdr_output(OutputId(7)).map(|output| output.white),
            Some(203.0)
        );
        set_hdr_displays(Vec::new());
        assert!(hdr_generation() > g2);
        assert_eq!(scene_encoding(), SceneEncoding::SDR);
    }

    #[test]
    fn row_major_matrix_transposes_column_major_output_color() {
        let color = OutputColor {
            // Column-major: col0=[1,2,3], col1=[4,5,6], col2=[7,8,9]
            matrix: [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0],
            pq_white: 0.0,
        };
        assert_eq!(
            color.row_major_matrix(),
            [1.0, 4.0, 7.0, 2.0, 5.0, 8.0, 3.0, 6.0, 9.0]
        );
    }

    #[test]
    fn srgb_transfer_round_trips_and_handles_endpoints() {
        assert_eq!(srgb_to_linear(0.0), 0.0);
        assert_eq!(srgb_to_linear(1.0), 1.0);
        assert_eq!(linear_to_srgb(0.0), 0.0);
        assert_eq!(linear_to_srgb(1.0), 1.0);
        for k in 0..=255 {
            let x = f64::from(k) / 255.0;
            let round = linear_to_srgb(srgb_to_linear(x));
            assert!((round - x).abs() < 1e-6, "k={k}: {round} vs {x}");
        }
    }

    #[test]
    fn crtc_gamut_tracks_changes_and_refusal() {
        let output = OutputId(991);
        let matrix = [0.9, 0.1, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        assert!(set_crtc_gamuts(vec![(output, matrix)]));
        assert!(!set_crtc_gamuts(vec![(output, matrix)]));
        if correction_enabled() {
            assert_eq!(crtc_gamut(output), Some(matrix));
        }
        refuse_crtc_gamut(output);
        assert!(crtc_gamut_refused(output));
        assert_eq!(crtc_gamut(output), None);
        assert!(set_crtc_gamuts(Vec::new()));
    }
}
