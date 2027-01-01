use super::*;
use std::os::unix::fs::symlink;

struct TemporaryDirectory(PathBuf);

impl TemporaryDirectory {
    fn new(label: &str) -> Self {
        let sequence = SETTINGS_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("denial-{label}-{}-{sequence}", std::process::id()));
        fs::create_dir(&path).expect("create temporary directory");
        Self(path)
    }

    fn settings_path(&self) -> PathBuf {
        self.0.join("denial/settings.json")
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn shell_document(value: Value) -> String {
    let mut document = value
        .as_object()
        .cloned()
        .expect("test shell document must be an object");
    if let Some(appearance) = document
        .get_mut("appearance")
        .and_then(Value::as_object_mut)
    {
        appearance
            .entry("allowClientCursorSurfaces")
            .or_insert(Value::Bool(true));
        appearance
            .entry("cursorSize")
            .or_insert(Value::from(DEFAULT_CURSOR_SIZE));
    }
    let layout = document
        .entry("layout")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("test shell layout must be an object");
    layout
        .entry("scrollingLayoutPreserveSwapSizes")
        .or_insert(Value::Bool(true));
    layout
        .entry("windowLayout")
        .or_insert_with(|| Value::String("stacking".to_owned()));
    layout
        .entry("scrollingLayoutWheelSpeed")
        .or_insert(Value::from(DEFAULT_SCROLLING_LAYOUT_WHEEL_SPEED));
    layout
        .entry("scrollingLayoutWheelUpDirection")
        .or_insert_with(|| Value::String("left".to_owned()));
    layout
        .entry("workspacesEnabled")
        .or_insert(Value::Bool(false));
    layout
        .entry("workspaceCount")
        .or_insert(Value::from(DEFAULT_WORKSPACE_COUNT));
    layout
        .entry("workspaceSwitchingOrientation")
        .or_insert_with(|| Value::String("horizontal".to_owned()));
    document.insert("version".to_owned(), Value::from(SETTINGS_SCHEMA_VERSION));
    serde_json::to_string(&document).expect("test shell document serializes")
}

#[test]
fn migrates_idle_timeouts_from_minutes_to_seconds() {
    let temporary = TemporaryDirectory::new("settings-idle-seconds");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        br#"{"version":29,"power":{"idleDpmsEnabled":true,"idleDpmsTimeoutMinutes":2,"idleLockTimeoutMinutes":16}}"#,
    )
    .unwrap();

    let manager = SettingsManager::load_path(path).unwrap();
    let document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    let power = document["power"].as_object().unwrap();
    assert_eq!(power["idleDpmsTimeoutSeconds"], 120);
    assert_eq!(power["idleLockTimeoutSeconds"], 960);
    assert_eq!(power["idleDpmsEnabled"], true);
    assert!(!power.contains_key("idleDpmsTimeoutMinutes"));
    assert!(!power.contains_key("idleLockTimeoutMinutes"));
    assert!(!power.contains_key("idleSuspendTimeoutSeconds"));
}

#[test]
fn migrates_existing_shell_document_without_losing_sections() {
    let temporary = TemporaryDirectory::new("settings-migrate");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, br#"{"version":7,"appearance":{"windowRadius":31}}"#).unwrap();

    let manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(manager.revision(), 1);
    assert_eq!(manager.keyboard(), &KeyboardSettings::default());
    assert_eq!(manager.mouse(), &MouseSettings::default());
    assert_eq!(manager.touchpad(), &TouchpadSettings::default());
    let document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    assert_eq!(document["version"], SETTINGS_SCHEMA_VERSION);
    assert_eq!(document["appearance"]["windowRadius"], 31);
    assert_eq!(
        document["appearance"]["colorSchemePreference"],
        "preferDark"
    );
    assert_eq!(document["appearance"]["allowClientCursorSurfaces"], true);
    assert_eq!(document["appearance"]["cursorSize"], DEFAULT_CURSOR_SIZE);
    assert_eq!(document["layout"]["windowLayout"], "stacking");
    assert_eq!(document["layout"]["scrollingLayoutPreserveSwapSizes"], true);
    assert_eq!(
        document["layout"]["scrollingLayoutWheelSpeed"],
        DEFAULT_SCROLLING_LAYOUT_WHEEL_SPEED
    );
    assert_eq!(
        document["layout"]["scrollingLayoutWheelUpDirection"],
        "left"
    );
    assert_eq!(document["layout"]["workspacesEnabled"], true);
    assert_eq!(document["layout"]["workspaceCount"], 4);
    assert_eq!(
        document["layout"]["workspaceSwitchingOrientation"],
        "horizontal"
    );
    assert_eq!(manager.workspace_settings(), WorkspaceSettings::default());
    assert_eq!(manager.window_layout_kind(), WindowLayoutKind::Stacking);
    assert!(manager.allow_client_cursor_surfaces());
    assert_eq!(
        manager.theme_snapshot(),
        DesktopThemeSnapshot::new(manager.revision(), DesktopColorSchemePreference::PreferDark,)
    );
    assert!(document.get("keyboard").is_some());
    assert!(document.get("mouse").is_some());
    assert!(document.get("touchpad").is_some());
    assert_eq!(
        document["applicationEnvironment"],
        serde_json::json!({"default": {}, "applications": {}})
    );
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn malformed_document_is_never_overwritten_during_startup() {
    let temporary = TemporaryDirectory::new("settings-malformed");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let malformed = b"{ this is not settings JSON\n";
    fs::write(&path, malformed).unwrap();

    let manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(manager.keyboard(), &KeyboardSettings::default());
    assert_eq!(manager.mouse(), &MouseSettings::default());
    assert_eq!(manager.touchpad(), &TouchpadSettings::default());
    assert_eq!(fs::read(path).unwrap(), malformed);
}

#[test]
fn shell_update_preserves_native_keyboard_and_checks_revision() {
    let temporary = TemporaryDirectory::new("settings-shell-update");
    let mut manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    let configured = KeyboardSettings {
        layouts: vec![KeyboardLayout {
            layout: "de".to_owned(),
            variant: "nodeadkeys".to_owned(),
        }],
        options: vec!["compose:menu".to_owned()],
        repeat_delay_ms: 450,
        repeat_rate_hz: 30,
    };
    let update = manager
        .prepare_keyboard_update(manager.revision(), configured.clone())
        .unwrap();
    manager.commit(update).unwrap();
    let configured_mouse = MouseSettings {
        speed: 0.35,
        acceleration_enabled: false,
        natural_scroll_enabled: true,
    };
    let update = manager
        .prepare_mouse_update(manager.revision(), configured_mouse.clone())
        .unwrap();
    manager.commit(update).unwrap();
    let old_revision = manager.revision();
    let shell_update = shell_document(serde_json::json!({
        "appearance": {
            "colorSchemePreference": "preferLight",
            "allowClientCursorSurfaces": false,
            "cursorSize": 48
        },
        "applicationEnvironment": {
            "default": {"MOZ_ENABLE_WAYLAND": "1", "DISPLAY": null},
            "applications": {
                "org.mozilla.firefox.desktop": {"MOZ_ENABLE_WAYLAND": "0"}
            }
        },
        "revision": 999,
        "keyboard": {"layouts": []},
        "mouse": {"speed": -0.8},
        "touchpad": {"tapToClickEnabled": false},
        "power": {"idleDpmsEnabled": false}
    }));
    let update = manager
        .prepare_shell_update(old_revision, &shell_update)
        .unwrap();
    manager.commit(update).unwrap();
    assert_eq!(manager.keyboard(), &configured);
    assert_eq!(manager.mouse(), &configured_mouse);
    assert_eq!(manager.revision(), old_revision + 1);
    assert_eq!(manager.cursor_size(), 48);
    let document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    assert_eq!(
        document["applicationEnvironment"]["default"]["MOZ_ENABLE_WAYLAND"],
        "1"
    );
    assert_eq!(
        document["applicationEnvironment"]["default"]["DISPLAY"],
        Value::Null
    );
    assert_eq!(
        document["applicationEnvironment"]["applications"]["org.mozilla.firefox.desktop"]["MOZ_ENABLE_WAYLAND"],
        "0"
    );
    assert_eq!(
        manager.theme_snapshot().configured_preference,
        DesktopColorSchemePreference::PreferLight
    );
    assert!(!manager.allow_client_cursor_surfaces());
    let stale_update = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferDark"}
    }));
    assert!(matches!(
        manager.prepare_shell_update(old_revision, &stale_update),
        Err(SettingsError::Revision { .. })
    ));
}

#[test]
fn apps_scale_defaults_to_the_screen_and_rejects_out_of_range_values() {
    let temporary = TemporaryDirectory::new("settings-apps-scale");
    let mut manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    assert_eq!(manager.apps_scale(), 1.0);
    let with_scale = |scale: f64| {
        shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "apps": {"scale": scale}
        }))
    };
    for scale in [0.5, 3.5] {
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &with_scale(scale)),
            Err(SettingsError::Document(message)) if message.starts_with("apps.scale")
        ));
    }
    let document = with_scale(2.0);
    let update = manager
        .prepare_shell_update(manager.revision(), &document)
        .unwrap();
    manager.commit(update).unwrap();
    assert_eq!(manager.apps_scale(), 2.0);
}

