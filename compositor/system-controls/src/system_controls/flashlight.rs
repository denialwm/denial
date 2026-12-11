use super::*;

const LEDS_ROOT: &str = "/sys/class/leds";
const DEFAULT_FLASHLIGHT_LEVEL: f64 = 0.5;
const MIN_FLASHLIGHT_LEVEL: f64 = 0.01;

#[derive(Clone, Debug, Eq, PartialEq)]
struct FlashlightDevice {
    name: String,
    path: PathBuf,
    max_brightness: u32,
}

struct FlashlightController {
    leds_root: PathBuf,
    devices: Vec<FlashlightDevice>,
    remembered_level: f64,
    on: bool,
    we_enabled: bool,
    logind: Option<zbus::blocking::Connection>,
    failure_latched: bool,
}

impl FlashlightController {
    fn new(leds_root: impl Into<PathBuf>) -> Self {
        let leds_root = leds_root.into();
        let devices = discover_flashlights(&leds_root);
        let mut controller = Self {
            leds_root,
            devices,
            remembered_level: DEFAULT_FLASHLIGHT_LEVEL,
            on: false,
            we_enabled: false,
            logind: None,
            failure_latched: false,
        };
        controller.refresh_from_sysfs();
        controller
    }

    fn available(&self) -> bool {
        !self.devices.is_empty()
    }

    fn state(&self) -> SystemControlEvent {
        SystemControlEvent::FlashlightState {
            available: self.available(),
            on: self.available() && self.on,
            level: self.remembered_level.clamp(MIN_FLASHLIGHT_LEVEL, 1.0),
        }
    }

    fn read(&mut self, events: &SystemControlEventSender) {
        if self.devices.is_empty() {
            self.devices = discover_flashlights(&self.leds_root);
        }
        self.refresh_from_sysfs();
        events.try_send(self.state());
    }

    fn set(&mut self, on: bool, level: Option<f64>, events: &SystemControlEventSender) {
        if self.devices.is_empty() {
            self.devices = discover_flashlights(&self.leds_root);
        }
        if let Some(level) = level {
            self.remembered_level = level.clamp(MIN_FLASHLIGHT_LEVEL, 1.0);
        }
        if self.devices.is_empty() {
            self.on = false;
            self.we_enabled = false;
            events.try_send(self.state());
            return;
        }
        match self.apply(on, self.remembered_level) {
            Ok(()) => {
                self.on = on;
                self.we_enabled = on;
                self.failure_latched = false;
            }
            Err(error) => {
                if !self.failure_latched {
                    warn!(%error, "could not set flashlight");
                    self.failure_latched = true;
                }
                self.refresh_from_sysfs();
            }
        }
        events.try_send(self.state());
    }

    fn toggle(&mut self, events: &SystemControlEventSender) {
        if self.devices.is_empty() {
            self.devices = discover_flashlights(&self.leds_root);
        }
        self.refresh_from_sysfs();
        let next_on = !self.on;
        self.set(next_on, None, events);
    }

    fn shutdown(&mut self) {
        if self.we_enabled && !self.devices.is_empty() {
            if let Err(error) = self.apply(false, self.remembered_level) {
                warn!(%error, "could not turn off flashlight on shutdown");
            }
            self.on = false;
            self.we_enabled = false;
        }
    }

    fn refresh_from_sysfs(&mut self) {
        if self.devices.is_empty() {
            self.on = false;
            return;
        }
        let mut lit_sum = 0.0f64;
        let mut lit_count = 0u32;
        for device in &self.devices {
            let Ok(raw) = read_u32(&device.path.join("brightness")) else {
                continue;
            };
            if raw > 0 {
                let fraction = f64::from(raw.min(device.max_brightness))
                    / f64::from(device.max_brightness);
                lit_sum += fraction;
                lit_count += 1;
            }
        }
        if lit_count > 0 {
            self.on = true;
            self.remembered_level =
                (lit_sum / f64::from(lit_count)).clamp(MIN_FLASHLIGHT_LEVEL, 1.0);
        } else {
            self.on = false;
        }
    }

