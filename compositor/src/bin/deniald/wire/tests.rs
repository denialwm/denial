//! Protocol boundary tests and malformed-input corpus.

use super::*;
use denial_core::topology::{
    LogicalPoint, OutputSpec, OutputTransform, PixelSize, TopologyManager,
};

fn bridge() -> WireBridge {
    let topology = TopologyManager::new([
        OutputSpec {
            id: OutputId(7),
            name: "left".into(),
            position: LogicalPoint::new(-1920, 0),
            mode: PixelSize::new(1920, 1080),
            scale_120: 120,
            refresh_millihz: 60_000,
            transform: OutputTransform::Normal,
        },
        OutputSpec {
            id: OutputId(9),
            name: "main".into(),
            position: LogicalPoint::new(0, 0),
            mode: PixelSize::new(2560, 1440),
            scale_120: 120,
            refresh_millihz: 180_000,
            transform: OutputTransform::Normal,
        },
    ])
    .unwrap();
    let snapshot = topology.snapshot();
    let atlas = AtlasPlan::for_snapshot(&snapshot).unwrap();
    WireBridge::new(&snapshot, &atlas, WorkAreaOptions::default()).unwrap()
}

fn request(kind: fb::WindowRequestKind, request_id: u64) -> Vec<u8> {
    window_request(kind, request_id, 0, None)
}

fn window_request(
    kind: fb::WindowRequestKind,
    request_id: u64,
    window_id: u64,
    geometry: Option<fb::WireRect>,
) -> Vec<u8> {
    window_request_with_sequence(kind, request_id, window_id, geometry, 4)
}

fn window_request_with_sequence(
    kind: fb::WindowRequestKind,
    request_id: u64,
    window_id: u64,
    geometry: Option<fb::WireRect>,
    sequence: u64,
) -> Vec<u8> {
    window_request_with_flags(kind, request_id, window_id, geometry, sequence, 0)
}

