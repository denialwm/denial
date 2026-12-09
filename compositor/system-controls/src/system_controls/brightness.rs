use super::*;

trait BrightnessProvider {
    fn name(&self) -> &'static str;
    fn controls(&mut self, connector: &str) -> bool;
    fn read(&mut self, connector: &str) -> Result<f64, String>;
    fn set(&mut self, connector: &str, level: f64) -> Result<(), String>;

    /// The level a raw backlight code is, where the provider has codes.
    fn level_for_raw(&mut self, _connector: &str, _raw: u32) -> Option<f64> {
        None
    }
}

/// Fade steps: about one per frame at 120 Hz.
const FADE_STEP: Duration = Duration::from_millis(8);

/// Steps of a fade that follows the light: slow enough for 60 Hz.
const LIGHT_STEP: Duration = Duration::from_millis(16);
/// Into the light the panel must be readable soon; into the dark it goes
/// gently, and a passing shadow hardly moves it.
const BRIGHTEN: Duration = Duration::from_millis(600);
const DARKEN: Duration = Duration::from_millis(2500);
/// No light takes the panel lower than this.
const DARKEST: f64 = 0.01;

/// How bright a panel is in which light, before the user has a say.
const LIGHT_LEVELS: [(f64, f64); 7] = [
    (0.0, 0.03),
    (10.0, 0.10),
    (50.0, 0.18),
    (200.0, 0.32),
    (1_000.0, 0.55),
    (5_000.0, 0.85),
    (10_000.0, 1.0),
];

/// A panel that follows the light.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FollowedLight {
    lux: f64,
    /// How much brighter than [`LIGHT_LEVELS`] the user wants the panel.
    preference: f64,
}

impl FollowedLight {
    fn level(self) -> f64 {
        (level_in_light(self.lux) * self.preference).clamp(DARKEST, 1.0)
    }

    /// The user chose `level` in this light.
    fn prefer(&mut self, level: f64) {
        self.preference = (level / level_in_light(self.lux)).clamp(0.2, 5.0);
    }
}

/// Follows [`LIGHT_LEVELS`] between its points, by the ratio of the light as
/// the eye does.
fn level_in_light(lux: f64) -> f64 {
    let above = LIGHT_LEVELS.partition_point(|(point, _)| *point <= lux);
    let (low, from) = LIGHT_LEVELS[above.saturating_sub(1)];
    let Some(&(high, to)) = LIGHT_LEVELS.get(above) else {
        return from;
    };
    let t = (lux.ln_1p() - low.ln_1p()) / (high.ln_1p() - low.ln_1p());
    perceptual_mix(from, to, t)
}

struct BrightnessProviders {
    providers: Vec<Box<dyn BrightnessProvider>>,
    desired: HashMap<String, f64>,
    failure_latched: HashMap<String, bool>,
    /// The level a dim left, until the restore or the user's next change.
    dimmed: HashMap<String, f64>,
    light: HashMap<String, FollowedLight>,
}

impl BrightnessProviders {
    fn start() -> Result<Self, String> {
        let mut providers: Vec<Box<dyn BrightnessProvider>> = Vec::new();
        let mut failures = Vec::new();

        match BacklightWorker::start() {
            Ok(provider) => {
                providers.push(Box::new(provider));
                // Defer libddcutil until an output is not controlled by a
                // kernel backlight: ddca_init2 spawns libddcutil's 2 Hz
                // sleep_watch_thread unconditionally, so phones and laptops
                // without external monitors avoid loading it at all.
                providers.push(Box::new(DdcWorker::lazy()));
            }
            Err(error) => {
                failures.push(format!("kernel backlight: {error}"));
                match DdcWorker::start() {
                    Ok(provider) => providers.push(Box::new(provider)),
                    Err(ddc_error) => failures.push(format!("DDC/CI: {ddc_error}")),
                }
            }
        }

        if providers.is_empty() {
            return Err(failures.join("; "));
        }
        if !failures.is_empty() {
            info!(unavailable = %failures.join("; "), "some brightness providers are unavailable");
        }
        Ok(Self {
            providers,
            desired: HashMap::new(),
            failure_latched: HashMap::new(),
            dimmed: HashMap::new(),
            light: HashMap::new(),
        })
    }

    fn read(&mut self, connector: &str, monitor_id: i64, events: &SystemControlEventSender) {
        self.control(connector, monitor_id, None, events);
    }

    fn set(
        &mut self,
        connector: &str,
        monitor_id: i64,
        level: f64,
        events: &SystemControlEventSender,
    ) {
        self.control(
            connector,
            monitor_id,
            Some(BrightnessChange::Set(level)),
            events,
        );
    }

    fn adjust(
        &mut self,
        connector: &str,
        monitor_id: i64,
        delta: f64,
        events: &SystemControlEventSender,
    ) {
        self.control(
            connector,
            monitor_id,
            Some(BrightnessChange::Adjust(delta)),
            events,
        );
    }