    fn apply(&mut self, on: bool, level: f64) -> Result<(), String> {
        let clamped = level.clamp(MIN_FLASHLIGHT_LEVEL, 1.0);
        let devices = self.devices.clone();
        let mut first_error: Option<String> = None;
        let mut succeeded = 0usize;
        for device in &devices {
            let value = if on {
                ((clamped * f64::from(device.max_brightness)).round() as u32)
                    .clamp(1, device.max_brightness)
            } else {
                0
            };
            match self.write_device(device, value) {
                Ok(()) => succeeded += 1,
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if succeeded == 0 {
            if let Some(error) = first_error {
                return Err(error);
            }
        }
        Ok(())
    }

    fn write_device(&mut self, device: &FlashlightDevice, value: u32) -> Result<(), String> {
        match write_led_brightness(&device.path, value) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(error) => {
                return Err(format!(
                    "kernel LED write failed for {}: {error}",
                    device.name
                ));
            }
        }
        self.set_brightness_via_logind(&device.name, value)
    }

    fn set_brightness_via_logind(&mut self, name: &str, value: u32) -> Result<(), String> {
        if self.logind.is_none() {
            let connection = zbus::blocking::Connection::system()
                .map_err(|error| format!("could not connect to system D-Bus: {error}"))?;
            self.logind = Some(connection);
        }
        let connection = self
            .logind
            .as_ref()
            .expect("logind connection initialized above");
        let proxy = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(connection)
            .destination("org.freedesktop.login1")
            .and_then(|builder| builder.path("/org/freedesktop/login1/session/auto"))
            .and_then(|builder| builder.interface("org.freedesktop.login1.Session"))
            .and_then(|builder| {
                builder
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
            })
            .map_err(|error| format!("could not open logind session: {error}"))?;
        let _: () = proxy
            .call("SetBrightness", &("leds", name, value))
            .map_err(|error| format!("logind SetBrightness failed for {name}: {error}"))?;
        Ok(())
    }
}

pub(super) fn run_flashlight_worker(
    receiver: Receiver<FlashlightCommand>,
    events: SystemControlEventSender,
) {
    let mut controller = FlashlightController::new(LEDS_ROOT);
    while let Ok(command) = receiver.recv() {
        match command {
            FlashlightCommand::Read => controller.read(&events),
            FlashlightCommand::Set { on, level } => controller.set(on, level, &events),
            FlashlightCommand::Toggle => controller.toggle(&events),
            FlashlightCommand::Stop => {
                controller.shutdown();
                break;
            }
        }
    }
}

fn discover_flashlights(leds_root: &Path) -> Vec<FlashlightDevice> {
    let Ok(entries) = fs::read_dir(leds_root) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if !is_flashlight_led(&name, &path) {
            continue;
        }
        if !path.join("brightness").exists() {
            continue;
        }
        let Ok(max_brightness) = read_u32(&path.join("max_brightness")) else {
            continue;
        };
        if max_brightness == 0 {
            continue;
        }
        devices.push(FlashlightDevice {
            name,
            path,
            max_brightness,
        });
    }
    devices.sort_by(|left, right| left.name.cmp(&right.name));
    devices
}

fn is_flashlight_led(name: &str, path: &Path) -> bool {
    if name.is_empty() || name.starts_with('.') || path.join("multi_intensity").exists() {
        return false;
    }
    if path.join("flash_strobe").exists() {
        return true;
    }
    let function = name.rsplit(':').next().unwrap_or(name);
    let lower = function.to_ascii_lowercase();
    lower.starts_with("flash") || lower.starts_with("torch")
}

fn write_led_brightness(path: &Path, value: u32) -> io::Result<()> {
    // Never create a replacement if the kernel device disappeared.
    let mut attribute = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path.join("brightness"))?;
    io::Write::write_all(&mut attribute, format!("{value}\n").as_bytes())
}

