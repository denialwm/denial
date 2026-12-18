//! Connector discovery, output-control validation, and topology projection.

use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum ScrollingLayoutAxis {
    #[default]
    Auto,
    Horizontal,
    Vertical,
}

impl ScrollingLayoutAxis {
    pub(super) const fn settings_name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }

    pub(super) fn from_settings_name(name: &str) -> Option<Self> {
        match name {
            "auto" => Some(Self::Auto),
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct OutputModePreference {
    pub(super) width: Option<u32>,
    pub(super) height: Option<u32>,
    pub(super) refresh_millihz: Option<u32>,
}

#[derive(Clone, Debug)]
pub(super) struct RuntimeOutputConfiguration {
    pub(super) primary_output: Option<String>,
    pub(super) positions: BTreeMap<String, LogicalPoint>,
    pub(super) modes: BTreeMap<String, OutputModePreference>,
    pub(super) scales_120: BTreeMap<String, u32>,
    pub(super) transforms: BTreeMap<String, OutputTransform>,
    pub(super) scrolling_layout_axes: BTreeMap<String, ScrollingLayoutAxis>,
    /// Transient device rotation from steinerd. `transforms` remains
    /// the persistent panel-mount baseline.
    pub(super) sensor_rotation: OutputTransform,
    pub(super) vrr_outputs: BTreeSet<String>,
    pub(super) disabled_outputs: BTreeSet<String>,
    /// What covers the built-in panels now: the lid, or a monitor beside a
    /// phone whose screen stays off beside one. It shapes which outputs are
    /// lit, but it is never saved with the output preferences.
    pub(super) cover: output_policy::PanelCover,
}

#[derive(Clone, Debug)]
pub(super) struct ConnectedConnector {
    pub(super) info: connector::Info,
    pub(super) crtc: crtc::Handle,
}

/// The DRM connectors with a display, each on a CRTC of its own.
///
/// VR headsets are kept apart: the kernel marks their connector
/// `non-desktop`, and Denial never makes an output of one. Clients lease them
/// (`wayland_frontend::headset_lease`).
pub(super) struct ConnectorScanner {
    scanner: DrmScanner<SimpleCrtcMapper>,
    /// One property for every connector of the device, once one was found.
    non_desktop: Option<property::Handle>,
    headsets: Vec<ConnectedConnector>,
}

impl ConnectorScanner {
    pub(super) fn new() -> Self {
        Self {
            scanner: DrmScanner::new(),
            non_desktop: None,
            headsets: Vec::new(),
        }
    }

    /// The headsets of the last scan.
    pub(super) fn headsets(&self) -> &[ConnectedConnector] {
        &self.headsets
    }

    /// Whether the kernel says the display on `connector` is no part of a
    /// desktop. False where it cannot say: a display is better lit than lost.
    fn is_headset(&mut self, drm: &DrmDevice, connector: connector::Handle) -> bool {
        let Ok(properties) = drm.get_properties(connector) else {
            return false;
        };
        for (handle, value) in properties {
            let non_desktop = match self.non_desktop {
                Some(known) => known == handle,
                None => drm
                    .get_property(handle)
                    .is_ok_and(|info| info.name().to_bytes() == b"non-desktop"),
            };
            if non_desktop {
                self.non_desktop = Some(handle);
                return value != 0;
            }
        }
        false
    }
}

impl RuntimeOutputConfiguration {
    pub(super) fn from_options(options: &Options) -> Self {
        let mut modes = options
            .refresh_millihz
            .iter()
            .map(|(name, refresh_millihz)| {
                (
                    name.clone(),
                    OutputModePreference {
                        width: None,
                        height: None,
                        refresh_millihz: Some(*refresh_millihz),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for (name, (width, height)) in &options.mode_sizes {
            let preference = modes.entry(name.clone()).or_insert(OutputModePreference {
                width: None,
                height: None,
                refresh_millihz: None,
            });
            preference.width = Some(*width);
            preference.height = Some(*height);
        }
        Self {
            primary_output: options.primary_output.clone(),
            positions: options.positions.clone(),
            modes,
            scales_120: options.scales_120.clone(),
            transforms: options.transforms.clone(),
            scrolling_layout_axes: options.scrolling_layout_axes.clone(),
            sensor_rotation: OutputTransform::Normal,
            vrr_outputs: options.vrr_outputs.clone(),
            disabled_outputs: options.disabled_outputs.clone(),
            cover: output_policy::PanelCover::default(),
        }
    }

    /// Returns to the user's earlier `configuration`, as a rollback does.
    /// What follows the device, the lid, the monitors and the orientation
    /// sensor, stays as it is now.
    pub(super) fn roll_back_to(&mut self, configuration: Self) {
        let cover = std::mem::take(&mut self.cover);
        let sensor_rotation = self.sensor_rotation;
        *self = configuration;
        self.cover = cover;
        self.sensor_rotation = sensor_rotation;
    }

    pub(super) fn effective_transform(&self, name: &str) -> OutputTransform {
        let baseline = self
            .transforms
            .get(name)
            .copied()
            .unwrap_or(OutputTransform::Normal);
        if orientation_sensor_output(name) {
            baseline.rotated_by(self.sensor_rotation)
        } else {
            baseline
        }
    }

    pub(super) fn baseline_transform(
        &self,
        name: &str,
        effective: OutputTransform,
    ) -> OutputTransform {
        if orientation_sensor_output(name) {
            effective.rotated_by(self.sensor_rotation.inverse_rotation())
        } else {
            effective
        }
    }

    pub(super) fn scrolling_layout_axis(&self, name: &str) -> ScrollingLayoutAxis {
        self.scrolling_layout_axes
            .get(name)
            .copied()
            .unwrap_or_default()
    }
}

pub(super) fn orientation_sensor_output(name: &str) -> bool {
    output_policy::is_internal_panel(name)
}

fn connector_name(connector: &connector::Info) -> String {
    format!(
        "{}-{}",
        connector.interface().as_str(),
        connector.interface_id()
    )
}

/// The connected outputs to light, and the display policy which chose them.
pub(super) struct ConfiguredOutputs {
    pub(super) outputs: Vec<ConnectedOutput>,
    pub(super) selection: output_policy::OutputSelection,
    /// Connected connectors left off: by the configuration, a closed lid or
    /// the output limit, and VR headsets.
    pub(super) unlit: Vec<connector::Handle>,
}

pub(super) fn connected_outputs(
    scanner: &mut ConnectorScanner,
    drm: &DrmDevice,
    max_outputs: usize,
    configuration: &RuntimeOutputConfiguration,
) -> Result<ConfiguredOutputs, Box<dyn Error>> {
    let connected = scan_connected_connectors(scanner, drm)?;
    let mut configured = configured_outputs(connected, max_outputs, configuration)?;
    configured
        .unlit
        .extend(scanner.headsets.iter().map(|headset| headset.info.handle()));
    Ok(configured)
}

pub(super) fn scan_connected_connectors(
    scanner: &mut ConnectorScanner,
    drm: &DrmDevice,
) -> Result<Vec<ConnectedConnector>, Box<dyn Error>> {
    let scan = scanner.scanner.scan_connectors(drm)?;
    for event in scan.iter() {
        match event {
            DrmScanEvent::Connected { connector, crtc } => info!(
                connector = %format!("{}-{}", connector.interface().as_str(), connector.interface_id()),
                ?crtc,
                "DRM connector added"
            ),
            DrmScanEvent::Disconnected { connector, crtc } => info!(
                connector = %format!("{}-{}", connector.interface().as_str(), connector.interface_id()),
                ?crtc,
                "DRM connector removed"
            ),
            DrmScanEvent::Changed { connector, crtc } => info!(
                connector = %format!("{}-{}", connector.interface().as_str(), connector.interface_id()),
                ?crtc,
                "DRM connector modes changed"
            ),
        }
    }
    let mut headsets = all_connected_connectors(&scanner.scanner);
    headsets.retain(|connector| scanner.is_headset(drm, connector.info.handle()));
    scanner.headsets = headsets;
    Ok(current_connected_connectors(scanner))
}

/// The connected displays the desktop may use.
fn current_connected_connectors(scanner: &ConnectorScanner) -> Vec<ConnectedConnector> {
    let mut connected = all_connected_connectors(&scanner.scanner);
    connected.retain(|connector| {
        !scanner
            .headsets
            .iter()
            .any(|headset| headset.info.handle() == connector.info.handle())
    });
    connected
}

fn all_connected_connectors(scanner: &DrmScanner<SimpleCrtcMapper>) -> Vec<ConnectedConnector> {
    let mut connected = scanner
        .crtcs()
        .filter(|(connector, _)| connector.state() == connector::State::Connected)
        .map(|(connector, crtc)| ConnectedConnector {
            info: connector.clone(),
            crtc,
        })
        .collect::<Vec<_>>();

    connected.sort_by_key(|connector| {
        (
            connector.info.interface().as_str().to_owned(),
            connector.info.interface_id(),
        )
    });
    connected
}

pub(super) fn configured_outputs(
    connected: Vec<ConnectedConnector>,
    max_outputs: usize,
    configuration: &RuntimeOutputConfiguration,
) -> Result<ConfiguredOutputs, Box<dyn Error>> {
    let mut named = connected
        .into_iter()
        .map(|connector| (connector_name(&connector.info), connector))
        .collect::<Vec<_>>();
    let selection = output_policy::select_outputs(
        named.iter().map(|(name, _)| name.as_str()),
        &configuration.disabled_outputs,
        &configuration.cover,
    );
    let connected = named
        .iter()
        .map(|(_, connector)| connector.info.handle())
        .collect::<Vec<_>>();
    named.retain(|(name, _)| {
        let lit = selection.lit.contains(name);
        if !lit {
            debug!(output = name, "leaving connected KMS output off");
        }
        lit
    });
    named.truncate(max_outputs);
    // One display's fault must not cost the others, nor the session: a
    // connector that lists no mode stays dark until a rescan finds one.
    named.retain(|(name, connector)| {
        let usable = !connector.info.modes().is_empty();
        if !usable {
            warn!(
                output = name,
                "connected display lists no mode; leaving it off"
            );
        }
        usable
    });
    let unlit = connected
        .into_iter()
        .filter(|handle| {
            !named
                .iter()
                .any(|(_, connector)| connector.info.handle() == *handle)
        })
        .collect();

    let outputs = named
        .into_iter()
        .map(|(name, connector)| {
            let vrr_enabled = configuration.vrr_outputs.contains(&name);
            let mode_preference = configuration.modes.get(&name).copied();
            let configured_mode = select_output_mode(connector.info.modes(), mode_preference);
            let mode = configured_mode
                .or_else(|| select_output_mode(connector.info.modes(), None))
                .ok_or_else(|| format!("{name} has no usable native mode"))?;
            let output_mode = denial_kms::mode_refresh::output_mode(mode);
            if configured_mode.is_none() {
                // A dock or a cable that trained a slower link comes back
                // without the larger modes. The preference stays, for the
                // rescan that finds its resolution again.
                warn!(
                    output = name,
                    requested = ?mode_preference,
                    width = output_mode.size.w,
                    height = output_mode.size.h,
                    refresh_millihz = output_mode.refresh,
                    "configured resolution is unavailable; using the display's own mode"
                );
            }
            // Of the configured resolution: the fallback has its own refresh.
            let configured_refresh_millihz = configured_mode
                .and(mode_preference)
                .and_then(|preference| preference.refresh_millihz);
            if let (Some(configured), Ok(selected)) = (
                configured_refresh_millihz,
                u32::try_from(output_mode.refresh),
            ) && selected.abs_diff(configured) > REFRESH_FALLBACK_WARNING_MILLIHERTZ
            {
                warn!(
                    output = name,
                    requested_refresh_millihz = configured,
                    selected_refresh_millihz = selected,
                    "requested refresh is unavailable; using the closest mode"
                );
            }
            info!(
                output = name,
                crtc = ?connector.crtc,
                width = output_mode.size.w,
                height = output_mode.size.h,
                refresh_millihz = output_mode.refresh,
                configured_refresh_millihz,
                vrr_enabled,
                "connected KMS output"
            );
            let transform = configuration.effective_transform(&name);
            let (width, height) = mode.size();
            let default_scale_120 =
                default_scale_120(&connector.info, (width.into(), height.into()));
            if default_scale_120 != SCALE_BASE && !configuration.scales_120.contains_key(&name) {
                info!(
                    output = name,
                    scale = f64::from(default_scale_120) / f64::from(SCALE_BASE),
                    "scaling handheld panel by its pixel density"
                );
            }
            Ok(ConnectedOutput {
                id: OutputId(u64::from(u32::from(connector.info.handle()))),
                name,
                connector: connector.info.handle(),
                crtc: connector.crtc,
                mode,
                transform,
                vrr_enabled,
                default_scale_120,
            })
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    Ok(ConfiguredOutputs {
        outputs,
        selection,
        unlit,
    })
}

pub(super) fn output_control_state(
    scanner: &ConnectorScanner,
    scanouts: &[Scanout],
    topology: &TopologyManager,
    configuration: &RuntimeOutputConfiguration,
    persistence_available: bool,
    pending_confirmation: Option<output_control::OutputControlConfirmation>,
) -> Result<output_control::OutputControlState, Box<dyn Error>> {
    let snapshot = topology.snapshot();
    let mut outputs = Vec::new();
    let mut placement = HorizontalOutputPlacement::default();
    for output in &snapshot.outputs {
        placement.include(
            output.position,
            i32::try_from(output.logical_rect().width.ceil() as i64)?,
        )?;
    }
    for connector in current_connected_connectors(scanner) {
        let name = format!(
            "{}-{}",
            connector.info.interface().as_str(),
            connector.info.interface_id()
        );
        let id = OutputId(u64::from(u32::from(connector.info.handle())));
        let scanout = scanouts.iter().find(|scanout| scanout.output.id == id);
        let spec = snapshot.outputs.iter().find(|output| output.id == id);
        let enabled = scanout.is_some();
        let transform = spec
            .map(|output| output.transform)
            .unwrap_or_else(|| configuration.effective_transform(&name));
        let modes = output_control_modes(&connector.info);
        let current_mode =
            scanout.and_then(|scanout| output_control_mode(&connector.info, scanout.output.mode));
        let fallback_mode = current_mode.or_else(|| {
            select_output_mode(
                connector.info.modes(),
                configuration.modes.get(&name).copied(),
            )
            .and_then(|mode| output_control_mode(&connector.info, mode))
            .or_else(|| modes.first().copied())
        });
        let scale_120 = spec
            .map(|output| output.scale_120)
            .or_else(|| configuration.scales_120.get(&name).copied())
            .unwrap_or_else(|| {
                fallback_mode.map_or(SCALE_BASE, |mode| {
                    default_scale_120(&connector.info, (mode.width, mode.height))
                })
            });
        let (logical_width, logical_height) = fallback_mode.map_or((0, 0), |mode| {
            logical_size_for_control(mode, scale_120, transform)
        });
        // Output control speaks in persistent layout coordinates. The live
        // topology is rebased independently, so publishing `spec.position`
        // first would turn that transient origin shift into configuration the
        // next time Settings applies an otherwise unchanged request.
        let position = placement.resolve(
            configuration
                .positions
                .get(&name)
                .copied()
                .or_else(|| spec.map(|output| output.position)),
        );
        placement.include(position, i32::try_from(logical_width)?)?;
        let (physical_width_mm, physical_height_mm) = connector
            .info
            .size()
            .map_or((None, None), |(width, height)| (Some(width), Some(height)));
        let adaptive_sync = scanout
            .map(|scanout| scanout.output.vrr_enabled)
            .unwrap_or_else(|| configuration.vrr_outputs.contains(&name));
        let adaptive_sync_supported = scanout.is_some_and(|scanout| {
            match scanout.surface.vrr_supported(connector.info.handle()) {
                Ok(support) => support != VrrSupport::NotSupported,
                Err(error) => {
                    warn!(
                        output = name,
                        %error,
                        "could not query variable refresh rate support"
                    );
                    false
                }
            }
        });

        outputs.push(output_control::OutputControlOutput {
            monitor_id: i64::try_from(id.0)?,
            name: name.clone(),
            description: name.clone(),
            connected: true,
            enabled,
            powered: scanout.is_some_and(|scanout| scanout.powered),
            x: position.x,
            y: position.y,
            logical_width,
            logical_height,
            physical_width_mm,
            physical_height_mm,
            scale: f64::from(scale_120) / f64::from(SCALE_BASE),
            transform: output_transform_name(transform),
            scrolling_layout_axis: configuration.scrolling_layout_axis(&name),
            adaptive_sync_supported,
            adaptive_sync,
            current_mode,
            modes,
        });
    }
    let capabilities = output_control::OutputControlCapabilities {
        persistent: persistence_available,
        ..Default::default()
    };
    Ok(output_control::OutputControlState {
        capabilities,
        primary_output: configuration.primary_output.clone(),
        outputs,
        pending_confirmation,
    })
}

fn output_control_modes(connector: &connector::Info) -> Vec<output_control::OutputControlMode> {
    let mut modes = BTreeMap::new();
    for mode in connector.modes() {
        let output_mode = denial_kms::mode_refresh::output_mode(*mode);
        let Ok(width) = u32::try_from(output_mode.size.w) else {
            continue;
        };
        let Ok(height) = u32::try_from(output_mode.size.h) else {
            continue;
        };
        let Ok(refresh_millihz) = u32::try_from(output_mode.refresh) else {
            continue;
        };
        let preferred = mode.mode_type().contains(ModeTypeFlags::PREFERRED);
        modes
            .entry((width, height, refresh_millihz))
            .and_modify(|existing| *existing |= preferred)
            .or_insert(preferred);
    }
    let mut modes = modes
        .into_iter()
        .map(
            |((width, height, refresh_millihz), preferred)| output_control::OutputControlMode {
                width,
                height,
                refresh_millihz,
                preferred,
            },
        )
        .collect::<Vec<_>>();
    modes.sort_by_key(|mode| {
        (
            std::cmp::Reverse(mode.preferred),
            std::cmp::Reverse(u64::from(mode.width) * u64::from(mode.height)),
            std::cmp::Reverse(mode.refresh_millihz),
        )
    });
    modes
}

fn output_control_mode(
    connector: &connector::Info,
    mode: Mode,
) -> Option<output_control::OutputControlMode> {
    let output_mode = denial_kms::mode_refresh::output_mode(mode);
    Some(output_control::OutputControlMode {
        width: u32::try_from(output_mode.size.w).ok()?,
        height: u32::try_from(output_mode.size.h).ok()?,
        refresh_millihz: u32::try_from(output_mode.refresh).ok()?,
        preferred: connector.modes().iter().any(|candidate| {
            candidate.size() == mode.size()
                && denial_kms::mode_refresh::output_mode(*candidate).refresh == output_mode.refresh
                && candidate.mode_type().contains(ModeTypeFlags::PREFERRED)
        }),
    })
}

/// Logical pixels per inch on handheld panels: the density the mobile shell and
/// desktop clients were tuned at (scale 2 on the 450 ppi 12R and Edge 70), so
/// layouts keep one physical size on every panel.
const HANDHELD_LOGICAL_PPI: f64 = 225.0;
/// Density scales are rounded to quarter steps, which keeps sizes within a few
/// percent and lands common panels on integer scales clients need not resample.
const DENSITY_SCALE_STEP_120: f64 = 30.0;

/// The scale of an output whose configuration names none. A built-in DSI panel
/// that reports its size is scaled to `HANDHELD_LOGICAL_PPI`; other outputs,
/// and panels reporting no plausible size, keep the unscaled default.
fn default_scale_120(info: &connector::Info, (width, height): (u32, u32)) -> u32 {
    let Some((width_mm, height_mm)) = info.size() else {
        return SCALE_BASE;
    };
    if info.interface() != connector::Interface::DSI || width_mm == 0 || height_mm == 0 {
        return SCALE_BASE;
    }
    density_scale_120(
        f64::from(width).hypot(f64::from(height)),
        f64::from(width_mm).hypot(f64::from(height_mm)),
    )
}

fn density_scale_120(diagonal_pixels: f64, diagonal_mm: f64) -> u32 {
    let pixels_per_inch = diagonal_pixels / diagonal_mm * 25.4;
    if !(HANDHELD_LOGICAL_PPI..=2000.0).contains(&pixels_per_inch) {
        return SCALE_BASE;
    }
    let scale_120 = pixels_per_inch / HANDHELD_LOGICAL_PPI * f64::from(SCALE_BASE);
    ((scale_120 / DENSITY_SCALE_STEP_120).round() * DENSITY_SCALE_STEP_120) as u32
}

fn logical_size_for_control(
    mode: output_control::OutputControlMode,
    scale_120: u32,
    transform: OutputTransform,
) -> (u32, u32) {
    if scale_120 == 0 {
        return (0, 0);
    }
    let (width, height) = if transform.swaps_axes() {
        (mode.height, mode.width)
    } else {
        (mode.width, mode.height)
    };
    let scaled = |value: u32| {
        let numerator = u64::from(value) * u64::from(SCALE_BASE);
        u32::try_from((numerator + u64::from(scale_120) / 2) / u64::from(scale_120))
            .unwrap_or(u32::MAX)
    };
    (scaled(width), scaled(height))
}

fn output_transform_name(transform: OutputTransform) -> output_control::OutputTransformName {
    match transform {
        OutputTransform::Normal => output_control::OutputTransformName::Normal,
        OutputTransform::Rotate90 => output_control::OutputTransformName::Rotate90,
        OutputTransform::Rotate180 => output_control::OutputTransformName::Rotate180,
        OutputTransform::Rotate270 => output_control::OutputTransformName::Rotate270,
        OutputTransform::Flipped => output_control::OutputTransformName::Flipped,
        OutputTransform::Flipped90 => output_control::OutputTransformName::Flipped90,
        OutputTransform::Flipped180 => output_control::OutputTransformName::Flipped180,
        OutputTransform::Flipped270 => output_control::OutputTransformName::Flipped270,
    }
}

fn output_transform_from_name(transform: output_control::OutputTransformName) -> OutputTransform {
    match transform {
        output_control::OutputTransformName::Normal => OutputTransform::Normal,
        output_control::OutputTransformName::Rotate90 => OutputTransform::Rotate90,
        output_control::OutputTransformName::Rotate180 => OutputTransform::Rotate180,
        output_control::OutputTransformName::Rotate270 => OutputTransform::Rotate270,
        output_control::OutputTransformName::Flipped => OutputTransform::Flipped,
        output_control::OutputTransformName::Flipped90 => OutputTransform::Flipped90,
        output_control::OutputTransformName::Flipped180 => OutputTransform::Flipped180,
        output_control::OutputTransformName::Flipped270 => OutputTransform::Flipped270,
    }
}

pub(super) fn output_request_changes_only_transforms(
    current: &[output_control::OutputControlOutput],
    requested: &[output_control::RequestedOutput],
) -> bool {
    if current.len() != requested.len() {
        return false;
    }

    let mut transform_changed = false;
    for requested in requested {
        let Some(current) = current
            .iter()
            .find(|current| current.name == requested.name)
        else {
            return false;
        };
        let Some(mode) = current.current_mode else {
            return false;
        };
        if current.enabled != requested.enabled
            || current.powered != requested.powered
            || current.x != requested.x
            || current.y != requested.y
            || mode.width != requested.mode.width
            || mode.height != requested.mode.height
            || mode.refresh_millihz != requested.mode.refresh_millihz
            || current.scale != requested.scale
            || current.adaptive_sync != requested.adaptive_sync
        {
            return false;
        }
        transform_changed |= current.transform != requested.transform;
    }
    transform_changed
}

pub(super) fn configuration_from_output_request(
    request: &output_control::ApplyOutputConfiguration,
    connectors: &[ConnectedConnector],
    max_outputs: usize,
    current: &RuntimeOutputConfiguration,
    persistence_available: bool,
) -> Result<
    (RuntimeOutputConfiguration, BTreeMap<OutputId, bool>),
    output_control::OutputControlFailure,
> {
    const MIN_SCALE: f64 = 0.25;
    const MAX_SCALE: f64 = 8.0;
    const MIN_CONFIRMATION_TIMEOUT_MILLISECONDS: u64 = 1_000;
    const MAX_CONFIRMATION_TIMEOUT_MILLISECONDS: u64 = 60_000;

    if request.persistent && !persistence_available {
        return Err(output_control::OutputControlFailure::new(
            "unsupported",
            "persistent output configuration requires deniald --output-config",
        ));
    }
    if request
        .confirmation_timeout_milliseconds
        .is_some_and(|timeout| {
            !(MIN_CONFIRMATION_TIMEOUT_MILLISECONDS..=MAX_CONFIRMATION_TIMEOUT_MILLISECONDS)
                .contains(&timeout)
        })
    {
        return Err(output_control::OutputControlFailure::new(
            "invalid_configuration",
            format!(
                "output confirmation timeout must be within [{MIN_CONFIRMATION_TIMEOUT_MILLISECONDS}, {MAX_CONFIRMATION_TIMEOUT_MILLISECONDS}] milliseconds"
            ),
        ));
    }
    if let Some(primary_output) = request.primary_output.as_deref()
        && (primary_output.is_empty()
            || primary_output.trim() != primary_output
            || primary_output
                .chars()
                .any(|character| character.is_control() || matches!(character, '#' | ',' | '=')))
    {
        return Err(output_control::OutputControlFailure::new(
            "invalid_configuration",
            format!("invalid primary output name {primary_output:?}"),
        ));
    }
    if request.outputs.len() != connectors.len() {
        return Err(output_control::OutputControlFailure::new(
            "invalid_configuration",
            format!(
                "a complete configuration for {} connected outputs is required, received {}",
                connectors.len(),
                request.outputs.len()
            ),
        ));
    }

    let mut requested_by_name = BTreeMap::new();
    for output in &request.outputs {
        if requested_by_name
            .insert(output.name.as_str(), output)
            .is_some()
        {
            return Err(output_control::OutputControlFailure::new(
                "invalid_configuration",
                format!("output {} appears more than once", output.name),
            ));
        }
    }
    let connected_names = connectors
        .iter()
        .map(|connector| {
            format!(
                "{}-{}",
                connector.info.interface().as_str(),
                connector.info.interface_id()
            )
        })
        .collect::<BTreeSet<_>>();
    let requested_names = requested_by_name
        .keys()
        .map(|name| (*name).to_owned())
        .collect::<BTreeSet<_>>();
    if connected_names != requested_names {
        let missing = connected_names
            .difference(&requested_names)
            .cloned()
            .collect::<Vec<_>>();
        let unknown = requested_names
            .difference(&connected_names)
            .cloned()
            .collect::<Vec<_>>();
        return Err(output_control::OutputControlFailure::new(
            "invalid_configuration",
            format!(
                "output set does not match connected hardware; missing={missing:?}, unknown={unknown:?}"
            ),
        ));
    }

    let enabled_count = request
        .outputs
        .iter()
        .filter(|output| output.enabled)
        .count();
    if enabled_count == 0 {
        return Err(output_control::OutputControlFailure::new(
            "invalid_configuration",
            "at least one connected output must remain enabled",
        ));
    }
    if enabled_count > max_outputs {
        return Err(output_control::OutputControlFailure::new(
            "invalid_configuration",
            format!(
                "{enabled_count} enabled outputs exceed Denial's configured limit of {max_outputs}"
            ),
        ));
    }

    let mut staged = current.clone();
    staged.primary_output = request.primary_output.clone();
    let mut power = BTreeMap::new();
    for connector in connectors {
        let name = format!(
            "{}-{}",
            connector.info.interface().as_str(),
            connector.info.interface_id()
        );
        let output = requested_by_name[&name.as_str()];
        if !output.enabled && output.powered {
            return Err(output_control::OutputControlFailure::new(
                "invalid_configuration",
                format!("disabled output {name} cannot be powered on"),
            ));
        }
        if !output.scale.is_finite() || !(MIN_SCALE..=MAX_SCALE).contains(&output.scale) {
            return Err(output_control::OutputControlFailure::new(
                "invalid_configuration",
                format!("{name} scale must be finite and within [{MIN_SCALE}, {MAX_SCALE}]"),
            ));
        }
        let mode = OutputModePreference {
            width: Some(output.mode.width),
            height: Some(output.mode.height),
            refresh_millihz: Some(output.mode.refresh_millihz),
        };
        let Some(selected) = select_output_mode(connector.info.modes(), Some(mode)) else {
            return Err(output_control::OutputControlFailure::new(
                "invalid_configuration",
                format!(
                    "{} does not advertise {}x{} at {} mHz",
                    name, output.mode.width, output.mode.height, output.mode.refresh_millihz
                ),
            ));
        };

        let scale_120 = (output.scale * f64::from(SCALE_BASE)).round() as u32;
        staged
            .positions
            .insert(name.clone(), LogicalPoint::new(output.x, output.y));
        // A request states every output's mode. Where it only repeats the mode
        // standing in for a resolution the display lost, the saved one stays.
        if !stands_in_for_preference(
            connector.info.modes(),
            current.modes.get(&name).copied(),
            selected,
        ) {
            staged.modes.insert(name.clone(), mode);
        }
        staged.scales_120.insert(name.clone(), scale_120);
        let effective_transform = output_transform_from_name(output.transform);
        staged.transforms.insert(
            name.clone(),
            current.baseline_transform(&name, effective_transform),
        );
        if let Some(axis) = output.scrolling_layout_axis {
            if axis == ScrollingLayoutAxis::Auto {
                staged.scrolling_layout_axes.remove(&name);
            } else {
                staged.scrolling_layout_axes.insert(name.clone(), axis);
            }
        }
        if output.enabled {
            power.insert(
                OutputId(u64::from(u32::from(connector.info.handle()))),
                output.powered,
            );
        } else {
            power.remove(&OutputId(u64::from(u32::from(connector.info.handle()))));
        }
        if output.adaptive_sync {
            staged.vrr_outputs.insert(name);
        } else {
            staged.vrr_outputs.remove(&name);
        }
    }
    // Settings shows a fallback output as on and a covered panel as off.
    // Changing only the preferences this layout needs keeps such an
    // output's saved preference when the user leaves it untouched.
    let names = connectors
        .iter()
        .map(|connector| connector_name(&connector.info))
        .collect::<Vec<_>>();
    staged.disabled_outputs = output_policy::reconcile_disabled_outputs(
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
        &current.disabled_outputs,
        &current.cover,
        |name| requested_by_name[name].enabled,
    );
    Ok((staged, power))
}

pub(super) fn stage_output_vrr(
    surface: &DrmSurface,
    output: &ConnectedOutput,
) -> Result<(), Box<dyn Error>> {
    if output.vrr_enabled {
        let support = surface.vrr_supported(output.connector)?;
        if support == VrrSupport::NotSupported {
            return Err(format!("{} does not advertise VRR support", output.name).into());
        }
        if surface.vrr_enabled() {
            return Ok(());
        }
        info!(
            output = output.name,
            ?support,
            "enabling variable refresh rate"
        );
    } else {
        if !surface.vrr_enabled() {
            return Ok(());
        }
        info!(output = output.name, "disabling variable refresh rate");
    }
    surface
        .use_vrr(output.vrr_enabled)
        .map_err(|error| format!("{} VRR staging failed: {error}", output.name).into())
}

const REFRESH_FALLBACK_WARNING_MILLIHERTZ: u32 = 1_000;

/// Whether `selected` is the display's own mode, in use because `modes` lacks
/// the resolution `preference` names.
fn stands_in_for_preference(
    modes: &[Mode],
    preference: Option<OutputModePreference>,
    selected: Mode,
) -> bool {
    preference.is_some()
        && select_output_mode(modes, preference).is_none()
        && select_output_mode(modes, None) == Some(selected)
}

/// The mode of `modes` that `preference` asks for: its resolution, or the
/// display's own, at the refresh closest to its own, or the highest. None when
/// no mode has that resolution.
fn select_output_mode(modes: &[Mode], preference: Option<OutputModePreference>) -> Option<Mode> {
    let preferred = modes
        .iter()
        .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or_else(|| modes.first())?;
    let selected_size = match preference {
        Some(OutputModePreference {
            width: Some(width),
            height: Some(height),
            ..
        }) => (u16::try_from(width).ok()?, u16::try_from(height).ok()?),
        Some(OutputModePreference {
            width: None,
            height: None,
            ..
        })
        | None => preferred.size(),
        Some(_) => return None,
    };
    let configured_refresh_millihz = preference.and_then(|preference| preference.refresh_millihz);

    let matching_modes = modes
        .iter()
        .filter(|mode| mode.size() == selected_size)
        .filter_map(|mode| {
            let refresh =
                u32::try_from(denial_kms::mode_refresh::output_mode(*mode).refresh).ok()?;
            Some((*mode, refresh))
        })
        .collect::<Vec<_>>();
    let selected_refresh = select_refresh_millihz(
        matching_modes.iter().map(|(_, refresh)| *refresh),
        configured_refresh_millihz,
    )?;
    matching_modes
        .into_iter()
        .find_map(|(mode, refresh)| (refresh == selected_refresh).then_some(mode))
}

fn select_refresh_millihz(
    refreshes: impl IntoIterator<Item = u32>,
    configured_refresh_millihz: Option<u32>,
) -> Option<u32> {
    let refreshes = refreshes.into_iter();
    match configured_refresh_millihz {
        Some(configured) => refreshes
            .min_by_key(|refresh| (refresh.abs_diff(configured), std::cmp::Reverse(*refresh))),
        None => refreshes.max(),
    }
}

pub(super) fn topology_for_outputs(
    outputs: &[ConnectedOutput],
    configuration: &RuntimeOutputConfiguration,
) -> Result<TopologyManager, Box<dyn Error>> {
    Ok(TopologyManager::new_with_primary_output(
        output_specs(outputs, configuration)?,
        configuration.primary_output.clone(),
    )?)
}

pub(super) fn update_topology_for_outputs(
    topology: &mut TopologyManager,
    outputs: &[ConnectedOutput],
    configuration: &RuntimeOutputConfiguration,
) -> Result<TopologySnapshot, Box<dyn Error>> {
    let specs = output_specs(outputs, configuration)?;
    let desired = specs.iter().map(|output| output.id).collect::<HashSet<_>>();
    let mut changes = topology
        .snapshot()
        .outputs
        .into_iter()
        .filter(|output| !desired.contains(&output.id))
        .map(|output| TopologyChange::Remove(output.id))
        .collect::<Vec<_>>();
    changes.extend(specs.into_iter().map(TopologyChange::Upsert));
    topology.apply_with_primary_output(changes, configuration.primary_output.clone())?;
    Ok(topology.snapshot())
}

fn output_specs(
    outputs: &[ConnectedOutput],
    configuration: &RuntimeOutputConfiguration,
) -> Result<Vec<OutputSpec>, Box<dyn Error>> {
    let mut pending = Vec::with_capacity(outputs.len());

    for output in outputs {
        let mode = denial_kms::mode_refresh::output_mode(output.mode);
        let width = u32::try_from(mode.size.w)?;
        let height = u32::try_from(mode.size.h)?;
        let configured_position = configuration.positions.get(&output.name).copied();
        let scale_120 = configuration
            .scales_120
            .get(&output.name)
            .copied()
            .unwrap_or(output.default_scale_120);
        pending.push((
            OutputSpec {
                id: output.id,
                name: output.name.clone(),
                position: configured_position.unwrap_or(LogicalPoint::new(0, 0)),
                mode: PixelSize::new(width, height),
                scale_120,
                refresh_millihz: u32::try_from(mode.refresh)?,
                transform: output.transform,
            },
            configured_position.is_some(),
        ));
    }

    let mut placement = HorizontalOutputPlacement::default();
    for (spec, configured) in &pending {
        if *configured {
            placement.include(
                spec.position,
                i32::try_from(spec.logical_rect().width.ceil() as i64)?,
            )?;
        }
    }

    let mut specs = Vec::with_capacity(pending.len());
    for (mut spec, configured) in pending {
        if !configured {
            spec.position = placement.resolve(None);
        }
        placement.include(
            spec.position,
            i32::try_from(spec.logical_rect().width.ceil() as i64)?,
        )?;
        specs.push(spec);
    }

    normalize_live_output_positions(&mut specs)?;
    Ok(specs)
}

/// Rebase only the connected, in-memory layout to a non-negative origin.
///
/// Persistent connector coordinates remain in `RuntimeOutputConfiguration`.
/// Recomputing this projection after every connector scan therefore removes
/// empty Xwayland root space while restoring the configured relative layout
/// when an absent output reconnects.
fn normalize_live_output_positions(outputs: &mut [OutputSpec]) -> Result<(), Box<dyn Error>> {
    let Some(origin_x) = outputs.iter().map(|output| output.position.x).min() else {
        return Ok(());
    };
    let origin_y = outputs
        .iter()
        .map(|output| output.position.y)
        .min()
        .expect("a non-empty output layout has a vertical origin");

    for output in outputs {
        output.position = LogicalPoint::new(
            i32::try_from(i64::from(output.position.x) - i64::from(origin_x))
                .map_err(|_| "output layout X normalization overflow")?,
            i32::try_from(i64::from(output.position.y) - i64::from(origin_y))
                .map_err(|_| "output layout Y normalization overflow")?,
        );
    }
    Ok(())
}

#[derive(Default)]
struct HorizontalOutputPlacement {
    default_x: i32,
}

impl HorizontalOutputPlacement {
    fn resolve(&self, configured: Option<LogicalPoint>) -> LogicalPoint {
        configured.unwrap_or(LogicalPoint::new(self.default_x, 0))
    }

    fn include(
        &mut self,
        position: LogicalPoint,
        logical_width: i32,
    ) -> Result<(), Box<dyn Error>> {
        self.default_x = self.default_x.max(
            position
                .x
                .checked_add(logical_width)
                .ok_or("output layout overflow")?,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(name: &str, position: LogicalPoint, mode: PixelSize, scale_120: u32) -> OutputSpec {
        OutputSpec {
            id: OutputId(name.bytes().map(u64::from).sum()),
            name: name.to_owned(),
            position,
            mode,
            scale_120,
            refresh_millihz: 60_000,
            transform: OutputTransform::Normal,
        }
    }

    fn mode(width: u16, height: u16, hertz: u32, preferred: bool) -> Mode {
        let (htotal, vtotal) = (width + 160, height + 40);
        let mut raw = drm_ffi::drm_mode_modeinfo::default();
        raw.hdisplay = width;
        raw.vdisplay = height;
        raw.htotal = htotal;
        raw.vtotal = vtotal;
        raw.vrefresh = hertz;
        raw.clock = u32::from(htotal) * u32::from(vtotal) * hertz / 1000;
        if preferred {
            raw.type_ = ModeTypeFlags::PREFERRED.bits();
        }
        Mode::from(raw)
    }

    fn preference(width: u32, height: u32, refresh_millihz: u32) -> Option<OutputModePreference> {
        Some(OutputModePreference {
            width: Some(width),
            height: Some(height),
            refresh_millihz: Some(refresh_millihz),
        })
    }

    #[test]
    fn a_lost_resolution_leaves_the_displays_own_mode_and_keeps_the_preference() {
        let saved = preference(2560, 1440, 59_951);
        let whole = [mode(2560, 1440, 60, true), mode(1920, 1080, 60, false)];
        let reduced = [mode(1024, 768, 60, false), mode(1920, 1080, 60, true)];

        assert_eq!(select_output_mode(&whole, saved), Some(whole[0]));
        assert!(!stands_in_for_preference(&whole, saved, whole[0]));

        assert_eq!(select_output_mode(&reduced, saved), None);
        assert_eq!(select_output_mode(&reduced, None), Some(reduced[1]));
        assert!(stands_in_for_preference(&reduced, saved, reduced[1]));
        // Another mode is the user's own choice, and so is any mode where
        // nothing was saved.
        assert!(!stands_in_for_preference(&reduced, saved, reduced[0]));
        assert!(!stands_in_for_preference(&reduced, None, reduced[1]));
        assert_eq!(select_output_mode(&[], None), None);
    }

    #[test]
    fn handheld_panels_scale_to_the_tuned_density_in_quarter_steps() {
        let scale = |pixels: (f64, f64), mm: (f64, f64)| {
            density_scale_120(pixels.0.hypot(pixels.1), mm.0.hypot(mm.1))
        };
        // OnePlus 12R, Motorola Edge 70, OnePlus Pad 4.
        assert_eq!(scale((1264.0, 2780.0), (71.0, 157.0)), 240);
        assert_eq!(scale((1220.0, 2712.0), (69.0, 154.0)), 240);
        assert_eq!(scale((3392.0, 2400.0), (274.0, 193.0)), 180);
        // Below 225 ppi, or an implausible size, stays unscaled.
        assert_eq!(scale((1920.0, 1080.0), (344.0, 194.0)), SCALE_BASE);
        assert_eq!(scale((1264.0, 2780.0), (1.0, 1.0)), SCALE_BASE);
    }

    #[test]
    fn rotation_lock_offset_preserves_manual_baseline_and_reconnected_panels() {
        let mut configuration = RuntimeOutputConfiguration {
            primary_output: None,
            positions: BTreeMap::new(),
            modes: BTreeMap::new(),
            scales_120: BTreeMap::new(),
            transforms: BTreeMap::new(),
            scrolling_layout_axes: BTreeMap::new(),
            sensor_rotation: OutputTransform::Rotate270,
            vrr_outputs: BTreeSet::new(),
            disabled_outputs: BTreeSet::new(),
            cover: Default::default(),
        };
        // The native frozen offset applies to internal panels, including a
        // panel that reconnects later; never rotate an external monitor.
        assert_eq!(
            configuration.effective_transform("DSI-1"),
            OutputTransform::Rotate270
        );
        assert_eq!(
            configuration.effective_transform("eDP-2"),
            OutputTransform::Rotate270
        );
        assert_eq!(
            configuration.effective_transform("HDMI-A-1"),
            OutputTransform::Normal
        );
        let requested = OutputTransform::Rotate180;
        let baseline = configuration.baseline_transform("DSI-1", requested);
        configuration
            .transforms
            .insert("DSI-1".to_owned(), baseline);
        assert_eq!(configuration.effective_transform("DSI-1"), requested);
        assert_eq!(configuration.sensor_rotation, OutputTransform::Rotate270);
        let reconnected = configuration.clone();
        assert_eq!(reconnected.effective_transform("DSI-1"), requested);
        // Unlocking resumes device rotation atop the saved manual baseline.
        configuration.sensor_rotation = OutputTransform::Normal;
        assert_eq!(configuration.effective_transform("DSI-1"), baseline);
    }

    #[test]
    fn lone_connected_output_is_rebased_without_mutating_stored_coordinates() {
        let stored = output(
            "eDP-1",
            LogicalPoint::new(1_375, 2_400),
            PixelSize::new(2_560, 1_600),
            180,
        );
        let mut live = vec![stored.clone()];

        normalize_live_output_positions(&mut live).unwrap();

        assert_eq!(live[0].position, LogicalPoint::new(0, 0));
        assert_eq!(stored.position, LogicalPoint::new(1_375, 2_400));
    }

    #[test]
    fn connected_layout_keeps_relative_placement_after_rebase() {
        let mut live = vec![
            output(
                "DP-3",
                LogicalPoint::new(1_375, 1_200),
                PixelSize::new(3_840, 2_400),
                240,
            ),
            output(
                "eDP-1",
                LogicalPoint::new(1_375, 2_400),
                PixelSize::new(2_560, 1_600),
                180,
            ),
        ];

        normalize_live_output_positions(&mut live).unwrap();

        assert_eq!(live[0].position, LogicalPoint::new(0, 0));
        assert_eq!(live[1].position, LogicalPoint::new(0, 1_200));
    }

    #[test]
    fn reconnect_recomputes_from_persistent_coordinates() {
        let configured = vec![
            output(
                "DP-3",
                LogicalPoint::new(1_375, 1_200),
                PixelSize::new(3_840, 2_400),
                240,
            ),
            output(
                "eDP-1",
                LogicalPoint::new(1_375, 2_400),
                PixelSize::new(2_560, 1_600),
                180,
            ),
        ];
        let mut panel_only = vec![configured[1].clone()];
        normalize_live_output_positions(&mut panel_only).unwrap();
        assert_eq!(panel_only[0].position, LogicalPoint::new(0, 0));

        let mut reconnected = configured.clone();
        normalize_live_output_positions(&mut reconnected).unwrap();

        assert_eq!(reconnected[0].position, LogicalPoint::new(0, 0));
        assert_eq!(reconnected[1].position, LogicalPoint::new(0, 1_200));
        assert_eq!(configured[0].position, LogicalPoint::new(1_375, 1_200));
        assert_eq!(configured[1].position, LogicalPoint::new(1_375, 2_400));
    }
}