    fn control(
        &mut self,
        connector: &str,
        monitor_id: i64,
        change: Option<BrightnessChange>,
        events: &SystemControlEventSender,
    ) {
        let Some(provider) = self
            .providers
            .iter_mut()
            .find_map(|provider| provider.controls(connector).then_some(provider))
        else {
            self.log_failure_once(connector, "no registered provider controls this output");
            return;
        };
        let provider_name = provider.name();
        let actual = match provider.read(connector) {
            Ok(level) => level.clamp(0.0, 1.0),
            Err(error) => {
                self.log_failure_once(
                    connector,
                    &format!("{provider_name} could not read brightness: {error}"),
                );
                return;
            }
        };
        let Some(change) = change else {
            self.desired.insert(connector.to_owned(), actual);
            self.failure_latched.insert(connector.to_owned(), false);
            let _ = events.try_send(SystemControlEvent::BrightnessLevel {
                monitor_id,
                level: actual,
                automatic: false,
            });
            return;
        };
        self.dimmed.remove(connector);
        let target = match change {
            BrightnessChange::Set(level) => level.clamp(0.0, 1.0),
            BrightnessChange::Adjust(delta) => {
                (self.desired.get(connector).copied().unwrap_or(actual) + delta).clamp(0.0, 1.0)
            }
        };
        let _ = events.try_send(SystemControlEvent::BrightnessLevel {
            monitor_id,
            level: target,
            automatic: false,
        });
        if let Err(error) = provider.set(connector, target) {
            self.log_failure_once(
                connector,
                &format!("{provider_name} could not write brightness: {error}"),
            );
            let _ = events.try_send(SystemControlEvent::BrightnessLevel {
                monitor_id,
                level: actual,
                automatic: false,
            });
            self.desired.insert(connector.to_owned(), actual);
            return;
        }
        self.desired.insert(connector.to_owned(), target);
        self.failure_latched.insert(connector.to_owned(), false);
        if let Some(light) = self.light.get_mut(connector) {
            light.prefer(target);
        }
    }