fn window_request_with_flags(
    kind: fb::WindowRequestKind,
    request_id: u64,
    window_id: u64,
    geometry: Option<fb::WireRect>,
    sequence: u64,
    flags: u32,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let request = fb::WindowRequest::create(
        &mut builder,
        &fb::WindowRequestArgs {
            kind,
            window_id,
            geometry: geometry.as_ref(),
            app_id: None,
            title: None,
            flags,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id,
            payload_type: fb::Payload::WindowRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

fn workspace_request(
    kind: fb::WindowRequestKind,
    window_id: u64,
    monitor_id: i64,
    workspace_id: u32,
    flags: u32,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let request = fb::WindowRequest::create(
        &mut builder,
        &fb::WindowRequestArgs {
            kind,
            window_id,
            monitor_id,
            workspace_id,
            flags,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 4,
            request_id: 0,
            payload_type: fb::Payload::WindowRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

fn workspace_drop_request(
    window_id: u64,
    monitor_id: i64,
    workspace_id: u32,
    flags: u32,
    geometry: Option<fb::WireRect>,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let request = fb::WindowRequest::create(
        &mut builder,
        &fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::MoveWindowToWorkspace,
            window_id,
            geometry: geometry.as_ref(),
            monitor_id,
            workspace_id,
            flags,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 4,
            request_id: 0,
            payload_type: fb::Payload::WindowRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

fn system_bar_request(
    side: fb::SystemBarSide,
    monitor_ids: &[i64],
    thickness: f64,
    maximize_padding: f64,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let monitor_ids = builder.create_vector(monitor_ids);
    let request = fb::WindowRequest::create(
        &mut builder,
        &fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::ConfigureSystemBar,
            system_bar_side: side,
            system_bar_monitor_ids: Some(monitor_ids),
            system_bar_thickness: thickness,
            maximize_padding,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 4,
            request_id: 41,
            payload_type: fb::Payload::WindowRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn dart_system_bar_request_updates_the_complete_native_work_area() {
    let mut bridge = bridge();
    let response = bridge
        .handle(include_bytes!(
            "../../../../../protocol/golden/dart_system_bar.denw"
        ))
        .unwrap();
    assert!(response.is_some());

    let work_area = bridge.take_work_area_update().unwrap();
    assert_eq!(work_area.system_bar.side, SystemBarSide::Right);
    assert_eq!(work_area.system_bar.outputs, ["left", "main"]);
    assert_eq!(work_area.system_bar.thickness, 46.0);
    assert_eq!(work_area.maximize_padding, 18.0);
}

#[test]
fn dart_edge_swipe_regions_follow_window_regions_intact() {
    // The Dart encoder writes this struct vector after the window regions;
    // both must keep their 8-byte alignment for every field to decode.
    let mut bridge = bridge();
    bridge
        .handle(include_bytes!(
            "../../../../../protocol/golden/dart_input_edges.denw"
        ))
        .unwrap();
    let layout = bridge.take_input_layout_update().unwrap();
    assert_eq!(
        layout
            .windows
            .iter()
            .map(|window| (window.object_id, window.z, window.flags))
            .collect::<Vec<_>>(),
        [
            (0x1_0000_0002, 2, 5),
            (0x1_0000_0001, 1, 1),
            (0x1_0000_0000, 0, 5),
        ]
    );
    assert_eq!(layout.windows[0].rect.x, -6.0);
    let strip = |x| InputRect {
        x,
        y: 48.0,
        width: 24.0,
        height: 1288.5,
    };
    assert_eq!(
        layout.edge_swipe_regions,
        [
            EdgeSwipeRegion {
                rect: strip(0.0),
                edge: InputEdge::Left,
            },
            EdgeSwipeRegion {
                rect: strip(586.25),
                edge: InputEdge::Right,
            },
        ]
    );
}

#[test]
fn legacy_system_bar_request_retains_native_work_area_metrics() {
    let mut bridge = bridge();
    let request = system_bar_request(fb::SystemBarSide::Bottom, &[9], -1.0, -1.0);
    assert!(bridge.handle(&request).unwrap().is_some());

    let work_area = bridge.take_work_area_update().unwrap();
    assert_eq!(work_area.system_bar.side, SystemBarSide::Bottom);
    assert_eq!(work_area.system_bar.outputs, ["main"]);
    assert_eq!(work_area.system_bar.thickness, 32.0);
    assert_eq!(work_area.maximize_padding, 10.0);
}

#[test]
fn mobile_work_area_can_transition_to_desktop_and_back() {
    let mut bridge = bridge();
    bridge.work_area.system_bar.side = SystemBarSide::Hidden;
    bridge.work_area.system_bar.outputs.clear();
    bridge.work_area.system_bar.thickness = 0.0;
    bridge.work_area.maximize_padding = 0.0;
    let desktop = system_bar_request(fb::SystemBarSide::Bottom, &[9], 60.0, 8.0);
    let response = bridge.handle(&desktop).unwrap().unwrap();
    let envelope = fb::root_as_envelope(response).unwrap();
    let layout = envelope
        .payload_as_window_response()
        .unwrap()
        .display_layout()
        .unwrap();
    assert_eq!(layout.system_bar_side(), fb::SystemBarSide::Bottom);
    assert_eq!(layout.system_bar_monitor_id(), 9);
    assert_eq!(layout.system_bar_thickness(), 60.0);
    assert_eq!(layout.maximize_padding(), 8.0);
    let work_area = bridge.take_work_area_update().unwrap();
    assert_eq!(work_area.system_bar.outputs, ["main"]);
    assert_eq!(work_area.system_bar.thickness, 60.0);
    assert_eq!(work_area.maximize_padding, 8.0);

    let mobile = system_bar_request(fb::SystemBarSide::Hidden, &[], 0.0, 0.0);
    let response = bridge.handle(&mobile).unwrap().unwrap();
    let envelope = fb::root_as_envelope(response).unwrap();
    let layout = envelope
        .payload_as_window_response()
        .unwrap()
        .display_layout()
        .unwrap();
    assert_eq!(layout.system_bar_side(), fb::SystemBarSide::Hidden);
    assert_eq!(layout.system_bar_monitor_id(), -1);
    assert_eq!(layout.system_bar_monitor_ids().unwrap().len(), 0);
    assert_eq!(layout.system_bar_thickness(), 0.0);
    assert_eq!(layout.maximize_padding(), 0.0);
    let work_area = bridge.take_work_area_update().unwrap();
    assert_eq!(work_area.system_bar.side, SystemBarSide::Hidden);
    assert!(work_area.system_bar.outputs.is_empty());
    assert_eq!(work_area.system_bar.thickness, 0.0);
    assert_eq!(work_area.maximize_padding, 0.0);

    assert!(bridge.handle(&desktop).unwrap().is_some());
    assert_eq!(
        bridge.take_work_area_update().unwrap().maximize_padding,
        8.0
    );
}

#[test]
fn desktop_padding_can_be_configured_without_a_panel() {
    let mut bridge = bridge();
    let request = system_bar_request(fb::SystemBarSide::Hidden, &[], 0.0, 12.0);
    assert!(bridge.handle(&request).unwrap().is_some());
    let work_area = bridge.take_work_area_update().unwrap();
    assert_eq!(work_area.system_bar.side, SystemBarSide::Hidden);
    assert_eq!(work_area.maximize_padding, 12.0);
}

#[test]
fn system_bar_request_requires_hosts_and_thickness_only_when_visible() {
    let mut bridge = bridge();
    for request in [
        system_bar_request(fb::SystemBarSide::Hidden, &[9], 0.0, 0.0),
        system_bar_request(fb::SystemBarSide::Hidden, &[], 32.0, 0.0),
        system_bar_request(fb::SystemBarSide::Bottom, &[], 32.0, 8.0),
        system_bar_request(fb::SystemBarSide::Bottom, &[9], 0.0, 8.0),
    ] {
        assert!(bridge.handle(&request).is_err());
        assert!(bridge.take_work_area_update().is_none());
    }
}

#[test]
fn system_bar_request_rejects_invalid_work_area_metrics() {
    let mut bridge = bridge();
    for request in [
        system_bar_request(fb::SystemBarSide::Top, &[9], f64::NAN, 10.0),
        system_bar_request(
            fb::SystemBarSide::Top,
            &[9],
            32.0,
            MAX_MAXIMIZE_PADDING + 1.0,
        ),
    ] {
        assert!(matches!(bridge.handle(&request), Err(WireError::Payload)));
        assert!(bridge.take_work_area_update().is_none());
    }
}

#[test]
fn display_layout_says_how_an_output_is_turned() {
    let topology = TopologyManager::new([OutputSpec {
        id: OutputId(7),
        name: "DSI-1".into(),
        position: LogicalPoint::new(0, 0),
        mode: PixelSize::new(1080, 2400),
        scale_120: 240,
        refresh_millihz: 120_000,
        transform: OutputTransform::Rotate270,
    }])
    .unwrap();
    let snapshot = topology.snapshot();
    let atlas = AtlasPlan::for_snapshot(&snapshot).unwrap();
    let mut bridge = WireBridge::new(&snapshot, &atlas, WorkAreaOptions::default()).unwrap();
    let request = request(fb::WindowRequestKind::GetDisplayLayout, 44);
    let response = bridge.handle(&request).unwrap().unwrap();
    let outputs = fb::root_as_envelope(response)
        .unwrap()
        .payload_as_window_response()
        .unwrap()
        .display_layout()
        .unwrap()
        .outputs()
        .unwrap();
    // wl_output.transform's 270.
    assert_eq!(outputs.get(0).transform(), 3);
}

#[test]
fn display_layout_carries_authoritative_active_workspaces() {
    let mut bridge = bridge();
    let update = bridge.update_active_workspace(9, 4).unwrap().to_vec();
    let envelope = fb::root_as_envelope(&update).unwrap();
    let layout = envelope
        .payload_as_window_response()
        .unwrap()
        .display_layout()
        .unwrap();
    let outputs = layout.outputs().unwrap();
    let workspaces = outputs
        .iter()
        .map(|output| (output.monitor_id(), output.active_workspace()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(workspaces, BTreeMap::from([(7, 1), (9, 4)]));

    let request = request(fb::WindowRequestKind::GetDisplayLayout, 44);
    let response = bridge.handle(&request).unwrap().unwrap();
    let envelope = fb::root_as_envelope(response).unwrap();
    let outputs = envelope
        .payload_as_window_response()
        .unwrap()
        .display_layout()
        .unwrap()
        .outputs()
        .unwrap();
    assert_eq!(
        outputs
            .iter()
            .find(|output| output.monitor_id() == 9)
            .unwrap()
            .active_workspace(),
        4
    );
}

#[test]
fn workspace_requests_preserve_monitor_membership_and_follow_policy() {
    let mut bridge = bridge();
    assert!(
        bridge
            .handle(&workspace_request(
                fb::WindowRequestKind::SwitchWorkspace,
                0,
                9,
                4,
                0,
            ))
            .unwrap()
            .is_none()
    );
    assert!(
        bridge
            .handle(&workspace_request(
                fb::WindowRequestKind::MoveWindowToWorkspace,
                42,
                7,
                3,
                1,
            ))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![
            WindowCommand::SwitchWorkspace {
                monitor_id: 9,
                workspace_id: 4,
            },
            WindowCommand::MoveToWorkspace {
                window_id: 42,
                monitor_id: Some(7),
                workspace_id: 3,
                follow: true,
            },
        ]
    );
}

#[test]
fn workspace_drops_resolve_on_one_output_and_previews_end_without_geometry() {
    let geometry = fb::WireRect::new(100.0, 200.0, 800.0, 600.0);
    let expected = WindowGeometry {
        x: 100.0,
        y: 200.0,
        width: 800.0,
        height: 600.0,
    };
    let mut bridge = bridge();
    for request in [
        workspace_drop_request(42, 7, 3, 2, Some(geometry)),
        workspace_drop_request(42, 7, 3, 4, Some(geometry)),
        workspace_drop_request(42, 7, 3, 4, None),
    ] {
        assert!(bridge.handle(&request).unwrap().is_none());
    }
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![
            WindowCommand::DropOnWorkspace {
                window_id: 42,
                monitor_id: 7,
                workspace_id: 3,
                geometry: expected,
            },
            WindowCommand::PreviewWorkspaceDrop {
                window_id: 42,
                monitor_id: 7,
                workspace_id: 3,
                geometry: Some(expected),
            },
            WindowCommand::PreviewWorkspaceDrop {
                window_id: 42,
                monitor_id: 7,
                workspace_id: 3,
                geometry: None,
            },
        ]
    );

    assert!(matches!(
        bridge.handle(&workspace_drop_request(42, 7, 3, 2, None)),
        Err(WireError::Geometry)
    ));
    assert!(matches!(
        bridge.handle(&workspace_drop_request(42, -1, 3, 2, Some(geometry))),
        Err(WireError::Identity)
    ));
    // Scrolling strips extend left of their output.
    assert!(
        bridge
            .handle(&workspace_drop_request(
                42,
                7,
                3,
                4,
                Some(fb::WireRect::new(-1_200.0, 300.0, 2.0, 2.0)),
            ))
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        bridge.drain_window_commands().next(),
        Some(WindowCommand::PreviewWorkspaceDrop {
            geometry: Some(WindowGeometry { x: -1_200.0, .. }),
            ..
        })
    ));
    for flags in [3, 6, 8] {
        assert!(matches!(
            bridge.handle(&workspace_drop_request(42, 7, 3, flags, Some(geometry))),
            Err(WireError::Flags)
        ));
    }
}

#[test]
fn taskbar_minimize_targets_native_window_state_without_geometry() {
    let mut bridge = bridge();
    assert!(
        bridge
            .handle(&window_request(
                fb::WindowRequestKind::MinimizeWindow,
                0,
                42,
                None
            ))
            .unwrap()
            .is_none()
    );
    let commands = bridge.drain_window_commands().collect::<Vec<_>>();
    assert_eq!(commands, vec![WindowCommand::Minimize { window_id: 42 }]);
    assert_eq!(commands[0].window_id(), Some(42));
}

#[test]
fn navigate_back_targets_one_window() {
    let mut wire = bridge();
    assert!(
        wire.handle(&window_request(
            fb::WindowRequestKind::NavigateBack,
            0,
            42,
            None
        ))
        .unwrap()
        .is_none()
    );
    let commands = wire.drain_window_commands().collect::<Vec<_>>();
    assert_eq!(
        commands,
        vec![WindowCommand::NavigateBack { window_id: 42 }]
    );
    assert_eq!(commands[0].window_id(), Some(42));
    assert!(matches!(
        bridge().handle(&request(fb::WindowRequestKind::NavigateBack, 0)),
        Err(WireError::Identity)
    ));
}

#[test]
fn input_layout_decodes_edge_swipe_regions() {
    let rect = |x| fb::WireRect::new(x, 48.0, 24.0, 700.0);
    let edges = [
        fb::EdgeSwipeRegion::new(&rect(0.0), fb::InputEdge::Left),
        fb::EdgeSwipeRegion::new(&rect(376.0), fb::InputEdge::Right),
    ];
    let mut wire = bridge();
    wire.handle(&input_layout_with_edges(&[], &[], &[], &edges, 0))
        .unwrap();
    let layout = wire.take_input_layout_update().unwrap();
    assert_eq!(
        layout.edge_swipe_regions,
        vec![
            EdgeSwipeRegion {
                rect: InputRect {
                    x: 0.0,
                    y: 48.0,
                    width: 24.0,
                    height: 700.0,
                },
                edge: InputEdge::Left,
            },
            EdgeSwipeRegion {
                rect: InputRect {
                    x: 376.0,
                    y: 48.0,
                    width: 24.0,
                    height: 700.0,
                },
                edge: InputEdge::Right,
            },
        ]
    );

    let unknown = [fb::EdgeSwipeRegion::new(&rect(0.0), fb::InputEdge(9))];
    assert!(matches!(
        bridge().handle(&input_layout_with_edges(&[], &[], &[], &unknown, 0)),
        Err(WireError::Payload)
    ));
}

#[test]
fn taskbar_minimize_rejects_missing_identity_and_unknown_flags() {
    assert!(matches!(
        bridge().handle(&request(fb::WindowRequestKind::MinimizeWindow, 0)),
        Err(WireError::Identity)
    ));
    assert!(matches!(
        bridge().handle(&window_request_with_flags(
            fb::WindowRequestKind::MinimizeWindow,
            0,
            42,
            None,
            4,
            1,
        )),
        Err(WireError::Flags)
    ));
}

#[test]
fn configure_window_distinguishes_layout_drops_from_exact_geometry() {
    let geometry = fb::WireRect::new(100.0, 200.0, 800.0, 600.0);
    let mut bridge = bridge();
    assert!(
        bridge
            .handle(&window_request_with_flags(
                fb::WindowRequestKind::ConfigureWindow,
                0,
                42,
                Some(geometry),
                4,
                2,
            ))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![WindowCommand::Configure {
            window_id: 42,
            geometry: WindowGeometry {
                x: 100.0,
                y: 200.0,
                width: 800.0,
                height: 600.0,
            },
            exact: false,
            layout_drop: true,
        }]
    );

    assert!(matches!(
        bridge.handle(&window_request_with_flags(
            fb::WindowRequestKind::ConfigureWindow,
            0,
            42,
            Some(geometry),
            5,
            3,
        )),
        Err(WireError::Flags)
    ));
}

fn place_request(args: fb::WindowRequestArgs, request_id: u64, sequence: u64) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let request = fb::WindowRequest::create(&mut builder, &args);
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id,
            payload_type: fb::Payload::WindowRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn a_place_is_a_rule_and_is_answered_by_its_request() {
    let left_half = fb::WireRect::new(0.0, 0.0, 0.5, 1.0);
    let mut bridge = bridge();
    assert!(
        bridge
            .handle(&place_request(
                fb::WindowRequestArgs {
                    kind: fb::WindowRequestKind::PlaceWindow,
                    window_id: 42,
                    place_kind: fb::WindowPlaceKind::Area,
                    place_share: Some(&left_half),
                    monitor_id: 3,
                    ..Default::default()
                },
                9,
                4,
            ))
            .unwrap()
            .is_none()
    );
    assert!(
        bridge
            .handle(&place_request(
                fb::WindowRequestArgs {
                    kind: fb::WindowRequestKind::ResolveWindowPlace,
                    window_id: 42,
                    place_kind: fb::WindowPlaceKind::Restore,
                    ..Default::default()
                },
                10,
                5,
            ))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![
            WindowCommand::Place {
                window_id: 42,
                request_id: 9,
                place: WindowPlace::Area {
                    monitor_id: Some(3),
                    share: WindowGeometry {
                        x: 0.0,
                        y: 0.0,
                        width: 0.5,
                        height: 1.0,
                    },
                },
                apply: true,
            },
            WindowCommand::Place {
                window_id: 42,
                request_id: 10,
                place: WindowPlace::Restore,
                apply: false,
            },
        ]
    );

    // Without a request id there is nothing to answer.
    assert!(matches!(
        bridge.handle(&place_request(
            fb::WindowRequestArgs {
                kind: fb::WindowRequestKind::PlaceWindow,
                window_id: 42,
                place_kind: fb::WindowPlaceKind::Restore,
                ..Default::default()
            },
            0,
            6,
        )),
        Err(WireError::RequestId)
    ));
    // A share never leaves the work area.
    let beyond = fb::WireRect::new(0.5, 0.0, 0.75, 1.0);
    assert!(matches!(
        bridge.handle(&place_request(
            fb::WindowRequestArgs {
                kind: fb::WindowRequestKind::PlaceWindow,
                window_id: 42,
                place_kind: fb::WindowPlaceKind::Area,
                place_share: Some(&beyond),
                ..Default::default()
            },
            11,
            7,
        )),
        Err(WireError::Geometry)
    ));

    let answer = bridge
        .encode_window_place_result(WindowPlaceResult {
            request_id: 9,
            window_id: 42,
            status: WindowPlaceStatus::Adjusted,
            frame: WindowGeometry {
                x: 0.0,
                y: 40.0,
                width: 960.0,
                height: 1040.0,
            },
            geometry: WindowGeometry {
                x: 1.0,
                y: 72.0,
                width: 958.0,
                height: 1007.0,
            },
            monitor_id: 3,
        })
        .unwrap()
        .to_vec();
    let envelope = fb::root_as_envelope(&answer).unwrap();
    assert_eq!(envelope.request_id(), 9);
    let response = envelope.payload_as_window_response().unwrap();
    assert_eq!(response.kind(), fb::WindowResponseKind::Place);
    assert!(response.success());
    assert_eq!(response.window_id(), 42);
    assert_eq!(response.place_status(), fb::WindowPlaceStatus::Adjusted);
    assert_eq!(response.frame().unwrap().height(), 1040.0);
    assert_eq!(response.geometry().unwrap().y(), 72.0);
    assert_eq!(response.monitor_id(), 3);
}

#[test]
fn a_shell_drag_names_a_window_and_the_edges_it_resizes() {
    let mut bridge = bridge();
    let begin = |kind, flags, sequence| {
        place_request(
            fb::WindowRequestArgs {
                kind,
                window_id: 42,
                flags,
                ..Default::default()
            },
            0,
            sequence,
        )
    };
    bridge
        .handle(&begin(fb::WindowRequestKind::BeginWindowMove, 0, 4))
        .unwrap();
    bridge
        .handle(&begin(
            fb::WindowRequestKind::BeginWindowResize,
            WINDOW_RESIZE_BOTTOM | WINDOW_RESIZE_RIGHT,
            5,
        ))
        .unwrap();
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![
            WindowCommand::BeginMove { window_id: 42 },
            WindowCommand::BeginResize {
                window_id: 42,
                edges: WINDOW_RESIZE_BOTTOM | WINDOW_RESIZE_RIGHT,
            },
        ]
    );
    // No edge, both edges of one axis, and unknown bits are not a resize.
    for (flags, sequence) in [
        (0, 6),
        (WINDOW_RESIZE_LEFT | WINDOW_RESIZE_RIGHT, 7),
        (1 << 4, 8),
    ] {
        assert!(matches!(
            bridge.handle(&begin(
                fb::WindowRequestKind::BeginWindowResize,
                flags,
                sequence
            )),
            Err(WireError::Flags)
        ));
    }
}

#[test]
fn the_shell_declares_the_frame_it_draws() {
    let frame = fb::WireInsets::new(1.0, 32.0, 1.0, 1.0);
    let title_bar_only = fb::WireInsets::new(0.0, 32.0, 0.0, 0.0);
    let mut bridge = bridge();
    bridge
        .handle(&place_request(
            fb::WindowRequestArgs {
                kind: fb::WindowRequestKind::ConfigureWindowFrame,
                frame_margins: Some(&frame),
                maximized_frame_margins: Some(&title_bar_only),
                ..Default::default()
            },
            0,
            4,
        ))
        .unwrap();
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![WindowCommand::ConfigureFrame {
            monitor_id: None,
            margins: WindowFrameMargins {
                left: 1,
                top: 32,
                right: 1,
                bottom: 1,
            },
            maximized: Some(WindowFrameMargins {
                left: 0,
                top: 32,
                right: 0,
                bottom: 0,
            }),
        }]
    );

    let negative = fb::WireInsets::new(-1.0, 0.0, 0.0, 0.0);
    assert!(matches!(
        bridge.handle(&place_request(
            fb::WindowRequestArgs {
                kind: fb::WindowRequestKind::ConfigureWindowFrame,
                frame_margins: Some(&negative),
                ..Default::default()
            },
            0,
            5,
        )),
        Err(WireError::Geometry)
    ));
}

#[test]
fn dart_places_and_frames_keep_every_inline_rectangle() {
    // The Dart encoder writes each rectangle inline in the request table;
    // all of them must keep their 8-byte alignment beside the identities.
    let mut bridge = bridge();
    bridge
        .handle(include_bytes!(
            "../../../../../protocol/golden/dart_window_place.denw"
        ))
        .unwrap();
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![WindowCommand::Place {
            window_id: 0x1_0000_0042,
            request_id: 77,
            place: WindowPlace::Area {
                monitor_id: Some(7),
                share: WindowGeometry {
                    x: 0.5,
                    y: 0.0,
                    width: 0.5,
                    height: 1.0,
                },
            },
            apply: true,
        }]
    );

    let mut bridge = self::bridge();
    bridge
        .handle(include_bytes!(
            "../../../../../protocol/golden/dart_window_frame.denw"
        ))
        .unwrap();
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![WindowCommand::ConfigureFrame {
            monitor_id: None,
            margins: WindowFrameMargins {
                left: 1,
                top: 34,
                right: 1,
                bottom: 1,
            },
            maximized: Some(WindowFrameMargins {
                left: 0,
                top: 34,
                right: 0,
                bottom: 0,
            }),
        }]
    );
}

fn pet_request(args: fb::PetRequestArgs) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let request = fb::PetRequest::create(&mut builder, &args);
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 4,
            request_id: 0,
            payload_type: fb::Payload::PetRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn pet_requests_carry_the_shells_hold_and_velocity() {
    let mut bridge = bridge();
    let hold = pet_request(fb::PetRequestArgs {
        kind: fb::PetRequestKind::Hold,
        pet_id: 5,
        window_id: 9,
        hold: 1,
        share: 0.25,
        ..Default::default()
    });
    let free = pet_request(fb::PetRequestArgs {
        kind: fb::PetRequestKind::Hold,
        pet_id: 5,
        ..Default::default()
    });
    let carried = pet_request(fb::PetRequestArgs {
        kind: fb::PetRequestKind::Carried,
        pet_id: 5,
        velocity_x: -120.0,
        velocity_y: 30.5,
        ..Default::default()
    });
    for request in [&hold, &free, &carried] {
        assert!(bridge.handle(request).unwrap().is_none());
    }
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![
            WindowCommand::HoldPet {
                pet_id: 5,
                hold: Some((9, 1, 0.25)),
            },
            WindowCommand::HoldPet {
                pet_id: 5,
                hold: None,
            },
            WindowCommand::CarryPet {
                pet_id: 5,
                velocity_x: -120.0,
                velocity_y: 30.5,
            },
        ]
    );
}

#[test]
fn pet_requests_reject_malformed_values() {
    let mut bridge = bridge();
    let rejected = [
        // No pet.
        fb::PetRequestArgs {
            kind: fb::PetRequestKind::Carried,
            ..Default::default()
        },
        // A share beyond the edge.
        fb::PetRequestArgs {
            kind: fb::PetRequestKind::Hold,
            pet_id: 5,
            window_id: 9,
            hold: 1,
            share: 1.5,
            ..Default::default()
        },
        // An endless velocity.
        fb::PetRequestArgs {
            kind: fb::PetRequestKind::Carried,
            pet_id: 5,
            velocity_x: f64::INFINITY,
            ..Default::default()
        },
    ];
    for args in rejected {
        assert!(bridge.handle(&pet_request(args)).is_err());
    }
    assert_eq!(bridge.drain_window_commands().count(), 0);
}

fn input_layout(
    shell_regions: &[fb::WireRect],
    windows: &[fb::InputWindowRegion],
    flags: u32,
) -> Vec<u8> {
    input_layout_with_visible(shell_regions, windows, &[], flags)
}

#[test]
fn input_layout_selects_presentation_without_changing_legacy_defaults() {
    for (flags, expected) in [
        (0, None),
        (INPUT_LAYOUT_MOBILE_PRESENTATION, None),
        (INPUT_LAYOUT_PRESENTATION_SPECIFIED, Some(false)),
        (
            INPUT_LAYOUT_PRESENTATION_SPECIFIED | INPUT_LAYOUT_MOBILE_PRESENTATION,
            Some(true),
        ),
    ] {
        let mut bridge = bridge();
        assert!(bridge.handle(&input_layout(&[], &[], flags)).is_ok());
        assert_eq!(
            bridge
                .take_input_layout_update()
                .unwrap()
                .mobile_presentation(),
            expected
        );
    }
}

fn input_layout_with_visible(
    shell_regions: &[fb::WireRect],
    windows: &[fb::InputWindowRegion],
    visible_surface_ids: &[u64],
    flags: u32,
) -> Vec<u8> {
    input_layout_with_edges(shell_regions, windows, visible_surface_ids, &[], flags)
}

fn input_layout_with_edges(
    shell_regions: &[fb::WireRect],
    windows: &[fb::InputWindowRegion],
    visible_surface_ids: &[u64],
    edge_swipe_regions: &[fb::EdgeSwipeRegion],
    flags: u32,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let shell_regions = builder.create_vector(shell_regions);
    let windows = builder.create_vector(windows);
    let visible_surface_ids = builder.create_vector(visible_surface_ids);
    let edge_swipe_regions =
        (!edge_swipe_regions.is_empty()).then(|| builder.create_vector(edge_swipe_regions));
    let layout = fb::InputLayout::create(
        &mut builder,
        &fb::InputLayoutArgs {
            epoch: 7,
            flags,
            shell_regions: Some(shell_regions),
            windows: Some(windows),
            visible_surface_ids: Some(visible_surface_ids),
            software_keyboard_regions: None,
            edge_swipe_regions,
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 9,
            payload_type: fb::Payload::InputLayout,
            payload: Some(layout.as_union_value()),
            ..Default::default()
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn panel_dismissal_decodes_as_an_intent_not_a_key() {
    let mut builder = FlatBufferBuilder::new();
    let command = fb::KeyboardCommand::create(
        &mut builder,
        &fb::KeyboardCommandArgs {
            kind: fb::KeyboardCommandKind::DismissPanel,
            activation_serial: 42,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 1,
            payload_type: fb::Payload::KeyboardCommand,
            payload: Some(command.as_union_value()),
            ..Default::default()
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    let mut bridge = bridge();
    bridge.handle(builder.finished_data()).unwrap();
    assert_eq!(
        bridge.pending_keyboard_commands.pop_front().unwrap(),
        KeyboardCommand::DismissPanel {
            activation_serial: 42
        }
    );
}

fn panel_motion(height: u32, duration_ms: u32) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let command = fb::KeyboardCommand::create(
        &mut builder,
        &fb::KeyboardCommandArgs {
            kind: fb::KeyboardCommandKind::PanelMotion,
            panel_height: height,
            panel_duration_ms: duration_ms,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 1,
            payload_type: fb::Payload::KeyboardCommand,
            payload: Some(command.as_union_value()),
            ..Default::default()
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn panel_motion_decodes_height_and_duration_within_bounds() {
    let mut bridge = bridge();
    bridge.handle(&panel_motion(368, 420)).unwrap();
    bridge.handle(&panel_motion(0, 0)).unwrap();
    assert_eq!(
        bridge
            .pending_keyboard_commands
            .drain(..)
            .collect::<Vec<_>>(),
        [
            KeyboardCommand::PanelMotion {
                height: 368,
                duration_ms: 420
            },
            KeyboardCommand::PanelMotion {
                height: 0,
                duration_ms: 0
            },
        ]
    );
    for (height, duration_ms) in [
        (MAX_KEYBOARD_PANEL_HEIGHT + 1, 0),
        (0, MAX_KEYBOARD_PANEL_DURATION_MS + 1),
    ] {
        assert!(bridge.handle(&panel_motion(height, duration_ms)).is_err());
    }
    assert!(bridge.pending_keyboard_commands.is_empty());
}

#[test]
fn next_layout_decodes_without_a_payload() {
    let mut bridge = bridge();
    bridge
        .handle(&keyboard_command(
            fb::KeyboardCommandKind::NextLayout,
            None,
            None,
            0,
        ))
        .unwrap();
    assert_eq!(
        bridge.pending_keyboard_commands.pop_front().unwrap(),
        KeyboardCommand::NextLayout
    );
    for (text, key, flags) in [(Some("a"), None, 0), (None, Some("a"), 0), (None, None, 1)] {
        assert!(
            bridge
                .handle(&keyboard_command(
                    fb::KeyboardCommandKind::NextLayout,
                    text,
                    key,
                    flags
                ))
                .is_err()
        );
    }
    assert!(bridge.pending_keyboard_commands.is_empty());
}

#[test]
fn clipboard_selection_keyboard_commands_decode_without_a_payload() {
    let mut bridge = bridge();
    let cases = [
        (fb::KeyboardCommandKind::Copy, KeyboardCommand::Copy),
        (fb::KeyboardCommandKind::Cut, KeyboardCommand::Cut),
        (fb::KeyboardCommandKind::Paste, KeyboardCommand::Paste),
        (fb::KeyboardCommandKind::SelectAll, KeyboardCommand::SelectAll),
    ];
    for (kind, expected) in cases {
        bridge
            .handle(&keyboard_command(kind, None, None, 0))
            .unwrap();
        assert_eq!(
            bridge.pending_keyboard_commands.pop_front().unwrap(),
            expected
        );
        for (text, key, flags) in [(Some("a"), None, 0), (None, Some("a"), 0), (None, None, 1)] {
            assert!(
                bridge
                    .handle(&keyboard_command(kind, text, key, flags))
                    .is_err()
            );
        }
    }
    assert!(bridge.pending_keyboard_commands.is_empty());
}

fn keyboard_command(
    kind: fb::KeyboardCommandKind,
    text: Option<&str>,
    key: Option<&str>,
    flags: u32,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let text = text.map(|value| builder.create_string(value));
    let key = key.map(|value| builder.create_string(value));
    let command = fb::KeyboardCommand::create(
        &mut builder,
        &fb::KeyboardCommandArgs {
            kind,
            text,
            key,
            flags,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 11,
            payload_type: fb::Payload::KeyboardCommand,
            payload: Some(command.as_union_value()),
            ..Default::default()
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

fn notification_command(
    kind: fb::DesktopNotificationCommandKind,
    notification_id: u32,
    action_key: Option<&str>,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let action_key = action_key.map(|value| builder.create_string(value));
    let command = fb::DesktopNotificationCommand::create(
        &mut builder,
        &fb::DesktopNotificationCommandArgs {
            kind,
            notification_id,
            action_key,
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 12,
            payload_type: fb::Payload::DesktopNotificationCommand,
            payload: Some(command.as_union_value()),
            ..Default::default()
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

fn xembed_tray_command(kind: fb::XEmbedTrayCommandKind, window_id: u32, x: i32, y: i32) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let command = fb::XEmbedTrayCommand::create(
        &mut builder,
        &fb::XEmbedTrayCommandArgs {
            kind,
            window_id,
            x,
            y,
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 14,
            payload_type: fb::Payload::XEmbedTrayCommand,
            payload: Some(command.as_union_value()),
            ..Default::default()
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn enforces_message_collection_and_command_queue_limits() {
    let mut bridge = bridge();
    assert!(matches!(
        bridge.handle(&vec![0; MAX_MESSAGE_BYTES + 1]),
        Err(WireError::Size(size)) if size == MAX_MESSAGE_BYTES + 1
    ));

    let rect = fb::WireRect::new(0.0, 0.0, 1.0, 1.0);
    let shell_regions = vec![rect; MAX_REGIONS + 1];
    assert!(matches!(
        bridge.handle(&input_layout(&shell_regions, &[], 0)),
        Err(WireError::Count)
    ));

    bridge.pending_window_commands =
        vec![WindowCommand::Close { window_id: 1 }; MAX_PENDING_WINDOW_COMMANDS]
            .into_iter()
            .collect();
    assert!(matches!(
        bridge.handle(&window_request(
            fb::WindowRequestKind::CloseWindow,
            0,
            1,
            None,
        )),
        Err(WireError::Count)
    ));

    bridge.pending_keyboard_commands =
        vec![KeyboardCommand::Text("a".into()); MAX_PENDING_KEYBOARD_COMMANDS]
            .into_iter()
            .collect();
    assert!(matches!(
        bridge.handle(&keyboard_command(
            fb::KeyboardCommandKind::Text,
            Some("a"),
            None,
            0,
        )),
        Err(WireError::Count)
    ));

    bridge.pending_notification_commands = vec![
        NotificationCommand::Dismiss { notification_id: 1 };
        MAX_PENDING_NOTIFICATION_COMMANDS
    ]
    .into_iter()
    .collect();
    assert!(matches!(
        bridge.handle(&notification_command(
            fb::DesktopNotificationCommandKind::Dismiss,
            1,
            None,
        )),
        Err(WireError::Count)
    ));

    bridge.pending_xembed_tray_commands = vec![
        XEmbedTrayCommand {
            action: XEmbedTrayAction::Activate,
            window_id: 1,
            x: 0,
            y: 0,
        };
        MAX_PENDING_XEMBED_TRAY_COMMANDS
    ]
    .into_iter()
    .collect();
    assert!(matches!(
        bridge.handle(&xembed_tray_command(
            fb::XEmbedTrayCommandKind::Activate,
            1,
            0,
            0,
        )),
        Err(WireError::Count)
    ));
}

#[test]
fn encodes_atomic_cursor_states_and_rejects_invalid_values_without_sequence_gaps() {
    let mut bridge = bridge();
    let invalid_named = CursorStateDescription {
        epoch: 1,
        kind: CursorStateKind::Named,
        shape: " \t\n ".into(),
        hotspot_x: 0.0,
        hotspot_y: 0.0,
        surfaces: Vec::new(),
        drag_active: false,
        drag_surfaces: Vec::new(),
    };
    assert!(matches!(
        bridge.encode_cursor_state(&invalid_named),
        Err(WireError::Payload)
    ));

    let mut state = CursorStateDescription {
        epoch: 27,
        kind: CursorStateKind::Surface,
        shape: String::new(),
        hotspot_x: 4.5,
        hotspot_y: 7.25,
        drag_active: false,
        drag_surfaces: Vec::new(),
        surfaces: vec![SurfaceLayerDescription {
            surface_id: 91,
            parent_surface_id: 0,
            popup_root_surface_id: 0,
            role: SurfaceRoleDescription::Root,
            texture_id: 501,
            width: 32,
            height: 48,
            surface_x: 0.0,
            surface_y: 0.0,
            surface_width: 16.0,
            surface_height: 24.0,
            texture_source_x: 0.0,
            texture_source_y: 0.0,
            texture_source_width: 32.0,
            texture_source_height: 48.0,
            transform: 0,
            scale_120: 240,
            composition_order: 0,
            opacity: 1.0,
            opaque: false,
            window_geometry: None,
        }],
    };
    let bytes = bridge.encode_cursor_state(&state).unwrap();
    let envelope = fb::root_as_envelope(bytes).unwrap();
    let cursor = envelope.payload_as_cursor_state().unwrap();
    let hotspot = cursor.hotspot().unwrap();
    let surface = cursor.surfaces().unwrap().get(0);
    assert_eq!(envelope.protocol_version(), PROTOCOL_VERSION);
    assert_eq!(envelope.sequence(), 1);
    assert_eq!(envelope.request_id(), 0);
    assert_eq!(envelope.payload_type(), fb::Payload::CursorState);
    assert_eq!(cursor.epoch(), 27);
    assert_eq!(cursor.kind(), fb::CursorStateKind::Surface);
    assert_eq!((hotspot.x(), hotspot.y()), (4.5, 7.25));
    assert_eq!(surface.surface_id(), 91);
    assert_eq!(surface.texture_id(), 501);
    assert_eq!(surface.scale_120(), 240);

    let named = CursorStateDescription {
        epoch: 28,
        ..CursorStateDescription::named("text")
    };
    let bytes = bridge.encode_cursor_state(&named).unwrap();
    let envelope = fb::root_as_envelope(bytes).unwrap();
    assert_eq!(envelope.sequence(), 2);
    assert_eq!(
        envelope.payload_as_cursor_state().unwrap().shape(),
        Some("text")
    );

    // Drag textures can accompany a themed cursor. A subsurface tree and
    // negative attachment offset survive the same atomic cursor epoch.
    let mut root = state.surfaces[0].clone();
    root.surface_id = 92;
    root.texture_id = 502;
    root.surface_x = -12.0;
    root.surface_y = -18.0;
    let mut child = root.clone();
    child.surface_id = 93;
    child.texture_id = 503;
    child.parent_surface_id = 92;
    child.role = SurfaceRoleDescription::Subsurface;
    child.surface_x = 3.0;
    child.surface_y = 4.0;
    child.composition_order = 1;
    state = CursorStateDescription {
        epoch: 29,
        drag_active: true,
        drag_surfaces: vec![root, child],
        ..CursorStateDescription::named("default")
    };
    let bytes = bridge.encode_cursor_state(&state).unwrap();
    let cursor = fb::root_as_envelope(bytes)
        .unwrap()
        .payload_as_cursor_state()
        .unwrap();
    assert_eq!(cursor.epoch(), 29);
    assert!(cursor.drag_active());
    assert_eq!(cursor.kind(), fb::CursorStateKind::Named);
    assert!(cursor.surfaces().unwrap().is_empty());
    let drag = cursor.drag_surfaces().unwrap();
    assert_eq!(drag.len(), 2);
    assert_eq!(drag.get(0).surface_x(), -12.0);
    assert_eq!(drag.get(0).surface_y(), -18.0);
    assert_eq!(drag.get(0).transform(), 0);
    assert_eq!(drag.get(0).scale_120(), 240);
    assert_eq!(drag.get(1).parent_surface_id(), 92);

    let mut invalid = state.clone();
    invalid.drag_active = false;
    assert!(matches!(
        bridge.encode_cursor_state(&invalid),
        Err(WireError::Payload)
    ));
    invalid = state.clone();
    invalid.drag_surfaces[1].parent_surface_id = 99;
    assert!(matches!(
        bridge.encode_cursor_state(&invalid),
        Err(WireError::Payload)
    ));
    invalid = state.clone();
    invalid.drag_surfaces[1].surface_id = 92;
    assert!(matches!(
        bridge.encode_cursor_state(&invalid),
        Err(WireError::Payload)
    ));

    // A drag need not supply artwork; completion/cancellation clears both
    // the active flag and the texture tree without leaving a stale icon.
    state.epoch += 1;
    state.drag_surfaces.clear();
    let bytes = bridge.encode_cursor_state(&state).unwrap();
    let cursor = fb::root_as_envelope(bytes)
        .unwrap()
        .payload_as_cursor_state()
        .unwrap();
    assert!(cursor.drag_active());
    assert!(cursor.drag_surfaces().unwrap().is_empty());
    state.epoch += 1;
    state.drag_active = false;
    let bytes = bridge.encode_cursor_state(&state).unwrap();
    let envelope = fb::root_as_envelope(bytes).unwrap();
    let cursor = envelope.payload_as_cursor_state().unwrap();
    assert!(!cursor.drag_active());
    assert!(cursor.drag_surfaces().unwrap().is_empty());
    assert_eq!(envelope.sequence(), 5);
}

#[test]
fn validates_cursor_payload_before_runtime_assigns_its_epoch() {
    let pending = CursorStateDescription::named("pointer");
    assert_eq!(pending.epoch, 0);
    assert!(super::validate_cursor_state_payload(&pending).is_ok());
    assert!(matches!(
        super::validate_cursor_state(&pending),
        Err(WireError::Geometry)
    ));
}

#[test]
fn malformed_truncated_and_mutated_corpus_never_panics() {
    fn exercise(bytes: &[u8]) {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut bridge = bridge();
            bridge
                .handle(bytes)
                .map(|response| response.map(<[u8]>::len))
        }));
        match outcome {
            Ok(Ok(Some(response_len))) => assert!(response_len <= MAX_MESSAGE_BYTES),
            Ok(_) => {}
            Err(_) => panic!("wire handler panicked for {} input bytes", bytes.len()),
        }
    }

    let seeds = [
        request(fb::WindowRequestKind::ListWindows, 41),
        input_layout(&[fb::WireRect::new(0.0, 0.0, 10.0, 10.0)], &[], 0),
        keyboard_command(fb::KeyboardCommandKind::Text, Some("corpus"), None, 0),
    ];
    for seed in &seeds {
        for end in 0..seed.len() {
            exercise(&seed[..end]);
        }
        for index in 0..seed.len() {
            let mut mutated = seed.clone();
            mutated[index] ^= 0xa5;
            exercise(&mutated);
        }
    }

    let mut state = 0x4d59_5df4_d0f3_3173_u64;
    for case in 0..256_usize {
        let len = (state as usize ^ case.wrapping_mul(131)) % 2048;
        let mut bytes = vec![0_u8; len];
        for byte in &mut bytes {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
        if case % 2 == 0 && bytes.len() >= 8 {
            bytes[4..8].copy_from_slice(b"DENW");
        }
        exercise(&bytes);
    }
}

fn scene_window(id: u64) -> WindowDescription {
    WindowDescription {
        object_id: id,
        surface_id: id,
        window_id: id,
        texture_id: id,
        client_texture: None,
        title: format!("window {id}"),
        app_id: "test".into(),
        width: 100,
        height: 80,
        surface_x: 0.0,
        surface_y: 0.0,
        surface_width: 100.0,
        surface_height: 80.0,
        texture_source_x: 0.0,
        texture_source_y: 0.0,
        texture_source_width: 100.0,
        texture_source_height: 80.0,
        geometry_x: 0.0,
        geometry_y: 0.0,
        geometry_width: 100.0,
        geometry_height: 80.0,
        monitor_id: 9,
        workspace_id: 1,
        transient_parent_id: 0,
        minimized: false,
        fullscreen: false,
        maximized: false,
        pinned: false,
        transform: 0,
        scale_120: 120,
        content_x: 0.0,
        content_y: 0.0,
        content_width: 100.0,
        content_height: 80.0,
        surfaces: vec![],
        suppress_animations: false,
        server_side_decorated: true,
        opacity: 1.0,
        content_kind: WindowContentKind::SurfaceTree,
        opacity_class: WindowOpacityClass::FullyOpaque,
        pet: None,
        ambient: None,
        keyboard_inset: false,
        client_title_bar: false,
        wants_attention: false,
        split_group_id: 0,
        scroll_axis: None,
    }
}

#[test]
fn metadata_updates_suppress_identical_snapshots_even_at_new_revisions() {
    let mut bridge = bridge();
    let windows = vec![scene_window(1), scene_window(2)];
    assert!(
        bridge
            .update_windows(1, windows.clone(), &BTreeSet::new())
            .unwrap()
            .0
            .is_some()
    );
    assert!(
        bridge
            .update_windows(2, windows, &BTreeSet::new())
            .unwrap()
            .0
            .is_none()
    );
    assert_eq!(bridge.windows_revision, Some(2));
}

#[test]
fn negotiated_window_deltas_preserve_order_removals_and_restored_state() {
    let mut bridge = bridge();
    let mut windows = vec![scene_window(1), scene_window(2)];
    bridge
        .update_windows(1, windows.clone(), &BTreeSet::new())
        .unwrap();
    let mut builder = FlatBufferBuilder::new();
    let req = fb::WindowRequest::create(
        &mut builder,
        &fb::WindowRequestArgs {
            window_deltas: true,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 1,
            request_id: 1,
            payload_type: fb::Payload::WindowRequest,
            payload: Some(req.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    let full = bridge.handle(builder.finished_data()).unwrap().unwrap();
    let full = fb::root_as_envelope(full)
        .unwrap()
        .payload_as_window_response()
        .unwrap()
        .windows()
        .unwrap();
    assert!(!full.delta());
    assert_eq!(full.windows().unwrap().len(), 2);

    windows[1].title = "updated".into();
    let (bytes, _) = bridge
        .update_windows(2, windows.clone(), &BTreeSet::new())
        .unwrap();
    let update = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert!(update.delta());
    assert_eq!(update.windows().unwrap().len(), 1);
    assert_eq!(update.windows().unwrap().get(0).window_id(), 2);
    assert_eq!(
        update.window_order().unwrap().iter().collect::<Vec<_>>(),
        vec![1, 2]
    );

    windows.reverse();
    let (bytes, _) = bridge
        .update_windows(3, windows.clone(), &BTreeSet::new())
        .unwrap();
    let update = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert_eq!(update.windows().unwrap().len(), 0);
    assert_eq!(
        update.window_order().unwrap().iter().collect::<Vec<_>>(),
        vec![2, 1]
    );

    let (bytes, _) = bridge
        .update_windows(4, windows, &BTreeSet::from([1]))
        .unwrap();
    let update = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert_eq!(update.windows().unwrap().get(0).window_id(), 1);
    assert_eq!(update.restored_window_ids().unwrap().get(0), 1);

    let (bytes, _) = bridge.update_windows(5, vec![], &BTreeSet::new()).unwrap();
    let update = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert!(update.delta());
    assert_eq!(update.window_order().unwrap().len(), 0);
}

#[test]
fn legacy_window_readers_continue_receiving_full_snapshots() {
    let mut bridge = bridge();
    bridge
        .update_windows(1, vec![scene_window(1)], &BTreeSet::new())
        .unwrap();
    let (bytes, _) = bridge
        .update_windows(2, vec![scene_window(1), scene_window(2)], &BTreeSet::new())
        .unwrap();
    let update = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert!(!update.delta());
    assert_eq!(update.windows().unwrap().len(), 2);
}

#[test]
fn an_invalid_window_is_left_out_instead_of_failing_the_snapshot() {
    let mut bridge = bridge();
    let mut zero_width = scene_window(2);
    zero_width.width = 0;
    let (bytes, _) = bridge
        .update_windows(
            1,
            vec![scene_window(1), zero_width.clone()],
            &BTreeSet::new(),
        )
        .unwrap();
    let update = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    let windows = update.windows().unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows.get(0).window_id(), 1);
    assert_eq!(bridge.rejected_window_ids, [2]);

    // Errors of the whole list still fail the update.
    let too_many = (1..=MAX_WINDOWS as u64 + 1).map(scene_window).collect();
    assert!(matches!(
        bridge.update_windows(2, too_many, &BTreeSet::new()),
        Err(WireError::Count)
    ));

    // A window that becomes valid again is no longer remembered as rejected.
    bridge
        .update_windows(3, vec![scene_window(1), scene_window(2)], &BTreeSet::new())
        .unwrap();
    assert!(bridge.rejected_window_ids.is_empty());
}

#[test]
fn plugin_action_transport_preserves_catalog_ids_and_generations() {
    let mut bridge = bridge();
    let mut builder = FlatBufferBuilder::new();
    let json = r#"[{"id":"external.run","label":"Run","description":"","provider":"External"}]"#;
    let descriptors = builder.create_string(json);
    let catalog = fb::PluginActionCatalog::create(
        &mut builder,
        &fb::PluginActionCatalogArgs {
            generation: 42,
            actions_json: Some(descriptors),
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 1,
            request_id: 0,
            payload_type: fb::Payload::PluginActionCatalog,
            payload: Some(catalog.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    assert!(bridge.handle(builder.finished_data()).unwrap().is_none());
    let catalog = bridge.take_plugin_actions().unwrap();
    assert_eq!(catalog.generation, 42);
    assert!(catalog.contains("external.run"));
    assert!(bridge.take_plugin_actions().is_none());
    let bindings = [ShortcutBinding {
        shortcut: "Super".into(),
        target: ShortcutTarget::PluginAction {
            id: "external.run".into(),
        },
    }];
    let bytes = bridge
        .encode_shortcut_configuration_response(1, 5, &bindings, &[], &catalog, None)
        .unwrap();
    let envelope = fb::root_as_envelope(bytes).unwrap();
    let configuration = envelope
        .payload_as_settings_response()
        .unwrap()
        .shortcuts()
        .unwrap();
    assert_eq!(configuration.action_generation(), 42);
    let binding = configuration.shortcuts().unwrap().get(0);
    assert_eq!(
        binding
            .target_as_shortcut_plugin_action_target()
            .unwrap()
            .id(),
        Some("external.run")
    );
    assert_eq!(configuration.plugin_actions_json(), Some(json));
    let bytes = bridge
        .encode_plugin_action(42, "external.run", Some(9))
        .unwrap();
    let envelope = fb::root_as_envelope(bytes).unwrap();
    let invocation = envelope.payload_as_plugin_action_invocation().unwrap();
    assert_eq!(invocation.generation(), 42);
    assert_eq!(invocation.id(), Some("external.run"));
    assert_eq!(invocation.monitor_id(), 9);
}

#[test]
fn reset_width_shortcut_schema_decodes_and_encodes_without_changing_height_id() {
    assert_eq!(fb::ShortcutActionKind::ResetWindowHeight.0, 58);
    assert_eq!(fb::ShortcutActionKind::ResetWindowWidth.0, 59);
    assert_eq!(fb::ShortcutActionKind::CyclePresetWindowWidth.0, 60);
    assert_eq!(fb::ShortcutActionKind::FocusNextMonitor.0, 61);
    assert_eq!(fb::ShortcutActionKind::FocusPreviousMonitor.0, 62);
    assert_eq!(fb::ShortcutActionKind::ScrollLayoutUp.0, 63);
    assert_eq!(fb::ShortcutActionKind::ScrollLayoutDown.0, 64);
    assert_eq!(fb::ShortcutActionKind::ToggleOverview.0, 2);
    assert_eq!(fb::ShortcutActionKind::OpenOverview.0, 65);
    assert_eq!(fb::ShortcutActionKind::CloseOverview.0, 66);
    let mut bridge = bridge();
    let mut builder = FlatBufferBuilder::new();
    let text = builder.create_string("Super+R");
    let target = fb::ShortcutDenialActionTarget::create(
        &mut builder,
        &fb::ShortcutDenialActionTargetArgs {
            action: fb::ShortcutActionKind::ResetWindowWidth,
        },
    );
    let binding = fb::ShortcutBinding::create(
        &mut builder,
        &fb::ShortcutBindingArgs {
            shortcut: Some(text),
            target_type: fb::ShortcutTarget::ShortcutDenialActionTarget,
            target: Some(target.as_union_value()),
        },
    );
    let request = fb::SettingsRequest::create(
        &mut builder,
        &fb::SettingsRequestArgs {
            kind: fb::SettingsRequestKind::ValidateShortcut,
            shortcut: Some(binding),
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 1,
            request_id: 17,
            payload_type: fb::Payload::SettingsRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    assert!(bridge.handle(builder.finished_data()).unwrap().is_none());
    let binding = ShortcutBinding {
        shortcut: "Super+R".into(),
        target: ShortcutTarget::DenialAction {
            action: ShortcutAction::ResetWindowWidth,
        },
    };
    assert_eq!(
        bridge.drain_settings_commands().collect::<Vec<_>>(),
        vec![SettingsCommand::ValidateShortcut {
            request_id: 17,
            shortcut: binding.clone(),
            existing_shortcut: None,
        }]
    );
    let bytes = bridge
        .encode_shortcut_configuration_response(
            17,
            1,
            &[binding],
            &[],
            &crate::plugin_actions::ActionCatalog::default(),
            None,
        )
        .unwrap();
    let envelope = fb::root_as_envelope(bytes).unwrap();
    let configuration = envelope
        .payload_as_settings_response()
        .unwrap()
        .shortcuts()
        .unwrap();
    assert_eq!(
        configuration
            .shortcuts()
            .unwrap()
            .get(0)
            .target_as_shortcut_denial_action_target()
            .unwrap()
            .action(),
        fb::ShortcutActionKind::ResetWindowWidth
    );
}

#[test]
fn optional_client_texture_preserves_real_tree_and_fractional_source_extent() {
    let mut scene = scene_window(17);
    let client = ClientTextureDescription {
        texture_id: (1_u64 << 62) | 17,
        width: 126,
        height: 101,
        source_width: 125.25,
        source_height: 100.5,
    };
    scene.client_texture = Some(client);
    let mut bridge = bridge();
    let (bytes, _) = bridge
        .update_windows(1, vec![scene], &BTreeSet::new())
        .unwrap();
    let snapshot = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    let window = snapshot.windows().unwrap().get(0);
    assert_eq!(window.surface_id(), 17);
    assert_eq!(window.texture_id(), 17);
    let merged = window.client_texture().unwrap();
    assert_eq!(merged.texture_id(), client.texture_id);
    assert_eq!((merged.width(), merged.height()), (126, 101));
    assert_eq!(
        (merged.source_width(), merged.source_height()),
        (125.25, 100.5)
    );
    let (bytes, _) = bridge
        .update_windows(2, vec![scene_window(17)], &BTreeSet::new())
        .unwrap();
    let snapshot = fb::root_as_envelope(bytes.unwrap())
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert!(
        snapshot
            .windows()
            .unwrap()
            .get(0)
            .client_texture()
            .is_none()
    );
}

#[test]
fn client_texture_rejects_invalid_native_image_contracts() {
    let valid = ClientTextureDescription {
        texture_id: 1_u64 << 62,
        width: 100,
        height: 80,
        source_width: 100.0,
        source_height: 80.0,
    };
    for invalid in [
        ClientTextureDescription {
            texture_id: 0,
            ..valid
        },
        ClientTextureDescription {
            texture_id: u64::MAX,
            ..valid
        },
        ClientTextureDescription { width: 0, ..valid },
        ClientTextureDescription {
            width: 8193,
            ..valid
        },
        ClientTextureDescription {
            width: 8192,
            height: 8192,
            ..valid
        },
        ClientTextureDescription {
            source_width: f64::NAN,
            ..valid
        },
        ClientTextureDescription {
            source_height: f64::INFINITY,
            ..valid
        },
        ClientTextureDescription {
            source_width: 100.1,
            ..valid
        },
        ClientTextureDescription {
            source_height: 0.0,
            ..valid
        },
    ] {
        let mut scene = scene_window(1);
        scene.client_texture = Some(invalid);
        assert!(validate_windows(&[scene]).is_err());
    }
    for kind in [
        WindowContentKind::LocalFlutter,
        WindowContentKind::PopupSurface,
        WindowContentKind::LayerShellTop,
    ] {
        let mut scene = scene_window(1);
        scene.content_kind = kind;
        scene.client_texture = Some(valid);
        assert!(validate_windows(&[scene]).is_err());
    }
}

fn keyboard_replace(replaced: &str, text: &str) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let replaced = builder.create_string(replaced);
    let text = builder.create_string(text);
    let command = fb::KeyboardCommand::create(
        &mut builder,
        &fb::KeyboardCommandArgs {
            kind: fb::KeyboardCommandKind::Replace,
            text: Some(text),
            replaced: Some(replaced),
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 12,
            payload_type: fb::Payload::KeyboardCommand,
            payload: Some(command.as_union_value()),
            ..Default::default()
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn keyboard_replace_allows_empty_replacement_for_deletion() {
    let mut bridge = bridge();
    bridge
        .handle(&keyboard_replace("perche", "perché"))
        .unwrap();
    assert_eq!(
        bridge.pending_keyboard_commands.pop_front().unwrap(),
        KeyboardCommand::Replace {
            replaced: "perche".into(),
            text: "perché".into()
        }
    );
    bridge.handle(&keyboard_replace("hello", "")).unwrap();
    assert_eq!(
        bridge.pending_keyboard_commands.pop_front().unwrap(),
        KeyboardCommand::Replace {
            replaced: "hello".into(),
            text: String::new()
        }
    );
    assert!(bridge.handle(&keyboard_replace("", "a")).is_err());
    assert!(bridge.pending_keyboard_commands.is_empty());
}

fn prediction_request(serial: u64, word: &str, xs: &[f32], ys: &[f32], request_id: u64) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let word = builder.create_string(word);
    let xs = builder.create_vector(xs);
    let ys = builder.create_vector(ys);
    let request = fb::TextPredictionRequest::create(
        &mut builder,
        &fb::TextPredictionRequestArgs {
            serial,
            word: Some(word),
            touch_x: Some(xs),
            touch_y: Some(ys),
            manual_capital: true,
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 13,
            request_id,
            payload_type: fb::Payload::TextPredictionRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn text_prediction_keeps_only_the_newest_request() {
    let mut bridge = bridge();
    bridge
        .handle(&prediction_request(1, "ci", &[], &[], 0))
        .unwrap();
    bridge
        .handle(&prediction_request(
            2,
            "città",
            &[0.1, f32::NAN, 0.0, 0.0, 0.0],
            &[0.2, 0.0, 0.0, 0.0, -0.3],
            0,
        ))
        .unwrap();
    assert_eq!(
        bridge.take_text_prediction_request(),
        Some(TextPredictionRequest {
            serial: 2,
            word: "città".into(),
            touches: vec![
                Some((0.1, 0.2)),
                None,
                Some((0.0, 0.0)),
                Some((0.0, 0.0)),
                Some((0.0, -0.3))
            ],
            manual_capital: true,
            swipe: Vec::new(),
        })
    );
    assert_eq!(bridge.take_text_prediction_request(), None);

    assert!(matches!(
        bridge.handle(&prediction_request(3, "ab", &[0.0], &[0.0], 0)),
        Err(WireError::Count)
    ));
    assert!(matches!(
        bridge.handle(&prediction_request(4, "ab", &[], &[], 9)),
        Err(WireError::RequestId)
    ));
    assert!(
        bridge
            .handle(&prediction_request(
                5,
                &"a".repeat(MAX_PREDICTION_WORD_CHARS + 1),
                &[],
                &[],
                0
            ))
            .is_err()
    );
    assert_eq!(bridge.take_text_prediction_request(), None);
}

#[test]
fn text_prediction_encodes_suggestions() {
    let mut bridge = bridge();
    let prediction = TextPrediction {
        serial: 7,
        word: "perche".into(),
        correction: Some("perché".into()),
        suggestions: vec!["perché".into(), "perche".into(), "perciò".into()],
        languages: vec!["en".into(), "it".into()],
    };
    let bytes = bridge.encode_text_prediction(&prediction).unwrap().to_vec();
    let envelope = fb::root_as_envelope(&bytes).unwrap();
    assert_eq!(envelope.request_id(), 0);
    let decoded = envelope.payload_as_text_prediction().unwrap();
    assert_eq!(decoded.serial(), 7);
    assert_eq!(decoded.word(), Some("perche"));
    assert_eq!(decoded.correction(), Some("perché"));
    assert_eq!(
        decoded.suggestions().unwrap().iter().collect::<Vec<_>>(),
        ["perché", "perche", "perciò"]
    );
    assert_eq!(
        decoded.languages().unwrap().iter().collect::<Vec<_>>(),
        ["en", "it"]
    );

    let none = TextPrediction {
        correction: None,
        ..prediction
    };
    let bytes = bridge.encode_text_prediction(&none).unwrap().to_vec();
    let decoded = fb::root_as_envelope(&bytes)
        .unwrap()
        .payload_as_text_prediction()
        .unwrap();
    assert_eq!(decoded.correction(), None);
}

fn reserving_request(reservations: &[(fb::SystemBarSide, f64, &[i64])]) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let bar_monitors = builder.create_vector(&[9_i64]);
    let reservations = reservations
        .iter()
        .map(|(side, thickness, monitor_ids)| {
            let monitor_ids = builder.create_vector(monitor_ids);
            fb::WorkAreaReservation::create(
                &mut builder,
                &fb::WorkAreaReservationArgs {
                    side: *side,
                    thickness: *thickness,
                    monitor_ids: Some(monitor_ids),
                },
            )
        })
        .collect::<Vec<_>>();
    let reservations = builder.create_vector(&reservations);
    let request = fb::WindowRequest::create(
        &mut builder,
        &fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::ConfigureSystemBar,
            system_bar_side: fb::SystemBarSide::Top,
            system_bar_monitor_ids: Some(bar_monitors),
            system_bar_thickness: 32.0,
            maximize_padding: 8.0,
            work_area_reservations: Some(reservations),
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 4,
            request_id: 42,
            payload_type: fb::Payload::WindowRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn reservations_besides_the_bar_reach_the_work_area_and_come_back() {
    let mut bridge = bridge();
    let request = reserving_request(&[(fb::SystemBarSide::Bottom, 64.0, &[9, 7])]);
    let response = bridge.handle(&request).unwrap().unwrap();
    let envelope = fb::root_as_envelope(response).unwrap();
    let layout = envelope
        .payload_as_window_response()
        .unwrap()
        .display_layout()
        .unwrap();
    assert_eq!(layout.system_bar_side(), fb::SystemBarSide::Top);
    let reservations = layout.work_area_reservations().unwrap();
    assert_eq!(reservations.len(), 1);
    assert_eq!(reservations.get(0).side(), fb::SystemBarSide::Bottom);
    assert_eq!(reservations.get(0).thickness(), 64.0);
    assert_eq!(
        reservations
            .get(0)
            .monitor_ids()
            .unwrap()
            .iter()
            .collect::<Vec<_>>(),
        [7, 9]
    );
    let work_area = bridge.take_work_area_update().unwrap();
    assert_eq!(
        work_area.reservations,
        [EdgeReservation {
            outputs: vec!["main".into(), "left".into()],
            side: SystemBarSide::Bottom,
            thickness: 64.0,
        }]
    );

    // A later request without reservations clears them.
    let cleared = system_bar_request(fb::SystemBarSide::Top, &[9], 32.0, 8.0);
    let response = bridge.handle(&cleared).unwrap().unwrap();
    let envelope = fb::root_as_envelope(response).unwrap();
    assert!(
        envelope
            .payload_as_window_response()
            .unwrap()
            .display_layout()
            .unwrap()
            .work_area_reservations()
            .is_none()
    );
    assert!(
        bridge
            .take_work_area_update()
            .unwrap()
            .reservations
            .is_empty()
    );
}

#[test]
fn reservations_reject_hidden_edges_dead_outputs_and_bad_thickness() {
    for reservations in [
        &[(fb::SystemBarSide::Hidden, 64.0, &[9_i64][..])][..],
        &[(fb::SystemBarSide::Bottom, 64.0, &[3][..])],
        &[(fb::SystemBarSide::Bottom, 64.0, &[][..])],
        &[(fb::SystemBarSide::Bottom, 0.0, &[9][..])],
        &[(fb::SystemBarSide::Bottom, f64::NAN, &[9][..])],
        &[(fb::SystemBarSide::Bottom, 64.0, &[9, 9][..])],
    ] {
        let mut bridge = bridge();
        assert!(bridge.handle(&reserving_request(reservations)).is_err());
        assert!(bridge.take_work_area_update().is_none());
    }
}

#[test]
fn dart_reservation_request_decodes_natively() {
    let mut bridge = bridge();
    assert!(
        bridge
            .handle(include_bytes!(
                "../../../../../protocol/golden/dart_work_area_reservations.denw"
            ))
            .unwrap()
            .is_some()
    );
    let work_area = bridge.take_work_area_update().unwrap();
    assert_eq!(work_area.system_bar.side, SystemBarSide::Top);
    assert_eq!(work_area.system_bar.thickness, 32.0);
    assert_eq!(
        work_area.reservations,
        [EdgeReservation {
            outputs: vec!["main".into(), "left".into()],
            side: SystemBarSide::Bottom,
            thickness: 64.0,
        }]
    );
}

fn swipe_request(word: &str, xs: &[f32], ys: &[f32], times: &[u32]) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let word = builder.create_string(word);
    let xs = builder.create_vector(xs);
    let ys = builder.create_vector(ys);
    let times = builder.create_vector(times);
    let request = fb::TextPredictionRequest::create(
        &mut builder,
        &fb::TextPredictionRequestArgs {
            serial: 21,
            word: Some(word),
            swipe_x: Some(xs),
            swipe_y: Some(ys),
            swipe_ms: Some(times),
            ..Default::default()
        },
    );
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence: 14,
            request_id: 0,
            payload_type: fb::Payload::TextPredictionRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn text_prediction_takes_a_swipe_path() {
    let mut bridge = bridge();
    bridge
        .handle(&swipe_request("", &[0.0, 1.5], &[0.0, 1.0], &[0, 120]))
        .unwrap();
    assert_eq!(
        bridge.take_text_prediction_request(),
        Some(TextPredictionRequest {
            serial: 21,
            word: String::new(),
            touches: Vec::new(),
            manual_capital: false,
            swipe: vec![
                SwipeSample {
                    x: 0.0,
                    y: 0.0,
                    ms: 0
                },
                SwipeSample {
                    x: 1.5,
                    y: 1.0,
                    ms: 120
                },
            ],
        })
    );
    // A swipe is no typed word; its three lists match; time never goes back.
    assert!(
        bridge
            .handle(&swipe_request("ab", &[0.0], &[0.0], &[0]))
            .is_err()
    );
    assert!(
        bridge
            .handle(&swipe_request("", &[0.0, 1.0], &[0.0], &[0, 1]))
            .is_err()
    );
    assert!(
        bridge
            .handle(&swipe_request("", &[0.0, 1.0], &[0.0, 0.0], &[5, 1]))
            .is_err()
    );
    assert!(
        bridge
            .handle(&swipe_request("", &[f32::NAN], &[0.0], &[0]))
            .is_err()
    );
    assert_eq!(bridge.take_text_prediction_request(), None);
}

fn widget_request_envelope(
    args_fn: impl for<'a> FnOnce(
        &mut FlatBufferBuilder<'a>,
    ) -> flatbuffers::WIPOffset<fb::WidgetRequest<'a>>,
    sequence: u64,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let request = args_fn(&mut builder);
    let envelope = fb::Envelope::create(
        &mut builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::WidgetRequest,
            payload: Some(request.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(&mut builder, envelope);
    builder.finished_data().to_vec()
}

#[test]
fn widget_requests_decode_all_kinds_and_reject_invalid_payloads() {
    let mut bridge = bridge();

    let sync_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            let provider_id = builder.create_string("droidloom");
            let kind = builder.create_string("com.example/.ClockWidget");
            let size_a = fb::WidgetSize::create(
                builder,
                &fb::WidgetSizeArgs {
                    width: 320,
                    height: 160,
                },
            );
            let size_b = fb::WidgetSize::create(
                builder,
                &fb::WidgetSizeArgs {
                    width: 480,
                    height: 200,
                },
            );
            let sizes = builder.create_vector(&[size_a, size_b]);
            let spec = fb::WidgetInstanceSpec::create(
                builder,
                &fb::WidgetInstanceSpecArgs {
                    instance_id: Some(instance_id),
                    provider_id: Some(provider_id),
                    kind: Some(kind),
                    width: 320,
                    height: 160,
                    sizes: Some(sizes),
                    state: fb::WidgetState::Live,
                    appearance_flags: WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND,
                    monitor_id: 2,
                },
            );
            let specs = builder.create_vector(&[spec]);
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::SyncInstances,
                    authoritative: true,
                    instances: Some(specs),
                    ..Default::default()
                },
            )
        },
        4,
    );
    bridge.handle(&sync_msg).unwrap();

    let create_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440001");
            let provider_id = builder.create_string("droidloom");
            let kind = builder.create_string("com.example/.WeatherWidget");
            let spec = fb::WidgetInstanceSpec::create(
                builder,
                &fb::WidgetInstanceSpecArgs {
                    instance_id: Some(instance_id),
                    provider_id: Some(provider_id),
                    kind: Some(kind),
                    width: 240,
                    height: 120,
                    sizes: None,
                    state: fb::WidgetState::Frozen,
                    appearance_flags: 0,
                    monitor_id: -1,
                },
            );
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::CreateInstance,
                    instance: Some(spec),
                    ..Default::default()
                },
            )
        },
        5,
    );
    bridge.handle(&create_msg).unwrap();

    let configure_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::Configure,
                    instance_id: Some(instance_id),
                    width: 400,
                    height: 200,
                    monitor_id: 3,
                    ..Default::default()
                },
            )
        },
        6,
    );
    bridge.handle(&configure_msg).unwrap();

    let sizes_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            let size = fb::WidgetSize::create(
                builder,
                &fb::WidgetSizeArgs {
                    width: 400,
                    height: 200,
                },
            );
            let sizes = builder.create_vector(&[size]);
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::UpdateSizes,
                    instance_id: Some(instance_id),
                    sizes: Some(sizes),
                    ..Default::default()
                },
            )
        },
        7,
    );
    bridge.handle(&sizes_msg).unwrap();

    let state_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::SetState,
                    instance_id: Some(instance_id),
                    state: fb::WidgetState::Frozen,
                    monitor_id: -1,
                    ..Default::default()
                },
            )
        },
        8,
    );
    bridge.handle(&state_msg).unwrap();

    let appearance_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::SetAppearance,
                    instance_id: Some(instance_id),
                    appearance_flags: WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND,
                    ..Default::default()
                },
            )
        },
        9,
    );
    bridge.handle(&appearance_msg).unwrap();

    let reconfig_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::Reconfigure,
                    instance_id: Some(instance_id),
                    ..Default::default()
                },
            )
        },
        10,
    );
    bridge.handle(&reconfig_msg).unwrap();

    let remove_msg = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440001");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::Remove,
                    instance_id: Some(instance_id),
                    ..Default::default()
                },
            )
        },
        11,
    );
    bridge.handle(&remove_msg).unwrap();

    let preview_msg = widget_request_envelope(
        |builder| {
            let provider_id = builder.create_string("droidloom");
            let kind = builder.create_string("com.example/.ClockWidget");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::RequestPreview,
                    provider_id: Some(provider_id),
                    widget_kind: Some(kind),
                    width: 240,
                    height: 120,
                    scale_120: 240,
                    serial: 77,
                    ..Default::default()
                },
            )
        },
        12,
    );
    bridge.handle(&preview_msg).unwrap();

    let refresh_msg = widget_request_envelope(
        |builder| {
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::RefreshCatalog,
                    ..Default::default()
                },
            )
        },
        13,
    );
    bridge.handle(&refresh_msg).unwrap();

    let claim_msg = widget_request_envelope(
        |builder| {
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::ClaimTouch,
                    widget_id: 99,
                    ..Default::default()
                },
            )
        },
        14,
    );
    bridge.handle(&claim_msg).unwrap();

    let commands: Vec<WidgetCommand> = bridge.drain_widget_commands().collect();
    assert_eq!(commands.len(), 11);
    assert!(matches!(
        &commands[0],
        WidgetCommand::SyncInstances {
            authoritative: true,
            instances,
        } if instances.len() == 1
            && instances[0].monitor_id == Some(2)
            && instances[0].sizes.len() == 2
            && instances[0].state == WidgetState::Live
    ));
    assert!(matches!(
        &commands[1],
        WidgetCommand::CreateInstance { instance }
            if instance.provider_id == "droidloom"
                && instance.monitor_id.is_none()
                && instance.state == WidgetState::Frozen
    ));
    assert_eq!(
        commands[2],
        WidgetCommand::Configure {
            instance_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            width: 400,
            height: 200,
            monitor_id: Some(3),
        }
    );
    assert_eq!(
        commands[3],
        WidgetCommand::UpdateSizes {
            instance_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            sizes: vec![WidgetSize {
                width: 400,
                height: 200,
            }],
        }
    );
    assert_eq!(
        commands[4],
        WidgetCommand::SetState {
            instance_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            state: WidgetState::Frozen,
            monitor_id: None,
        }
    );
    assert_eq!(
        commands[5],
        WidgetCommand::SetAppearance {
            instance_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            flags: WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND,
        }
    );
    assert_eq!(
        commands[6],
        WidgetCommand::Reconfigure {
            instance_id: "550e8400-e29b-41d4-a716-446655440000".into(),
        }
    );
    assert_eq!(
        commands[7],
        WidgetCommand::Remove {
            instance_id: "550e8400-e29b-41d4-a716-446655440001".into(),
        }
    );
    assert_eq!(
        commands[8],
        WidgetCommand::RequestPreview {
            provider_id: "droidloom".into(),
            widget_kind: "com.example/.ClockWidget".into(),
            width: 240,
            height: 120,
            scale_120: 240,
            serial: 77,
        }
    );
    assert_eq!(
        commands[9],
        WidgetCommand::RefreshCatalog { provider_id: None }
    );
    assert_eq!(commands[10], WidgetCommand::ClaimTouch { widget_id: 99 });

    // Reject zero dimensions, unknown appearance bits, and zero scale_120.
    let bad_configure = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::Configure,
                    instance_id: Some(instance_id),
                    width: 0,
                    height: 200,
                    ..Default::default()
                },
            )
        },
        15,
    );
    assert!(bridge.handle(&bad_configure).is_err());

    let bad_appearance = widget_request_envelope(
        |builder| {
            let instance_id = builder.create_string("550e8400-e29b-41d4-a716-446655440000");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::SetAppearance,
                    instance_id: Some(instance_id),
                    appearance_flags: 1 << 4,
                    ..Default::default()
                },
            )
        },
        16,
    );
    assert!(matches!(
        bridge.handle(&bad_appearance),
        Err(WireError::Flags)
    ));

    let bad_preview = widget_request_envelope(
        |builder| {
            let provider_id = builder.create_string("droidloom");
            let kind = builder.create_string("com.example/.ClockWidget");
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::RequestPreview,
                    provider_id: Some(provider_id),
                    widget_kind: Some(kind),
                    width: 200,
                    height: 100,
                    scale_120: 0,
                    serial: 1,
                    ..Default::default()
                },
            )
        },
        17,
    );
    assert!(bridge.handle(&bad_preview).is_err());

    let bad_claim = widget_request_envelope(
        |builder| {
            fb::WidgetRequest::create(
                builder,
                &fb::WidgetRequestArgs {
                    kind: fb::WidgetRequestKind::ClaimTouch,
                    widget_id: 0,
                    ..Default::default()
                },
            )
        },
        18,
    );
    assert!(matches!(bridge.handle(&bad_claim), Err(WireError::Identity)));
}