#[test]
fn shell_update_keeps_a_missing_color_scheme_and_rejects_an_unknown_one() {
    let temporary = TemporaryDirectory::new("settings-color-scheme");
    let mut manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    for document in [
        shell_document(serde_json::json!({})),
        shell_document(serde_json::json!({"appearance": {}})),
    ] {
        let prepared = manager
            .prepare_shell_update(manager.revision(), &document)
            .unwrap();
        manager.commit(prepared).unwrap();
        assert_eq!(
            manager.theme_snapshot().configured_preference,
            DesktopColorSchemePreference::PreferDark
        );
    }
    let document = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "automatic"}
    }));
    assert!(matches!(
        manager.prepare_shell_update(manager.revision(), &document),
        Err(SettingsError::Document(_))
    ));
}

#[test]
fn window_layout_is_validated_and_persisted() {
    let temporary = TemporaryDirectory::new("settings-window-layout");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let update = manager
        .prepare_shell_update(
            manager.revision(),
            &shell_document(serde_json::json!({
                "appearance": {"colorSchemePreference": "preferDark"},
                "layout": {"windowLayout": "dwindle"}
            })),
        )
        .unwrap();
    manager.commit(update).unwrap();

    assert_eq!(manager.window_layout_kind(), WindowLayoutKind::Dwindle);
    assert_eq!(
        SettingsManager::load_path(path)
            .unwrap()
            .window_layout_kind(),
        WindowLayoutKind::Dwindle
    );

    let update = manager
        .prepare_shell_update(
            manager.revision(),
            &shell_document(serde_json::json!({
                "appearance": {"colorSchemePreference": "preferDark"},
                "layout": {"windowLayout": "scrolling"}
            })),
        )
        .unwrap();
    manager.commit(update).unwrap();
    assert_eq!(manager.window_layout_kind(), WindowLayoutKind::Scrolling);

    for window_layout in [Value::String("columns".to_owned()), Value::Bool(true)] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "layout": {"windowLayout": window_layout}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

#[test]
fn scrolling_layout_wheel_settings_are_validated_and_persisted() {
    let temporary = TemporaryDirectory::new("settings-scrolling-layout-wheel");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let update = manager
        .prepare_shell_update(
            manager.revision(),
            &shell_document(serde_json::json!({
                "appearance": {"colorSchemePreference": "preferDark"},
                "layout": {
                    "scrollingLayoutWheelSpeed": 2.25,
                    "scrollingLayoutWheelUpDirection": "right"
                }
            })),
        )
        .unwrap();
    manager.commit(update).unwrap();

    let configured = ScrollingLayoutWheelSettings {
        speed: 2.25,
        up_direction: ScrollingLayoutWheelUpDirection::Right,
    };
    assert_eq!(manager.scrolling_layout_wheel_settings(), configured);
    assert_eq!(
        SettingsManager::load_path(path)
            .unwrap()
            .scrolling_layout_wheel_settings(),
        configured
    );

    for speed in [0.249, 4.001] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "layout": {"scrollingLayoutWheelSpeed": speed}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
    let invalid_direction = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferDark"},
        "layout": {"scrollingLayoutWheelUpDirection": "up"}
    }));
    assert!(matches!(
        manager.prepare_shell_update(manager.revision(), &invalid_direction),
        Err(SettingsError::Document(_))
    ));
}

#[test]
fn touchpad_update_is_persistent_and_revisioned() {
    let temporary = TemporaryDirectory::new("settings-touchpad-update");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let configured = TouchpadSettings {
        tap_to_click_enabled: false,
        natural_scroll_enabled: true,
        scroll_speed_factor: 2.5,
        scrolling_layout_swipe_speed_factor: 1.75,
    };
    let old_revision = manager.revision();
    let update = manager
        .prepare_touchpad_update(old_revision, configured.clone())
        .unwrap();
    manager.commit(update).unwrap();

    assert_eq!(manager.revision(), old_revision + 1);
    assert_eq!(manager.touchpad(), &configured);
    let reloaded = SettingsManager::load_path(path).unwrap();
    assert_eq!(reloaded.revision(), old_revision + 1);
    assert_eq!(reloaded.touchpad(), &configured);
}

#[test]
fn display_color_is_saved_and_kept_from_shell_updates() {
    use super::super::color_grade::Grade;
    use super::super::output_color::{HdrMode, SignalPrimaries};
    let temporary = TemporaryDirectory::new("settings-color-update");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(manager.color(), &ColorSettings::default());
    let hdr = HdrMode {
        white: 150.0,
        primaries: SignalPrimaries::Srgb,
    };
    let color = manager
        .color()
        .clone()
        .with(ColorChange::Correction(false))
        .with(ColorChange::DesktopLut(Some("/luts/deep.cube".into())))
        .with(ColorChange::AppLut(
            "chromium".to_owned(),
            Some("/luts/warm.cube".into()),
        ))
        .with(ColorChange::Hdr("DP-4".to_owned(), Some(hdr)))
        .with(ColorChange::DesktopGrade(Some(Grade {
            exposure: 0.5,
            lift: [0.0, 0.0, 0.05],
            ..Grade::default()
        })))
        .with(ColorChange::AppGrade(
            "chromium".to_owned(),
            Some(Grade {
                saturation: 0.3,
                ..Grade::default()
            }),
        ));
    let update = manager
        .prepare_color_update(manager.revision(), color.clone())
        .unwrap();
    manager.commit(update).unwrap();
    let shell_update = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferDark"},
        "color": {"correction": true}
    }));
    let update = manager
        .prepare_shell_update(manager.revision(), &shell_update)
        .unwrap();
    manager.commit(update).unwrap();
    assert_eq!(manager.color(), &color);

    let reloaded = SettingsManager::load_path(path).unwrap();
    assert_eq!(reloaded.color(), &color);
    assert_eq!(reloaded.color().hdr["DP-4"], hdr);
    let cleared = color
        .with(ColorChange::DesktopLut(None))
        .with(ColorChange::Hdr("DP-4".to_owned(), None))
        .with(ColorChange::AppGrade("chromium".to_owned(), None));
    assert_eq!(cleared.desktop_lut, None);
    assert!(cleared.app_grades.is_empty());
    assert!(cleared.hdr.is_empty());
}

#[test]
fn rejects_relative_luts_and_out_of_range_color() {
    use super::super::output_color::HdrMode;
    let temporary = TemporaryDirectory::new("settings-color-validate");
    let manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    let relative = ColorSettings::default().with(ColorChange::DesktopLut(Some("deep.cube".into())));
    assert!(
        manager
            .prepare_color_update(manager.revision(), relative)
            .is_err()
    );
    let bright = ColorSettings::default().with(ColorChange::Hdr(
        "DP-4".to_owned(),
        Some(HdrMode {
            white: 5000.0,
            primaries: Default::default(),
        }),
    ));
    assert!(
        manager
            .prepare_color_update(manager.revision(), bright)
            .is_err()
    );
    let wild = ColorSettings::default().with(ColorChange::DesktopGrade(Some(
        super::super::color_grade::Grade {
            exposure: 40.0,
            ..Default::default()
        },
    )));
    assert!(
        manager
            .prepare_color_update(manager.revision(), wild)
            .is_err()
    );
}

#[test]
fn rejects_touchpad_scroll_speed_outside_supported_range() {
    let temporary = TemporaryDirectory::new("settings-touchpad-scroll-speed");
    let manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    for scroll_speed_factor in [0.049, 5.001, f64::NAN] {
        let configured = TouchpadSettings {
            scroll_speed_factor,
            ..TouchpadSettings::default()
        };
        assert!(matches!(
            manager.prepare_touchpad_update(manager.revision(), configured),
            Err(SettingsError::Touchpad(_))
        ));
    }
}

#[test]
fn rejects_touchpad_scrolling_layout_swipe_speed_outside_supported_range() {
    let temporary = TemporaryDirectory::new("settings-touchpad-scrolling-layout-swipe-speed");
    let manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    for scrolling_layout_swipe_speed_factor in [0.249, 4.001, f64::NAN] {
        let configured = TouchpadSettings {
            scrolling_layout_swipe_speed_factor,
            ..TouchpadSettings::default()
        };
        assert!(matches!(
            manager.prepare_touchpad_update(manager.revision(), configured),
            Err(SettingsError::Touchpad(_))
        ));
    }
}

#[test]
fn mouse_update_is_persistent_and_revisioned() {
    let temporary = TemporaryDirectory::new("settings-mouse-update");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let configured = MouseSettings {
        speed: 0.55,
        acceleration_enabled: false,
        natural_scroll_enabled: true,
    };
    let old_revision = manager.revision();
    let update = manager
        .prepare_mouse_update(old_revision, configured.clone())
        .unwrap();
    manager.commit(update).unwrap();

    assert_eq!(manager.revision(), old_revision + 1);
    assert_eq!(manager.mouse(), &configured);
    let reloaded = SettingsManager::load_path(path).unwrap();
    assert_eq!(reloaded.revision(), old_revision + 1);
    assert_eq!(reloaded.mouse(), &configured);
}