    /// Fades the panel to the level its light asks for. Newer light turns the
    /// fade, and the user's own change ends it. False on Stop.
    fn follow_light(
        &mut self,
        connector: &str,
        monitor_id: i64,
        lux: Option<f64>,
        commands: &Receiver<BrightnessCommand>,
        deferred: &mut VecDeque<BrightnessCommand>,
        events: &SystemControlEventSender,
    ) -> bool {
        let Some(mut lux) = lux else {
            self.light.remove(connector);
            return true;
        };
        let Some(index) = self
            .providers
            .iter_mut()
            .position(|provider| provider.controls(connector))
        else {
            return true;
        };
        'light: loop {
            let light = self
                .light
                .entry(connector.to_owned())
                .or_insert(FollowedLight {
                    lux,
                    preference: 1.0,
                });
            light.lux = lux;
            let to = light.level();
            if let Some(kept) = self.dimmed.get_mut(connector) {
                *kept = to;
                return true;
            }
            let Ok(from) = self.providers[index].read(connector) else {
                return true;
            };
            let duration = if to > from { BRIGHTEN } else { DARKEN };
            let start = Instant::now();
            loop {
                let progress = (start.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0);
                let level = perceptual_mix(from, to, ease_in_out_cubic(progress));
                if let Err(error) = self.providers[index].set(connector, level) {
                    self.log_failure_once(
                        connector,
                        &format!("following the light failed: {error}"),
                    );
                    return true;
                }
                if progress >= 1.0 {
                    self.desired.insert(connector.to_owned(), to);
                    let _ = events.try_send(SystemControlEvent::BrightnessLevel {
                        monitor_id,
                        level: to,
                        automatic: true,
                    });
                    return true;
                }
                match commands.recv_timeout(LIGHT_STEP) {
                    Ok(BrightnessCommand::Light {
                        connector: next,
                        lux: Some(newer),
                        ..
                    }) if next == connector => {
                        lux = newer;
                        continue 'light;
                    }
                    Ok(BrightnessCommand::Stop) | Err(RecvTimeoutError::Disconnected) => {
                        return false;
                    }
                    Ok(command) => {
                        self.desired.insert(connector.to_owned(), level);
                        // A read leaves the fade unfinished: it goes on after.
                        let read = matches!(command, BrightnessCommand::Read { .. });
                        deferred.push_back(command);
                        if read {
                            deferred.push_back(BrightnessCommand::Light {
                                connector: connector.to_owned(),
                                monitor_id,
                                lux: Some(lux),
                            });
                        }
                        return true;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }
    }

    /// Runs a fade to its end, taking a newer fade of the same output on
    /// the way and keeping other commands for later. False on Stop.
    fn fade(
        &mut self,
        connector: &str,
        mut toward: BrightnessFade,
        commands: &Receiver<BrightnessCommand>,
        deferred: &mut VecDeque<BrightnessCommand>,
    ) -> bool {
        let Some(index) = self
            .providers
            .iter_mut()
            .position(|provider| provider.controls(connector))
        else {
            return true;
        };
        'fade: loop {
            let provider = &mut self.providers[index];
            let Ok(from) = provider.read(connector) else {
                return true;
            };
            let (to, duration, ease): (f64, Duration, fn(f64) -> f64) = match toward {
                BrightnessFade::Dim { raw, duration } => {
                    let Some(to) = provider.level_for_raw(connector, raw) else {
                        return true;
                    };
                    self.dimmed.entry(connector.to_owned()).or_insert(from);
                    (to, duration, ease_in_out_cubic)
                }
                BrightnessFade::Restore { duration } => {
                    let Some(to) = self.dimmed.remove(connector) else {
                        return true;
                    };
                    (to, duration, ease_out_cubic)
                }
            };
            let start = Instant::now();
            loop {
                let progress = if duration.is_zero() {
                    1.0
                } else {
                    (start.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0)
                };
                let level = perceptual_mix(from, to, ease(progress));
                if let Err(error) = self.providers[index].set(connector, level) {
                    self.log_failure_once(connector, &format!("brightness fade failed: {error}"));
                    return true;
                }
                if progress >= 1.0 {
                    return true;
                }
                match commands.recv_timeout(FADE_STEP) {
                    Ok(BrightnessCommand::Fade {
                        connector: next,
                        toward: newer,
                    }) if next == connector => {
                        toward = newer;
                        continue 'fade;
                    }
                    Ok(BrightnessCommand::Stop) | Err(RecvTimeoutError::Disconnected) => {
                        return false;
                    }
                    Ok(command) => deferred.push_back(command),
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }
    }

    fn log_failure_once(&mut self, connector: &str, message: &str) {
        if !self
            .failure_latched
            .insert(connector.to_owned(), true)
            .unwrap_or(false)
        {
            warn!(connector, %message, "native brightness adjustment failed");
        }
    }
}

#[derive(Clone, Debug)]
struct BacklightDevice {
    name: String,
    path: PathBuf,
    device_path: PathBuf,
    kind: String,
    maximum: u32,
}

struct BacklightWorker {
    connection: zbus::blocking::Connection,
    displays: HashMap<String, BacklightDevice>,
    cached_file: Option<(PathBuf, fs::File)>,
}

impl BacklightWorker {
    fn start() -> Result<Self, String> {
        let connection = denial_platform::bus::blocking_system()
            .map_err(|error| format!("could not connect to logind: {error}"))?;
        let mut worker = Self {
            connection,
            displays: HashMap::new(),
            cached_file: None,
        };
        worker.refresh_displays();
        info!(
            outputs = worker.displays.len(),
            "Denial brightness registered the kernel backlight provider"
        );
        Ok(worker)
    }

    fn refresh_displays(&mut self) {
        self.cached_file = None;
        self.displays = discover_backlights(
            Path::new("/sys/class/backlight"),
            Path::new("/sys/class/drm"),
        );
    }

    fn display(&mut self, connector: &str) -> Option<&BacklightDevice> {
        if !self.displays.contains_key(connector) {
            self.refresh_displays();
        }
        self.displays.get(connector)
    }
}

impl BrightnessProvider for BacklightWorker {
    fn name(&self) -> &'static str {
        "kernel backlight"
    }

    fn controls(&mut self, connector: &str) -> bool {
        self.display(connector).is_some()
    }

    fn read(&mut self, connector: &str) -> Result<f64, String> {
        let display = self
            .display(connector)
            .ok_or_else(|| "output is not associated with a backlight device".to_owned())?;
        let current = read_u32(&display.path.join("actual_brightness"))
            .or_else(|_| read_u32(&display.path.join("brightness")))?;
        Ok(f64::from(current.min(display.maximum)) / f64::from(display.maximum))
    }

    fn level_for_raw(&mut self, connector: &str, raw: u32) -> Option<f64> {
        let maximum = self.display(connector)?.maximum;
        Some(f64::from(raw.min(maximum)) / f64::from(maximum))
    }

    fn set(&mut self, connector: &str, level: f64) -> Result<(), String> {
        let (name, maximum, path) = {
            let display = self
                .display(connector)
                .ok_or_else(|| "output is not associated with a backlight device".to_owned())?;
            (display.name.clone(), display.maximum, display.path.clone())
        };
        let value = (level.clamp(0.0, 1.0) * f64::from(maximum)).round() as u32;
        // A seatd session may already have access through a udev rule or run
        // as root without logind. Use that existing permission; otherwise let
        // logind authorize the request for the active session as before.
        match write_backlight_cached(&mut self.cached_file, &path, value) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(error) => return Err(format!("kernel backlight write failed: {error}")),
        }
        let proxy = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(
            &self.connection,
        )
        .destination("org.freedesktop.login1")
        .and_then(|builder| builder.path("/org/freedesktop/login1/session/auto"))
        .and_then(|builder| builder.interface("org.freedesktop.login1.Session"))
        .and_then(|builder| {
            builder
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
        })
        .map_err(|error| format!("could not open the logind session: {error}"))?;
        let _: () = proxy
            .call("SetBrightness", &("backlight", name.as_str(), value))
            .map_err(|error| format!("logind SetBrightness failed: {error}"))?;
        Ok(())
    }
}

/// Mixes two levels evenly to the eye: lightness goes about as the cube root
/// of light.
fn perceptual_mix(from: f64, to: f64, t: f64) -> f64 {
    let (from, to) = (from.max(0.0).cbrt(), to.max(0.0).cbrt());
    (from + (to - from) * t).powi(3).clamp(0.0, 1.0)
}

/// The shell's Curves.easeInOutCubic, which its always-on fade uses.
fn ease_in_out_cubic(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (2.0 - 2.0 * t).powi(3) / 2.0
    }
}

/// The shell's Curves.easeOutCubic, which its wake fade uses.
fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

fn open_backlight_file(path: &Path) -> io::Result<fs::File> {
    // Never create a replacement if the kernel device disappeared.
    fs::OpenOptions::new()
        .write(true)
        .open(path.join("brightness"))
}

fn write_backlight_cached(
    cached_file: &mut Option<(PathBuf, fs::File)>,
    path: &Path,
    value: u32,
) -> io::Result<()> {
    if let Some((cached_path, file)) = cached_file.as_mut() {
        if cached_path == path
            && io::Seek::seek(file, io::SeekFrom::Start(0))
                .and_then(|_| write_backlight_attribute(file, value))
                .is_ok()
        {
            return Ok(());
        }
        // Path changed or the cached descriptor failed (for example after a
        // device reset or rebind); close it and reopen below.
        *cached_file = None;
    }
    let mut file = open_backlight_file(path)?;
    write_backlight_attribute(&mut file, value)?;
    *cached_file = Some((path.to_path_buf(), file));
    Ok(())
}

