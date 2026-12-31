//! DRM gamma-LUT ownership shared by Denial's software dimmer, Wayland
//! clients, the display's ICC calibration and the desktop grade.
//!
//! The LUT is the desktop grade's curves, then the client ramp (or a linear
//! one), then night light's tint, then the calibration curve of the
//! display's ICC profile, then the dimmer level. With a calibration the
//! inherited LUT is not used: it may be a calibration itself. The grade's
//! matrix goes in the CRTC's `CTM`, which the display applies before the LUT:
//! the order the grade is defined in.
//!
//! Night light's switch also decides whether a client's ramp shows: with it
//! off, the ramp is kept but not shown; with it on, the ramp shows as far as
//! the switch has faded in, and Denial adds no tint of its own.

use super::night_light::NightStage;
use super::*;
use smithay::reexports::drm::control::{AtomicCommitFlags, atomic::AtomicModeReq};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::os::fd::AsFd;
use std::sync::Arc;

const MAX_GAMMA_LUT_ENTRIES: u32 = 65_536;
/// At most this many replaced LUT blobs wait for a flip to show a newer one
/// (`GammaController::flip_presented`); past it the oldest goes. Two seconds
/// of fade steps, far longer than a queued flip waits.
const RETIRED_BLOBS: usize = 64;
const SOFTWARE_DIMMING_PACKET_BYTES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SoftwareDimmingRequest {
    Read { output: OutputId },
    Set { output: OutputId, level: f64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SoftwareDimmingRequestError {
    InvalidSize(usize),
    UnsupportedCommand(u8),
    InvalidOutput(i64),
}

impl fmt::Display for SoftwareDimmingRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize(size) => {
                write!(formatter, "invalid software-dimming packet size {size}")
            }
            Self::UnsupportedCommand(command) => {
                write!(formatter, "unsupported software-dimming command {command}")
            }
            Self::InvalidOutput(output) => {
                write!(formatter, "invalid software-dimming output id {output}")
            }
        }
    }
}

impl Error for SoftwareDimmingRequestError {}

