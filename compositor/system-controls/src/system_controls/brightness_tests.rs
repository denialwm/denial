use super::*;
use std::os::unix::fs::symlink;
use std::sync::atomic::AtomicUsize;

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

struct SysfsFixture(PathBuf);

impl SysfsFixture {
    fn new() -> Self {
        let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "denial-brightness-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        for directory in ["drm", "backlight", "devices"] {
            fs::create_dir(root.join(directory)).unwrap();
        }
        Self(root)
    }

    fn connector(&self, name: &str, status: &str, device: &str, modern: bool) -> PathBuf {
        let path = self.0.join("drm").join(name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("status"), status).unwrap();
        if modern {
            fs::write(path.join("connector_id"), "42\n").unwrap();
        }
        self.device_link(&path, device);
        path
    }

    fn backlight(&self, name: &str, device: &str, kind: &str) {
        let path = self.0.join("backlight").join(name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("max_brightness"), "100\n").unwrap();
        fs::write(path.join("type"), kind).unwrap();
        self.device_link(&path, device);
    }

    fn device_link(&self, path: &Path, device: &str) {
        let target = self.0.join("devices").join(device);
        fs::create_dir_all(&target).unwrap();
        symlink(target, path.join("device")).unwrap();
    }

    fn backlights(&self) -> HashMap<String, BacklightDevice> {
        discover_backlights(&self.0.join("backlight"), &self.0.join("drm"))
    }
}

impl Drop for SysfsFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn legacy_internal_connector_types_discover_standard_backlights() {
    for connector in ["DSI-1", "eDP-1", "LVDS-1"] {
        let fixture = SysfsFixture::new();
        fixture.connector(
            &format!("card0-{connector}"),
            "connected\n",
            "display",
            false,
        );
        fixture.backlight("panel", "separate-pwm-provider", "raw\n");
        let displays = fixture.backlights();
        assert_eq!(displays.len(), 1);
        assert_eq!(displays[connector].name, "panel");
    }
}

#[test]
fn modern_and_legacy_connectors_keep_their_own_backlights() {
    let fixture = SysfsFixture::new();
    fixture.connector("card0-eDP-1", "connected", "gpu0", true);
    fixture.connector("card1-DSI-1", "connected", "gpu1", false);
    fixture.backlight("laptop", "gpu0/panel", "raw");
    fixture.backlight("tablet", "gpu1/panel", "raw");
    let displays = fixture.backlights();
    assert_eq!(displays.len(), 2);
    assert_eq!(displays["eDP-1"].name, "laptop");
    assert_eq!(displays["DSI-1"].name, "tablet");
}

#[test]
fn disconnected_and_external_connectors_do_not_claim_backlights() {
    for modern in [false, true] {
        let fixture = SysfsFixture::new();
        fixture.connector("card0-eDP-1", "disconnected", "gpu", modern);
        fixture.connector("card0-HDMI-A-1", "connected", "gpu", modern);
        fixture.backlight("panel", "gpu/panel", "raw");
        assert!(fixture.backlights().is_empty());
    }
}

#[test]
fn legacy_discovery_keeps_backlight_priority_and_ambiguity_checks() {
    let fixture = SysfsFixture::new();
    fixture.connector("card0-eDP-1", "connected", "gpu", false);
    fixture.backlight("firmware", "gpu/panel", "firmware");
    fixture.backlight("native", "gpu/panel", "raw");
    assert_eq!(fixture.backlights()["eDP-1"].name, "native");
    fixture.backlight("other-native", "gpu/panel", "raw");
    assert!(fixture.backlights().is_empty());
}

#[test]
fn unrelated_multiple_backlights_remain_unclaimed() {
    for modern in [false, true] {
        let fixture = SysfsFixture::new();
        fixture.connector("card0-DSI-1", "connected", "display", modern);
        fixture.backlight("first", "first-pwm", "raw");
        fixture.backlight("second", "second-pwm", "raw");
        assert!(fixture.backlights().is_empty());
    }
}

#[test]
fn ddc_discovery_preserves_bus_and_edid_for_both_sysfs_layouts() {
    let fixture = SysfsFixture::new();
    for (name, modern, bus) in [("card0-DP-1", true, 7), ("card1-HDMI-A-1", false, 8)] {
        let connector = fixture.connector(name, "connected", "gpu", modern);
        let i2c = fixture.0.join(format!("i2c-{bus}"));
        fs::create_dir(&i2c).unwrap();
        symlink(i2c, connector.join("ddc")).unwrap();
        fs::write(connector.join("edid"), [bus as u8; 256]).unwrap();
    }
    for name in ["card0", "renderD128"] {
        fs::create_dir(fixture.0.join("drm").join(name)).unwrap();
    }
    let identities = drm_connector_identities(&fixture.0.join("drm"));
    assert_eq!(identities.len(), 2);
    for (name, bus) in [("DP-1", 7), ("HDMI-A-1", 8)] {
        let identity = identities.iter().find(|item| item.name == name).unwrap();
        assert_eq!(identity.i2c_bus, Some(bus));
        assert_eq!(identity.edid, Some([bus as u8; 128]));
    }
}