#[cfg(test)]
fn write_backlight_value(path: &Path, value: u32) -> io::Result<()> {
    // Never create a replacement if the kernel device disappeared.
    let mut attribute = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path.join("brightness"))?;
    write_backlight_attribute(&mut attribute, value)
}

fn write_backlight_attribute(attribute: &mut impl io::Write, value: u32) -> io::Result<()> {
    // Sysfs parses every write independently. Formatting into the file with
    // writeln! can send the newline as a second, invalid brightness value.
    attribute.write_all(format!("{value}\n").as_bytes())
}

fn read_u32(path: &Path) -> Result<u32, String> {
    fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?
        .trim()
        .parse()
        .map_err(|error| format!("invalid value in {}: {error}", path.display()))
}

fn internal_connector(name: &str) -> bool {
    ["eDP-", "LVDS-", "DSI-"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn connected_internal_connector(name: &str, status: &str) -> bool {
    internal_connector(name) && status.trim() == "connected"
}

fn backlight_kind_priority(kind: &str) -> u8 {
    match kind {
        "raw" => 3,
        "platform" => 2,
        "firmware" => 1,
        _ => 0,
    }
}

fn paths_related(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

fn drm_connector_sysfs_entry(path: &Path) -> bool {
    // Older kernels expose connector status without connector_id. Neither
    // brightness provider needs the numeric ID; names, device ancestry and
    // DDC/EDID relationships identify their outputs.
    path.join("connector_id").is_file() || path.join("status").is_file()
}

fn discover_backlights(backlight_root: &Path, drm_root: &Path) -> HashMap<String, BacklightDevice> {
    let mut backlights = fs::read_dir(backlight_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let maximum = read_u32(&path.join("max_brightness"))
                .ok()
                .filter(|value| *value > 0)?;
            let device_path = fs::canonicalize(path.join("device")).ok()?;
            let kind = fs::read_to_string(path.join("type"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            Some(BacklightDevice {
                name: entry.file_name().to_string_lossy().into_owned(),
                path,
                device_path,
                kind,
                maximum,
            })
        })
        .collect::<Vec<_>>();
    backlights.sort_by(|left, right| left.name.cmp(&right.name));

    let connectors = fs::read_dir(drm_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !drm_connector_sysfs_entry(&path) {
                return None;
            }
            let name = connector_from_ddc_name(&entry.file_name().to_string_lossy());
            let status = fs::read_to_string(path.join("status")).unwrap_or_default();
            if !connected_internal_connector(&name, &status) {
                return None;
            }
            let device_path = fs::canonicalize(path.join("device")).ok()?;
            Some((name, device_path))
        })
        .collect::<Vec<_>>();

    let mut displays = HashMap::new();
    for (connector, connector_device) in &connectors {
        let mut related = backlights
            .iter()
            .filter(|backlight| paths_related(&backlight.device_path, connector_device))
            .collect::<Vec<_>>();
        if related.is_empty() && connectors.len() == 1 && backlights.len() == 1 {
            related.push(&backlights[0]);
        }
        related
            .sort_by_key(|backlight| std::cmp::Reverse(backlight_kind_priority(&backlight.kind)));
        let Some(selected) = related.first() else {
            continue;
        };
        if related.get(1).is_some_and(|other| {
            backlight_kind_priority(&other.kind) == backlight_kind_priority(&selected.kind)
        }) {
            warn!(
                connector,
                "multiple equally suitable kernel backlights; leaving output unclaimed"
            );
            continue;
        }
        displays.insert(connector.clone(), (*selected).clone());
    }
    displays
}

/// Reads the current raw kernel backlight code for an internal connector, if one
/// is unambiguously attached.
pub fn read_backlight_raw(connector: &str) -> Option<u32> {
    let displays = discover_backlights(
        Path::new("/sys/class/backlight"),
        Path::new("/sys/class/drm"),
    );
    let device = displays.get(connector)?;
    read_u32(&device.path.join("brightness")).ok()
}

type DdcDisplayRef = *mut c_void;
type DdcDisplayHandle = *mut c_void;

#[repr(C)]
struct DdcIoPath {
    io_mode: c_int,
    path: c_int,
}

#[repr(C)]
struct DdcDisplayInfo {
    marker: [c_char; 4],
    dispno: c_int,
    path: DdcIoPath,
    usb_bus: c_int,
    usb_device: c_int,
    mfg_id: [c_char; 4],
    model_name: [c_char; 14],
    serial: [c_char; 14],
    product_code: u16,
    edid_bytes: [u8; 128],
    vcp_version: [u8; 2],
    dref: DdcDisplayRef,
}

#[repr(C)]
struct DdcDisplayInfo2 {
    legacy: DdcDisplayInfo,
    drm_card_connector: [c_char; 32],
    drm_card_connector_found_by: c_int,
    drm_connector_id: i16,
    unused: [*mut c_void; 8],
}

#[repr(C)]
#[derive(Default)]
struct DdcNonTableValue {
    maximum_high: u8,
    maximum_low: u8,
    current_high: u8,
    current_low: u8,
}

#[derive(Clone, Copy)]
enum DdcDisplayInfoApi {
    ConnectorAware {
        get: unsafe extern "C" fn(DdcDisplayRef, *mut *mut DdcDisplayInfo2) -> c_int,
        free: unsafe extern "C" fn(*mut DdcDisplayInfo2),
    },
    Stable {
        get: unsafe extern "C" fn(DdcDisplayRef, *mut *mut DdcDisplayInfo) -> c_int,
        free: unsafe extern "C" fn(*mut DdcDisplayInfo),
    },
}

struct DdcApi {
    _library: Library,
    init: unsafe extern "C" fn(*const c_char, c_int, c_int, *mut *mut *mut c_char) -> c_int,
    redetect_displays: unsafe extern "C" fn() -> c_int,
    get_display_refs: unsafe extern "C" fn(bool, *mut *mut DdcDisplayRef) -> c_int,
    display_info: DdcDisplayInfoApi,
    open_display: unsafe extern "C" fn(DdcDisplayRef, bool, *mut DdcDisplayHandle) -> c_int,
    close_display: unsafe extern "C" fn(DdcDisplayHandle) -> c_int,
    get_value: unsafe extern "C" fn(DdcDisplayHandle, u8, *mut DdcNonTableValue) -> c_int,
    set_value: unsafe extern "C" fn(DdcDisplayHandle, u8, u8, u8) -> c_int,
    status_description: unsafe extern "C" fn(c_int) -> *const c_char,
}

impl DdcApi {
    fn load() -> Result<Self, String> {
        // SAFETY: fixed SONAMEs are tried in ABI order and copied symbols stay
        // live because this value owns the loaded library.
        unsafe {
            let library = Library::new("libddcutil.so.5")
                .or_else(|_| Library::new("libddcutil.so"))
                .map_err(|error| format!("could not load libddcutil: {error}"))?;
            macro_rules! symbol {
                ($name:literal) => {
                    *library
                        .get(concat!($name, "\0").as_bytes())
                        .map_err(|error| format!("missing libddcutil symbol {}: {error}", $name))?
                };
            }
            let display_info = match (
                library
                    .get::<unsafe extern "C" fn(DdcDisplayRef, *mut *mut DdcDisplayInfo2) -> c_int>(
                        b"ddca_get_display_info2\0",
                    ),
                library.get::<unsafe extern "C" fn(*mut DdcDisplayInfo2)>(
                    b"ddca_free_display_info2\0",
                ),
            ) {
                (Ok(get), Ok(free)) => DdcDisplayInfoApi::ConnectorAware {
                    get: *get,
                    free: *free,
                },
                _ => {
                    let get: unsafe extern "C" fn(
                        DdcDisplayRef,
                        *mut *mut DdcDisplayInfo,
                    ) -> c_int = symbol!("ddca_get_display_info");
                    let free: unsafe extern "C" fn(*mut DdcDisplayInfo) =
                        symbol!("ddca_free_display_info");
                    info!(
                        "libddcutil exposes its stable display metadata API; correlating displays through DRM sysfs"
                    );
                    DdcDisplayInfoApi::Stable { get, free }
                }
            };
            let set_value: unsafe extern "C" fn(DdcDisplayHandle, u8, u8, u8) -> c_int =
                match library.get(b"ddca_set_non_table_vcp_value2\0") {
                    Ok(symbol) => *symbol,
                    Err(preferred_error) => {
                        let symbol = library.get(b"ddca_set_non_table_vcp_value\0").map_err(
                            |legacy_error| {
                                format!(
                                    concat!(
                                        "missing libddcutil VCP setter: ",
                                        "ddca_set_non_table_vcp_value2: {}; ",
                                        "ddca_set_non_table_vcp_value: {}"
                                    ),
                                    preferred_error, legacy_error
                                )
                            },
                        )?;
                        info!(
                            "libddcutil does not expose the verification-free VCP setter; using its ABI-compatible legacy setter"
                        );
                        *symbol
                    }
                };
            Ok(Self {
                init: symbol!("ddca_init2"),
                redetect_displays: symbol!("ddca_redetect_displays"),
                get_display_refs: symbol!("ddca_get_display_refs"),
                display_info,
                open_display: symbol!("ddca_open_display2"),
                close_display: symbol!("ddca_close_display"),
                get_value: symbol!("ddca_get_non_table_vcp_value"),
                set_value,
                status_description: symbol!("ddca_rc_desc"),
                _library: library,
            })
        }
    }

    fn describe_status(&self, status: c_int) -> String {
        // SAFETY: libddcutil returns a process-lifetime NUL-terminated string.
        let description = unsafe { (self.status_description)(status) };
        if description.is_null() {
            format!("status {status}")
        } else {
            // SAFETY: checked for null and owned by the loaded library.
            unsafe { CStr::from_ptr(description) }
                .to_string_lossy()
                .into_owned()
        }
    }

    fn display_connector(
        &self,
        reference: DdcDisplayRef,
        drm_connectors: &[DrmConnectorIdentity],
    ) -> Option<String> {
        // SAFETY: the selected function/free pair belongs to the same loaded
        // ABI, and the display reference came from that library.
        unsafe {
            match self.display_info {
                DdcDisplayInfoApi::ConnectorAware { get, free } => {
                    let mut info = ptr::null_mut();
                    let status = get(reference, &mut info);
                    let connector = (status == 0 && !info.is_null()).then(|| {
                        let metadata = &*info;
                        let published = fixed_c_string(&metadata.drm_card_connector);
                        if published.is_empty() {
                            connector_for_stable_display(&metadata.legacy, drm_connectors)
                        } else {
                            Some(connector_from_ddc_name(&published))
                        }
                    });
                    if !info.is_null() {
                        free(info);
                    }
                    connector.flatten().filter(|name| !name.is_empty())
                }
                DdcDisplayInfoApi::Stable { get, free } => {
                    let mut info = ptr::null_mut();
                    let status = get(reference, &mut info);
                    let connector = (status == 0 && !info.is_null())
                        .then(|| connector_for_stable_display(&*info, drm_connectors));
                    if !info.is_null() {
                        free(info);
                    }
                    connector.flatten().filter(|name| !name.is_empty())
                }
            }
        }
    }
}

#[derive(Debug)]
struct DrmConnectorIdentity {
    name: String,
    i2c_bus: Option<c_int>,
    edid: Option<[u8; 128]>,
}

fn fixed_c_string(chars: &[c_char]) -> String {
    let bytes = chars
        .iter()
        .map(|character| *character as u8)
        .take_while(|character| *character != 0)
        .collect::<Vec<_>>();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn drm_connector_identities(root: &Path) -> Vec<DrmConnectorIdentity> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !drm_connector_sysfs_entry(&path) {
                return None;
            }
            let name = connector_from_ddc_name(&entry.file_name().to_string_lossy());
            if name.is_empty() {
                return None;
            }
            let i2c_bus = fs::canonicalize(path.join("ddc"))
                .ok()
                .and_then(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .and_then(|name| name.strip_prefix("i2c-").and_then(|bus| bus.parse().ok()));
            let edid = fs::read(path.join("edid"))
                .ok()
                .and_then(|bytes| bytes.get(..128).and_then(|prefix| prefix.try_into().ok()));
            Some(DrmConnectorIdentity {
                name,
                i2c_bus,
                edid,
            })
        })
        .collect()
}

fn connector_for_stable_display(
    info: &DdcDisplayInfo,
    drm_connectors: &[DrmConnectorIdentity],
) -> Option<String> {
    // I2C bus ownership is authoritative and distinguishes identical monitor
    // models. USB displays lack that relationship, so use their complete base
    // EDID only when it identifies exactly one DRM connector.
    if info.path.io_mode == 0
        && let Some(connector) = drm_connectors
            .iter()
            .find(|connector| connector.i2c_bus == Some(info.path.path))
    {
        return Some(connector.name.clone());
    }
    if info.edid_bytes.iter().all(|byte| *byte == 0) {
        return None;
    }
    let mut matches = drm_connectors
        .iter()
        .filter(|connector| connector.edid.as_ref() == Some(&info.edid_bytes));
    let connector = matches.next()?;
    matches.next().is_none().then(|| connector.name.clone())
}

struct DdcActive {
    api: DdcApi,
    displays: HashMap<String, DdcDisplayRef>,
}

impl DdcActive {
    fn start() -> Result<Self, String> {
        let api = DdcApi::load()?;
        // DDCA_SYSLOG_NEVER=0 and DISABLE_CONFIG_FILE=1 keep this embedded
        // controller independent from global logging/configuration policy.
        // SAFETY: null optional arguments and flags follow ddca_init2's API.
        let status = unsafe { (api.init)(ptr::null(), 0, 1, ptr::null_mut()) };
        if status != 0 {
            return Err(format!(
                "DDC initialization failed: {}",
                api.describe_status(status)
            ));
        }
        let mut active = Self {
            api,
            displays: HashMap::new(),
        };
        let outputs = active
            .refresh_displays(false)
            .map_or(0, |()| active.displays.len());
        info!(
            outputs,
            "Denial brightness registered the native DDC/CI provider"
        );
        Ok(active)
    }

    fn refresh_displays(&mut self, redetect: bool) -> Result<(), String> {
        if redetect {
            // SAFETY: called only on the dedicated DDC worker.
            let status = unsafe { (self.api.redetect_displays)() };
            if status != 0 {
                return Err(format!(
                    "DDC display redetection failed: {}",
                    self.api.describe_status(status)
                ));
            }
        }
        let mut references: *mut DdcDisplayRef = ptr::null_mut();
        // SAFETY: libddcutil returns its null-terminated reference array.
        let status = unsafe { (self.api.get_display_refs)(false, &mut references) };
        if status != 0 || references.is_null() {
            return Err(format!(
                "DDC display enumeration failed: {}",
                self.api.describe_status(status)
            ));
        }
        let mut displays = HashMap::new();
        let drm_connectors = drm_connector_identities(Path::new("/sys/class/drm"));
        let mut index = 0usize;
        loop {
            // SAFETY: get_display_refs promises a null-terminated array.
            let reference = unsafe { *references.add(index) };
            if reference.is_null() {
                break;
            }
            if let Some(connector) = self.api.display_connector(reference, &drm_connectors) {
                displays.insert(connector, reference);
            }
            index += 1;
        }
        self.displays = displays;
        if self.displays.is_empty() {
            Err("DDC found no controllable displays".into())
        } else {
            Ok(())
        }
    }

    fn display(&mut self, connector: &str) -> Option<DdcDisplayRef> {
        if let Some(reference) = self.displays.get(connector) {
            return Some(*reference);
        }
        self.refresh_displays(true).ok()?;
        self.displays.get(connector).copied()
    }

    fn read_level(&mut self, connector: &str) -> Result<f64, String> {
        let Some(reference) = self.display(connector) else {
            return Err("has no matching DDC display".into());
        };
        let mut handle = ptr::null_mut();
        // SAFETY: reference is owned by libddcutil and all use is serialized.
        let open_status = unsafe { (self.api.open_display)(reference, false, &mut handle) };
        if open_status != 0 || handle.is_null() {
            let detail = self.api.describe_status(open_status);
            return Err(format!("could not open DDC display: {detail}"));
        }

        let mut value = DdcNonTableValue::default();
        // SAFETY: handle is open and value is a complete response buffer.
        let read_status = unsafe { (self.api.get_value)(handle, 0x10, &mut value) };
        let maximum = u16::from_be_bytes([value.maximum_high, value.maximum_low]);
        let current = u16::from_be_bytes([value.current_high, value.current_low]);
        if read_status != 0 || maximum == 0 {
            // SAFETY: balances the successful open above.
            unsafe { (self.api.close_display)(handle) };
            let detail = self.api.describe_status(read_status);
            return Err(format!("could not read VCP 0x10: {detail}"));
        }
        // SAFETY: balances the successful open above.
        unsafe { (self.api.close_display)(handle) };
        Ok(f64::from(current) / f64::from(maximum))
    }

    fn set_level(&mut self, connector: &str, level: f64) -> Result<(), String> {
        let Some(reference) = self.display(connector) else {
            return Err("has no matching DDC display".into());
        };
        let mut handle = ptr::null_mut();
        // SAFETY: reference is owned by libddcutil and all use is serialized.
        let open_status = unsafe { (self.api.open_display)(reference, false, &mut handle) };
        if open_status != 0 || handle.is_null() {
            let detail = self.api.describe_status(open_status);
            return Err(format!("could not open DDC display: {detail}"));
        }
        let mut value = DdcNonTableValue::default();
        // SAFETY: handle is open and value is a complete response buffer.
        let read_status = unsafe { (self.api.get_value)(handle, 0x10, &mut value) };
        let maximum = u16::from_be_bytes([value.maximum_high, value.maximum_low]);
        if read_status != 0 || maximum == 0 {
            // SAFETY: balances the successful open above.
            unsafe { (self.api.close_display)(handle) };
            let detail = self.api.describe_status(read_status);
            return Err(format!("could not read VCP 0x10: {detail}"));
        }
        let target_value = (level.clamp(0.0, 1.0) * f64::from(maximum)).round() as u16;
        let [high, low] = target_value.to_be_bytes();
        // SAFETY: handle is open and the VCP payload is two scalar bytes.
        let write_status = unsafe { (self.api.set_value)(handle, 0x10, high, low) };
        // SAFETY: balances the successful open above.
        unsafe { (self.api.close_display)(handle) };
        if write_status != 0 {
            let detail = self.api.describe_status(write_status);
            return Err(format!("could not write VCP 0x10: {detail}"));
        }
        Ok(())
    }
}

enum DdcState {
    Uninitialized,
    Ready(DdcActive),
    Unavailable,
}

struct DdcWorker {
    state: DdcState,
}

impl DdcWorker {
    fn lazy() -> Self {
        Self {
            state: DdcState::Uninitialized,
        }
    }

    fn start() -> Result<Self, String> {
        Ok(Self {
            state: DdcState::Ready(DdcActive::start()?),
        })
    }

    fn active(&mut self) -> Option<&mut DdcActive> {
        if matches!(self.state, DdcState::Uninitialized) {
            match DdcActive::start() {
                Ok(active) => self.state = DdcState::Ready(active),
                Err(error) => {
                    info!(
                        unavailable = %format!("DDC/CI: {error}"),
                        "some brightness providers are unavailable"
                    );
                    self.state = DdcState::Unavailable;
                }
            }
        }
        match &mut self.state {
            DdcState::Ready(active) => Some(active),
            DdcState::Uninitialized | DdcState::Unavailable => None,
        }
    }
}

impl BrightnessProvider for DdcWorker {
    fn name(&self) -> &'static str {
        "DDC/CI"
    }

    fn controls(&mut self, connector: &str) -> bool {
        self.active()
            .is_some_and(|active| active.display(connector).is_some())
    }

    fn read(&mut self, connector: &str) -> Result<f64, String> {
        self.active()
            .ok_or_else(|| "DDC/CI provider is unavailable".to_owned())?
            .read_level(connector)
    }

    fn set(&mut self, connector: &str, level: f64) -> Result<(), String> {
        self.active()
            .ok_or_else(|| "DDC/CI provider is unavailable".to_owned())?
            .set_level(connector, level)
    }
}

#[derive(Clone, Copy)]
enum BrightnessChange {
    Set(f64),
    Adjust(f64),
}

fn connector_from_ddc_name(name: &str) -> String {
    let name = name.trim_matches(char::from(0));
    if let Some(rest) = name.strip_prefix("card")
        && let Some((_, connector)) = rest.split_once('-')
    {
        return connector.to_owned();
    }
    name.to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PendingBrightnessCommand {
    Read,
    Set(f64),
    Adjust(f64),
}

fn brightness_command_parts(
    command: BrightnessCommand,
) -> Option<(String, i64, PendingBrightnessCommand)> {
    match command {
        BrightnessCommand::Read {
            connector,
            monitor_id,
        } => Some((connector, monitor_id, PendingBrightnessCommand::Read)),
        BrightnessCommand::Set {
            connector,
            monitor_id,
            level,
        } => Some((connector, monitor_id, PendingBrightnessCommand::Set(level))),
        BrightnessCommand::Adjust {
            connector,
            monitor_id,
            delta,
        } => Some((
            connector,
            monitor_id,
            PendingBrightnessCommand::Adjust(delta),
        )),
        // Callers take fades out first.
        BrightnessCommand::Stop
        | BrightnessCommand::Fade { .. }
        | BrightnessCommand::Light { .. } => None,
    }
}

fn merge_brightness_command(
    pending: &mut HashMap<String, (i64, PendingBrightnessCommand)>,
    connector: String,
    monitor_id: i64,
    incoming: PendingBrightnessCommand,
) {
    let Some((saved_monitor_id, saved)) = pending.get_mut(&connector) else {
        pending.insert(connector, (monitor_id, incoming));
        return;
    };
    *saved_monitor_id = monitor_id;
    *saved = match (*saved, incoming) {
        (saved, PendingBrightnessCommand::Read) => saved,
        (_, PendingBrightnessCommand::Set(level)) => PendingBrightnessCommand::Set(level),
        (PendingBrightnessCommand::Set(level), PendingBrightnessCommand::Adjust(delta)) => {
            PendingBrightnessCommand::Set((level + delta).clamp(0.0, 1.0))
        }
        (PendingBrightnessCommand::Adjust(delta), PendingBrightnessCommand::Adjust(next)) => {
            PendingBrightnessCommand::Adjust((delta + next).clamp(-1.0, 1.0))
        }
        (PendingBrightnessCommand::Read, PendingBrightnessCommand::Adjust(delta)) => {
            PendingBrightnessCommand::Adjust(delta)
        }
    };
}

fn receive_brightness_batch(
    first: BrightnessCommand,
    commands: &Receiver<BrightnessCommand>,
    deferred: &mut VecDeque<BrightnessCommand>,
) -> Option<HashMap<String, (i64, PendingBrightnessCommand)>> {
    let (connector, monitor_id, command) = brightness_command_parts(first)?;
    let mut pending = HashMap::new();
    merge_brightness_command(&mut pending, connector, monitor_id, command);
    let deadline = Instant::now() + DDC_COALESCE_WINDOW;
    loop {
        let timeout = deadline.saturating_duration_since(Instant::now());
        match commands.recv_timeout(timeout) {
            Ok(command @ (BrightnessCommand::Fade { .. } | BrightnessCommand::Light { .. })) => {
                // A fade starts now: the batch so far goes first.
                deferred.push_back(command);
                return Some(pending);
            }
            Ok(command) => {
                let (connector, monitor_id, command) = brightness_command_parts(command)?;
                merge_brightness_command(&mut pending, connector, monitor_id, command);
            }
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => return Some(pending),
        }
    }
}

pub(super) fn run_brightness_worker(
    commands: Receiver<BrightnessCommand>,
    events: SystemControlEventSender,
) {
    let mut worker = match BrightnessProviders::start() {
        Ok(worker) => worker,
        Err(error) => {
            warn!(%error, "native brightness controls are unavailable");
            while !matches!(commands.recv(), Ok(BrightnessCommand::Stop) | Err(_)) {}
            return;
        }
    };
    let mut deferred = VecDeque::new();
    loop {
        let Some(first) = deferred.pop_front().or_else(|| commands.recv().ok()) else {
            break;
        };
        let first = match first {
            BrightnessCommand::Fade { connector, toward } => {
                if !worker.fade(&connector, toward, &commands, &mut deferred) {
                    break;
                }
                continue;
            }
            BrightnessCommand::Light {
                connector,
                monitor_id,
                lux,
            } => {
                if !worker.follow_light(
                    &connector,
                    monitor_id,
                    lux,
                    &commands,
                    &mut deferred,
                    &events,
                ) {
                    break;
                }
                continue;
            }
            command => command,
        };
        let Some(batch) = receive_brightness_batch(first, &commands, &mut deferred) else {
            break;
        };
        for (connector, (monitor_id, command)) in batch {
            match command {
                PendingBrightnessCommand::Read => worker.read(&connector, monitor_id, &events),
                PendingBrightnessCommand::Set(level) => {
                    worker.set(&connector, monitor_id, level, &events);
                }
                PendingBrightnessCommand::Adjust(delta) => {
                    worker.adjust(&connector, monitor_id, delta, &events);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "brightness_tests.rs"]
mod tests;

#[cfg(test)]
mod cached_file_tests {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    static NEXT_CACHE_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let sequence = NEXT_CACHE_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "denial-backlight-cache-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cached_backlight_handle_is_reused_and_reopened_on_path_change() {
        let dir = TempDir::new();
        let panel_a = dir.0.join("panel_a");
        let panel_b = dir.0.join("panel_b");
        fs::create_dir(&panel_a).unwrap();
        fs::create_dir(&panel_b).unwrap();
        fs::write(panel_a.join("brightness"), "0\n").unwrap();
        fs::write(panel_b.join("brightness"), "0\n").unwrap();

        let mut cached = None;
        write_backlight_cached(&mut cached, &panel_a, 12).unwrap();
        let first_fd = cached.as_ref().unwrap().1.as_raw_fd();
        assert_eq!(read_u32(&panel_a.join("brightness")).unwrap(), 12);

        // Consecutive writes to the same panel reuse the open descriptor.
        write_backlight_cached(&mut cached, &panel_a, 120).unwrap();
        assert_eq!(cached.as_ref().unwrap().1.as_raw_fd(), first_fd);
        assert_eq!(read_u32(&panel_a.join("brightness")).unwrap(), 120);

        // Switching paths replaces the cached handle cleanly.
        write_backlight_cached(&mut cached, &panel_b, 80).unwrap();
        assert_eq!(cached.as_ref().unwrap().0, panel_b);
        assert_eq!(read_u32(&panel_b.join("brightness")).unwrap(), 80);

        // Missing attribute is never recreated.
        let missing = dir.0.join("missing");
        fs::create_dir(&missing).unwrap();
        let err = write_backlight_cached(&mut cached, &missing, 50).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(cached.is_none());
        assert!(!missing.join("brightness").exists());
    }
}