pub(super) fn decode_software_dimming_request(
    packet: &[u8],
) -> Result<SoftwareDimmingRequest, SoftwareDimmingRequestError> {
    if packet.len() != SOFTWARE_DIMMING_PACKET_BYTES {
        return Err(SoftwareDimmingRequestError::InvalidSize(packet.len()));
    }
    let command = packet[0];
    if command > 1 {
        return Err(SoftwareDimmingRequestError::UnsupportedCommand(command));
    }
    let monitor_id = i64::from_le_bytes(
        packet[1..9]
            .try_into()
            .expect("software-dimming output id has a fixed packet width"),
    );
    let output = u64::try_from(monitor_id)
        .ok()
        .filter(|output| *output != 0)
        .map(OutputId)
        .ok_or(SoftwareDimmingRequestError::InvalidOutput(monitor_id))?;
    match command {
        0 => Ok(SoftwareDimmingRequest::Read { output }),
        1 => Ok(SoftwareDimmingRequest::Set {
            output,
            level: f64::from(packet[9].min(100)) / 100.0,
        }),
        _ => unreachable!("software-dimming command was range checked"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SoftwareDimmingState {
    pub(super) output: OutputId,
    pub(super) level: f64,
    pub(super) supported: bool,
}

#[derive(Debug)]
struct OutputGamma {
    crtc: crtc::Handle,
    property: property::Handle,
    size: u32,
    original_ramp: Option<Vec<u16>>,
    installed_blob: Option<u64>,
    external_ramp: Option<Vec<u16>>,
    /// The profile the calibration was made from, and the calibration: the
    /// profile's curves at this LUT's size, channel after channel.
    calibration_source: Option<Arc<output_color::DisplayProfile>>,
    calibration: Option<Vec<u16>>,
    /// The desktop grade this CRTC shows (`output_color::crtc_grade`).
    grade: Option<color_grade::Grade>,
    /// The row-major linear SDR gamut matrix this CRTC shows (`DEGAMMA_LUT` +
    /// `CTM` + `GAMMA_LUT` encoding linear->sRGB).
    gamut: Option<[f32; 9]>,
    /// Night light as this output shows it.
    night: NightStage,
    /// The CRTC holds a LUT: ours or the inherited one.
    lut_on_crtc: bool,
    /// This pass hands the LUT to the output's flips instead of setting it
    /// in a blocking ioctl: night light's fade steps, while the CRTC already
    /// holds a LUT (so the change needs no new display resources).
    by_flip: bool,
    /// The blob the flips should carry, from a pass `by_flip`.
    flip: Option<u64>,
    /// The last pass set the LUT in a blocking ioctl.
    set_now: bool,
    /// Replaced blobs, oldest first: a queued flip may still name one, so
    /// each stays until a flip showing a newer one reached the screen.
    retired: Vec<u64>,
    /// The driver refused the last LUT.
    failed: bool,
    dirty: bool,
}

impl OutputGamma {
    fn matches(&self, scanout: &Scanout) -> bool {
        self.crtc == scanout.output.crtc
    }

    /// Takes off everything Denial or a client put over the LUT found at
    /// start, so that LUT comes next. What stayed would be found by the next
    /// Denial, which would put its own over it.
    fn clear_stages(&mut self) {
        self.external_ramp = None;
        self.grade = None;
        self.gamut = None;
        self.calibration_source = None;
        self.calibration = None;
        self.night = NightStage::OFF;
        self.by_flip = false;
    }
}

#[derive(Debug, Default)]
pub(super) struct GammaController {
    outputs: BTreeMap<OutputId, OutputGamma>,
    /// Every output whose CRTC has a `CTM`, with or without `GAMMA_LUT`.
    matrices: BTreeMap<OutputId, CrtcMatrix>,
    /// Every output whose CRTC has a usable `DEGAMMA_LUT` (size >= 33).
    degammas: BTreeMap<OutputId, CrtcDegamma>,
    unsupported: BTreeMap<OutputId, crtc::Handle>,
    internal_levels: BTreeMap<OutputId, f64>,
    /// Night light now, for every output.
    night: NightStage,
    /// What `color.icc.get` reads changed since it was last published.
    unpublished: bool,
}

#[derive(Debug, Default)]
pub(super) struct GammaApplyOutcome {
    pub(super) failed_external: Vec<OutputId>,
    pub(super) failed_outputs: BTreeSet<OutputId>,
    /// LUTs for the outputs' flips to carry: `GAMMA_LUT` and the blob.
    pub(super) flips: Vec<(OutputId, property::Handle, u64)>,
    /// Outputs whose LUT was set at once: their flips stop carrying one.
    pub(super) set_now: Vec<OutputId>,
}

impl GammaController {
    fn topology_matches<I>(&self, scanouts: I) -> bool
    where
        I: ExactSizeIterator<Item = (OutputId, crtc::Handle)>,
    {
        self.outputs.len() + self.unsupported.len() == scanouts.len()
            && scanouts.into_iter().all(|(output, crtc)| {
                self.outputs
                    .get(&output)
                    .is_some_and(|state| state.crtc == crtc)
                    || self
                        .unsupported
                        .get(&output)
                        .is_some_and(|known| *known == crtc)
            })
    }

    pub(super) fn reconcile_if_needed(
        &mut self,
        drm: &DrmDevice,
        scanouts: &[Scanout],
        force_reapply: bool,
    ) -> Option<BTreeMap<OutputId, u32>> {
        if !force_reapply
            && self.topology_matches(
                scanouts
                    .iter()
                    .map(|scanout| (scanout.output.id, scanout.output.crtc)),
            )
        {
            return None;
        }

        self.unpublished = true;
        self.reconcile_matrices(drm, scanouts);
        self.reconcile_degammas(drm, scanouts);
        self.unsupported
            .retain(|output, _| scanouts.iter().any(|scanout| scanout.output.id == *output));
        if force_reapply {
            self.unsupported.clear();
        }
        // All before the first probe: a CRTC can go from one output to
        // another, which must not find the LUT made for the first.
        self.outputs.retain(|output, state| {
            if scanouts
                .iter()
                .any(|scanout| scanout.output.id == *output && state.matches(scanout))
            {
                return true;
            }
            if let Err(error) = restore_output(drm, state) {
                warn!(?output, %error, "could not restore gamma on the CRTC an output left");
            }
            false
        });

        for scanout in scanouts {
            let output = scanout.output.id;
            if let Some(state) = self.outputs.get_mut(&output) {
                state.dirty |= force_reapply;
                continue;
            }

            if self
                .unsupported
                .get(&output)
                .is_some_and(|crtc| *crtc == scanout.output.crtc)
            {
                continue;
            }

            match probe_output(drm, scanout) {
                Ok(state) => {
                    self.unsupported.remove(&output);
                    info!(
                        output = scanout.output.name,
                        gamma_size = state.size,
                        "registered DRM gamma-LUT control"
                    );
                    self.outputs.insert(output, state);
                }
                Err(error) => {
                    self.unsupported.insert(output, scanout.output.crtc);
                    debug!(
                        output = scanout.output.name,
                        %error,
                        "DRM gamma-LUT control is unavailable"
                    );
                }
            }
        }

        Some(
            self.outputs
                .iter()
                .map(|(output, state)| (*output, state.size))
                .collect(),
        )
    }

    /// Applies what changed. `flip`: the outputs whose LUT may change with
    /// their flips this pass.
    pub(super) fn apply(
        &mut self,
        drm: &DrmDevice,
        external_changes: impl IntoIterator<Item = (OutputId, Option<Vec<u16>>)>,
        internal_requests: &[SoftwareDimmingRequest],
        force_reapply: bool,
        powered: impl Fn(OutputId) -> bool,
        flip: impl Fn(OutputId) -> bool,
    ) -> GammaApplyOutcome {
        self.ingest_requests(external_changes, internal_requests);
        self.refresh_calibration(output_color::calibration);
        self.refresh_grade(output_color::crtc_grade);
        self.refresh_night(|output| output_color::hdr_output(output).is_some());
        self.apply_gamut_transitions(drm, force_reapply, powered);
        let changed = self.unpublished || self.outputs.values().any(|state| state.dirty);
        for (&output, state) in &mut self.outputs {
            state.by_flip = state.lut_on_crtc && flip(output);
        }
        let mut outcome = self.apply_with(
            std::iter::empty::<(OutputId, Option<Vec<u16>>)>(),
            &[],
            |state, level| apply_output(drm, state, level),
        );
        for (&output, state) in &mut self.outputs {
            state.by_flip = false;
            if let Some(blob) = state.flip.take() {
                outcome.flips.push((output, state.property, blob));
            }
            if std::mem::take(&mut state.set_now) {
                outcome.set_now.push(output);
            }
        }
        self.apply_matrices(drm);
        if changed {
            self.publish();
        }
        outcome
    }

    fn ingest_requests(
        &mut self,
        external_changes: impl IntoIterator<Item = (OutputId, Option<Vec<u16>>)>,
        internal_requests: &[SoftwareDimmingRequest],
    ) {
        for (output, ramp) in external_changes {
            if let Some(state) = self.outputs.get_mut(&output) {
                state.external_ramp = ramp;
                state.dirty = true;
            }
        }
        for request in internal_requests {
            if let SoftwareDimmingRequest::Set { output, level } = *request {
                self.internal_levels.insert(output, level.clamp(0.0, 1.0));
                if let Some(state) = self.outputs.get_mut(&output) {
                    state.dirty = true;
                }
            }
        }
    }

    /// Tells the control side where each display's calibration stands.
    fn publish(&mut self) {
        self.unpublished = false;
        output_color::set_calibration_status(
            self.outputs
                .iter()
                .filter(|(_, state)| state.calibration.is_some())
                .map(|(&output, state)| {
                    let status = if state.failed {
                        output_color::CalibrationStatus::Refused
                    } else {
                        output_color::CalibrationStatus::GammaLut
                    };
                    (output, status)
                })
                .chain(
                    self.unsupported
                        .keys()
                        .map(|&output| (output, output_color::CalibrationStatus::NoGammaLut)),
                )
                .collect(),
        );
    }

    /// Takes each output's current calibration, rebuilding the curves only
    /// when its profile changed.
    fn refresh_calibration(
        &mut self,
        mut wanted: impl FnMut(OutputId) -> Option<Arc<output_color::DisplayProfile>>,
    ) {
        for (&output, state) in &mut self.outputs {
            let wanted = wanted(output);
            let same = match (&state.calibration_source, &wanted) {
                (Some(current), Some(wanted)) => Arc::ptr_eq(current, wanted),
                (current, wanted) => current.is_none() && wanted.is_none(),
            };
            if same {
                continue;
            }
            state.calibration = wanted.as_ref().and_then(|profile| {
                profile
                    .profile
                    .output_ramp(usize::try_from(state.size).ok()?)
            });
            if wanted.is_some() {
                info!(
                    ?output,
                    curves = state.calibration.is_some(),
                    "applying the display's ICC calibration to its gamma LUT"
                );
            }
            state.calibration_source = wanted;
            state.dirty = true;
        }
    }

    /// Night light changed: every output shows the new stage at the next
    /// apply.
    pub(super) fn set_night(&mut self, stage: NightStage) {
        self.night = stage;
    }

    /// Gives each output its share of night light: no tint of Denial's own
    /// on an HDR output, whose LUT does not hold gamma 2.2 values.
    fn refresh_night(&mut self, mut hdr: impl FnMut(OutputId) -> bool) {
        for (&output, state) in &mut self.outputs {
            let wanted = if hdr(output) {
                self.night.untinted()
            } else {
                self.night
            };
            if state.night != wanted {
                state.night = wanted;
                state.dirty = true;
            }
        }
    }

    /// Takes the grade each output's CRTC should show.
    fn refresh_grade(&mut self, mut wanted: impl FnMut(OutputId) -> Option<color_grade::Grade>) {
        for (&output, state) in &mut self.outputs {
            let wanted = wanted(output);
            if state.grade != wanted {
                state.grade = wanted;
                state.dirty = true;
            }
        }
    }

    fn apply_with(
        &mut self,
        external_changes: impl IntoIterator<Item = (OutputId, Option<Vec<u16>>)>,
        internal_requests: &[SoftwareDimmingRequest],
        mut apply: impl FnMut(&mut OutputGamma, f64) -> Result<(), String>,
    ) -> GammaApplyOutcome {
        self.ingest_requests(external_changes, internal_requests);

        let mut outcome = GammaApplyOutcome::default();
        let (outputs, internal_levels) = (&mut self.outputs, &self.internal_levels);
        for (&output, state) in outputs.iter_mut().filter(|(_, state)| state.dirty) {
            let level = internal_levels
                .get(&output)
                .copied()
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);
            let had_external = state.external_ramp.is_some();
            let result = apply(state, level);
            state.failed = result.is_err();
            if let Err(error) = result {
                warn!(?output, %error, "could not apply DRM gamma LUT");
                outcome.failed_outputs.insert(output);
                if state.grade.take().is_some() {
                    // The output copies its scene for the grade from now on.
                    warn!(
                        ?output,
                        "the display refused the grade in its CRTC; the GPU applies it instead"
                    );
                    output_color::refuse_crtc_grade(output);
                    let reset = apply(state, level);
                    state.failed = reset.is_err();
                }
                if had_external {
                    outcome.failed_external.push(output);
                    state.external_ramp = None;
                    let reset = apply(state, level);
                    state.failed = reset.is_err();
                    if let Err(reset_error) = reset {
                        warn!(?output, %reset_error, "could not restore the internal gamma layer after a client failure");
                    }
                }
                // A failed DRM apply is terminal for this state transition. Retrying the
                // same rejected LUT every frame cannot make it valid; a new client ramp,
                // dimming request, modeset, or topology change will mark it dirty again.
                state.dirty = false;
            }
        }
        outcome
    }

    /// A flip showing `blob` reached output `output`'s screen: no flip
    /// still queued names a blob replaced before it.
    pub(super) fn flip_presented(&mut self, drm: &DrmDevice, output: OutputId, blob: u64) {
        let Some(state) = self.outputs.get_mut(&output) else {
            return;
        };
        let Some(older) = retired_before(&state.retired, state.installed_blob, blob) else {
            return;
        };
        for retired in state.retired.drain(..older) {
            if let Err(error) = drm.destroy_property_blob(retired) {
                warn!(blob = retired, %error, "could not destroy replaced gamma LUT blob");
            }
        }
    }

    /// Sets the LUT a flip could not carry (its output presents nothing)
    /// at once.
    pub(super) fn set_now(&mut self, drm: &DrmDevice, output: OutputId) {
        let Some(state) = self.outputs.get_mut(&output) else {
            return;
        };
        let blob = state.installed_blob.unwrap_or(0);
        if let Err(error) = drm.set_property(
            state.crtc,
            state.property,
            property::Value::Blob(blob).into(),
        ) {
            warn!(?output, %error, "could not set the gamma LUT a flip could not carry");
        }
    }

    pub(super) fn internal_level(&self, output: OutputId) -> f64 {
        self.internal_levels
            .get(&output)
            .copied()
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    }

    pub(super) fn software_state(&self, output: OutputId, failed: bool) -> SoftwareDimmingState {
        SoftwareDimmingState {
            output,
            level: self.internal_level(output),
            supported: !failed
                && (self.outputs.contains_key(&output)
                    || self
                        .matrices
                        .get(&output)
                        .is_some_and(|matrix| !matrix.refused)),
        }
    }

    /// Keeps a `CTM` record for each output whose CRTC has one, taking the
    /// matrix off a CRTC an output leaves.
    fn reconcile_matrices(&mut self, drm: &DrmDevice, scanouts: &[Scanout]) {
        self.matrices.retain(|output, matrix| {
            let kept = scanouts
                .iter()
                .any(|scanout| scanout.output.id == *output && scanout.output.crtc == matrix.crtc);
            if !kept && let Err(error) = matrix.clear(drm) {
                warn!(?output, %error, "could not take the grade off a CRTC");
            }
            kept
        });
        for scanout in scanouts {
            if self.matrices.contains_key(&scanout.output.id) {
                continue;
            }
            if let Some(matrix) = CrtcMatrix::probe(drm, scanout.output.crtc) {
                self.matrices.insert(scanout.output.id, matrix);
            }
        }
    }

    /// Keeps a `DEGAMMA_LUT` record for each output whose CRTC has one,
    /// clearing it when an output leaves its CRTC.
    fn reconcile_degammas(&mut self, drm: &DrmDevice, scanouts: &[Scanout]) {
        self.degammas.retain(|output, degamma| {
            let kept = scanouts
                .iter()
                .any(|scanout| scanout.output.id == *output && scanout.output.crtc == degamma.crtc);
            if !kept && let Err(error) = degamma.clear(drm) {
                warn!(?output, %error, "could not clear DEGAMMA_LUT on a removed CRTC");
            }
            kept
        });
        for scanout in scanouts {
            if self.degammas.contains_key(&scanout.output.id) {
                continue;
            }
            if let Some(degamma) = CrtcDegamma::probe(drm, scanout.output.crtc) {
                self.degammas.insert(scanout.output.id, degamma);
            }
        }
    }

    /// Atomically commits `DEGAMMA_LUT` + `CTM` + `GAMMA_LUT` whenever an
    /// output transitions into, out of, or across CRTC SDR gamut correction,
    /// avoiding a 1-frame dark/bright mismatch between degamma and gamma.
    fn apply_gamut_transitions(
        &mut self,
        drm: &DrmDevice,
        force_reapply: bool,
        powered: impl Fn(OutputId) -> bool,
    ) {
        let Self {
            outputs,
            matrices,
            degammas,
            internal_levels,
            ..
        } = self;
        for (&output, state) in outputs.iter_mut() {
            let requested = output_color::crtc_gamut(output);
            let capable = state.size >= output_color::MIN_CRTC_GAMMA_LUT_SIZE_FOR_GAMUT
                && matrices.get(&output).is_some_and(|m| !m.refused)
                && degammas.get(&output).is_some_and(|d| !d.refused);
            let effective = if requested.is_some() && !capable {
                warn!(
                    ?output,
                    "CRTC lacks usable DEGAMMA_LUT + CTM + GAMMA_LUT for gamut correction; falling back to GPU copy"
                );
                output_color::refuse_crtc_gamut(output);
                None
            } else {
                requested
            };
            let Some(degamma) = degammas.get_mut(&output) else {
                if state.gamut.take().is_some() {
                    state.dirty = true;
                }
                continue;
            };
            let needs_atomic = state.gamut != effective
                || degamma.active != effective.is_some()
                || degamma.inherited_set
                || (force_reapply && effective.is_some());
            if !needs_atomic {
                continue;
            }
            let Some(matrix) = matrices.get_mut(&output) else {
                if effective.is_some() {
                    output_color::refuse_crtc_gamut(output);
                }
                let _ = degamma.clear(drm);
                state.gamut = None;
                state.dirty = true;
                continue;
            };
            let previous_gamut = state.gamut;
            state.gamut = effective;
            let level = internal_levels
                .get(&output)
                .copied()
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);
            let ctm_base =
                effective.or_else(|| output_color::crtc_grade(output).map(|grade| grade.matrix()));
            let ctm_wanted = held_matrix(matrix.matrix, ctm_base);
            let ctm_changed = ctm_wanted != matrix.matrix || (force_reapply && effective.is_some());

            let commit = (|| -> Result<(Option<u64>, Option<u64>, Option<u64>), String> {
                let mut created = Vec::with_capacity(3);
                let degamma_blob = if effective.is_some() {
                    let mut bytes = srgb_degamma_drm_lut(degamma.size);
                    let blob = drm_ffi::mode::create_property_blob(drm.as_fd(), &mut bytes)
                        .map_err(|error| format!("creating DEGAMMA_LUT blob failed: {error}"))?;
                    let id = u64::from(blob.blob_id);
                    created.push(id);
                    Some(id)
                } else {
                    None
                };
                let ctm_blob = if ctm_changed {
                    match ctm_wanted {
                        Some(m) => {
                            let mut bytes = ctm_bytes(&m);
                            let blob = drm_ffi::mode::create_property_blob(drm.as_fd(), &mut bytes)
                                .map_err(|error| format!("creating CTM blob failed: {error}"))?;
                            let id = u64::from(blob.blob_id);
                            created.push(id);
                            Some(id)
                        }
                        None => None,
                    }
                } else {
                    None
                };
                let gamma_blob = match output_lut(state, level)? {
                    Some(mut bytes) => {
                        let blob = drm_ffi::mode::create_property_blob(drm.as_fd(), &mut bytes)
                            .map_err(|error| format!("creating GAMMA_LUT blob failed: {error}"))?;
                        let id = u64::from(blob.blob_id);
                        created.push(id);
                        Some(id)
                    }
                    None => None,
                };
                let mut request = AtomicModeReq::new();
                request.add_raw_property(
                    state.crtc.into(),
                    degamma.property,
                    degamma_blob.unwrap_or(0),
                );
                if ctm_changed {
                    request.add_raw_property(
                        state.crtc.into(),
                        matrix.property,
                        ctm_blob.unwrap_or(0),
                    );
                }
                request.add_raw_property(
                    state.crtc.into(),
                    state.property,
                    gamma_blob.unwrap_or(0),
                );
                let result = drm
                    .atomic_commit(AtomicCommitFlags::TEST_ONLY, request.clone())
                    .and_then(|()| drm.atomic_commit(AtomicCommitFlags::empty(), request));
                if let Err(error) = result {
                    for blob in created {
                        let _ = drm.destroy_property_blob(blob);
                    }
                    return Err(format!("atomic CRTC color commit failed: {error}"));
                }
                Ok((degamma_blob, ctm_blob, gamma_blob))
            })();

            match commit {
                Ok((degamma_blob, ctm_blob, gamma_blob)) => {
                    if let Some(previous) = std::mem::replace(&mut degamma.blob, degamma_blob) {
                        let _ = drm.destroy_property_blob(previous);
                    }
                    degamma.active = effective.is_some();
                    degamma.inherited_set = false;
                    if ctm_changed {
                        if let Some(previous) = std::mem::replace(&mut matrix.blob, ctm_blob) {
                            let _ = drm.destroy_property_blob(previous);
                        }
                        matrix.matrix = ctm_wanted;
                    }
                    let previous_gamma = std::mem::replace(&mut state.installed_blob, gamma_blob);
                    retire_blob(drm, state, previous_gamma);
                    state.lut_on_crtc = gamma_blob.is_some();
                    state.flip = None;
                    state.set_now = true;
                    state.dirty = false;
                    state.failed = false;
                    if previous_gamut.is_none() && effective.is_some() {
                        info!(
                            ?output,
                            degamma_size = degamma.size,
                            gamma_size = state.size,
                            "enabled CRTC hardware gamut correction (DEGAMMA_LUT + CTM + GAMMA_LUT)"
                        );
                    } else if previous_gamut.is_some() && effective.is_none() {
                        info!(?output, "disabled CRTC hardware gamut correction");
                    }
                }
                Err(error) => {
                    state.gamut = previous_gamut;
                    if effective.is_some() {
                        if powered(output) {
                            warn!(
                                ?output,
                                %error,
                                "the display refused CRTC gamut correction; rebuilding output to copy on the GPU instead"
                            );
                            output_color::refuse_crtc_gamut(output);
                            degamma.refused = true;
                            state.gamut = None;
                            state.dirty = true;
                        } else {
                            debug!(
                                ?output,
                                %error,
                                "deferring CRTC gamut commit while output is powered off"
                            );
                        }
                    } else {
                        warn!(?output, %error, "could not atomically clear CRTC gamut correction");
                        let _ = degamma.clear(drm);
                        state.gamut = None;
                        state.dirty = true;
                    }
                }
            }
        }
        // Clear any leftover inherited DEGAMMA_LUT on outputs without GAMMA_LUT.
        for (&output, degamma) in degammas.iter_mut() {
            if !outputs.contains_key(&output)
                && (degamma.inherited_set || degamma.active)
                && let Err(error) = degamma.clear(drm)
            {
                warn!(?output, %error, "could not clear inherited DEGAMMA_LUT");
            }
        }
    }

    /// Puts each CRTC's share of the desktop grade or SDR gamut correction in
    /// its `CTM`, and night light and the software dimming where the CRTC has
    /// no gamma LUT to carry them. A CRTC that refuses its matrix gives them
    /// all up: its output copies its scene for the grade, and it cannot tint
    /// or dim.
    fn apply_matrices(&mut self, drm: &DrmDevice) {
        let Self {
            matrices,
            outputs,
            internal_levels,
            night,
            ..
        } = self;
        for (&output, matrix) in matrices.iter_mut().filter(|(_, matrix)| !matrix.refused) {
            let active_gamut = outputs.get(&output).and_then(|state| state.gamut);
            let grade = active_gamut
                .or_else(|| output_color::crtc_grade(output).map(|grade| grade.matrix()));
            let (level, gains) = if outputs.contains_key(&output) {
                (1.0, [1.0; 3])
            } else if output_color::hdr_output(output).is_some() {
                (
                    internal_levels.get(&output).copied().unwrap_or(1.0),
                    [1.0; 3],
                )
            } else {
                (
                    internal_levels.get(&output).copied().unwrap_or(1.0),
                    night.gains,
                )
            };
            let wanted = dimmed_matrix(tinted_matrix(grade, gains), level);
            if let Err(error) = matrix.set(drm, wanted) {
                warn!(?output, %error, "the display refused the CTM; the GPU applies the grade instead and the output cannot dim");
                output_color::refuse_crtc_grade(output);
                if active_gamut.is_some() {
                    output_color::refuse_crtc_gamut(output);
                }
                matrix.refused = true;
                if let Err(error) = matrix.clear(drm) {
                    warn!(?output, %error, "could not take the grade's matrix off");
                }
            }
        }
    }

    /// Gives an output's CRTC the identity `CTM` while the output is off, so
    /// the first grade after it wakes needs no modeset (see [`CrtcMatrix::set`]).
    pub(super) fn prime_matrix(&mut self, drm: &DrmDevice, output: OutputId) {
        if let Some(matrix) = self.matrices.get_mut(&output)
            && let Err(error) = matrix.prime(drm)
        {
            debug!(?output, %error, "could not give a dark CRTC the identity matrix");
        }
    }

    /// Leaves each CRTC's `CTM` at the identity, not off: that shows the
    /// same and spares the next Denial a modeset on its first grade.
    /// Outputs with active CRTC gamut correction restore `DEGAMMA_LUT`,
    /// `CTM`, and `GAMMA_LUT` in a single atomic commit so losing DRM master
    /// mid-shutdown can never strand an OETF `GAMMA_LUT` without `DEGAMMA_LUT`.
    pub(super) fn restore_all(&mut self, drm: &DrmDevice) -> Vec<String> {
        let mut failures = Vec::new();
        let mut degammas = std::mem::take(&mut self.degammas);
        let mut matrices = std::mem::take(&mut self.matrices);
        let mut outputs = std::mem::take(&mut self.outputs);

        let gamut_outputs: Vec<OutputId> = outputs
            .iter()
            .filter_map(|(&output, state)| {
                let degamma_active = degammas
                    .get(&output)
                    .is_some_and(|d| d.active || d.inherited_set || d.blob.is_some());
                (state.gamut.is_some() || degamma_active).then_some(output)
            })
            .collect();

        for output in gamut_outputs {
            let mut state = outputs.remove(&output).expect("gamut output present");
            let mut degamma = degammas.remove(&output);
            let mut matrix = matrices.remove(&output);

            state.clear_stages();

            let restore_res = (|| -> Result<(), String> {
                let mut created = Vec::with_capacity(2);
                let mut request = AtomicModeReq::new();
                if let Some(d) = degamma.as_ref() {
                    request.add_raw_property(d.crtc.into(), d.property, 0);
                }
                let mut ctm_blob = None;
                if let Some(m) = matrix.as_ref()
                    && m.matrix.is_some()
                {
                    let mut bytes = ctm_bytes(&IDENTITY);
                    let blob = drm_ffi::mode::create_property_blob(drm.as_fd(), &mut bytes)
                        .map_err(|error| format!("creating identity CTM blob failed: {error}"))?;
                    let id = u64::from(blob.blob_id);
                    created.push(id);
                    ctm_blob = Some(id);
                    request.add_raw_property(m.crtc.into(), m.property, id);
                }
                let gamma_blob = match output_lut(&state, 1.0)? {
                    Some(mut bytes) => {
                        let blob = drm_ffi::mode::create_property_blob(drm.as_fd(), &mut bytes)
                            .map_err(|error| format!("creating GAMMA_LUT blob failed: {error}"))?;
                        let id = u64::from(blob.blob_id);
                        created.push(id);
                        Some(id)
                    }
                    None => None,
                };
                request.add_raw_property(
                    state.crtc.into(),
                    state.property,
                    gamma_blob.unwrap_or(0),
                );
                if let Err(error) = drm.atomic_commit(AtomicCommitFlags::empty(), request) {
                    for blob in created {
                        let _ = drm.destroy_property_blob(blob);
                    }
                    return Err(format!("atomic CRTC color restore failed: {error}"));
                }
                if let Some(d) = degamma.as_mut()
                    && let Some(prev) = d.blob.take()
                {
                    let _ = drm.destroy_property_blob(prev);
                }
                if let Some(m) = matrix.as_mut()
                    && let Some(prev) = std::mem::replace(&mut m.blob, ctm_blob)
                {
                    let _ = drm.destroy_property_blob(prev);
                }
                if let Some(prev) = std::mem::replace(&mut state.installed_blob, gamma_blob) {
                    let _ = drm.destroy_property_blob(prev);
                }
                Ok(())
            })();

            if let Err(error) = restore_res {
                failures.push(format!("output {} CRTC color restore failed: {error}", output.0));
            }
            for blob in state
                .installed_blob
                .take()
                .into_iter()
                .chain(state.retired.drain(..))
            {
                let _ = drm.destroy_property_blob(blob);
            }
            if let Some(mut m) = matrix
                && let Some(blob) = m.blob.take()
            {
                let _ = drm.destroy_property_blob(blob);
            }
            if let Some(mut d) = degamma
                && let Some(blob) = d.blob.take()
            {
                let _ = drm.destroy_property_blob(blob);
            }
        }

        for (output, mut degamma) in degammas {
            if let Err(error) = degamma.clear(drm) {
                failures.push(format!(
                    "output {} DEGAMMA_LUT restore failed: {error}",
                    output.0
                ));
            }
        }
        for (output, mut matrix) in matrices {
            if let Err(error) = matrix.set(drm, None) {
                failures.push(format!("output {} CTM restore failed: {error}", output.0));
            }
        }
        for (output, mut state) in outputs {
            if let Err(error) = restore_output(drm, &mut state) {
                failures.push(format!("output {} gamma restore failed: {error}", output.0));
            }
        }
        failures
    }
}

/// What a gamma pass leaves the caller: the dimmer states the shell asked
/// for, LUTs for the outputs' flips to carry, and the outputs whose LUT was
/// set at once.
pub(super) struct GammaSync {
    pub(super) states: Vec<SoftwareDimmingState>,
    pub(super) flips: Vec<(OutputId, property::Handle, u64)>,
    pub(super) set_now: Vec<OutputId>,
}

pub(super) fn synchronize_gamma_control(
    drm: &DrmDevice,
    scanouts: &[Scanout],
    events: &mut RuntimeState,
    internal_requests: &[SoftwareDimmingRequest],
    force_reapply: bool,
    flip: impl Fn(OutputId) -> bool,
) -> GammaSync {
    let pending_controls = events
        .control
        .software_dimming
        .drain(..)
        .map(PendingSoftwareDimming::into_parts)
        .collect::<Vec<_>>();
    let requests = internal_requests.to_vec();
    let requests = {
        let mut requests = requests;
        requests.extend(pending_controls.iter().map(|(request, _)| *request));
        requests
    };
    let capabilities = {
        let mut controller = events
            .gamma_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        controller.reconcile_if_needed(drm, scanouts, force_reapply)
    };
    if let (Some(frontend), Some(capabilities)) = (events.wayland.as_mut(), capabilities) {
        frontend.set_gamma_capabilities(capabilities);
    }
    let external_changes = events
        .wayland
        .as_mut()
        .map(|frontend| frontend.take_gamma_changes())
        .unwrap_or_default();
    let (outcome, mut states) = {
        let mut controller = events
            .gamma_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = controller.apply(
            drm,
            external_changes,
            &requests,
            force_reapply,
            |output| {
                scanouts
                    .iter()
                    .any(|scanout| scanout.output.id == output && scanout.powered)
            },
            flip,
        );
        for scanout in scanouts.iter().filter(|scanout| !scanout.powered) {
            controller.prime_matrix(drm, scanout.output.id);
        }
        let states = requests
            .iter()
            .map(|request| {
                let output = match *request {
                    SoftwareDimmingRequest::Read { output }
                    | SoftwareDimmingRequest::Set { output, .. } => output,
                };
                controller.software_state(output, outcome.failed_outputs.contains(&output))
            })
            .collect::<Vec<_>>();
        (outcome, states)
    };
    if let Some(frontend) = events.wayland.as_mut() {
        for output in outcome.failed_external {
            frontend.gamma_control_failed(output);
        }
    }
    {
        for ((request, reply), state) in pending_controls
            .into_iter()
            .zip(states.iter().skip(internal_requests.len()).copied())
        {
            let result = if state.supported {
                match request {
                    SoftwareDimmingRequest::Read { .. } => Ok(serde_json::json!({
                        "monitor_id": state.output.0,
                        "level": state.level,
                        "supported": true,
                    })),
                    SoftwareDimmingRequest::Set { .. } => Ok(serde_json::json!({
                        "accepted": true,
                        "monitor_id": state.output.0,
                        "level": state.level,
                    })),
                }
            } else if matches!(request, SoftwareDimmingRequest::Read { .. }) {
                Ok(serde_json::json!({
                    "monitor_id": state.output.0,
                    "level": state.level,
                    "supported": false,
                }))
            } else {
                Err(OutputControlFailure::new(
                    "unavailable",
                    "the output does not expose a usable DRM gamma LUT",
                ))
            };
            let _ = reply.send(result);
        }
    }
    states.truncate(internal_requests.len());
    GammaSync {
        states,
        flips: outcome.flips,
        set_now: outcome.set_now,
    }
}

fn probe_output(drm: &DrmDevice, scanout: &Scanout) -> Result<OutputGamma, Box<dyn Error>> {
    let mut gamma_lut = None;
    let mut gamma_lut_size = None;
    let mut degamma_blob = 0u64;
    for (handle, value) in drm.get_properties(scanout.output.crtc)? {
        let info = drm.get_property(handle)?;
        let Ok(name) = info.name().to_str() else {
            continue;
        };
        match name {
            "GAMMA_LUT" if matches!(info.value_type(), property::ValueType::Blob) => {
                gamma_lut = Some((handle, value));
            }
            "GAMMA_LUT_SIZE"
                if matches!(info.value_type(), property::ValueType::UnsignedRange(_, _)) =>
            {
                gamma_lut_size = Some(value);
            }
            "DEGAMMA_LUT" if matches!(info.value_type(), property::ValueType::Blob) => {
                degamma_blob = value;
            }
            _ => {}
        }
    }
    let (property, original_blob) = gamma_lut.ok_or("missing GAMMA_LUT property")?;
    let size = u32::try_from(gamma_lut_size.ok_or("missing GAMMA_LUT_SIZE property")?)?;
    if !(2..=MAX_GAMMA_LUT_ENTRIES).contains(&size) {
        return Err(format!("invalid gamma LUT size {size}").into());
    }
    let decoded_ramp = if original_blob == 0 || degamma_blob != 0 {
        None
    } else {
        match drm.get_property_blob(original_blob) {
            Ok(bytes) => decode_drm_lut(&bytes, size),
            Err(error) => {
                warn!(
                    output = scanout.output.name,
                    %error,
                    "could not read the inherited DRM gamma LUT; using a linear base"
                );
                None
            }
        }
    };
    let inherited_oetf = decoded_ramp
        .as_deref()
        .is_some_and(|ramp| looks_like_oetf_ramp(ramp, size));
    let inherited_night = decoded_ramp
        .as_deref()
        .is_some_and(|ramp| is_night_light_ramp(ramp, size));
    let original_ramp = if inherited_oetf || inherited_night {
        None
    } else {
        decoded_ramp
    };
    // An inherited LUT that is not a full sRGB-domain calibration ramp (a boot
    // splash's 256-entry legacy LUT, a linear-to-sRGB OETF left behind when
    // a previous session exited without DRM master, or the night light of a
    // Denial that was killed) cannot be our base: composing our own on top
    // would double-encode gamma, or tint twice.
    let replace_inherited = original_blob != 0 && original_ramp.is_none();
    if replace_inherited {
        info!(
            output = scanout.output.name,
            degamma_set = degamma_blob != 0,
            inherited_oetf,
            inherited_night,
            "replacing an inherited DRM gamma LUT instead of composing over it"
        );
    }
    Ok(OutputGamma {
        crtc: scanout.output.crtc,
        property,
        size,
        original_ramp,
        installed_blob: None,
        external_ramp: None,
        calibration_source: None,
        calibration: None,
        grade: None,
        gamut: None,
        night: NightStage::OFF,
        lut_on_crtc: original_blob != 0,
        by_flip: false,
        flip: None,
        set_now: false,
        retired: Vec::new(),
        failed: false,
        dirty: replace_inherited,
    })
}

fn decode_drm_lut(bytes: &[u8], size: u32) -> Option<Vec<u16>> {
    let size = usize::try_from(size).ok()?;
    if bytes.len() != size.checked_mul(8)? {
        return None;
    }
    let mut ramp = vec![0u16; size.checked_mul(3)?];
    for (index, entry) in bytes.chunks_exact(8).enumerate() {
        ramp[index] = u16::from_ne_bytes(entry[0..2].try_into().ok()?);
        ramp[size + index] = u16::from_ne_bytes(entry[2..4].try_into().ok()?);
        ramp[size * 2 + index] = u16::from_ne_bytes(entry[4..6].try_into().ok()?);
    }
    Some(ramp)
}

/// True when `ramp` has the steep linear-to-sRGB OETF knee (e.g. a leftover
/// post-CTM `GAMMA_LUT` from a session that lost DRM master before restoring),
/// rather than a near-linear sRGB-domain VCGT calibration ramp.
///
/// Normalized by each channel's endpoint so night-light tinting or dimming
/// cannot mask an orphaned OETF:
/// - linear: `(0.05, 0.25, 0.50)`
/// - extreme VCGT `x^0.75`: `(0.106, 0.354, 0.595)`
/// - sRGB OETF: `(0.249, 0.537, 0.735)`
/// - double-stacked sRGB OETF: `(0.537, 0.758, 0.873)`
fn looks_like_oetf_ramp(ramp: &[u16], size: u32) -> bool {
    let Ok(size) = usize::try_from(size) else {
        return false;
    };
    if size < 32 || ramp.len() != size.saturating_mul(3) {
        return false;
    }
    let last = size - 1;
    let idx = |frac: f64| ((frac * last as f64).round() as usize).min(last);
    let (i05, i25, i50) = (idx(0.05), idx(0.25), idx(0.50));
    (0..3).all(|channel| {
        let curve = &ramp[channel * size..(channel + 1) * size];
        let peak = f64::from(curve[last]);
        if peak < 4096.0 {
            return false;
        }
        let y05 = f64::from(curve[i05]) / peak;
        let y25 = f64::from(curve[i25]) / peak;
        let y50 = f64::from(curve[i50]) / peak;
        y05 >= 0.20 && y25 >= 0.48 && y50 >= 0.68
    })
}

/// True when `ramp` is exactly what night light alone puts on a display, at
/// any dimmer level: a Denial that was killed left it there.
///
/// The three channels must be straight lines whose slopes belong to one
/// [`NightStage`], to the rounding. A calibration bends its channels, and one
/// that only moves the white point would have to land on Denial's own curve of
/// warm whites to a few parts in 65536; another program's night light does not.
/// Night light over a calibration or a grade is not recognized: nothing in such a
/// ramp tells the two apart.
fn is_night_light_ramp(ramp: &[u16], size: u32) -> bool {
    let Ok(entries) = usize::try_from(size) else {
        return false;
    };
    if entries < 32 || ramp.len() != entries.saturating_mul(3) {
        return false;
    }
    let peak = |channel: usize| f64::from(ramp[(channel + 1) * entries - 1]);
    // Night light leaves red alone, so red's end is the dimmer level.
    if peak(0) < 4096.0 {
        return false;
    }
    let night = NightStage::with_blue(peak(2) / peak(0));
    let level = peak(0) / f64::from(u16::MAX);
    night.tints()
        && decode_drm_lut(
            &compose_drm_lut(
                &linear_ramp(size),
                entries,
                level,
                night.gains,
                None,
                None,
                false,
            ),
            size,
        )
        .is_some_and(|made| {
            ramp.iter()
                .zip(made)
                .all(|(found, made)| found.abs_diff(made) <= 2)
        })
}

fn apply_output(drm: &DrmDevice, state: &mut OutputGamma, level: f64) -> Result<(), String> {
    state.dirty = false;
    let blob = match output_lut(state, level)? {
        Some(mut bytes) => {
            let blob = drm_ffi::mode::create_property_blob(drm.as_fd(), &mut bytes)
                .map_err(|error| format!("creating GAMMA_LUT blob failed: {error}"))?;
            u64::from(blob.blob_id)
        }
        None => 0,
    };
    let owned = (blob != 0).then_some(blob);
    if state.by_flip {
        let previous = std::mem::replace(&mut state.installed_blob, owned);
        retire_blob(drm, state, previous);
        state.flip = Some(blob);
        state.lut_on_crtc = blob != 0;
        return Ok(());
    }
    install_blob(drm, state, blob, owned)
}

/// How many of the `retired` blobs (oldest first) no queued flip can name
/// once a flip showing `shown` reached the screen: those up to and with it,
/// or all when it is the newest, `installed`. None for a blob we do not know.
fn retired_before(retired: &[u64], installed: Option<u64>, shown: u64) -> Option<usize> {
    match retired.iter().position(|&blob| blob == shown) {
        Some(index) => Some(index + 1),
        None if installed == Some(shown) => Some(retired.len()),
        None => None,
    }
}

/// Keeps `previous` until a flip shows a newer blob, or `RETIRED_BLOBS`
/// newer ones replaced it: the CRTC keeps its own reference to what it
/// shows, but a queued flip names its blob only by its id.
fn retire_blob(drm: &DrmDevice, state: &mut OutputGamma, previous: Option<u64>) {
    state.retired.extend(previous);
    while state.retired.len() > RETIRED_BLOBS {
        let blob = state.retired.remove(0);
        if let Err(error) = drm.destroy_property_blob(blob) {
            warn!(blob, %error, "could not destroy replaced gamma LUT blob");
        }
    }
}

/// A CRTC's `CTM`, where the desktop grade's matrix goes.
#[derive(Debug)]
struct CrtcMatrix {
    crtc: crtc::Handle,
    property: property::Handle,
    /// The matrix it holds, and our blob that holds it.
    matrix: Option<[f32; 9]>,
    blob: Option<u64>,
    /// The driver refused a matrix: the CRTC is left without one.
    refused: bool,
}

impl CrtcMatrix {
    fn probe(drm: &DrmDevice, crtc: crtc::Handle) -> Option<Self> {
        let (property, value) =
            drm.get_properties(crtc)
                .ok()?
                .into_iter()
                .find(|(handle, _)| {
                    drm.get_property(*handle).is_ok_and(|info| {
                        info.name().to_bytes() == b"CTM"
                            && matches!(info.value_type(), property::ValueType::Blob)
                    })
                })?;
        Some(Self {
            crtc,
            property,
            // A CTM left set (by a Denial that stopped) is unknown: the first
            // grade replaces it, and no grade makes it the identity.
            matrix: (value != 0).then_some([f32::NAN; 9]),
            blob: None,
            refused: false,
        })
    }

    /// Holds `wanted`. Once the CRTC holds a matrix, no grade (None or the
    /// identity) keeps the identity rather than taking the `CTM` off: in
    /// msm, putting a `CTM` on or taking it off adds or drops the DSPP, a
    /// full modeset that turns the panel off and on and blocks this thread
    /// for about half a second. The identity is exact in every driver.
    fn set(&mut self, drm: &DrmDevice, wanted: Option<[f32; 9]>) -> Result<(), String> {
        self.install(drm, held_matrix(self.matrix, wanted))
    }

    /// The identity for a CRTC that holds nothing, while its output is off
    /// and a modeset costs nothing to see.
    fn prime(&mut self, drm: &DrmDevice) -> Result<(), String> {
        if self.matrix.is_some() {
            return Ok(());
        }
        self.install(drm, Some(IDENTITY))
    }

    /// Takes the `CTM` off, for a CRTC its output leaves or one that
    /// refused a matrix.
    fn clear(&mut self, drm: &DrmDevice) -> Result<(), String> {
        self.install(drm, None)
    }

    fn install(&mut self, drm: &DrmDevice, wanted: Option<[f32; 9]>) -> Result<(), String> {
        if wanted == self.matrix {
            return Ok(());
        }
        let blob = match wanted {
            Some(matrix) => {
                let mut bytes = ctm_bytes(&matrix);
                let blob = drm_ffi::mode::create_property_blob(drm.as_fd(), &mut bytes)
                    .map_err(|error| format!("creating CTM blob failed: {error}"))?;
                u64::from(blob.blob_id)
            }
            None => 0,
        };
        if let Err(error) =
            drm.set_property(self.crtc, self.property, property::Value::Blob(blob).into())
        {
            if blob != 0 {
                let _ = drm.destroy_property_blob(blob);
            }
            return Err(format!("setting CTM failed: {error}"));
        }
        if let Some(previous) = std::mem::replace(&mut self.blob, (blob != 0).then_some(blob)) {
            let _ = drm.destroy_property_blob(previous);
        }
        self.matrix = wanted;
        Ok(())
    }
}

/// A CRTC's `DEGAMMA_LUT`, used to decode sRGB to linear light ahead of `CTM`
/// when hardware SDR gamut correction is active.
#[derive(Debug)]
struct CrtcDegamma {
    crtc: crtc::Handle,
    property: property::Handle,
    size: u32,
    active: bool,
    inherited_set: bool,
    blob: Option<u64>,
    refused: bool,
}

impl CrtcDegamma {
    fn probe(drm: &DrmDevice, crtc: crtc::Handle) -> Option<Self> {
        let mut prop = None;
        let mut size = None;
        for (handle, value) in drm.get_properties(crtc).ok()? {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            match info.name().to_bytes() {
                b"DEGAMMA_LUT" if matches!(info.value_type(), property::ValueType::Blob) => {
                    prop = Some((handle, value));
                }
                b"DEGAMMA_LUT_SIZE"
                    if matches!(info.value_type(), property::ValueType::UnsignedRange(_, _)) =>
                {
                    size = u32::try_from(value).ok();
                }
                _ => {}
            }
        }
        let (property, initial_blob) = prop?;
        let size = size?;
        if !(output_color::MIN_CRTC_DEGAMMA_LUT_SIZE..=MAX_GAMMA_LUT_ENTRIES).contains(&size) {
            return None;
        }
        Some(Self {
            crtc,
            property,
            size,
            active: false,
            inherited_set: initial_blob != 0,
            blob: None,
            refused: false,
        })
    }

    fn clear(&mut self, drm: &DrmDevice) -> Result<(), String> {
        if !self.active && !self.inherited_set && self.blob.is_none() {
            return Ok(());
        }
        if let Err(error) =
            drm.set_property(self.crtc, self.property, property::Value::Blob(0).into())
        {
            return Err(format!("clearing DEGAMMA_LUT failed: {error}"));
        }
        if let Some(previous) = self.blob.take() {
            let _ = drm.destroy_property_blob(previous);
        }
        self.active = false;
        self.inherited_set = false;
        Ok(())
    }
}

/// IEC 61966-2-1 sRGB EOTF encoded as `drm_color_lut` entries (equal channels,
/// monotonically non-decreasing) for `DEGAMMA_LUT`.
fn srgb_degamma_drm_lut(size: u32) -> Vec<u8> {
    let size = usize::try_from(size).unwrap_or(0);
    let last = size.saturating_sub(1).max(1) as f64;
    let mut bytes = Vec::with_capacity(size.saturating_mul(8));
    for index in 0..size {
        let linear = output_color::srgb_to_linear(index as f64 / last);
        let value = (linear * f64::from(u16::MAX)).round() as u16;
        let raw = value.to_ne_bytes();
        bytes.extend_from_slice(&raw);
        bytes.extend_from_slice(&raw);
        bytes.extend_from_slice(&raw);
        bytes.extend_from_slice(&0u16.to_ne_bytes());
    }
    bytes
}

const IDENTITY: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// The grade's matrix with the software dimming in it. Scaling the matrix
/// scales each channel's value, as the dimming does in a gamma LUT. Without
/// dimming the grade stays as it is, so no grade still asks for no matrix.
fn dimmed_matrix(grade: Option<[f32; 9]>, level: f64) -> Option<[f32; 9]> {
    let level = level.clamp(0.0, 1.0) as f32;
    if level >= 1.0 {
        return grade;
    }
    Some(grade.unwrap_or(IDENTITY).map(|value| value * level))
}

/// The grade's matrix with night light's channel gains after it: each row
/// scaled by its channel's gain. Without a tint the grade stays as it is.
fn tinted_matrix(grade: Option<[f32; 9]>, gains: [f64; 3]) -> Option<[f32; 9]> {
    if gains == [1.0; 3] {
        return grade;
    }
    let mut matrix = grade.unwrap_or(IDENTITY);
    for (row, gain) in matrix.chunks_exact_mut(3).zip(gains) {
        for value in row {
            *value *= gain as f32;
        }
    }
    Some(matrix)
}

/// What a CRTC holding `current` should hold for `wanted`: nothing stays
/// nothing, and once it holds a matrix no grade is the identity.
fn held_matrix(current: Option<[f32; 9]>, wanted: Option<[f32; 9]>) -> Option<[f32; 9]> {
    match wanted.filter(|matrix| *matrix != IDENTITY) {
        Some(matrix) => Some(matrix),
        None => current.map(|_| IDENTITY),
    }
}

/// A row-major matrix as `drm_color_ctm`: S31.32 sign-magnitude entries.
fn ctm_bytes(matrix: &[f32; 9]) -> Vec<u8> {
    matrix
        .iter()
        .flat_map(|&value| {
            let magnitude =
                ((f64::from(value).abs() * 4_294_967_296.0).round() as u64) & !(1u64 << 63);
            let entry = if value < 0.0 {
                magnitude | 1u64 << 63
            } else {
                magnitude
            };
            entry.to_ne_bytes()
        })
        .collect()
}

/// The LUT bytes for `level`, or `None` for no LUT. The inherited LUT is rebuilt from its
/// copy: its blob lives only while the CRTC references it, so its ID dies with the first
/// LUT we install.
fn output_lut(state: &OutputGamma, level: f64) -> Result<Option<Vec<u8>>, String> {
    let size = usize::try_from(state.size).map_err(|error| error.to_string())?;
    let expected = size
        .checked_mul(3)
        .ok_or_else(|| "gamma ramp length overflow".to_owned())?;
    let calibration = state
        .calibration
        .as_deref()
        .filter(|calibration| calibration.len() == expected);
    let curves = state.grade.map(|grade| grade.curves());
    let curves = curves.as_ref();
    let gamut_encode = state.gamut.is_some();
    let night = state.night;
    // A client's ramp shows only while night light is on.
    let external = state
        .external_ramp
        .as_deref()
        .filter(|_| night.strength > 0.0);
    Ok(Some(match external {
        Some(ramp) if ramp.len() == expected => {
            let ramp = faded_ramp(ramp, size, night.strength);
            compose_drm_lut(&ramp, size, level, [1.0; 3], calibration, curves, gamut_encode)
        }
        Some(ramp) => {
            return Err(format!(
                "gamma ramp has {} entries, expected {expected}",
                ramp.len()
            ));
        }
        None if calibration.is_some() => compose_drm_lut(
            &linear_ramp(state.size),
            size,
            level,
            night.gains,
            calibration,
            curves,
            gamut_encode,
        ),
        None => match state.original_ramp.as_deref() {
            Some(ramp) => compose_drm_lut(ramp, size, level, night.gains, None, curves, gamut_encode),
            None if level >= 1.0 && curves.is_none() && !night.tints() && !gamut_encode => {
                return Ok(None);
            }
            None => compose_drm_lut(
                &linear_ramp(state.size),
                size,
                level,
                night.gains,
                None,
                curves,
                gamut_encode,
            ),
        },
    }))
}

/// A client's `ramp` shown `strength` of the way from a linear one.
fn faded_ramp(ramp: &[u16], size: usize, strength: f64) -> std::borrow::Cow<'_, [u16]> {
    if strength >= 1.0 {
        return std::borrow::Cow::Borrowed(ramp);
    }
    let linear = linear_ramp(u32::try_from(size).unwrap_or(u32::MAX));
    std::borrow::Cow::Owned(
        ramp.iter()
            .zip(linear)
            .map(|(&client, linear)| {
                let (client, linear) = (f64::from(client), f64::from(linear));
                (linear + (client - linear) * strength).round() as u16
            })
            .collect(),
    )
}

