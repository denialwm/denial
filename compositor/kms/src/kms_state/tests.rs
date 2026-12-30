use super::{
    AtlasFormat, SCANOUT_FOURCCS, ScanoutIdentity, ScanoutIdentityError, SceneTarget,
    compatible_scanout_formats, framebuffer_from_property_value, lit_plane_properties,
    ordered_scanout_formats, prefer_eight_bit_scanout, validate_scanout_identities,
};
use smithay::backend::allocator::{Format, Fourcc, Modifier, format::FormatSet};
use smithay::backend::drm::{PlaneConfig, PlaneState};
use smithay::reexports::drm::control::from_u32;
use smithay::utils::{Rectangle, Transform};

fn formats(entries: &[(Fourcc, Modifier)]) -> FormatSet {
    entries
        .iter()
        .map(|&(code, modifier)| Format { code, modifier })
        .collect()
}

#[test]
fn the_atlas_prefers_ten_bits_when_planes_and_renderer_share_it() {
    let compressed = Modifier::Qcom_compressed;
    let plane = formats(&[
        (Fourcc::Xrgb2101010, compressed),
        (Fourcc::Xrgb2101010, Modifier::Linear),
        (Fourcc::Xrgb8888, compressed),
        (Fourcc::Xrgb8888, Modifier::Linear),
    ]);
    let renderer = formats(&[
        (Fourcc::Xrgb2101010, compressed),
        (Fourcc::Xrgb8888, compressed),
        (Fourcc::Xrgb8888, Modifier::Linear),
    ]);
    assert_eq!(
        compatible_scanout_formats(&SCANOUT_FOURCCS, &[&plane], &renderer),
        vec![
            AtlasFormat {
                code: Fourcc::Xrgb2101010,
                modifiers: vec![compressed],
            },
            AtlasFormat {
                code: Fourcc::Xrgb8888,
                modifiers: vec![compressed, Modifier::Linear],
            },
        ]
    );
}

#[test]
fn the_atlas_keeps_eight_bits_when_any_plane_lacks_ten() {
    let ten = formats(&[
        (Fourcc::Xrgb2101010, Modifier::Linear),
        (Fourcc::Xrgb8888, Modifier::Linear),
    ]);
    let eight = formats(&[(Fourcc::Xrgb8888, Modifier::Linear)]);
    assert_eq!(
        compatible_scanout_formats(&SCANOUT_FOURCCS, &[&ten, &eight], &ten),
        vec![AtlasFormat {
            code: Fourcc::Xrgb8888,
            modifiers: vec![Modifier::Linear],
        }]
    );
}

#[test]
fn zero_framebuffer_property_means_no_predecessor_scanout() {
    assert_eq!(framebuffer_from_property_value(0).unwrap(), None);
}

#[test]
fn nonzero_framebuffer_property_identifies_predecessor_scanout() {
    let framebuffer = framebuffer_from_property_value(17)
        .unwrap()
        .expect("nonzero FB_ID should produce a framebuffer handle");

    assert_eq!(u32::from(framebuffer), 17);
}

#[test]
fn oversized_framebuffer_property_is_rejected() {
    assert!(framebuffer_from_property_value(u64::MAX).is_err());
}

#[test]
fn scanout_identity_validation_rejects_every_alias_class() {
    let identity = |output, connector, crtc, plane| ScanoutIdentity {
        output,
        connector,
        crtc,
        plane,
    };
    let baseline = identity(1, 1, 10, 20);
    assert!(validate_scanout_identities([baseline]).is_ok());
    assert_eq!(
        validate_scanout_identities([baseline, identity(1, 2, 11, 21)]),
        Err(ScanoutIdentityError::DuplicateOutput(1))
    );
    assert_eq!(
        validate_scanout_identities([baseline, identity(2, 1, 11, 21)]),
        Err(ScanoutIdentityError::DuplicateConnector(1))
    );
    assert_eq!(
        validate_scanout_identities([baseline, identity(2, 2, 10, 21)]),
        Err(ScanoutIdentityError::DuplicateCrtc(10))
    );
    assert_eq!(
        validate_scanout_identities([baseline, identity(2, 2, 11, 20)]),
        Err(ScanoutIdentityError::DuplicatePlane(20))
    );
    assert_eq!(
        validate_scanout_identities([identity(9, 1, 10, 20)]),
        Err(ScanoutIdentityError::OutputConnectorMismatch {
            output: 9,
            connector: 1,
        })
    );
    for zeroed in [
        identity(0, 1, 10, 20),
        identity(1, 0, 10, 20),
        identity(1, 1, 0, 20),
        identity(1, 1, 10, 0),
    ] {
        assert!(matches!(
            validate_scanout_identities([zeroed]),
            Err(ScanoutIdentityError::Zero(_))
        ));
    }
}