#[test]
fn rejects_mouse_speed_outside_supported_range() {
    let temporary = TemporaryDirectory::new("settings-mouse-speed");
    let manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    for speed in [-1.001, 1.001, f64::NAN] {
        assert!(matches!(
            manager.prepare_mouse_update(
                manager.revision(),
                MouseSettings {
                    speed,
                    ..MouseSettings::default()
                }
            ),
            Err(SettingsError::Mouse(_))
        ));
    }
}

#[test]
fn rejects_external_edits_before_commit() {
    let temporary = TemporaryDirectory::new("settings-conflict");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let shell_update = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferDark"}
    }));
    let prepared = manager
        .prepare_shell_update(manager.revision(), &shell_update)
        .unwrap();
    let external_edit = shell_document(serde_json::json!({"revision": 77}));
    fs::write(&path, format!("{external_edit}\n")).unwrap();
    assert!(matches!(
        manager.commit(prepared),
        Err(SettingsError::Conflict)
    ));
}

#[test]
fn reloads_external_edit_with_an_authoritative_revision() {
    let temporary = TemporaryDirectory::new("settings-external-reload");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let old_revision = manager.revision();
    let external_edit = shell_document(serde_json::json!({
        "revision": 9000,
        "appearance": {
            "colorSchemePreference": "preferLight",
            "cursorSize": 48
        },
        "externalEditorMarker": true
    }));
    fs::write(&path, format!("{external_edit}\n")).unwrap();

    let prepared = manager
        .prepare_external_reload()
        .unwrap()
        .expect("external bytes should produce a transaction");
    manager.commit(prepared).unwrap();

    assert_eq!(manager.revision(), old_revision + 1);
    assert_eq!(manager.cursor_size(), 48);
    let document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    assert_eq!(document["revision"], old_revision + 1);
    assert_eq!(
        document["appearance"]["colorSchemePreference"],
        "preferLight"
    );
    assert_eq!(document["externalEditorMarker"], true);
    assert!(manager.prepare_external_reload().unwrap().is_none());

    let update = manager
        .prepare_mouse_update(
            manager.revision(),
            MouseSettings {
                speed: 0.25,
                ..MouseSettings::default()
            },
        )
        .unwrap();
    manager.commit(update).unwrap();
}

#[test]
fn external_removal_restores_and_recreates_defaults() {
    let temporary = TemporaryDirectory::new("settings-external-removal");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let update = manager
        .prepare_mouse_update(
            manager.revision(),
            MouseSettings {
                speed: 0.75,
                ..MouseSettings::default()
            },
        )
        .unwrap();
    manager.commit(update).unwrap();
    let old_revision = manager.revision();
    fs::remove_file(&path).unwrap();

    let prepared = manager
        .prepare_external_reload()
        .unwrap()
        .expect("removal should produce a default-settings transaction");
    manager.commit(prepared).unwrap();

    assert_eq!(manager.revision(), old_revision + 1);
    assert_eq!(manager.mouse(), &MouseSettings::default());
    assert!(path.is_file());
}

#[test]
fn invalid_external_edit_stays_on_disk_without_changing_live_state() {
    let temporary = TemporaryDirectory::new("settings-invalid-external-reload");
    let path = temporary.settings_path();
    let manager = SettingsManager::load_path(path.clone()).unwrap();
    let old_revision = manager.revision();
    fs::write(&path, b"{ invalid json\n").unwrap();

    assert!(matches!(
        manager.prepare_external_reload(),
        Err(SettingsError::Json(_))
    ));
    assert_eq!(manager.revision(), old_revision);
    assert_eq!(fs::read(&path).unwrap(), b"{ invalid json\n");
}

#[test]
fn rejects_a_second_external_edit_during_reload() {
    let temporary = TemporaryDirectory::new("settings-external-reload-race");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    let first = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferLight"}
    }));
    fs::write(&path, format!("{first}\n")).unwrap();
    let prepared = manager
        .prepare_external_reload()
        .unwrap()
        .expect("first external edit should prepare");
    let second = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "noPreference"}
    }));
    fs::write(&path, format!("{second}\n")).unwrap();

    assert!(matches!(
        manager.commit(prepared),
        Err(SettingsError::Conflict)
    ));
}

#[test]
fn rejects_symlink_target() {
    let temporary = TemporaryDirectory::new("settings-symlink");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let target = temporary.0.join("target");
    fs::write(&target, b"{}\n").unwrap();
    symlink(&target, &path).unwrap();
    assert!(matches!(
        SettingsManager::load_path(path),
        Err(SettingsError::Path(_))
    ));
}

#[test]
fn validates_keyboard_bounds_and_installed_keymaps() {
    let defaults = KeyboardSettings::default();
    assert_eq!(defaults.compiled_layout_names().unwrap().len(), 1);

    let mut invalid = defaults.clone();
    invalid.layouts[0].layout = "not,a,layout".to_owned();
    assert!(matches!(
        invalid.validate(),
        Err(SettingsError::Keyboard(_))
    ));

    let mut missing = defaults;
    missing.layouts[0].layout = "denial_missing_layout".to_owned();
    assert!(matches!(
        missing.compiled_layout_names(),
        Err(SettingsError::Keyboard(_))
    ));
}