/// Optional linear->sRGB encode (when `DEGAMMA_LUT` + `CTM` apply gamut
/// correction), then the grade's `curves`, then `base`, then night light's
/// channel `gains`, then `calibration` (both channel after channel, `size`
/// entries each), then scaled by the dimmer `level`, as `drm_color_lut`
/// entries.
fn compose_drm_lut(
    base: &[u16],
    size: usize,
    level: f64,
    gains: [f64; 3],
    calibration: Option<&[u16]>,
    curves: Option<&color_grade::Curves>,
    gamut_encode: bool,
) -> Vec<u8> {
    let level = level.clamp(0.0, 1.0);
    let mut bytes = Vec::with_capacity(size.saturating_mul(8));
    let last = size.saturating_sub(1).max(1) as f64;
    for index in 0..size {
        let input = index as f64 / last;
        let encoded = if gamut_encode {
            output_color::linear_to_srgb(input)
        } else {
            input
        };
        for channel in 0..3 {
            let base_curve = &base[channel * size..(channel + 1) * size];
            let mut value = match curves {
                Some(curves) => lookup(
                    base_curve,
                    f64::from(curves.apply(channel, encoded as f32)) * f64::from(u16::MAX),
                ),
                None if gamut_encode => lookup(base_curve, encoded * f64::from(u16::MAX)),
                None => f64::from(base_curve[index]),
            };
            value *= gains[channel];
            if let Some(calibration) = calibration {
                value = lookup(&calibration[channel * size..(channel + 1) * size], value);
            }
            let value = (value * level).round() as u16;
            bytes.extend_from_slice(&value.to_ne_bytes());
        }
        bytes.extend_from_slice(&0u16.to_ne_bytes());
    }
    bytes
}