#[test]
fn widget_events_snapshot_deltas_and_shared_touch_flag_round_trip() {
    let mut bridge = bridge();
    let sample_widget = WidgetDescription {
        widget_id: 501,
        instance_id: "550e8400-e29b-41d4-a716-446655440000".into(),
        provider_id: "droidloom".into(),
        kind: "com.example/.ClockWidget".into(),
        surface_id: 502,
        texture_id: 502,
        width: 320,
        height: 160,
        surface_width: 320.0,
        surface_height: 160.0,
        texture_source_x: 0.0,
        texture_source_y: 0.0,
        texture_source_width: 320.0,
        texture_source_height: 160.0,
        transform: 0,
        scale_120: 240,
        surfaces: Vec::new(),
        status: WidgetStatus::Ready,
        status_flags: WIDGET_STATUS_RECONFIGURABLE,
        live_surface: true,
        source_connected: true,
        gesture_regions: vec![WidgetGestureRegion {
            axis: WidgetAxis::Vertical,
            rect: InputRect {
                x: 0.0,
                y: 24.0,
                width: 320.0,
                height: 136.0,
            },
        }],
        snapshot_path: Some("/tmp/snap.png".into()),
        snapshot_generation: 3,
    };

    // Initial publication includes widgets.
    let empty_restored = BTreeSet::new();
    let first = bridge
        .update_windows_and_widgets(1, vec![], vec![sample_widget.clone()], &empty_restored)
        .unwrap()
        .0
        .unwrap()
        .to_vec();
    let first_env = fb::root_as_envelope(&first).unwrap();
    let first_snap = first_env.payload_as_window_snapshot().unwrap();
    assert!(first_snap.widgets_included());
    let encoded_widgets = first_snap.widgets().unwrap();
    assert_eq!(encoded_widgets.len(), 1);
    let encoded = encoded_widgets.get(0);
    assert_eq!(encoded.widget_id(), 501);
    assert_eq!(encoded.status(), fb::WidgetStatus::Ready);
    assert_eq!(encoded.status_flags(), WIDGET_STATUS_RECONFIGURABLE);
    assert_eq!(encoded.snapshot_generation(), 3);
    assert_eq!(encoded.gesture_regions().unwrap().len(), 1);
    assert_eq!(bridge.widget_descriptions().len(), 1);

    // Updating only windows skips re-encoding unchanged widgets when deltas are enabled.
    bridge.window_deltas = true;
    let window_only = bridge
        .update_windows_and_widgets(
            2,
            vec![scene_window(10)],
            vec![sample_widget.clone()],
            &empty_restored,
        )
        .unwrap()
        .0
        .unwrap()
        .to_vec();
    let window_only_env = fb::root_as_envelope(&window_only).unwrap();
    let window_only_snap = window_only_env.payload_as_window_snapshot().unwrap();
    assert!(!window_only_snap.widgets_included());
    assert!(window_only_snap.widgets().is_none());

    // ListWindows always returns the full snapshot including widgets.
    let list_msg = {
        let mut builder = FlatBufferBuilder::new();
        let req = fb::WindowRequest::create(
            &mut builder,
            &fb::WindowRequestArgs {
                kind: fb::WindowRequestKind::ListWindows,
                ..Default::default()
            },
        );
        let env = fb::Envelope::create(
            &mut builder,
            &fb::EnvelopeArgs {
                protocol_version: PROTOCOL_VERSION,
                sequence: 4,
                request_id: 99,
                payload_type: fb::Payload::WindowRequest,
                payload: Some(req.as_union_value()),
            },
        );
        fb::finish_envelope_buffer(&mut builder, env);
        builder.finished_data().to_vec()
    };
    let reply = bridge.handle(&list_msg).unwrap().unwrap();
    let reply_env = fb::root_as_envelope(&reply).unwrap();
    let reply_snap = reply_env
        .payload_as_window_response()
        .unwrap()
        .windows()
        .unwrap();
    assert!(reply_snap.widgets_included());
    assert_eq!(reply_snap.widgets().unwrap().len(), 1);

    // All WidgetEvent variants encode cleanly.
    for event in [
        WidgetEvent::CatalogChanged {
            provider_id: "droidloom".into(),
            generation: 5,
        },
        WidgetEvent::PreviewReady {
            provider_id: "droidloom".into(),
            serial: 77,
            widget_kind: "com.example/.ClockWidget".into(),
        },
        WidgetEvent::PreviewFailed {
            provider_id: "droidloom".into(),
            serial: 78,
            widget_kind: "com.example/.ClockWidget".into(),
        },
        WidgetEvent::SourceConnected {
            provider_id: "droidloom".into(),
        },
        WidgetEvent::SourceDisconnected {
            provider_id: "droidloom".into(),
        },
    ] {
        let bytes = bridge.encode_widget_event(&event).unwrap().to_vec();
        let env = fb::root_as_envelope(&bytes).unwrap();
        let payload = env.payload_as_widget_event().unwrap();
        assert_eq!(payload.provider_id().unwrap(), "droidloom");
    }

    // INPUT_WINDOW_SHARED_TOUCH flag (bit 3) survives InputLayout decode.
    let frame = fb::WireRect::new(16.0, 48.0, 320.0, 160.0);
    let source = fb::WireRect::new(0.0, 0.0, 320.0, 160.0);
    let win = fb::InputWindowRegion::new(502, 502, 501, &frame, &source, 0, INPUT_WINDOW_SHARED_TOUCH);
    let layout_msg = input_layout_with_visible(&[], &[win], &[502], 0);
    bridge.handle(&layout_msg).unwrap();
    let decoded_layout = bridge.take_input_layout_update().unwrap();
    assert_eq!(decoded_layout.windows.len(), 1);
    assert!(decoded_layout.windows[0].shared_touch());
}