#[test]
fn validates_application_environment_before_writing() {
    let temporary = TemporaryDirectory::new("settings-application-environment");
    let manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    let valid_document = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferDark"},
        "applicationEnvironment": {
            "default": {"EMPTY": "", "REMOVE_ME": null},
            "applications": {"org.example.App.desktop": {"APP_ONLY": "1"}}
        }
    }));
    let valid = manager
        .prepare_shell_update(manager.revision(), &valid_document)
        .expect("valid application environment");
    drop(valid);

    for document in [
        shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "applicationEnvironment": []
        })),
        shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "applicationEnvironment": {
                "default": {"invalid-name": "value"}, "applications": {}
            }
        })),
        shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "applicationEnvironment": {
                "default": {"VALID": 3}, "applications": {}
            }
        })),
        shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "applicationEnvironment": {
                "default": {},
                "applications": {"not/a.desktop": {"VALID": "1"}}
            }
        })),
    ] {
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

#[test]
fn gtk_input_method_policy_is_split_by_display_backend() {
    fn environment(value: serde_json::Value) -> ApplicationEnvironment {
        let document = serde_json::json!({"applicationEnvironment": value});
        ApplicationEnvironment::from_document(document.as_object().unwrap()).unwrap()
    }

    assert_eq!(GTK_INPUT_METHOD_BACKEND_FALLBACK, "wayland:xim");
    assert_eq!(x11_gtk_input_method_backend_fallback(), "xim");

    let configured = environment(serde_json::json!({
        "default": {"XMODIFIERS": "@im=fcitx"},
        "applications": {}
    }));
    let mut command = Command::new("true");
    configured.apply(&mut command, None, None);
    let child_environment = command.get_envs().collect::<BTreeMap<_, _>>();
    assert_eq!(
        child_environment.get(OsStr::new("XMODIFIERS")),
        Some(&Some(OsStr::new("@im=fcitx")))
    );
    assert!(!child_environment.contains_key(OsStr::new("GTK_IM_MODULE")));
}

#[test]
fn scrolling_swap_size_setting_is_validated_and_persisted() {
    let temporary = TemporaryDirectory::new("settings-scrolling-swap-size");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert!(manager.scrolling_layout_preserve_swap_sizes());
    for enabled in [false, true] {
        let update = manager
            .prepare_shell_update(
                manager.revision(),
                &shell_document(serde_json::json!({
                    "appearance": {"colorSchemePreference": "preferDark"},
                    "layout": {"scrollingLayoutPreserveSwapSizes": enabled}
                })),
            )
            .unwrap();
        manager.commit(update).unwrap();
        assert_eq!(manager.scrolling_layout_preserve_swap_sizes(), enabled);
        assert_eq!(
            SettingsManager::load_path(path.clone())
                .unwrap()
                .scrolling_layout_preserve_swap_sizes(),
            enabled
        );
    }
    for invalid in [Value::Null, Value::from(1), Value::from("false")] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "layout": {"scrollingLayoutPreserveSwapSizes": invalid}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

#[test]
fn focus_follows_cursor_is_off_until_set_and_persists() {
    let temporary = TemporaryDirectory::new("settings-focus-follows-cursor");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert!(!manager.focus_follows_cursor());
    for enabled in [true, false] {
        let update = manager
            .prepare_shell_update(
                manager.revision(),
                &shell_document(serde_json::json!({
                    "appearance": {"colorSchemePreference": "preferDark"},
                    "layout": {"focusFollowsCursor": enabled}
                })),
            )
            .unwrap();
        manager.commit(update).unwrap();
        assert_eq!(manager.focus_follows_cursor(), enabled);
        assert_eq!(
            SettingsManager::load_path(path.clone())
                .unwrap()
                .focus_follows_cursor(),
            enabled
        );
    }
    for invalid in [Value::Null, Value::from(1), Value::from("true")] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "layout": {"focusFollowsCursor": invalid}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

#[test]
fn resize_apps_above_keyboard_is_off_until_set_and_persists() {
    let temporary = TemporaryDirectory::new("settings-resize-apps-above-keyboard");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert!(!manager.resize_apps_above_keyboard());
    for enabled in [true, false] {
        let update = manager
            .prepare_shell_update(
                manager.revision(),
                &shell_document(serde_json::json!({
                    "appearance": {"colorSchemePreference": "preferDark"},
                    "osk": {"resizeApps": enabled}
                })),
            )
            .unwrap();
        manager.commit(update).unwrap();
        assert_eq!(manager.resize_apps_above_keyboard(), enabled);
        assert_eq!(
            SettingsManager::load_path(path.clone())
                .unwrap()
                .resize_apps_above_keyboard(),
            enabled
        );
    }
    for invalid in [Value::Null, Value::from(1), Value::from("true")] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "osk": {"resizeApps": invalid}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

#[test]
fn a_double_tap_wakes_until_set_off() {
    let temporary = TemporaryDirectory::new("settings-double-tap-to-wake");
    let mut manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    assert!(manager.double_tap_to_wake());
    for wakes in [false, true] {
        let update = manager
            .prepare_shell_update(
                manager.revision(),
                &shell_document(serde_json::json!({
                    "appearance": {"colorSchemePreference": "preferDark"},
                    "power": {"doubleTapToWake": wakes}
                })),
            )
            .unwrap();
        manager.commit(update).unwrap();
        assert_eq!(manager.double_tap_to_wake(), wakes);
    }
}

#[test]
fn the_phone_screen_stays_on_beside_a_monitor_until_set_off() {
    let temporary = TemporaryDirectory::new("settings-phone-screen-with-monitor");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert!(manager.phone_screen_with_monitor());
    for kept_on in [false, true] {
        let update = manager
            .prepare_shell_update(
                manager.revision(),
                &shell_document(serde_json::json!({
                    "appearance": {"colorSchemePreference": "preferDark"},
                    "power": {"phoneScreenWithMonitor": kept_on}
                })),
            )
            .unwrap();
        manager.commit(update).unwrap();
        assert_eq!(manager.phone_screen_with_monitor(), kept_on);
        assert_eq!(
            SettingsManager::load_path(path.clone())
                .unwrap()
                .phone_screen_with_monitor(),
            kept_on
        );
    }
    for invalid in [Value::Null, Value::from(0), Value::from("false")] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "power": {"phoneScreenWithMonitor": invalid}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

#[test]
fn automation_protocols_are_off_until_set_and_persist() {
    let temporary = TemporaryDirectory::new("settings-automation-protocols");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert!(!manager.automation_protocols());
    for enabled in [true, false] {
        let update = manager
            .prepare_shell_update(
                manager.revision(),
                &shell_document(serde_json::json!({
                    "appearance": {"colorSchemePreference": "preferDark"},
                    "automation": {"protocols": enabled}
                })),
            )
            .unwrap();
        manager.commit(update).unwrap();
        assert_eq!(manager.automation_protocols(), enabled);
        assert_eq!(
            SettingsManager::load_path(path.clone())
                .unwrap()
                .automation_protocols(),
            enabled
        );
    }
    for invalid in [Value::Null, Value::from(1), Value::from("true")] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "automation": {"protocols": invalid}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

#[test]
fn keyboard_resize_step_defaults_and_validates_on_load_and_update() {
    use super::super::keyboard_resize::ResizeStep;
    let temporary = TemporaryDirectory::new("keyboard-resize-step");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(manager.keyboard_resize_step(), ResizeStep::Percent(2.0));
    for (value, expected) in [
        ("32px", ResizeStep::Pixels(32.0)),
        ("5%", ResizeStep::Percent(5.0)),
    ] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "layout": {"keyboardResizeStep": value}
        }));
        let update = manager
            .prepare_shell_update(manager.revision(), &document)
            .unwrap();
        manager.commit(update).unwrap();
        assert_eq!(manager.keyboard_resize_step(), expected);
        assert_eq!(
            SettingsManager::load_path(path.clone())
                .unwrap()
                .keyboard_resize_step(),
            expected
        );
    }
    for value in [
        serde_json::json!(0),
        serde_json::json!("-10%"),
        serde_json::json!("101%"),
        Value::Null,
    ] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "layout": {"keyboardResizeStep": value}
        }));
        assert!(
            manager
                .prepare_shell_update(manager.revision(), &document)
                .is_err()
        );
    }
    let mut invalid = manager.document.clone();
    invalid["layout"]["keyboardResizeStep"] = Value::String("0px".into());
    let bytes = serde_json::to_vec(&invalid).unwrap();
    assert!(parse_document(&bytes).is_err());
    fs::write(&path, &bytes).unwrap();
    assert_eq!(
        SettingsManager::load_path(path.clone())
            .unwrap()
            .keyboard_resize_step(),
        ResizeStep::default()
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn scrolling_column_width_defaults_and_validates_on_load_and_update() {
    let temporary = TemporaryDirectory::new("scrolling-column-width");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(manager.scrolling_layout_default_column_width(), 0.6);
    let document = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferDark"},
        "layout": {"scrollingLayoutDefaultColumnWidth": 0.5}
    }));
    let update = manager
        .prepare_shell_update(manager.revision(), &document)
        .unwrap();
    manager.commit(update).unwrap();
    assert_eq!(manager.scrolling_layout_default_column_width(), 0.5);
    assert_eq!(
        SettingsManager::load_path(path.clone())
            .unwrap()
            .scrolling_layout_default_column_width(),
        0.5
    );
    for value in [
        serde_json::json!(0.2),
        serde_json::json!(1.5),
        serde_json::json!("50%"),
        Value::Null,
    ] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "layout": {"scrollingLayoutDefaultColumnWidth": value}
        }));
        assert!(
            manager
                .prepare_shell_update(manager.revision(), &document)
                .is_err()
        );
    }
}

/// A manager whose user turned automatic rotation on: rotation starts locked.
fn unlocked_rotation_manager(path: std::path::PathBuf) -> SettingsManager {
    let mut manager = SettingsManager::load_path(path).unwrap();
    let mut document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    document["rotationLock"] = serde_json::json!({"enabled": false});
    let prepared = manager
        .prepare_shell_update(manager.revision(), &document.to_string())
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.locked_sensor_rotation(), None);
    manager
}

#[test]
fn rotation_lock_captures_applied_orientation_and_survives_restart() {
    let directory = TemporaryDirectory::new("rotation-lock");
    let path = directory.settings_path();
    let mut manager = unlocked_rotation_manager(path.clone());
    manager.rotation_lock_supported = true;
    manager.current_sensor_rotation = OutputTransform::Rotate270;
    let document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    let mut request = document.clone();
    request["rotationLock"] = serde_json::json!({"enabled": true, "orientation": 90});
    let prepared = manager
        .prepare_shell_update(manager.revision(), &request.to_string())
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Rotate270)
    );
    assert_eq!(
        SettingsManager::load_path(path.clone())
            .unwrap()
            .locked_sensor_rotation(),
        Some(OutputTransform::Rotate270)
    );
    // Native-only snapshot metadata is not persisted or trusted from the shell.
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(saved.get("rotationLockSupported").is_none());
    let mut legacy_request = request.clone();
    legacy_request
        .as_object_mut()
        .unwrap()
        .remove("rotationLock");
    let prepared = manager
        .prepare_shell_update(manager.revision(), &legacy_request.to_string())
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Rotate270)
    );
    manager.current_sensor_rotation = OutputTransform::Rotate90;
    request["rotationLock"] = serde_json::json!({"enabled": true, "orientation": 180});
    let prepared = manager
        .prepare_shell_update(manager.revision(), &request.to_string())
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Rotate270)
    );
    request["rotationLock"] = serde_json::json!({"enabled": false});
    let prepared = manager
        .prepare_shell_update(manager.revision(), &request.to_string())
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.locked_sensor_rotation(), None);
    request["rotationLock"] = serde_json::json!({"enabled": true});
    let prepared = manager
        .prepare_shell_update(manager.revision(), &request.to_string())
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Rotate90)
    );
}

#[test]
fn a_locked_rotation_moves_without_unlocking() {
    let directory = TemporaryDirectory::new("rotation-lock-moves");
    let path = directory.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Normal)
    );
    let prepared = manager
        .prepare_locked_rotation(OutputTransform::Rotate90)
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Rotate90)
    );
    assert_eq!(
        SettingsManager::load_path(path)
            .unwrap()
            .locked_sensor_rotation(),
        Some(OutputTransform::Rotate90)
    );
}