/// `curve` (evenly spaced over 0..=65535) at `value`, linearly interpolated.
fn lookup(curve: &[u16], value: f64) -> f64 {
    let position = value / f64::from(u16::MAX) * (curve.len() - 1) as f64;
    let index = (position.floor().max(0.0) as usize).min(curve.len() - 2);
    let fraction = position - index as f64;
    let (low, high) = (f64::from(curve[index]), f64::from(curve[index + 1]));
    low + (high - low) * fraction
}

fn linear_ramp(size: u32) -> Vec<u16> {
    let denominator = u64::from(size.saturating_sub(1).max(1));
    let channel = (0..size)
        .map(|index| ((u64::from(index) * u64::from(u16::MAX)) / denominator) as u16)
        .collect::<Vec<_>>();
    let mut ramp = Vec::with_capacity(channel.len().saturating_mul(3));
    ramp.extend_from_slice(&channel);
    ramp.extend_from_slice(&channel);
    ramp.extend_from_slice(&channel);
    ramp
}

fn install_blob(
    drm: &DrmDevice,
    state: &mut OutputGamma,
    blob: u64,
    owned_blob: Option<u64>,
) -> Result<(), String> {
    if let Err(error) = drm.set_property(
        state.crtc,
        state.property,
        property::Value::Blob(blob).into(),
    ) {
        if let Some(blob) = owned_blob
            && let Err(destroy_error) = drm.destroy_property_blob(blob)
        {
            warn!(blob, %destroy_error, "could not destroy rejected gamma LUT blob");
        }
        state.dirty = true;
        return Err(format!("setting GAMMA_LUT failed: {error}"));
    }
    let previous = std::mem::replace(&mut state.installed_blob, owned_blob);
    retire_blob(drm, state, previous);
    state.lut_on_crtc = blob != 0;
    state.flip = None;
    state.set_now = true;
    Ok(())
}