#[test]
fn render_ahead_is_off_unless_turned_on() {
    use std::env::VarError;
    use super::render_ahead_enabled;
    assert!(!render_ahead_enabled(Err(&VarError::NotPresent)));
    assert!(!render_ahead_enabled(Ok("0")));
    assert!(render_ahead_enabled(Ok("1")));
    assert!(!render_ahead_enabled(Ok("yes")));
}

#[test]
fn amdgpu_sdr_direct_scanout_prefers_xr24_without_gpu_color_copy() {
    assert!(prefer_eight_bit_scanout(true, true, false, SceneTarget::None));
    assert!(!prefer_eight_bit_scanout(false, true, false, SceneTarget::None));
    assert!(!prefer_eight_bit_scanout(true, false, false, SceneTarget::None));
    assert!(!prefer_eight_bit_scanout(true, true, true, SceneTarget::None));
    assert!(!prefer_eight_bit_scanout(true, true, false, SceneTarget::IfDirect));
    assert!(!prefer_eight_bit_scanout(true, true, false, SceneTarget::Required));
}

#[test]
fn ordered_scanout_formats_promotes_xr24_only_when_requested() {
    let available = vec![
        AtlasFormat {
            code: Fourcc::Xrgb2101010,
            modifiers: vec![Modifier::Linear],
        },
        AtlasFormat {
            code: Fourcc::Xrgb8888,
            modifiers: vec![Modifier::Linear],
        },
    ];
    assert_eq!(ordered_scanout_formats(&available, false), available);
    assert_eq!(
        ordered_scanout_formats(&available, true)
            .into_iter()
            .map(|format| format.code)
            .collect::<Vec<_>>(),
        vec![Fourcc::Xrgb8888, Fourcc::Xrgb2101010]
    );
}

#[test]
fn a_wake_commits_the_frame_as_smithay_would() {
    let state = |transform| PlaneState {
        handle: from_u32(31).unwrap(),
        config: Some(PlaneConfig {
            src: Rectangle::from_size((2400.0, 3392.0).into()),
            dst: Rectangle::new((-8, 0).into(), (1200, 1696).into()),
            transform,
            alpha: 1.0,
            damage_clips: None,
            fb: from_u32(88).unwrap(),
            fence: None,
        }),
    };
    let crtc = from_u32(77).unwrap();
    let plane = lit_plane_properties(crtc, &state(Transform::Normal)).unwrap();
    assert_eq!(
        plane.required,
        [
            ("CRTC_ID", 77),
            ("FB_ID", 88),
            ("SRC_X", 0),
            ("SRC_Y", 0),
            ("SRC_W", 2400 << 16),
            ("SRC_H", 3392 << 16),
            ("CRTC_X", (-8i64) as u64),
            ("CRTC_Y", 0),
            ("CRTC_W", 1200),
            ("CRTC_H", 1696),
        ]
    );
    assert_eq!(
        plane.optional,
        [
            ("rotation", 1),
            ("alpha", 0xffff),
            ("FB_DAMAGE_CLIPS", 0),
            ("IN_FENCE_FD", (-1i64) as u64),
        ]
    );
    // Smithay knows how the plane turns a buffer; the blocking commit has it.
    assert!(lit_plane_properties(crtc, &state(Transform::_90)).is_none());
}