#[test]
fn rotation_lock_invalid_settings_and_revision_conflicts_are_safe() {
    let directory = TemporaryDirectory::new("rotation-lock-invalid");
    let mut manager = SettingsManager::load_path(directory.settings_path()).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Normal)
    );
    let mut document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    document["rotationLock"] = serde_json::json!({"enabled": "yes"});
    assert!(
        manager
            .prepare_shell_update(manager.revision(), &document.to_string())
            .is_err()
    );
    document["rotationLock"] = serde_json::json!({"enabled": true});
    assert!(
        manager
            .prepare_shell_update(manager.revision() + 1, &document.to_string())
            .is_err()
    );
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Normal)
    );
    for invalid in [
        serde_json::json!(45),
        serde_json::json!(-90),
        serde_json::json!("90"),
    ] {
        document["rotationLock"] = serde_json::json!({"enabled": true, "orientation": invalid});
        assert!(parse_document(document.to_string().as_bytes()).is_err());
    }
    let bytes = document.to_string().into_bytes();
    fs::write(manager.path(), &bytes).unwrap();
    manager = SettingsManager::load_path(manager.path().to_path_buf()).unwrap();
    // An unreadable file leaves the defaults in force, untouched on disk.
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Normal)
    );
    assert_eq!(fs::read(manager.path()).unwrap(), bytes);
}

#[test]
fn rotation_lock_external_enable_captures_current_not_editor_orientation() {
    let directory = TemporaryDirectory::new("rotation-lock-editor");
    let mut manager = unlocked_rotation_manager(directory.settings_path());
    manager.current_sensor_rotation = OutputTransform::Rotate180;
    let mut document: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    document["rotationLock"] = serde_json::json!({"enabled": true, "orientation": 0});
    fs::write(manager.path(), document.to_string()).unwrap();
    let prepared = manager.prepare_external_reload().unwrap().unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(
        manager.locked_sensor_rotation(),
        Some(OutputTransform::Rotate180)
    );
    document["rotationLock"] = serde_json::json!({"enabled": false, "orientation": 0});
    fs::write(manager.path(), document.to_string()).unwrap();
    let prepared = manager.prepare_external_reload().unwrap().unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.locked_sensor_rotation(), None);
}

#[test]
fn mobile_default_document_seeds_the_mobile_appearance() {
    let (desktop, _, _) = default_document(false);
    assert!(desktop["appearance"].get("glass").is_none());
    assert_eq!(desktop["appearance"]["transparencyMode"], "glass");

    let (mobile, _, _) = default_document(true);
    let appearance = &mobile["appearance"];
    assert_eq!(appearance["customAccentColor"], 0xFFD0_BCFF_u32);
    // The roundness defaults stand on a phone too.
    assert!(appearance.get("windowCornerRadiusScale").is_none());
    assert!(appearance.get("interfaceCornerRadiusScale").is_none());
    assert_eq!(appearance["glass"]["opacity"], 0.2);
    assert_eq!(appearance["glass"]["windowOpacity"], 0.5);
    assert_eq!(appearance["glass"]["appPanelOpacity"], 0.4);
    assert_eq!(appearance["glass"]["blurSigma"], 15.9);
    assert_eq!(appearance["colorSchemePreference"], "preferDark");
    assert_eq!(appearance["transparencyMode"], "glass");
    assert_eq!(mobile["power"]["idleDpmsTimeoutSeconds"], 30);
    assert!(desktop.get("power").is_none());
    assert_eq!(mobile["apps"]["scale"], 1.5);
    assert!(desktop.get("apps").is_none());
    parse_document(serde_json::to_string(&mobile).unwrap().as_bytes()).unwrap();
}

#[test]
fn new_documents_seed_mobile_quick_tiles_without_changing_existing_users() {
    for mobile in [false, true] {
        let (document, _, _) = default_document(mobile);
        let raw = document["plugins"]["denial_desktop.mobile_quick_tiles"]
            .as_str()
            .expect("seeded mobile quick tiles JSON string");
        let parsed: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({
                "visible": [
                    "builtin:wifi",
                    "builtin:bluetooth",
                    "builtin:mobile_data",
                    "builtin:desktop_mode",
                    "builtin:media",
                    "builtin:brightness",
                    "builtin:volume",
                    "builtin:dnd",
                    "builtin:silent",
                    "builtin:auto_rotate",
                    "builtin:screen_recording",
                    "builtin:airplane_mode",
                    "builtin:power_profile",
                    "builtin:flashlight",
                    "builtin:trigger_points",
                ],
                "hidden": [
                    "builtin:saturation",
                ],
            })
        );
        parse_document(serde_json::to_string(&document).unwrap().as_bytes()).unwrap();
    }

    // A document without a saved quick-tile layout has Denial's: the
    // user's file holds only what the user changed.
    let temporary = TemporaryDirectory::new("settings-existing-quick-tiles");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, br#"{"version":30,"plugins":{}}"#).unwrap();
    let manager = SettingsManager::load_path(path.clone()).unwrap();
    let loaded: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    assert!(loaded["plugins"]["denial_desktop.mobile_quick_tiles"].is_string());

    // Existing users with a customized layout keep it verbatim.
    let custom = r#"{"visible":["builtin:wifi"],"hidden":["builtin:bluetooth"]}"#;
    let custom_doc = serde_json::json!({
        "version": 30,
        "plugins": {
            "denial_desktop.mobile_quick_tiles": custom,
        },
    });
    fs::write(&path, custom_doc.to_string()).unwrap();
    let manager = SettingsManager::load_path(path).unwrap();
    let loaded: Value = serde_json::from_str(&manager.document_json().unwrap()).unwrap();
    assert_eq!(
        loaded["plugins"]["denial_desktop.mobile_quick_tiles"],
        custom
    );
}

#[test]
fn always_on_display_settings_default_on_and_follow_the_document() {
    let temporary = TemporaryDirectory::new("settings-always-on");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, br#"{"version":29}"#).unwrap();
    let manager = SettingsManager::load_path(path.clone()).unwrap();
    assert!(manager.always_on_display());
    assert!(manager.fingerprint_while_dark());

    fs::write(
        &path,
        br#"{"version":29,"lockScreen":{"alwaysOnDisplay":false,"fingerprintWhileDark":false}}"#,
    )
    .unwrap();
    let manager = SettingsManager::load_path(path).unwrap();
    assert!(!manager.always_on_display());
    assert!(!manager.fingerprint_while_dark());
}