#[test]
fn writable_kernel_backlight_needs_no_logind_request() {
    let fixture = SysfsFixture::new();
    fixture.connector("card0-DSI-1", "connected", "display", false);
    fixture.backlight("panel", "display/panel", "raw");
    let display = fixture.backlights().remove("DSI-1").unwrap();
    fs::write(display.path.join("brightness"), "100\n").unwrap();
    write_backlight_value(&display.path, 35).unwrap();
    assert_eq!(read_u32(&display.path.join("brightness")).unwrap(), 35);
    assert_eq!(read_u32(&display.path.join("max_brightness")).unwrap(), 100);
}

#[test]
fn removed_backlight_attribute_is_not_recreated() {
    let fixture = SysfsFixture::new();
    let panel = fixture.0.join("backlight");
    let error = write_backlight_value(&panel, 35).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(!panel.join("brightness").exists());
}

#[test]
fn brightness_attribute_receives_one_complete_numeric_write() {
    #[derive(Default)]
    struct SysfsAttribute(Vec<u32>);
    impl io::Write for SysfsAttribute {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let value = std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            self.0.push(value);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    for value in [0, 41, 205, 2047, 4095] {
        let mut attribute = SysfsAttribute::default();
        write_backlight_attribute(&mut attribute, value).unwrap();
        assert_eq!(attribute.0, [value]);
    }
}

#[test]
fn fallback_provider_is_not_queried_for_backlight_controlled_outputs() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    struct FixedProvider {
        connector: &'static str,
        level: f64,
        probed: Arc<AtomicBool>,
    }
    impl BrightnessProvider for FixedProvider {
        fn name(&self) -> &'static str {
            "test"
        }
        fn controls(&mut self, connector: &str) -> bool {
            self.probed.store(true, Ordering::Relaxed);
            connector == self.connector
        }
        fn read(&mut self, _connector: &str) -> Result<f64, String> {
            Ok(self.level)
        }
        fn set(&mut self, _connector: &str, level: f64) -> Result<(), String> {
            self.level = level;
            Ok(())
        }
    }

    let backlight_probed = Arc::new(AtomicBool::new(false));
    let ddc_probed = Arc::new(AtomicBool::new(false));
    let mut providers = BrightnessProviders {
        light: HashMap::new(),
        providers: vec![
            Box::new(FixedProvider {
                connector: "DSI-1",
                level: 0.5,
                probed: Arc::clone(&backlight_probed),
            }),
            Box::new(FixedProvider {
                connector: "DP-1",
                level: 0.7,
                probed: Arc::clone(&ddc_probed),
            }),
        ],
        desired: HashMap::new(),
        failure_latched: HashMap::new(),
        dimmed: HashMap::new(),
    };
    let (tx, _rx) = std::sync::mpsc::sync_channel(8);
    let events = SystemControlEventSender::new(tx, Arc::new(AtomicBool::new(false)));

    providers.read("DSI-1", 1, &events);
    providers.set("DSI-1", 1, 0.8, &events);
    assert!(backlight_probed.load(Ordering::Relaxed));
    assert!(!ddc_probed.load(Ordering::Relaxed));

    providers.read("DP-1", 2, &events);
    assert!(ddc_probed.load(Ordering::Relaxed));
}

#[test]
fn light_levels_rise_with_the_light() {
    let mut last = 0.0;
    for lux in [
        0.0, 1.0, 10.0, 60.0, 300.0, 2_000.0, 9_000.0, 10_000.0, 80_000.0,
    ] {
        let level = level_in_light(lux);
        assert!(level >= last, "{lux} lux: {level} < {last}");
        last = level;
    }
    assert!((level_in_light(200.0) - 0.32).abs() < 1e-9);
    assert_eq!(last, 1.0);
}

#[test]
fn the_users_level_carries_into_other_light() {
    let mut light = FollowedLight {
        lux: 200.0,
        preference: 1.0,
    };
    light.prefer(0.48);
    assert!((light.level() - 0.48).abs() < 1e-9);
    light.lux = 50.0;
    assert!((light.level() - 0.27).abs() < 1e-9);
    light.lux = 50_000.0;
    assert_eq!(light.level(), 1.0);
}