fn restore_output(drm: &DrmDevice, state: &mut OutputGamma) -> Result<(), String> {
    state.clear_stages();
    let result = apply_output(drm, state, 1.0);
    // The CRTC holds its own reference to whatever LUT it shows; ours would only leak.
    for blob in state
        .installed_blob
        .take()
        .into_iter()
        .chain(state.retired.drain(..))
    {
        if let Err(error) = drm.destroy_property_blob(blob) {
            warn!(blob, %error, "could not release the compositor gamma LUT blob");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use smithay::reexports::drm::control::from_u32;

    use super::*;

    #[test]
    fn topology_match_requires_the_same_outputs_and_crtcs() {
        let first_crtc = from_u32(1).expect("nonzero CRTC handle");
        let second_crtc = from_u32(2).expect("nonzero CRTC handle");
        let changed_crtc = from_u32(3).expect("nonzero CRTC handle");
        let mut controller = GammaController::default();
        controller.outputs.insert(
            OutputId(10),
            OutputGamma {
                crtc: first_crtc,
                property: from_u32(4).expect("nonzero property handle"),
                size: 256,
                original_ramp: None,
                installed_blob: None,
                external_ramp: None,
                calibration_source: None,
                calibration: None,
                grade: None,
                gamut: None,
                night: NightStage::OFF,
                lut_on_crtc: false,
                by_flip: false,
                flip: None,
                set_now: false,
                retired: Vec::new(),
                failed: false,
                dirty: false,
            },
        );
        controller.unsupported.insert(OutputId(20), second_crtc);

        assert!(controller.topology_matches(
            [(OutputId(20), second_crtc), (OutputId(10), first_crtc)].into_iter()
        ));
        assert!(!controller.topology_matches(
            [(OutputId(10), changed_crtc), (OutputId(20), second_crtc)].into_iter()
        ));
        assert!(!controller.topology_matches([(OutputId(10), first_crtc)].into_iter()));
        assert!(
            !controller.topology_matches(
                [
                    (OutputId(10), first_crtc),
                    (OutputId(20), second_crtc),
                    (OutputId(30), changed_crtc),
                ]
                .into_iter()
            )
        );
    }

    #[test]
    fn rejected_external_gamma_is_not_retried_without_a_new_change() {
        let output = OutputId(10);
        let mut controller = GammaController::default();
        controller.outputs.insert(
            output,
            OutputGamma {
                crtc: from_u32(1).expect("nonzero CRTC handle"),
                property: from_u32(2).expect("nonzero property handle"),
                size: 2,
                original_ramp: None,
                installed_blob: None,
                external_ramp: None,
                calibration_source: None,
                calibration: None,
                grade: None,
                gamut: None,
                night: NightStage::OFF,
                lut_on_crtc: false,
                by_flip: false,
                flip: None,
                set_now: false,
                retired: Vec::new(),
                failed: false,
                dirty: false,
            },
        );

        let mut attempts = 0;
        let outcome = controller.apply_with([(output, Some(vec![0; 6]))], &[], |state, _level| {
            attempts += 1;
            // Match install_blob's behavior when DRM rejects the property.
            state.dirty = true;
            Err("rejected gamma LUT".to_owned())
        });

        assert_eq!(
            attempts, 2,
            "client apply and internal restore are attempted"
        );
        assert_eq!(outcome.failed_external, vec![output]);
        assert_eq!(outcome.failed_outputs, BTreeSet::from([output]));
        let state = controller.outputs.get(&output).expect("known output");
        assert!(state.external_ramp.is_none());
        assert!(!state.dirty, "the rejected transition must remain latched");

        let outcome = controller.apply_with(
            std::iter::empty::<(OutputId, Option<Vec<u16>>)>(),
            &[],
            |_state, _level| panic!("an unchanged failed LUT must not be retried"),
        );
        assert!(outcome.failed_external.is_empty());
        assert!(outcome.failed_outputs.is_empty());

        let mut retried_after_change = false;
        let outcome =
            controller.apply_with([(output, Some(vec![u16::MAX; 6]))], &[], |state, _level| {
                retried_after_change = true;
                state.dirty = false;
                Ok(())
            });
        assert!(retried_after_change, "a new client ramp must be attempted");
        assert!(outcome.failed_external.is_empty());
        assert!(outcome.failed_outputs.is_empty());
    }

    #[test]
    fn decodes_software_dimming_requests() {
        let mut read = [0u8; SOFTWARE_DIMMING_PACKET_BYTES];
        read[1..9].copy_from_slice(&42i64.to_le_bytes());
        assert_eq!(
            decode_software_dimming_request(&read),
            Ok(SoftwareDimmingRequest::Read {
                output: OutputId(42)
            })
        );

        let mut set = read;
        set[0] = 1;
        set[9] = 37;
        assert_eq!(
            decode_software_dimming_request(&set),
            Ok(SoftwareDimmingRequest::Set {
                output: OutputId(42),
                level: 0.37,
            })
        );
    }

    #[test]
    fn rejects_invalid_software_dimming_packets() {
        assert_eq!(
            decode_software_dimming_request(&[0; 9]),
            Err(SoftwareDimmingRequestError::InvalidSize(9))
        );
        let mut invalid = [0u8; SOFTWARE_DIMMING_PACKET_BYTES];
        invalid[0] = 2;
        assert_eq!(
            decode_software_dimming_request(&invalid),
            Err(SoftwareDimmingRequestError::UnsupportedCommand(2))
        );
    }

    #[test]
    fn linear_ramp_covers_the_full_unsigned_range() {
        let ramp = linear_ramp(4);
        assert_eq!(&ramp[..4], &[0, 21_845, 43_690, 65_535]);
        assert_eq!(&ramp[4..8], &ramp[..4]);
        assert_eq!(&ramp[8..], &ramp[..4]);
    }

    #[test]
    fn decodes_interleaved_drm_color_lut_entries() {
        let mut bytes = Vec::new();
        for values in [[1u16, 2, 3], [4, 5, 6]] {
            for value in values {
                bytes.extend_from_slice(&value.to_ne_bytes());
            }
            bytes.extend_from_slice(&0u16.to_ne_bytes());
        }
        assert_eq!(decode_drm_lut(&bytes, 2), Some(vec![1, 4, 2, 5, 3, 6]));
    }

    #[test]
    fn full_level_rebuilds_the_inherited_lut_instead_of_reusing_its_blob() {
        let mut state = OutputGamma {
            crtc: from_u32(1).expect("nonzero CRTC handle"),
            property: from_u32(2).expect("nonzero property handle"),
            size: 2,
            original_ramp: None,
            installed_blob: None,
            external_ramp: None,
            calibration_source: None,
            calibration: None,
            grade: None,
            gamut: None,
            night: NightStage::OFF,
            lut_on_crtc: false,
            by_flip: false,
            flip: None,
            set_now: false,
            retired: Vec::new(),
            failed: false,
            dirty: false,
        };
        assert_eq!(
            output_lut(&state, 1.0),
            Ok(None),
            "no inherited LUT clears GAMMA_LUT"
        );
        assert!(output_lut(&state, 0.5).expect("dimmed LUT").is_some());

        let original = vec![100, 200, 300, 400, 500, 600];
        state.original_ramp = Some(original.clone());
        let bytes = output_lut(&state, 1.0)
            .expect("restored LUT")
            .expect("inherited LUT is rebuilt");
        assert_eq!(decode_drm_lut(&bytes, 2), Some(original));
    }

    #[test]
    fn a_restored_output_shows_the_inherited_lut_and_nothing_of_ours() {
        let inherited = vec![0, 30_000, 60_000, 0, 29_000, 59_000, 0, 28_000, 58_000];
        for original in [None, Some(inherited)] {
            let mut state = calibrated_state(Some([0, 10_000, 60_000].repeat(3)));
            state.original_ramp = original.clone();
            state.external_ramp = Some([0, 16_384, 32_767].repeat(3));
            state.grade = Some(color_grade::Grade {
                contrast: 1.0,
                ..color_grade::Grade::default()
            });
            state.gamut = Some(IDENTITY);
            state.night = NightStage::new(1.0, 0.4);
            state.clear_stages();
            let shown = output_lut(&state, 1.0).expect("restored LUT");
            assert_eq!(shown.and_then(|bytes| decode_drm_lut(&bytes, 3)), original);
        }
    }

    fn calibrated_state(calibration: Option<Vec<u16>>) -> OutputGamma {
        OutputGamma {
            crtc: from_u32(1).expect("nonzero CRTC handle"),
            property: from_u32(2).expect("nonzero property handle"),
            size: 3,
            original_ramp: None,
            installed_blob: None,
            external_ramp: None,
            calibration_source: None,
            calibration,
            grade: None,
            gamut: None,
            night: NightStage::OFF,
            lut_on_crtc: false,
            by_flip: false,
            flip: None,
            set_now: false,
            retired: Vec::new(),
            failed: false,
            dirty: false,
        }
    }

    #[test]
    fn the_grade_curves_come_before_the_client_ramp() {
        let mut state = calibrated_state(None);
        let grade = color_grade::Grade {
            contrast: 1.0,
            ..color_grade::Grade::default()
        };
        state.grade = Some(grade);
        // Without a ramp, the LUT is the grade's curves.
        let bytes = output_lut(&state, 1.0).unwrap().expect("a graded LUT");
        let lut = decode_drm_lut(&bytes, 3).unwrap();
        let curves = grade.curves();
        for (index, x) in [0.0f32, 0.5, 1.0].into_iter().enumerate() {
            let wanted = (curves.apply(0, x) * f32::from(u16::MAX)).round() as u16;
            assert!(lut[index].abs_diff(wanted) <= 1, "{lut:?}");
        }
        // A client ramp that halves every value takes the curves' output.
        state.night = NightStage::new(1.0, 0.0);
        state.external_ramp = Some(vec![
            0, 16_384, 32_767, 0, 16_384, 32_767, 0, 16_384, 32_767,
        ]);
        let bytes = output_lut(&state, 1.0).unwrap().unwrap();
        let halved = decode_drm_lut(&bytes, 3).unwrap();
        assert!(halved[1].abs_diff(lut[1] / 2) <= 2, "{halved:?} {lut:?}");
    }

    #[test]
    fn a_crtc_that_held_a_matrix_keeps_the_identity() {
        let half = [0.5, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.5];
        assert_eq!(held_matrix(None, None), None);
        assert_eq!(held_matrix(None, Some(IDENTITY)), None);
        assert_eq!(held_matrix(None, Some(half)), Some(half));
        assert_eq!(held_matrix(Some(half), None), Some(IDENTITY));
        assert_eq!(held_matrix(Some(half), Some(IDENTITY)), Some(IDENTITY));
        assert_eq!(held_matrix(Some(IDENTITY), None), Some(IDENTITY));
        // A matrix left by an earlier Denial.
        assert_eq!(held_matrix(Some([f32::NAN; 9]), None), Some(IDENTITY));
    }

    #[test]
    fn dimming_scales_the_grade_matrix() {
        let warm = [1.0, 0.1, 0.0, 0.0, 0.9, 0.0, 0.0, 0.0, 0.8];
        assert_eq!(dimmed_matrix(None, 1.0), None, "no grade, no dimming");
        assert_eq!(dimmed_matrix(Some(warm), 1.0), Some(warm));
        assert_eq!(
            dimmed_matrix(None, 0.5),
            Some([0.5, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.5])
        );
        assert_eq!(
            dimmed_matrix(Some(warm), 0.5),
            Some([0.5, 0.05, 0.0, 0.0, 0.45, 0.0, 0.0, 0.0, 0.4])
        );
    }

    #[test]
    fn a_crtc_matrix_without_a_gamma_lut_can_dim_until_refused() {
        let output = OutputId(7);
        let mut controller = GammaController::default();
        assert!(!controller.software_state(output, false).supported);
        controller.matrices.insert(
            output,
            CrtcMatrix {
                crtc: from_u32(1).expect("nonzero CRTC handle"),
                property: from_u32(2).expect("nonzero property handle"),
                matrix: None,
                blob: None,
                refused: false,
            },
        );
        assert!(controller.software_state(output, false).supported);
        controller
            .matrices
            .get_mut(&output)
            .expect("matrix")
            .refused = true;
        assert!(!controller.software_state(output, false).supported);
    }

    #[test]
    fn ctm_entries_are_sign_magnitude_s31_32() {
        let bytes = ctm_bytes(&[1.0, -0.5, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        let entry =
            |index: usize| u64::from_ne_bytes(bytes[index * 8..index * 8 + 8].try_into().unwrap());
        assert_eq!(entry(0), 1 << 32);
        assert_eq!(entry(1), (1 << 63) | (1 << 31));
        assert_eq!(entry(2), 0);
    }

    #[test]
    fn calibration_is_rebuilt_only_when_the_profile_changes() {
        use denial_color::icc::{Curve, Profile};
        let output = OutputId(10);
        let mut controller = GammaController::default();
        controller.outputs.insert(output, calibrated_state(None));
        let profile = Arc::new(output_color::DisplayProfile::new(
            "/display.icc".into(),
            Profile {
                version: 4,
                description: None,
                colorants: None,
                trc: None,
                from_table: false,
                vcgt: Some([Curve::Gamma(2.0), Curve::Gamma(1.0), Curve::Gamma(1.0)]),
            },
        ));

        controller.refresh_calibration(|_| Some(Arc::clone(&profile)));
        let state = controller.outputs.get_mut(&output).expect("known output");
        assert!(state.dirty);
        assert_eq!(
            state.calibration.as_deref(),
            Some(&[0, 16384, 65535, 0, 32768, 65535, 0, 32768, 65535][..])
        );
        state.dirty = false;

        controller.refresh_calibration(|_| Some(Arc::clone(&profile)));
        assert!(!controller.outputs[&output].dirty, "the same profile");

        controller.refresh_calibration(|_| None);
        let state = &controller.outputs[&output];
        assert!(state.dirty && state.calibration.is_none());
    }

    #[test]
    fn calibration_replaces_the_inherited_lut_and_follows_the_client_ramp() {
        let curve = [0, 10_000, 60_000];
        let mut state = calibrated_state(Some([curve, curve, curve].concat()));
        state.original_ramp = Some(vec![1; 9]);
        let bytes = output_lut(&state, 0.5)
            .expect("LUT")
            .expect("calibrated LUT");
        assert_eq!(
            decode_drm_lut(&bytes, 3),
            Some([0, 5_000, 30_000].repeat(3))
        );

        // A client ramp goes through the calibration: full red, half green,
        // no blue.
        state.night = NightStage::new(1.0, 0.0);
        state.external_ramp = Some(vec![
            65_535, 65_535, 65_535, 32_767, 32_767, 32_767, 0, 0, 0,
        ]);
        let bytes = output_lut(&state, 1.0)
            .expect("LUT")
            .expect("calibrated LUT");
        assert_eq!(
            decode_drm_lut(&bytes, 3),
            Some(vec![
                60_000, 60_000, 60_000, 10_000, 10_000, 10_000, 0, 0, 0
            ])
        );
    }

    #[test]
    fn night_light_shows_or_hides_the_client_ramp_and_adds_nothing_to_it() {
        let mut state = calibrated_state(None);
        state.external_ramp = Some(vec![
            0, 16_384, 32_767, 0, 16_384, 32_767, 0, 16_384, 32_767,
        ]);
        assert_eq!(output_lut(&state, 1.0), Ok(None), "off: the ramp is hidden");

        state.night = NightStage::new(1.0, 1.0);
        let bytes = output_lut(&state, 1.0).unwrap().unwrap();
        assert_eq!(
            decode_drm_lut(&bytes, 3),
            Some([0, 16_384, 32_767].repeat(3)),
            "on: the client's ramp, without Denial's tint"
        );

        state.night = NightStage::new(0.5, 1.0);
        let bytes = output_lut(&state, 1.0).unwrap().unwrap();
        let half = decode_drm_lut(&bytes, 3).unwrap();
        assert_eq!(half[2], 49_151, "halfway between linear and the ramp");
    }

    #[test]
    fn night_light_tints_before_the_calibration() {
        let curve = [0, 10_000, 60_000];
        let mut state = calibrated_state(Some([curve, curve, curve].concat()));
        state.night = NightStage {
            strength: 1.0,
            gains: [1.0, 0.5, 0.0],
        };
        let bytes = output_lut(&state, 1.0).unwrap().unwrap();
        assert_eq!(
            decode_drm_lut(&bytes, 3),
            Some(vec![0, 10_000, 60_000, 0, 5_000, 10_000, 0, 0, 0])
        );
        // Without a LUT to hold it, the tint goes in the matrix.
        assert_eq!(tinted_matrix(None, [1.0; 3]), None);
        assert_eq!(
            tinted_matrix(None, [1.0, 0.5, 0.25]),
            Some([1.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.25])
        );
    }

    #[test]
    fn a_shown_flip_lets_only_older_blobs_go() {
        let retired = [11, 12, 13];
        assert_eq!(retired_before(&retired, Some(14), 12), Some(2));
        assert_eq!(retired_before(&retired, Some(14), 14), Some(3));
        assert_eq!(retired_before(&retired, Some(14), 99), None);
        assert_eq!(retired_before(&[], None, 0), None);
    }

    #[test]
    fn internal_dimming_multiplies_every_external_gamma_channel() {
        let bytes = compose_drm_lut(
            &[100, 200, 300, 400, 500, 600],
            2,
            0.5,
            [1.0; 3],
            None,
            None,
            false,
        );
        assert_eq!(
            decode_drm_lut(&bytes, 2),
            Some(vec![50, 100, 150, 200, 250, 300]),
        );
    }

    #[test]
    fn crtc_gamut_degamma_and_gamma_luts_round_trip_within_half_lsb() {
        let size = 512u32;
        let degamma_bytes = srgb_degamma_drm_lut(size);
        let degamma = decode_drm_lut(&degamma_bytes, size).expect("valid degamma LUT");
        let sz = size as usize;
        // Equal channels and monotonically non-decreasing (i915 requirement).
        assert_eq!(&degamma[..sz], &degamma[sz..sz * 2]);
        assert_eq!(&degamma[..sz], &degamma[sz * 2..sz * 3]);
        assert!(degamma[..sz].windows(2).all(|w| w[0] <= w[1]));

        let mut state = calibrated_state(None);
        state.size = size;
        state.gamut = Some(IDENTITY);
        let gamma_bytes = output_lut(&state, 1.0)
            .expect("gamut LUT")
            .expect("gamut_encode must never clear GAMMA_LUT");
        let gamma = decode_drm_lut(&gamma_bytes, size).expect("valid gamma LUT");
        assert!(gamma[..sz].windows(2).all(|w| w[0] <= w[1]));

        let mut max_err_8bit = 0.0f64;
        for k in 0..=255 {
            let input = f64::from(k) / 255.0 * f64::from(u16::MAX);
            let linear = lookup(&degamma[..sz], input);
            let output = lookup(&gamma[..sz], linear) / f64::from(u16::MAX) * 255.0;
            max_err_8bit = max_err_8bit.max((output - f64::from(k)).abs());
        }
        assert!(
            max_err_8bit < 0.25,
            "512-entry sRGB degamma+gamma round-trip error {max_err_8bit:.3}/255 exceeded 0.25 LSB"
        );
    }

    #[test]
    fn crtc_gamut_composes_night_light_and_dimming_after_srgb_encode() {
        let size = 256u32;
        let mut state = calibrated_state(None);
        state.size = size;
        state.gamut = Some(IDENTITY);
        state.night = NightStage {
            strength: 1.0,
            gains: [1.0, 0.8, 0.5],
        };
        let bytes = output_lut(&state, 0.5).unwrap().unwrap();
        let lut = decode_drm_lut(&bytes, size).unwrap();
        let sz = size as usize;
        // At full linear input (index = sz - 1), linear_to_srgb(1.0) = 1.0,
        // multiplied by gains * 0.5 -> [0.5, 0.4, 0.25] * 65535.
        assert!(lut[sz - 1].abs_diff(32_768) <= 1);
        assert!(lut[sz * 2 - 1].abs_diff(26_214) <= 1);
        assert!(lut[sz * 3 - 1].abs_diff(16_384) <= 1);
    }

    #[test]
    fn looks_like_oetf_ramp_catches_orphaned_oetf_and_preserves_vcgt() {
        let size = 1024u32;
        let sz = size as usize;

        // Linear ramp and typical / extreme sRGB-domain VCGT calibrations stay intact.
        assert!(!looks_like_oetf_ramp(&linear_ramp(size), size));
        for gamma in [0.75f64, 0.9, 1.1, 1.35] {
            let mut vcgt = Vec::with_capacity(sz * 3);
            for _ in 0..3 {
                for i in 0..sz {
                    let x = i as f64 / (sz - 1) as f64;
                    vcgt.push((x.powf(gamma) * f64::from(u16::MAX)).round() as u16);
                }
            }
            assert!(
                !looks_like_oetf_ramp(&vcgt, size),
                "VCGT gamma={gamma} must not be classified as an OETF"
            );
        }

        // Single sRGB OETF (with or without night-light tinting) and double-stacked
        // OETF must be detected so probe_output never composes linear_to_srgb twice.
        let mut state = calibrated_state(None);
        state.size = size;
        state.gamut = Some(IDENTITY);
        let oetf_bytes = output_lut(&state, 1.0).unwrap().unwrap();
        let oetf_ramp = decode_drm_lut(&oetf_bytes, size).unwrap();
        assert!(looks_like_oetf_ramp(&oetf_ramp, size));

        state.night = NightStage {
            strength: 1.0,
            gains: [1.0, 0.78, 0.48],
        };
        let tinted_bytes = output_lut(&state, 0.7).unwrap().unwrap();
        let tinted_ramp = decode_drm_lut(&tinted_bytes, size).unwrap();
        assert!(looks_like_oetf_ramp(&tinted_ramp, size));

        // Double-stacked OETF (what happens if an older run leaked an OETF).
        state.night = NightStage::OFF;
        state.original_ramp = Some(oetf_ramp);
        let double_bytes = output_lut(&state, 1.0).unwrap().unwrap();
        let double_ramp = decode_drm_lut(&double_bytes, size).unwrap();
        assert!(looks_like_oetf_ramp(&double_ramp, size));
    }

    /// What an output of `size` entries with this night light and dimmer
    /// level shows over `original`.
    fn night_ramp(
        size: u32,
        night: NightStage,
        level: f64,
        original: Option<Vec<u16>>,
    ) -> Vec<u16> {
        let mut state = calibrated_state(None);
        state.size = size;
        state.night = night;
        state.original_ramp = original;
        let bytes = output_lut(&state, level).unwrap().expect("a tinted LUT");
        decode_drm_lut(&bytes, size).unwrap()
    }

    #[test]
    fn night_light_left_by_a_killed_denial_is_recognized() {
        for size in [256, 1024] {
            for step in 1..=100 {
                let night = NightStage::new(1.0, f64::from(step) / 100.0);
                for level in [1.0, 0.6, 0.1] {
                    assert!(
                        is_night_light_ramp(&night_ramp(size, night, level, None), size),
                        "size {size}, warmth step {step}, level {level}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_calibration_is_never_taken_for_night_light() {
        let size = 1024u32;
        let entries = size as usize;
        let ramp = |curve: &dyn Fn(usize, f64) -> f64| {
            (0..3)
                .flat_map(|channel| {
                    (0..entries).map(move |index| (channel, index as f64 / (entries - 1) as f64))
                })
                .map(|(channel, x)| (curve(channel, x) * f64::from(u16::MAX)).round() as u16)
                .collect::<Vec<_>>()
        };
        assert!(!is_night_light_ramp(&linear_ramp(size), size));
        assert!(!is_night_light_ramp(&ramp(&|_, x| x), size));
        // A gray ramp that only dims.
        assert!(!is_night_light_ramp(&ramp(&|_, x| x * 0.7), size));
        // Night light's own white, but on a curve.
        let gains = NightStage::new(1.0, 0.4).gains;
        assert!(is_night_light_ramp(&ramp(&|c, x| x * gains[c]), size));
        for gamma in [0.98, 1.02, 1.1] {
            assert!(!is_night_light_ramp(
                &ramp(&|c, x| x.powf(gamma) * gains[c]),
                size
            ));
        }
        // Straight lines to another white: a thousandth more or less green is
        // enough.
        for green in [0.999, 1.001] {
            let white = [1.0, gains[1] * green, gains[2]];
            assert!(!is_night_light_ramp(&ramp(&|c, x| x * white[c]), size));
        }
        // Night light over a calibration keeps the calibration.
        let calibration = ramp(&|c, x| x.powf(1.1) * [1.0, 0.98, 0.95][c]);
        let night = NightStage::new(1.0, 0.4);
        let tinted = night_ramp(size, night, 1.0, Some(calibration));
        assert!(!is_night_light_ramp(&tinted, size));
    }
}