#[test]
fn always_on_picture_follows_the_document_and_only_lets_its_app_through() {
    let temporary = TemporaryDirectory::new("settings-always-on-picture");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let read = |lock_screen: &str| {
        fs::write(
            &path,
            format!(r#"{{"version":30,"lockScreen":{lock_screen}}}"#),
        )
        .unwrap();
        SettingsManager::load_path(path.clone())
            .unwrap()
            .always_on_picture()
    };

    // Not chosen, or a value from a later version: any app, as before the
    // choice existed.
    assert_eq!(read("{}"), AlwaysOnPicture::Newest);
    assert_eq!(
        read(r#"{"alwaysOnApp":"org.example.Pet"}"#),
        AlwaysOnPicture::Newest
    );
    assert_eq!(
        read(r#"{"alwaysOnContent":"hologram"}"#),
        AlwaysOnPicture::Newest
    );
    assert!(AlwaysOnPicture::Newest.allows("anything"));

    for content in ["wallpaper", "clock"] {
        let chosen = read(&format!(
            r#"{{"alwaysOnContent":"{content}","alwaysOnApp":"org.example.Pet"}}"#
        ));
        assert_eq!(chosen, AlwaysOnPicture::Shell);
        assert!(!chosen.allows("org.example.Pet"));
    }

    let chosen = read(r#"{"alwaysOnContent":"app","alwaysOnApp":"org.example.Pet"}"#);
    assert!(chosen.allows("org.example.Pet"));
    assert!(!chosen.allows("org.example.Other"));
    assert!(!chosen.allows(""));

    // An app content without an app names nobody, a nameless surface included.
    let nobody = read(r#"{"alwaysOnContent":"app"}"#);
    assert!(!nobody.allows(""));
    assert!(!nobody.allows("org.example.Pet"));
}

#[test]
fn always_on_brightness_setting_and_capability_metadata() {
    let temporary = TemporaryDirectory::new("settings-always-on-brightness");
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, br#"{"version":29}"#).unwrap();

    // Unsupported by default: advertised as false, default omitted, setting unset.
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(manager.always_on_brightness(), None);
    let doc = effective(&manager);
    assert_eq!(doc["alwaysOnBrightnessSupported"], false);
    assert!(doc.get("alwaysOnBrightnessDefault").is_none());

    // Supported display advertises capability + normalized default without
    // persisting either runtime metadata key on disk.
    manager.always_on_brightness_default = Some(0.1618);
    let doc = effective(&manager);
    assert_eq!(doc["alwaysOnBrightnessSupported"], true);
    assert_eq!(doc["alwaysOnBrightnessDefault"], 0.1618);

    // Echoing document_json() back with lockScreen.alwaysOnBrightness set
    // persists the user preference and strips the runtime metadata fields.
    let mut update = doc.as_object().unwrap().clone();
    update.insert(
        "lockScreen".to_owned(),
        serde_json::json!({"alwaysOnBrightness": 0.42}),
    );
    let prepared = manager
        .prepare_shell_update(manager.revision(), &serde_json::to_string(&update).unwrap())
        .unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.always_on_brightness(), Some(0.42));
    let saved = on_disk(&manager);
    assert_eq!(saved["lockScreen"]["alwaysOnBrightness"], 0.42);
    assert!(saved.get("alwaysOnBrightnessSupported").is_none());
    assert!(saved.get("alwaysOnBrightnessDefault").is_none());

    // Clamping and invalid values on load (including legacy schema 29).
    for (raw, expected) in [
        (r#"{"version":29,"lockScreen":{"alwaysOnBrightness":0.0}}"#, Some(0.0)),
        (r#"{"version":30,"lockScreen":{"alwaysOnBrightness":1.0}}"#, Some(1.0)),
        (r#"{"version":30,"lockScreen":{"alwaysOnBrightness":-0.5}}"#, Some(0.0)),
        (r#"{"version":30,"lockScreen":{"alwaysOnBrightness":2.5}}"#, Some(1.0)),
        (r#"{"version":30,"lockScreen":{"alwaysOnBrightness":null}}"#, None),
        (r#"{"version":30,"lockScreen":{"alwaysOnBrightness":"bright"}}"#, None),
    ] {
        fs::write(&path, raw).unwrap();
        let loaded = SettingsManager::load_path(path.clone()).unwrap();
        assert_eq!(loaded.always_on_brightness(), expected, "{raw}");
    }

    // System defaults cannot forge runtime capability metadata.
    let defaults_dir = TemporaryDirectory::new("settings-aod-brightness-defaults");
    let (defaults_mgr, _) = defaults_manager(
        &defaults_dir,
        serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "alwaysOnBrightnessSupported": true,
            "alwaysOnBrightnessDefault": 0.9,
        }),
        None,
    );
    let defaults_doc = effective(&defaults_mgr);
    assert_eq!(defaults_doc["alwaysOnBrightnessSupported"], false);
    assert!(defaults_doc.get("alwaysOnBrightnessDefault").is_none());
}

#[test]
fn background_persist_coalesces_rapid_commits_and_flushes_on_drop() {
    let temporary = TemporaryDirectory::new("settings-bg-persist");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    // Long debounce ensures all three rapid commits coalesce into a single
    // disk write flushed synchronously when the manager drops.
    manager.enable_background_persist(Duration::from_secs(10));

    for size in [24, 32, 48] {
        let update = shell_document(serde_json::json!({
            "appearance": {
                "colorSchemePreference": "preferDark",
                "cursorSize": size
            }
        }));
        let prepared = manager
            .prepare_shell_update(manager.revision(), &update)
            .unwrap();
        manager.commit(prepared).unwrap();
    }

    assert_eq!(manager.cursor_size(), 48);
    // While debounced writes are pending, external reload ignores our stale disk image.
    assert!(manager.prepare_external_reload().unwrap().is_none());
    let worker_writes_before_drop = manager.persist_worker.as_ref().unwrap().write_count();
    assert_eq!(worker_writes_before_drop, 0);

    drop(manager);

    let reloaded = SettingsManager::load_path(path).unwrap();
    assert_eq!(reloaded.cursor_size(), 48);
}

#[test]
fn background_persist_keeps_writing_after_an_external_edit() {
    let temporary = TemporaryDirectory::new("settings-bg-external");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    manager.enable_background_persist(Duration::ZERO);
    let wait_for_writes = |manager: &SettingsManager, count: usize| {
        let worker = manager.persist_worker.as_ref().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.write_count() < count || worker.has_pending_or_in_flight() {
            assert!(
                Instant::now() < deadline,
                "the settings write never finished"
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    let set_cursor = |manager: &mut SettingsManager, size: u64| {
        let update = shell_document(serde_json::json!({
            "appearance": {
                "colorSchemePreference": "preferDark",
                "cursorSize": size
            }
        }));
        let prepared = manager
            .prepare_shell_update(manager.revision(), &update)
            .unwrap();
        manager.commit(prepared).unwrap();
    };

    set_cursor(&mut manager, 32);
    wait_for_writes(&manager, 1);

    let mut edited: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    edited["appearance"]["cursorSize"] = serde_json::json!(24);
    fs::write(&path, serde_json::to_vec_pretty(&edited).unwrap()).unwrap();
    let prepared = manager.prepare_external_reload().unwrap().unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.cursor_size(), 24);
    wait_for_writes(&manager, 2);

    set_cursor(&mut manager, 48);
    wait_for_writes(&manager, 3);
    assert_eq!(SettingsManager::load_path(path).unwrap().cursor_size(), 48);
}

#[test]
fn prediction_languages_default_normalize_and_validate() {
    let temporary = TemporaryDirectory::new("settings-prediction-languages");
    let path = temporary.settings_path();
    let mut manager = SettingsManager::load_path(path.clone()).unwrap();
    assert_eq!(manager.prediction_languages(), &["en".to_owned()]);

    for (input, expected) in [
        (
            serde_json::json!(["en", "it", "de"]),
            vec!["en".to_owned(), "it".to_owned(), "de".to_owned()],
        ),
        (
            serde_json::json!(["IT", "en", "it"]),
            vec!["it".to_owned(), "en".to_owned()],
        ),
        (serde_json::json!([]), Vec::<String>::new()),
    ] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "osk": {"predictionLanguages": input}
        }));
        let prepared = manager
            .prepare_shell_update(manager.revision(), &document)
            .unwrap();
        manager.commit(prepared).unwrap();
        assert_eq!(manager.prediction_languages(), expected.as_slice());
        assert_eq!(
            SettingsManager::load_path(path.clone())
                .unwrap()
                .prediction_languages(),
            expected.as_slice()
        );
    }

    for invalid in [
        serde_json::json!("en"),
        serde_json::json!([1]),
        serde_json::json!([""]),
        serde_json::json!(["en/us"]),
        serde_json::json!(["aaaaaaaaaaaaaaaaa"]),
        serde_json::json!(["en", "de", "es", "fr", "it", "nl", "pt", "pl", "sv"]),
    ] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "osk": {"predictionLanguages": invalid}
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }

    // Active prediction language narrows multi-language predictions and
    // falls back to all enabled languages when null or no longer enabled.
    for (languages, active, expected) in [
        (
            serde_json::json!(["it", "en"]),
            serde_json::json!(null),
            vec!["it".to_owned(), "en".to_owned()],
        ),
        (
            serde_json::json!(["it", "en"]),
            serde_json::json!("IT"),
            vec!["it".to_owned()],
        ),
        (
            serde_json::json!(["it", "en"]),
            serde_json::json!("en"),
            vec!["en".to_owned()],
        ),
        (
            serde_json::json!(["it", "en"]),
            serde_json::json!("de"),
            vec!["it".to_owned(), "en".to_owned()],
        ),
        (
            serde_json::json!(["it"]),
            serde_json::json!("it"),
            vec!["it".to_owned()],
        ),
    ] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "osk": {
                "predictionLanguages": languages,
                "activePredictionLanguage": active,
            }
        }));
        let prepared = manager
            .prepare_shell_update(manager.revision(), &document)
            .unwrap();
        manager.commit(prepared).unwrap();
        assert_eq!(manager.active_prediction_languages(), expected);
    }

    for invalid_active in [serde_json::json!(42), serde_json::json!("bad/code")] {
        let document = shell_document(serde_json::json!({
            "appearance": {"colorSchemePreference": "preferDark"},
            "osk": {
                "predictionLanguages": ["en", "it"],
                "activePredictionLanguage": invalid_active,
            }
        }));
        assert!(matches!(
            manager.prepare_shell_update(manager.revision(), &document),
            Err(SettingsError::Document(_))
        ));
    }
}

fn defaults_manager(
    temporary: &TemporaryDirectory,
    defaults: Value,
    user: Option<Value>,
) -> (SettingsManager, PathBuf) {
    let path = temporary.settings_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let defaults_path = temporary.0.join("xdg/denial/settings.json");
    fs::create_dir_all(defaults_path.parent().unwrap()).unwrap();
    fs::write(&defaults_path, defaults.to_string()).unwrap();
    if let Some(user) = user {
        fs::write(&path, user.to_string()).unwrap();
    }
    let missing = temporary.0.join("missing/denial/settings.json");
    let manager = SettingsManager::load_paths(StorePaths {
        settings: path,
        defaults_candidates: vec![missing, defaults_path.clone()],
        runtime: Some(temporary.0.join("runtime/denial/settings.json")),
        shell_defaults: Some(
            temporary
                .0
                .join("state/denial/shell-settings-defaults.json"),
        ),
    })
    .unwrap();
    (manager, defaults_path)
}

fn on_disk(manager: &SettingsManager) -> Value {
    serde_json::from_slice(&fs::read(manager.path()).unwrap()).unwrap()
}

fn effective(manager: &SettingsManager) -> Value {
    serde_json::from_str(&manager.document_json().unwrap()).unwrap()
}

#[test]
fn a_new_session_starts_from_the_system_defaults_and_writes_no_copy() {
    let temporary = TemporaryDirectory::new("settings-defaults-new");
    let (manager, _) = defaults_manager(
        &temporary,
        serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "revision": 77,
            "rotationLockSupported": true,
            "apps": {"scale": 1.25},
            "appearance": {"cursorSize": 40},
            "layout": {"workspacesEnabled": true},
            "power": {"suspendMode": "systemDefault"},
        }),
        None,
    );
    assert_eq!(manager.cursor_size(), 40);
    assert!(manager.workspace_settings().enabled);
    let document = effective(&manager);
    assert_eq!(document["apps"]["scale"], 1.25);
    assert_eq!(document["power"]["suspendMode"], "systemDefault");
    // The session owns the revision; the system's defaults lie over
    // Denial's own, which give what they leave out.
    assert_eq!(document["revision"], 1);
    assert!(document["plugins"]["denial_desktop.mobile_quick_tiles"].is_string());
    assert_eq!(
        on_disk(&manager),
        serde_json::json!({"version": SETTINGS_SCHEMA_VERSION, "revision": 1})
    );
}