#[test]
fn mobile_split_requests_and_divider_snapshots_round_trip() {
    let mut bridge = bridge();

    let encode_split_request = |args: fb::WindowRequestArgs<'_>, sequence: u64| {
        let mut builder = FlatBufferBuilder::new();
        let req = fb::WindowRequest::create(&mut builder, &args);
        let env = fb::Envelope::create(
            &mut builder,
            &fb::EnvelopeArgs {
                protocol_version: PROTOCOL_VERSION,
                sequence,
                request_id: 0,
                payload_type: fb::Payload::WindowRequest,
                payload: Some(req.as_union_value()),
            },
        );
        fb::finish_envelope_buffer(&mut builder, env);
        builder.finished_data().to_vec()
    };

    // JoinSplitGroup decodes window_id, target_window_id, and direction flags.
    let join_msg = encode_split_request(
        fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::JoinSplitGroup,
            window_id: 11,
            target_window_id: 22,
            flags: 2,
            ..Default::default()
        },
        10,
    );
    bridge.handle(&join_msg).unwrap();
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![WindowCommand::JoinSplitGroup {
            window_id: 11,
            target_window_id: 22,
            direction: Some(denial_window_layout::LayoutDirection::Right),
        }]
    );

    // Self-join is rejected.
    let bad_join = encode_split_request(
        fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::JoinSplitGroup,
            window_id: 11,
            target_window_id: 11,
            ..Default::default()
        },
        11,
    );
    assert!(bridge.handle(&bad_join).is_err());

    // LeaveSplitGroup decodes window_id.
    let leave_msg = encode_split_request(
        fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::LeaveSplitGroup,
            window_id: 11,
            ..Default::default()
        },
        12,
    );
    bridge.handle(&leave_msg).unwrap();
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![WindowCommand::LeaveSplitGroup { window_id: 11 }]
    );

    // ResizeSplitDivider decodes group_id, path, and ratio.
    let resize_msg = encode_split_request(
        fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::ResizeSplitDivider,
            split_group_id: 3,
            split_path: 0,
            split_ratio: 0.625,
            ..Default::default()
        },
        13,
    );
    bridge.handle(&resize_msg).unwrap();
    assert_eq!(
        bridge.drain_window_commands().collect::<Vec<_>>(),
        vec![WindowCommand::ResizeSplitDivider {
            group_id: 3,
            path: 0,
            ratio: 0.625,
        }]
    );

    // Out-of-range divider ratio is rejected.
    let bad_resize = encode_split_request(
        fb::WindowRequestArgs {
            kind: fb::WindowRequestKind::ResizeSplitDivider,
            split_group_id: 3,
            split_path: 0,
            split_ratio: 1.5,
            ..Default::default()
        },
        14,
    );
    assert!(bridge.handle(&bad_resize).is_err());

    // Snapshot encodes split_group_id and split_dividers and omits unchanged dividers on delta.
    let mut win_a = scene_window(11);
    win_a.split_group_id = 3;
    let mut win_b = scene_window(22);
    win_b.split_group_id = 3;
    let divider = SplitDividerDescription {
        group_id: 3,
        path: 0,
        axis: 1,
        ratio: 0.5,
        rect: WindowGeometry {
            x: 8.0,
            y: 620.0,
            width: 396.0,
            height: 12.0,
        },
        bounds: WindowGeometry {
            x: 8.0,
            y: 56.0,
            width: 396.0,
            height: 1140.0,
        },
        first_window_id: 11,
        second_window_id: 22,
    };
    let empty_restored = BTreeSet::new();
    let first = bridge
        .update_windows_widgets_and_dividers(
            1,
            vec![win_a.clone(), win_b.clone()],
            vec![],
            vec![divider.clone()],
            &empty_restored,
        )
        .unwrap()
        .0
        .unwrap()
        .to_vec();
    let first_snap = fb::root_as_envelope(&first)
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert!(first_snap.split_dividers_included());
    assert_eq!(first_snap.windows().unwrap().get(0).split_group_id(), 3);
    let encoded_dividers = first_snap.split_dividers().unwrap();
    assert_eq!(encoded_dividers.len(), 1);
    let encoded_divider = encoded_dividers.get(0);
    assert_eq!(encoded_divider.group_id(), 3);
    assert_eq!(encoded_divider.axis(), 1);
    assert!((encoded_divider.ratio() - 0.5).abs() < 1e-9);
    assert_eq!(encoded_divider.first_window_id(), 11);
    assert_eq!(encoded_divider.second_window_id(), 22);

    // Delta snapshot skips unchanged dividers.
    bridge.window_deltas = true;
    let mut win_a_moved = win_a.clone();
    win_a_moved.title = "Updated".into();
    let delta_msg = bridge
        .update_windows_widgets_and_dividers(
            2,
            vec![win_a_moved.clone(), win_b.clone()],
            vec![],
            vec![divider.clone()],
            &empty_restored,
        )
        .unwrap()
        .0
        .unwrap()
        .to_vec();
    let delta_snap = fb::root_as_envelope(&delta_msg)
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert!(!delta_snap.split_dividers_included());
    assert!(delta_snap.split_dividers().is_none());

    // Clearing dividers marks split_dividers_included = true with empty vector.
    let cleared_msg = bridge
        .update_windows_widgets_and_dividers(
            3,
            vec![win_a_moved, win_b],
            vec![],
            vec![],
            &empty_restored,
        )
        .unwrap()
        .0
        .unwrap()
        .to_vec();
    let cleared_snap = fb::root_as_envelope(&cleared_msg)
        .unwrap()
        .payload_as_window_snapshot()
        .unwrap();
    assert!(cleared_snap.split_dividers_included());
    assert_eq!(cleared_snap.split_dividers().unwrap().len(), 0);
}