fn read_u32(path: &Path) -> Result<u32, String> {
    fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?
        .trim()
        .parse::<u32>()
        .map_err(|error| format!("invalid integer in {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "denial-flashlight-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn create_led(root: &Path, name: &str, max: u32, brightness: u32, strobe: bool, multi: bool) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("max_brightness"), format!("{max}\n")).unwrap();
        fs::write(dir.join("brightness"), format!("{brightness}\n")).unwrap();
        if strobe {
            fs::write(dir.join("flash_strobe"), "0\n").unwrap();
        }
        if multi {
            fs::write(dir.join("multi_intensity"), "0 0 0\n").unwrap();
        }
    }

    fn read_brightness(root: &Path, name: &str) -> u32 {
        fs::read_to_string(root.join(name).join("brightness"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn test_channel() -> (SystemControlEventSender, Receiver<SystemControlEvent>) {
        let (tx, rx) = mpsc::sync_channel(16);
        let pending = Arc::new(AtomicBool::new(false));
        (SystemControlEventSender::new(tx, pending), rx)
    }

    #[test]
    fn discovery_filters_flash_and_torch_leds_only() {
        let root = temp_root("discover");
        create_led(&root, "rgb:logo", 255, 0, false, true);
        create_led(&root, "serial0-0::kbd_backlight", 100, 0, false, false);
        create_led(&root, "yellow:flash-0", 255, 0, true, false);
        create_led(&root, "white:flash-1", 255, 0, true, false);
        create_led(&root, "led:torch_0", 100, 0, false, false);

        let devices = discover_flashlights(&root);
        let names: Vec<&str> = devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["led:torch_0", "white:flash-1", "yellow:flash-0"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn toggle_levels_and_shutdown_drive_all_flash_leds() {
        let root = temp_root("control");
        create_led(&root, "yellow:flash-0", 255, 0, true, false);
        create_led(&root, "white:flash-1", 255, 0, true, false);
        let (tx, rx) = test_channel();
        let mut controller = FlashlightController::new(&root);

        controller.read(&tx);
        assert_eq!(
            rx.recv().unwrap(),
            SystemControlEvent::FlashlightState {
                available: true,
                on: false,
                level: 0.5,
            }
        );

        controller.toggle(&tx);
        assert_eq!(
            rx.recv().unwrap(),
            SystemControlEvent::FlashlightState {
                available: true,
                on: true,
                level: 0.5,
            }
        );
        assert_eq!(read_brightness(&root, "yellow:flash-0"), 128);
        assert_eq!(read_brightness(&root, "white:flash-1"), 128);

        controller.set(true, Some(0.2), &tx);
        assert_eq!(
            rx.recv().unwrap(),
            SystemControlEvent::FlashlightState {
                available: true,
                on: true,
                level: 0.2,
            }
        );
        assert_eq!(read_brightness(&root, "yellow:flash-0"), 51);
        assert_eq!(read_brightness(&root, "white:flash-1"), 51);

        // Toggle off preserves the remembered brightness level.
        controller.toggle(&tx);
        assert_eq!(
            rx.recv().unwrap(),
            SystemControlEvent::FlashlightState {
                available: true,
                on: false,
                level: 0.2,
            }
        );
        assert_eq!(read_brightness(&root, "yellow:flash-0"), 0);
        assert_eq!(read_brightness(&root, "white:flash-1"), 0);

        // Toggle back on restores 20%.
        controller.toggle(&tx);
        let _ = rx.recv().unwrap();
        assert_eq!(read_brightness(&root, "yellow:flash-0"), 51);
        assert_eq!(read_brightness(&root, "white:flash-1"), 51);

        // Shutdown turns off a torch that deniald enabled.
        controller.shutdown();
        assert_eq!(read_brightness(&root, "yellow:flash-0"), 0);
        assert_eq!(read_brightness(&root, "white:flash-1"), 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unavailable_when_no_flash_leds_exist() {
        let root = temp_root("empty");
        create_led(&root, "rgb:logo", 255, 0, false, true);
        let (tx, rx) = test_channel();
        let mut controller = FlashlightController::new(&root);
        controller.read(&tx);
        assert_eq!(
            rx.recv().unwrap(),
            SystemControlEvent::FlashlightState {
                available: false,
                on: false,
                level: 0.5,
            }
        );
        let _ = fs::remove_dir_all(&root);
    }
}