#[test]
fn the_user_file_holds_only_what_differs_from_the_defaults() {
    let temporary = TemporaryDirectory::new("settings-defaults-changes");
    let (mut manager, _) = defaults_manager(
        &temporary,
        serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "apps": {"scale": 1.25},
            "layout": {"clipboardTrayExtent": 160.0},
            "applicationEnvironment": {"default": {"QT_QPA_PLATFORM": "wayland", "KEEP": "1"}},
        }),
        Some(serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "revision": 5,
            "keyboard": {"repeatRateHz": 30},
            "applicationEnvironment": {"default": {"QT_QPA_PLATFORM": null}},
        })),
    );
    // Validation ran on the merged document: the partial keyboard is valid.
    assert_eq!(manager.keyboard().repeat_rate_hz, 30);
    let document = effective(&manager);
    assert_eq!(
        document["applicationEnvironment"]["default"],
        serde_json::json!({"QT_QPA_PLATFORM": null, "KEEP": "1"})
    );

    // The shell sends the whole document. A value equal to the default by
    // value is dropped, one set back to it follows the system again, and a
    // change is kept.
    let mut whole = document.as_object().unwrap().clone();
    whole.remove("rotationLockSupported");
    whole["apps"]["scale"] = serde_json::json!(1.25);
    whole["layout"]["clipboardTrayExtent"] = serde_json::json!(160);
    whole.insert(
        "lockScreen".to_owned(),
        serde_json::json!({"callsApp": "org.example.Calls"}),
    );
    let prepared = manager
        .prepare_shell_update(manager.revision(), &serde_json::to_string(&whole).unwrap())
        .unwrap();
    manager.commit(prepared).unwrap();
    let saved = on_disk(&manager);
    assert_eq!(saved["revision"], manager.revision());
    assert_eq!(saved["lockScreen"]["callsApp"], "org.example.Calls");
    assert_eq!(saved["keyboard"], serde_json::json!({"repeatRateHz": 30}));
    assert_eq!(
        saved["applicationEnvironment"],
        serde_json::json!({"default": {"QT_QPA_PLATFORM": null}})
    );
    for key in [
        "apps",
        "layout",
        "rotationLock",
        "mouse",
        "touchpad",
        "color",
        "appearance",
    ] {
        assert!(saved.get(key).is_none(), "{key} was written: {saved}");
    }
}

#[test]
fn the_lock_screens_camera_app_is_the_setting_or_ours() {
    for (value, app) in [
        (serde_json::json!({}), "org.denialwm.Camera"),
        (serde_json::json!({"cameraApp": ""}), "org.denialwm.Camera"),
        (serde_json::json!({"cameraApp": 3}), "org.denialwm.Camera"),
        (
            serde_json::json!({"cameraApp": "org.example.Cam"}),
            "org.example.Cam",
        ),
        (
            serde_json::json!({"cameraApp": "org.example.Cam.desktop"}),
            "org.example.Cam",
        ),
    ] {
        let temporary = TemporaryDirectory::new("settings-lock-camera");
        let (manager, _) = defaults_manager(
            &temporary,
            serde_json::json!({"version": SETTINGS_SCHEMA_VERSION}),
            Some(serde_json::json!({"version": SETTINGS_SCHEMA_VERSION, "lockScreen": value})),
        );
        assert_eq!(manager.camera_app(), app);
    }
}

#[test]
fn defaults_and_the_user_file_reload_live() {
    let temporary = TemporaryDirectory::new("settings-defaults-reload");
    let (mut manager, defaults_path) = defaults_manager(
        &temporary,
        serde_json::json!({"version": SETTINGS_SCHEMA_VERSION, "appearance": {"cursorSize": 40}}),
        Some(serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "appearance": {"cursorSize": 48},
        })),
    );
    assert_eq!(manager.cursor_size(), 48);

    // Removing the key from the user's file returns it to the default.
    fs::write(
        manager.path(),
        serde_json::json!({"version": SETTINGS_SCHEMA_VERSION}).to_string(),
    )
    .unwrap();
    let prepared = manager.prepare_external_reload().unwrap().unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.cursor_size(), 40);

    // A new default reaches the user.
    fs::write(
        &defaults_path,
        serde_json::json!({"version": SETTINGS_SCHEMA_VERSION, "appearance": {"cursorSize": 56}})
            .to_string(),
    )
    .unwrap();
    let prepared = manager.prepare_external_reload().unwrap().unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.cursor_size(), 56);
    assert!(manager.prepare_external_reload().unwrap().is_none());

    // An invalid change keeps the last valid defaults.
    fs::write(
        &defaults_path,
        b"{\"version\": 30, \"apps\": {\"scale\": 9}}",
    )
    .unwrap();
    assert!(manager.prepare_external_reload().is_err());
    assert_eq!(manager.cursor_size(), 56);

    // Without defaults, the user's file is the whole document again.
    fs::remove_file(&defaults_path).unwrap();
    let prepared = manager.prepare_external_reload().unwrap().unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.cursor_size(), DEFAULT_CURSOR_SIZE);
}

#[test]
fn invalid_defaults_at_startup_are_ignored() {
    let temporary = TemporaryDirectory::new("settings-defaults-invalid");
    let (manager, _) = defaults_manager(
        &temporary,
        serde_json::json!({"version": SETTINGS_SCHEMA_VERSION, "apps": {"scale": 9}}),
        Some(serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "appearance": {"cursorSize": 48},
        })),
    );
    assert_eq!(manager.cursor_size(), 48);
    assert!(manager.layers.system().is_none());
}

#[test]
fn a_layout_group_set_in_part_keeps_what_it_sets() {
    let parsed = parse_document(
        serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "layout": {"workspacesEnabled": true, "scrollingLayoutWheelSpeed": 2.0},
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    assert!(parsed.typed.workspace_settings.enabled);
    assert_eq!(
        parsed.typed.workspace_settings.count,
        DEFAULT_WORKSPACE_COUNT
    );
    assert_eq!(parsed.document["layout"]["scrollingLayoutWheelSpeed"], 2.0);
    assert!(parsed.migrated);
}

fn store_paths(temporary: &TemporaryDirectory) -> StorePaths {
    let settings = temporary.settings_path();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    StorePaths {
        settings,
        defaults_candidates: Vec::new(),
        runtime: Some(temporary.0.join("runtime/denial/settings.json")),
        shell_defaults: Some(
            temporary
                .0
                .join("state/denial/shell-settings-defaults.json"),
        ),
    }
}

fn runtime_copy(temporary: &TemporaryDirectory) -> Value {
    serde_json::from_slice(&fs::read(temporary.0.join("runtime/denial/settings.json")).unwrap())
        .unwrap()
}

#[test]
fn the_shell_declares_its_defaults_and_the_user_file_keeps_only_changes() {
    let temporary = TemporaryDirectory::new("settings-shell-defaults");
    let mut manager = SettingsManager::load_paths(store_paths(&temporary)).unwrap();
    let declared = serde_json::json!({
        "lockScreen": {"callsApp": "org.example.Calls", "fingerprintUnlock": true},
        "power": {"suspendMode": "systemDefault", "idleDpmsTimeoutSeconds": 900},
        "keyboard": {"repeatRateHz": 99},
    });
    let mut whole = effective(&manager).as_object().unwrap().clone();
    whole.remove("rotationLockSupported");
    // The shell's whole projection: its defaults, and one change of its user.
    whole.insert(
        "lockScreen".to_owned(),
        serde_json::json!({"callsApp": "org.example.Calls", "fingerprintUnlock": false}),
    );
    whole.insert(
        "power".to_owned(),
        serde_json::json!({"suspendMode": "systemDefault", "idleDpmsTimeoutSeconds": 900}),
    );
    whole.insert("shellDefaults".to_owned(), declared);
    let request = serde_json::to_string(&whole).unwrap();
    let prepared = manager
        .prepare_shell_update(manager.revision(), &request)
        .unwrap();
    manager.commit(prepared).unwrap();

    let saved = on_disk(&manager);
    assert_eq!(
        saved["lockScreen"],
        serde_json::json!({"fingerprintUnlock": false})
    );
    assert!(saved.get("shellDefaults").is_none());
    // Denial's own default for the profile lies over the shell's.
    let mobile = denial_core::environment::mobile_shell_profile();
    assert_eq!(saved.get("power").is_some(), mobile, "{saved}");
    let document = effective(&manager);
    assert!(document.get("shellDefaults").is_none());
    assert_eq!(document["lockScreen"]["callsApp"], "org.example.Calls");
    // Input devices are never the shell's to default.
    assert_ne!(document["keyboard"]["repeatRateHz"], 99);
    assert_eq!(
        runtime_copy(&temporary)["lockScreen"]["fingerprintUnlock"],
        false
    );

    // The same document again changes nothing: no revision, no write.
    let revision = manager.revision();
    let bytes = fs::read(manager.path()).unwrap();
    let prepared = manager.prepare_shell_update(revision, &request).unwrap();
    manager.commit(prepared).unwrap();
    assert_eq!(manager.revision(), revision);
    assert_eq!(fs::read(manager.path()).unwrap(), bytes);

    // The next session has the shell's defaults before the shell starts.
    drop(manager);
    let mut manager = SettingsManager::load_paths(store_paths(&temporary)).unwrap();
    let document = effective(&manager);
    assert_eq!(document["lockScreen"]["callsApp"], "org.example.Calls");
    assert_eq!(document["lockScreen"]["fingerprintUnlock"], false);
    assert_eq!(
        runtime_copy(&temporary)["lockScreen"]["callsApp"],
        "org.example.Calls"
    );

    // A newer shell changes a default. Its first write still carries the
    // old value it read; the user never set it, so the new default applies.
    let mut whole = document.as_object().unwrap().clone();
    whole.remove("rotationLockSupported");
    whole.insert(
        "shellDefaults".to_owned(),
        serde_json::json!({
            "lockScreen": {"callsApp": "org.example.NewCalls", "fingerprintUnlock": true},
            "power": {"suspendMode": "systemDefault", "idleDpmsTimeoutSeconds": 900},
        }),
    );
    let prepared = manager
        .prepare_shell_update(manager.revision(), &serde_json::to_string(&whole).unwrap())
        .unwrap();
    manager.commit(prepared).unwrap();
    let document = effective(&manager);
    assert_eq!(document["lockScreen"]["callsApp"], "org.example.NewCalls");
    assert_eq!(document["lockScreen"]["fingerprintUnlock"], false);
    assert_eq!(
        on_disk(&manager)["lockScreen"],
        serde_json::json!({"fingerprintUnlock": false})
    );
}

#[test]
fn an_old_spelling_in_the_user_file_wins_over_a_default() {
    let temporary = TemporaryDirectory::new("settings-defaults-old-spelling");
    let (manager, _) = defaults_manager(
        &temporary,
        serde_json::json!({
            "version": SETTINGS_SCHEMA_VERSION,
            "power": {"idleLockTimeoutSeconds": 60},
        }),
        Some(serde_json::json!({
            "version": 29,
            "power": {"idleLockTimeoutMinutes": 5},
        })),
    );
    let document = effective(&manager);
    assert_eq!(document["power"]["idleLockTimeoutSeconds"], 300);
    assert!(document["power"].get("idleLockTimeoutMinutes").is_none());
}

#[test]
fn tones_survive_shell_updates_native_saves_and_a_restart() {
    let temporary = TemporaryDirectory::new("settings-tones");
    let (mut manager, _) = defaults_manager(&temporary, serde_json::json!({}), None);
    assert_eq!(manager.notification_tone(), "");
    assert!((manager.notification_volume() - 0.6).abs() < 1e-6);
    assert!(!manager.do_not_disturb());
    assert!(!manager.silent());
    assert!((manager.notification_vibration() - 1.0).abs() < 1e-6);

    let tones = serde_json::json!({
        "ringtone": "/tones/Aurora.wav",
        "messageTone": "none",
        "notificationTone": "/tones/Bloom.wav",
        "alarmTone": "/tones/Horizon.wav",
        "notificationVolume": 0.25,
        "notificationVibration": 0.4,
        "silent": true,
        "vibrateForCalls": false
    });
    let document = shell_document(serde_json::json!({
        "appearance": {"colorSchemePreference": "preferDark"},
        "notifications": {"doNotDisturb": true},
        "sound": tones
    }));
    let update = manager
        .prepare_shell_update(manager.revision(), &document)
        .unwrap();
    manager.commit(update).unwrap();
    // The volume keys write the same section on their own.
    manager.set_ringing_volume(Ringing::Call, 0.5).unwrap();
    drop(manager);

    let manager = SettingsManager::load_path(temporary.settings_path()).unwrap();
    assert_eq!(manager.notification_tone(), "/tones/Bloom.wav");
    assert!((manager.notification_volume() - 0.25).abs() < 1e-6);
    assert!(manager.do_not_disturb());
    assert!(manager.silent());
    assert!((manager.notification_vibration() - 0.4).abs() < 1e-6);
    assert!((manager.ringing_volume(Ringing::Call) - 0.5).abs() < 1e-6);
    for source in [
        serde_json::from_str::<Value>(&manager.document_json().unwrap()).unwrap(),
        runtime_copy(&temporary),
    ] {
        for (key, value) in tones.as_object().unwrap() {
            assert_eq!(&source["sound"][key], value, "{key}");
        }
    }
}

#[test]
fn ring_volume_defaults_clamps_and_publishes_runtime_immediately() {
    let temporary = TemporaryDirectory::new("settings-ring-volume");
    let (mut manager, _) = defaults_manager(&temporary, serde_json::json!({}), None);
    manager.enable_background_persist(Duration::from_secs(10));
    assert!((manager.ringing_volume(Ringing::Call) - 0.8).abs() < 1e-6);

    let (prev, next) = manager.set_ringing_volume(Ringing::Call, 0.354).unwrap();
    assert!((prev - 0.8).abs() < 1e-6);
    assert!((next - 0.35).abs() < 1e-6);
    assert!((manager.ringing_volume(Ringing::Call) - 0.35).abs() < 1e-6);

    // The runtime copy must reflect the new ring volume before the 10 s disk
    // debounce elapses so live ringtone adjustments react immediately.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if runtime_copy(&temporary)["sound"]["ringVolume"] == serde_json::json!(0.35) {
            break;
        }
        assert!(Instant::now() < deadline, "runtime settings did not update");
        thread::sleep(Duration::from_millis(5));
    }

    let (_, clamped_low) = manager.set_ringing_volume(Ringing::Call, -0.2).unwrap();
    assert_eq!(clamped_low, 0.0);
    let (_, clamped_high) = manager.set_ringing_volume(Ringing::Call, 1.5).unwrap();
    assert_eq!(clamped_high, 1.0);

    // An alarm has its own, and is never silent.
    assert_eq!(manager.ringing_volume(Ringing::Alarm), 0.8);
    let (_, lowest) = manager.set_ringing_volume(Ringing::Alarm, 0.0).unwrap();
    assert_eq!(lowest, 0.15);
    assert_eq!(manager.ringing_volume(Ringing::Alarm), 0.15);
    assert_eq!(manager.ringing_volume(Ringing::Call), 1.0);
}

#[test]
fn off_workspace_frame_rate_defaults_clamps_disables_and_paces_cleanly() {
    let temporary = TemporaryDirectory::new("settings-off-workspace-rate");
    let (manager, _) = defaults_manager(&temporary, serde_json::json!({}), None);
    assert_eq!(
        manager.off_workspace_frame_rate(),
        Some(DEFAULT_OFF_WORKSPACE_FRAME_RATE)
    );

    let (disabled, _) = defaults_manager(
        &temporary,
        serde_json::json!({ "layout": { "offWorkspaceFrameRate": 0 } }),
        None,
    );
    assert_eq!(disabled.off_workspace_frame_rate(), None);

    let (clamped, _) = defaults_manager(
        &temporary,
        serde_json::json!({ "layout": { "offWorkspaceFrameRate": 999 } }),
        None,
    );
    assert_eq!(clamped.off_workspace_frame_rate(), Some(240));

    let (custom, _) = defaults_manager(
        &temporary,
        serde_json::json!({ "layout": { "offWorkspaceFrameRate": 15 } }),
        None,
    );
    assert_eq!(custom.off_workspace_frame_rate(), Some(15));

    // Disabled or output slower/equal to target does not throttle.
    let hz60 = Duration::from_nanos(1_000_000_000 / 60);
    let hz240 = Duration::from_nanos(1_000_000_000 / 240);
    let hz30 = Duration::from_nanos(1_000_000_000 / 30);
    assert_eq!(off_workspace_frame_interval(None, hz240), None);
    assert_eq!(off_workspace_frame_interval(Some(30), hz30), None);

    // 30 Hz on 60 Hz skips tick 1 (16.7 ms) and fires on tick 2 (33.3 ms).
    let interval60 = off_workspace_frame_interval(Some(30), hz60).unwrap();
    assert!(hz60 < interval60);
    assert!(hz60 * 2 >= interval60);

    // 30 Hz on 240 Hz skips ticks 1..7 and fires on tick 8 (33.3 ms).
    let interval240 = off_workspace_frame_interval(Some(30), hz240).unwrap();
    assert!(hz240 * 7 < interval240);
    assert!(hz240 * 8 >= interval240);
}
