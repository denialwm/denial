use super::*;
use crate::wire::SurfaceRoleDescription;

fn surface(id: u64, rect: ClientRect, buffer: [u32; 2]) -> SurfaceLayerDescription {
    SurfaceLayerDescription {
        surface_id: id,
        parent_surface_id: if id == 1 { 0 } else { 1 },
        popup_root_surface_id: 0,
        role: if id == 1 {
            SurfaceRoleDescription::Root
        } else {
            SurfaceRoleDescription::Subsurface
        },
        texture_id: id,
        width: buffer[0],
        height: buffer[1],
        surface_x: rect.x,
        surface_y: rect.y,
        surface_width: rect.width,
        surface_height: rect.height,
        texture_source_x: 0.0,
        texture_source_y: 0.0,
        texture_source_width: f64::from(buffer[0]),
        texture_source_height: f64::from(buffer[1]),
        transform: 0,
        scale_120: 240,
        composition_order: id as u32,
        opacity: 1.0,
        opaque: false,
        window_geometry: None,
    }
}

fn firefox_plan() -> NativeWindowPlan {
    let canvas = ClientRect::new(26.0, 23.0, 1678.0, 1130.0).unwrap();
    NativeWindowPlan::new(
        1,
        canvas,
        2.0,
        &[
            surface(
                1,
                ClientRect::new(0.0, 0.0, 1730.0, 1182.0).unwrap(),
                [3460, 2364],
            ),
            surface(2, canvas, [3356, 2260]),
        ],
    )
    .unwrap()
}

fn close(actual: f32, expected: f64) {
    assert!(
        (f64::from(actual) - expected).abs() < 0.00001,
        "{actual} != {expected}"
    );
}

#[test]
fn firefox_layers_merge_in_client_space_without_shadow_padding() {
    let plan = firefox_plan();
    assert_eq!((plan.width, plan.height), (3356, 2260));
    assert_eq!(
        plan.layers
            .iter()
            .map(|layer| layer.texture_id)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    let root = plan.vertices(&plan.layers[0], [3460, 2364]).unwrap();
    assert_eq!(root[0].position, [0.0, 0.0]);
    assert_eq!(root[3].position, [3356.0, 2260.0]);
    close(root[0].uv[0], 52.0 / 3460.0);
    close(root[0].uv[1], 46.0 / 2364.0);
    let child = plan.vertices(&plan.layers[1], [3356, 2260]).unwrap();
    assert_eq!(child[0].uv, [0.0, 0.0]);
    assert_eq!(child[3].uv, [1.0, 1.0]);
}

/// denial#367: a 1920x1080 screen at scale 0.95. Without a plan the shell
/// draws the window from its surfaces, which with a backdrop keeps the whole
/// output off the scene composer.
#[test]
fn windows_merge_on_an_output_scaled_below_one() {
    let canvas = ClientRect::new(24.0, 24.0, 2024.0, 1088.0).unwrap();
    let surfaces = [
        surface(
            1,
            ClientRect::new(0.0, 0.0, 2072.0, 1136.0).unwrap(),
            [2072, 1136],
        ),
        surface(2, canvas, [2024, 1088]),
    ];
    let plan = NativeWindowPlan::new(1, canvas, 0.95, &surfaces).unwrap();
    assert_eq!((plan.width, plan.height), (1923, 1034));
    let child = plan.vertices(&plan.layers[1], [2024, 1088]).unwrap();
    assert_eq!(child[0].uv, [0.0, 0.0]);
    close(child[3].uv[0], 1.0);
    close(child[3].uv[1], 1.0);
    assert!(NativeWindowPlan::new(1, canvas, MIN_OUTPUT_SCALE, &surfaces).is_some());
    assert!(NativeWindowPlan::new(1, canvas, 0.0, &surfaces).is_none());
}

#[test]
fn all_buffer_orientations_preserve_cropped_corner_order() {
    let mut layer = firefox_plan().layers[1].clone();
    layer.destination = ClientRect::new(4.0, 7.0, 60.0, 40.0).unwrap();
    layer.source = ClientRect::new(8.0, 12.0, 40.0, 20.0).unwrap();
    let corner_order = [
        [0, 1, 2, 3],
        [2, 0, 3, 1],
        [3, 2, 1, 0],
        [1, 3, 0, 2],
        [1, 0, 3, 2],
        [0, 2, 1, 3],
        [2, 3, 0, 1],
        [3, 1, 2, 0],
    ];
    let source = [[8.0, 12.0], [48.0, 12.0], [8.0, 32.0], [48.0, 32.0]];
    let points = [[4.0, 7.0], [64.0, 7.0], [4.0, 47.0], [64.0, 47.0]];
    for (transform, expected) in corner_order.iter().enumerate() {
        layer.transform = transform as u32;
        for (point, corner) in points.iter().zip(expected) {
            let actual = layer.uv_at(*point, [100, 80]).unwrap();
            close(actual[0], source[*corner][0] / 100.0);
            close(actual[1], source[*corner][1] / 80.0);
        }
    }
}

#[test]
fn strict_sampler_limits_handle_subtexel_crop_and_older_resize_buffer() {
    let mut layer = firefox_plan().layers[1].clone();
    layer.source = ClientRect::new(8.0, 12.0, 0.25, 0.75).unwrap();
    let limits = layer.sample_limits([100, 80]).unwrap();
    assert_eq!(limits[0], limits[2]);
    assert_eq!(limits[1], limits[3]);
    layer.source = ClientRect::new(20.0, 10.0, 80.0, 70.0).unwrap();
    let limits = layer.sample_limits([60, 40]).unwrap();
    close(limits[2], 59.5 / 60.0);
    close(limits[3], 39.5 / 40.0);
    assert!(layer.sample_limits([0, 40]).is_none());
}

/// As published by `cropped_buffer_canvas` for an integral viewport crop.
fn crop(source: [f64; 4]) -> ExternalTexturePresentation {
    ExternalTexturePresentation {
        struct_size: std::mem::size_of::<ExternalTexturePresentation>(),
        width: source[2],
        height: source[3],
        source,
        destination: [0.0, 0.0, source[2], source[3]],
        ..Default::default()
    }
}

#[test]
fn cropped_inputs_sample_their_crop_origin_instead_of_the_buffer_corner() {
    // The child shows the (200, 120) 200x150 crop of a 1000x800 buffer.
    // Its description carries only the virtual 200x150 canvas.
    let canvas = ClientRect::new(0.0, 0.0, 400.0, 300.0).unwrap();
    let child = ClientRect::new(50.0, 40.0, 200.0, 150.0).unwrap();
    let plan = NativeWindowPlan::new(
        1,
        canvas,
        1.0,
        &[
            surface(1, canvas, [400, 300]),
            surface(2, child, [200, 150]),
        ],
    )
    .unwrap();
    let presented = plan
        .presented(&[
            Some(ExternalTexturePresentation::default()),
            Some(crop([200.0, 120.0, 200.0, 150.0])),
        ])
        .unwrap();
    assert_eq!(presented.layers[0], plan.layers[0]);
    let layer = &presented.layers[1];
    assert_eq!(
        layer.source,
        ClientRect::new(200.0, 120.0, 200.0, 150.0).unwrap()
    );
    let vertices = presented.vertices(layer, [1000, 800]).unwrap();
    assert_eq!(vertices[0].position, [50.0, 40.0]);
    close(vertices[0].uv[0], 200.0 / 1000.0);
    close(vertices[0].uv[1], 120.0 / 800.0);
    close(vertices[3].uv[0], 400.0 / 1000.0);
    close(vertices[3].uv[1], 270.0 / 800.0);
    let limits = layer.sample_limits([1000, 800]).unwrap();
    close(limits[0], 200.5 / 1000.0);
    close(limits[1], 120.5 / 800.0);
    close(limits[2], 399.5 / 1000.0);
    close(limits[3], 269.5 / 800.0);
}

#[test]
fn presentations_other_than_crops_keep_the_surface_tree() {
    let plan = firefox_plan();
    let none = ExternalTexturePresentation::default();
    assert!(reproduces_presentation(&none));
    assert!(plan.presented(&[Some(none), Some(none)]).is_some());
    assert!(plan.presented(&[Some(none)]).is_none());
    // Mobile inset canvas: the image is placed below a background strip.
    let mut inset = crop([0.0, 0.0, 3460.0, 2364.0]);
    inset.height += 96.0;
    inset.destination[1] = 96.0;
    inset.background = [0.0, 0.0, 3460.0, 96.0];
    assert!(!reproduces_presentation(&inset));
    assert!(plan.presented(&[Some(inset), Some(none)]).is_none());
    let mut strip = crop([0.0, 0.0, 3460.0, 2364.0]);
    strip.background = [0.0, 0.0, 3460.0, 96.0];
    assert!(!reproduces_presentation(&strip));
    let mut invalid = crop([0.0, 0.0, 3460.0, 2364.0]);
    invalid.source[0] = f64::NAN;
    assert!(!reproduces_presentation(&invalid));
}

#[test]
fn layers_without_a_current_buffer_wait_instead_of_failing_the_window() {
    // A tooltip subsurface mapped since the last tick: the plan already
    // lists it, but its first buffer has not advanced.
    let plan = firefox_plan();
    let none = ExternalTexturePresentation::default();
    let presented = plan.presented(&[Some(none), None]).unwrap();
    assert_eq!(presented.layers, [plan.layers[0].clone()]);
    assert_eq!(
        (presented.texture_id, presented.width, presented.height),
        (plan.texture_id, plan.width, plan.height)
    );
    assert!(plan.presented(&[None, None]).unwrap().layers.is_empty());
}

#[test]
fn popups_single_images_and_fully_covered_roots_keep_existing_routes() {
    let plan = firefox_plan();
    let mut surfaces = vec![
        surface(1, plan.canvas, [3356, 2260]),
        surface(2, plan.canvas, [3356, 2260]),
    ];
    surfaces[1].popup_root_surface_id = 2;
    assert!(NativeWindowPlan::new(1, plan.canvas, 2.0, &surfaces).is_none());
    surfaces[1].popup_root_surface_id = 0;
    surfaces[1].opaque = true;
    assert!(NativeWindowPlan::new(1, plan.canvas, 2.0, &surfaces).is_none());
    surfaces[1].opacity = 0.5;
    assert_eq!(
        NativeWindowPlan::new(1, plan.canvas, 2.0, &surfaces)
            .unwrap()
            .layers
            .len(),
        2
    );
}

#[test]
fn a_cover_without_a_current_buffer_shows_what_it_covers() {
    // Droidloom: a root kept under an opaque full-window child, plus a popup.
    let plan = firefox_plan();
    let mut surfaces = vec![
        surface(1, plan.canvas, [3356, 2260]),
        surface(2, plan.canvas, [3356, 2260]),
        surface(
            3,
            ClientRect::new(100.0, 100.0, 200.0, 200.0).unwrap(),
            [400, 400],
        ),
    ];
    surfaces[1].opaque = true;
    let plan = NativeWindowPlan::new(1, plan.canvas, 2.0, &surfaces).unwrap();
    assert_eq!(plan.layers.len(), 3);
    assert_eq!(plan.drawn(&[true, true, true]), [false, true, true]);
    assert_eq!(plan.drawn(&[true, false, true]), [true, false, true]);
    assert_eq!(plan.drawn(&[true, false, false]), [true, false, false]);
}

/// Droidloom between its merged and direct modes: the root under a child
/// that is either a transparent pixel in the window's corner or an opaque
/// full-window buffer, and under a spare child that stays such a pixel.
fn droidloom_surfaces(canvas: ClientRect, direct: bool) -> Vec<SurfaceLayerDescription> {
    let pixel = |id| {
        surface(
            id,
            ClientRect::new(canvas.x, canvas.y, 1.0, 1.0).unwrap(),
            [1, 1],
        )
    };
    let mut child = match direct {
        true => surface(2, canvas, [3356, 2260]),
        false => pixel(2),
    };
    child.opaque = direct;
    vec![surface(1, canvas, [3356, 2260]), child, pixel(3)]
}

#[test]
fn a_buffer_older_than_the_plan_keeps_the_placement_of_its_own_commit() {
    let canvas = firefox_plan().canvas;
    let merged = NativeWindowPlan::new(1, canvas, 2.0, &droidloom_surfaces(canvas, false)).unwrap();
    let direct = NativeWindowPlan::new(1, canvas, 2.0, &droidloom_surfaces(canvas, true)).unwrap();
    // The newest plan alone hides the root under the child, whatever buffer
    // the child still shows.
    assert_eq!(direct.drawn(&[true, true, true]), [false, true, true]);

    // The direct plan while the child still shows the pixel: the pixel stays
    // a pixel in the corner and the root shows.
    let mut shown = direct.clone();
    assert!(shown.place(1, merged.layers[1].placement()));
    assert_eq!(shown.drawn(&[true, true, true]), [true, true, true]);
    let pixel = shown.vertices(&shown.layers[1], [1, 1]).unwrap();
    assert_eq!(pixel[0].uv, [0.0, 0.0]);
    assert_eq!(pixel[3].uv, [1.0, 1.0]);
    assert_eq!(pixel[3].position, [2.0, 2.0]);

    // The merged plan while the child still shows its full buffer: the
    // buffer still covers the window.
    let mut shown = merged.clone();
    assert!(shown.place(1, direct.layers[1].placement()));
    assert_eq!(shown.drawn(&[true, true, true]), [false, true, true]);
    let full = shown.vertices(&shown.layers[1], [3356, 2260]).unwrap();
    assert_eq!(full[3].uv, [1.0, 1.0]);
    assert_eq!(full[3].position, [3356.0, 2260.0]);

    // A buffer committed outside the window is not drawn.
    let mut outside = direct.layers[1].placement();
    outside.destination = ClientRect::new(-50.0, -50.0, 10.0, 10.0).unwrap();
    assert!(!shown.place(1, outside));
}

#[test]
fn a_layer_that_is_the_whole_window_is_sampled_without_a_merge() {
    let canvas = firefox_plan().canvas;
    let direct = NativeWindowPlan::new(1, canvas, 2.0, &droidloom_surfaces(canvas, true)).unwrap();
    let none = ExternalTexturePresentation::default();
    // The opaque child: all of its buffer over all of the window, at any
    // buffer resolution the description names.
    assert!(direct.fills_window(1, &none, [3356, 2260]));
    assert!(direct.fills_window(0, &none, [3356, 2260]));
    // Not the pixel in the corner, a part of a buffer, a crop of it, or a
    // rotated or translucent layer.
    assert!(!direct.fills_window(2, &none, [1, 1]));
    assert!(!direct.fills_window(1, &none, [4000, 2260]));
    assert!(!direct.fills_window(1, &crop([8.0, 8.0, 3356.0, 2260.0]), [3364, 2268]));
    assert!(direct.fills_window(1, &crop([0.0, 0.0, 3356.0, 2260.0]), [3356, 2260]));
    for change in [
        (|layer: &mut NativeWindowLayer| layer.transform = 1) as fn(&mut NativeWindowLayer),
        |layer| layer.opacity = 0.5,
    ] {
        let mut plan = direct.clone();
        change(&mut plan.layers[1]);
        assert!(!plan.fills_window(1, &none, [3356, 2260]));
    }
}

#[test]
fn a_placement_reaches_the_screen_with_its_buffer() {
    use super::super::texture::{ExternalTextureSlot, ExternalTextureSource, ShmTextureFrame};
    use std::time::{Duration, Instant};
    let canvas = firefox_plan().canvas;
    let merged = NativeWindowPlan::new(1, canvas, 2.0, &droidloom_surfaces(canvas, false)).unwrap();
    let direct = NativeWindowPlan::new(1, canvas, 2.0, &droidloom_surfaces(canvas, true)).unwrap();
    let (pixel, full) = (merged.layers[1].placement(), direct.layers[1].placement());
    let source = |revision| {
        ExternalTextureSource::Shm(
            ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 0]).unwrap(),
        )
    };
    let scene = Some(Default::default());
    let interval = Duration::from_millis(7);
    let now = Instant::now();
    let mut slot = ExternalTextureSlot::default();
    slot.queue(source(1), false, scene, Some(full), None, now);
    assert_eq!(slot.layer, Some(full));
    assert!(slot.take_layer_change());

    // Two commits within one tick: merged, then direct again.
    slot.queue(source(2), false, scene, Some(pixel), None, now);
    slot.queue(source(3), false, scene, Some(full), None, now);
    assert_eq!(slot.layer, Some(full));
    assert!(slot.advance(interval));
    assert_eq!(slot.current.as_ref().unwrap().generation(), 2);
    assert_eq!(slot.layer, Some(pixel));
    assert!(slot.take_layer_change());
    assert!(slot.advance(interval));
    assert_eq!(slot.current.as_ref().unwrap().generation(), 3);
    assert_eq!(slot.layer, Some(full));
    assert!(slot.take_layer_change());

    // A buffer-only update keeps the placement; a scene update that only
    // moves the buffer replaces it at the next tick.
    slot.queue(source(4), false, None, None, None, now);
    assert!(slot.advance(interval));
    assert_eq!(slot.layer, Some(full));
    assert!(!slot.take_layer_change());
    slot.queue(source(4), false, scene, Some(pixel), None, now);
    assert_eq!(slot.layer, Some(full));
    assert!(slot.advance(interval));
    assert_eq!(slot.layer, Some(pixel));
}

#[test]
fn layer_damage_shows_where_the_layer_is_drawn_in_the_window() {
    let plan = firefox_plan();
    let root = &plan.layers[0];
    // Buffer pixels at scale 2, half a logical pixel wider on each side.
    let (damage, strip) = plan
        .window_damage(root, Some([126.0, 123.0, 200.0, 100.0]))
        .unwrap();
    assert_eq!(strip, None);
    let expected = [36.5 / 1678.0, 38.0 / 1130.0, 101.0 / 1678.0, 51.0 / 1130.0];
    for (actual, expected) in damage.into_iter().zip(expected) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "{damage:?} != {expected:?}"
        );
    }
    // The shadow outside the window shows nowhere.
    assert_eq!(plan.window_damage(root, Some([0.0, 0.0, 20.0, 20.0])), None);
    // A layer changed whole changes where it shows.
    assert_eq!(
        plan.window_damage(&plan.layers[1], None),
        Some(([0.0, 0.0, 1.0, 1.0], None))
    );
}

#[test]
fn mobile_inset_plan_projects_content_below_status_strip() {
    let content = ClientRect::new(24.0, 24.0, 610.0, 1308.0).unwrap();
    let frame = ClientRect::new(24.0, -24.0, 610.0, 1356.0).unwrap();
    let plan = NativeWindowPlan::new_with_inset(
        7,
        frame,
        Some(content),
        2.0,
        &[
            surface(1, content, [1220, 2616]),
            surface(2, content, [1220, 2617]),
        ],
    )
    .unwrap();
    assert_eq!((plan.width, plan.height), (1220, 2616));
    assert_eq!(plan.presented_dimensions(), (1220, 2712, 1220.0, 2712.0));
    let presentation = plan.presentation.expect("mobile inset presentation");
    assert_eq!(presentation.width, 1220.0);
    assert_eq!(presentation.height, 2712.0);
    assert_eq!(presentation.source, [0.0, 0.0, 1220.0, 2616.0]);
    assert_eq!(presentation.destination, [0.0, 96.0, 1220.0, 2616.0]);
    assert_eq!(presentation.background, [0.0, 0.0, 1220.0, 96.0]);

    let adapted = plan.presentation_for_buffer([1220, 2617]).unwrap();
    assert_eq!(adapted.source, [0.0, 0.0, 1220.0, 2617.0]);

    // Damage in the middle of the page maps into the content destination without
    // dirtying the status strip.
    let (mid, mid_strip) = plan
        .window_damage(&plan.layers[1], Some([100.0, 500.0, 200.0, 100.0]))
        .unwrap();
    assert_eq!(mid_strip, None);
    assert!(mid[1] > 96.0 / 2712.0);

    // Damage touching the top-left sample texel also dirties the status strip.
    let (_, top_strip) = plan
        .window_damage(&plan.layers[1], Some([0.0, 0.0, 40.0, 40.0]))
        .unwrap();
    let strip = top_strip.expect("top-left damage invalidates backing strip");
    assert!((strip[0] - 0.0).abs() < 1e-9);
    assert!((strip[1] - 0.0).abs() < 1e-9);
    assert!((strip[2] - 1.0).abs() < 1e-9);
    assert!((strip[3] - 96.0 / 2712.0).abs() < 1e-9);
}

#[test]
fn allocation_and_input_limits_reject_invalid_client_geometry() {
    let plan = firefox_plan();
    let layers = [
        surface(1, plan.canvas, [3356, 2260]),
        surface(2, plan.canvas, [3356, 2260]),
    ];
    assert!(
        NativeWindowPlan::new(NATIVE_WINDOW_TEXTURE_NAMESPACE, plan.canvas, 2.0, &layers).is_none()
    );
    assert!(NativeWindowPlan::new(1, plan.canvas, f64::NAN, &layers).is_none());
    assert!(
        NativeWindowPlan::new(
            1,
            ClientRect::new(0.0, 0.0, 9000.0, 9000.0).unwrap(),
            1.0,
            &layers
        )
        .is_none()
    );
    let mut invalid = layers.clone();
    invalid[1].transform = 8;
    assert!(NativeWindowPlan::new(1, plan.canvas, 2.0, &invalid).is_none());
    invalid[1].transform = 0;
    invalid[1].texture_source_width = 4000.0;
    assert!(NativeWindowPlan::new(1, plan.canvas, 2.0, &invalid).is_none());
}

#[test]
fn fractional_scale_retains_exact_source_extent_inside_rounded_allocation() {
    let mut plan = firefox_plan();
    let layers = [
        surface(1, plan.canvas, [3356, 2260]),
        surface(2, plan.canvas, [3356, 2260]),
    ];
    plan = NativeWindowPlan::new(1, plan.canvas, 1.25, &layers).unwrap();
    assert_eq!((plan.width, plan.height), (2098, 1413));
    let vertices = plan.vertices(&plan.layers[0], [3356, 2260]).unwrap();
    assert_eq!(vertices[3].position, [2097.5, 1412.5]);
}

#[test]
fn registry_reuses_geometry_and_routes_each_input_update_to_one_window() {
    let mut registry = NativeWindowRegistry::default();
    let first = registry.upsert(firefox_plan()).unwrap();
    let again = registry.upsert(firefox_plan()).unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    let mut changed = vec![2, 1, 2];
    registry.include_dependents(&mut changed);
    assert_eq!(
        changed
            .iter()
            .filter(|id| **id == first.plan.texture_id)
            .count(),
        1
    );
    let mut resized = firefox_plan();
    resized.layers[1].source.width -= 1.0;
    let next = registry.upsert(resized).unwrap();
    assert!(next.revision > first.revision);
    assert_eq!(first.plan.layers[1].source.width, 3356.0);
    assert_eq!(
        registry.get(next.plan.texture_id).unwrap().revision,
        next.revision
    );
    registry.remove(next.plan.texture_id);
    let mut changed = vec![1, 2];
    registry.include_dependents(&mut changed);
    assert_eq!(changed, [1, 2]);
}

#[test]
fn native_routing_preserves_reserved_system_images() {
    let mut registry = NativeWindowRegistry::default();
    let id = firefox_plan().texture_id;
    assert!(!registry.handles_texture(id));
    registry.upsert(firefox_plan()).unwrap();
    assert!(registry.handles_texture(id));
    for source in [0, 1, -1, i64::MAX, i64::MAX - 1, id + 1] {
        assert!(!registry.handles_texture(source), "source ID {source}");
    }
    registry.remove(id);
    assert!(!registry.handles_texture(id));
}

#[test]
fn unrounded_app_scale_subsurfaces_map_one_to_one_without_upscale() {
    // Moto Edge 70 (1220x2712 at 2x, apps_scale 1.5, preferred_scale 3x):
    // Vector5 root 407x904 (1221x2712) + Firefox 407x811 at (0, 93) (1221x2433)
    // in exact logical space: root 610.5x1356.0, Firefox (0, 139.5) 610.5x1216.5.
    let roadstr_canvas = ClientRect::new(0.0, 0.0, 610.0, 1356.0).unwrap();
    let roadstr_layers = [
        surface(
            1,
            ClientRect::new(0.0, 0.0, 610.5, 1356.0).unwrap(),
            [1221, 2712],
        ),
        surface(
            2,
            ClientRect::new(0.0, 139.5, 610.5, 1216.5).unwrap(),
            [1221, 2433],
        ),
    ];
    let plan = NativeWindowPlan::new(1, roadstr_canvas, 2.0, &roadstr_layers).unwrap();
    let firefox = plan.vertices(&plan.layers[1], [1221, 2433]).unwrap();
    assert_eq!(firefox[0].position, [0.0, 279.0]);
    assert_eq!(firefox[3].position, [1220.0, 2712.0]);
    assert!((firefox[3].uv[0] * 1221.0 - 1220.0).abs() < 1e-4);
    assert!((firefox[3].uv[1] * 2433.0 - 2433.0).abs() < 1e-4);

    // RedMagic 11 Pro (1216x2688 at 2x, apps_scale 1.5, client 406x896):
    // root 609.0x1344.0 (1218x2688), Firefox (0, 139.5) 609.0x1204.5 (1218x2409).
    let nx_canvas = ClientRect::new(0.0, 0.0, 608.0, 1344.0).unwrap();
    let nx_layers = [
        surface(
            1,
            ClientRect::new(0.0, 0.0, 609.0, 1344.0).unwrap(),
            [1218, 2688],
        ),
        surface(
            2,
            ClientRect::new(0.0, 139.5, 609.0, 1204.5).unwrap(),
            [1218, 2409],
        ),
    ];
    let plan = NativeWindowPlan::new(2, nx_canvas, 2.0, &nx_layers).unwrap();
    let firefox = plan.vertices(&plan.layers[1], [1218, 2409]).unwrap();
    assert_eq!(firefox[0].position, [0.0, 279.0]);
    assert_eq!(firefox[3].position, [1216.0, 2688.0]);
    assert!((firefox[3].uv[0] * 1218.0 - 1216.0).abs() < 1e-4);
    assert!((firefox[3].uv[1] * 2409.0 - 2409.0).abs() < 1e-4);
}

#[test]
fn fractional_app_scale_subsurfaces_snap_to_whole_pixels_and_unit_texel_scale() {
    // Desktop 1x monitor with apps.scale = 1.1: Vector5 places Firefox at
    // client y = 85 -> exact logical y = 93.5, exact size 1268.3 x 1331.0
    // (or 1333.2 with a 1333 px buffer). Snapping keeps texel centers aligned
    // to output pixel centers (du/dx = 1/w, dv/dy = 1/h, integer origin) even
    // when linear sampling is active beside a YCbCr video layer.
    let canvas = ClientRect::new(0.0, 0.0, 1268.0, 1424.0).unwrap();
    let layers = [
        surface(
            1,
            ClientRect::new(0.0, 0.0, 1268.3, 1424.5).unwrap(),
            [1268, 1425],
        ),
        surface(
            2,
            ClientRect::new(0.0, 93.5, 1268.3, 1331.0).unwrap(),
            [1268, 1331],
        ),
    ];
    let plan = NativeWindowPlan::new(1, canvas, 1.0, &layers).unwrap();

    let root = plan.vertices(&plan.layers[0], [1268, 1425]).unwrap();
    assert_eq!(root[0].position, [0.0, 0.0]);
    assert_eq!(root[3].position, [1268.0, 1424.0]);
    close(root[3].uv[0], 1.0);
    close(root[3].uv[1], 1424.0 / 1425.0);

    let firefox = plan.vertices(&plan.layers[1], [1268, 1331]).unwrap();
    assert_eq!(firefox[0].position, [0.0, 94.0]);
    assert_eq!(firefox[3].position, [1268.0, 1424.0]);
    close(firefox[0].uv[0], 0.0);
    close(firefox[0].uv[1], 0.0);
    close(firefox[3].uv[0], 1.0);
    close(firefox[3].uv[1], 1330.0 / 1331.0);

    // When a client floors its fractional-scale buffer height (1337 px for
    // 1337.6 px starting at y = 92.4 inside a 1430 px window), snapping picks
    // y = 93 so the bottom edge stays flush at 1430 with exact 1:1 texels.
    let floored_canvas = ClientRect::new(0.0, 0.0, 1268.0, 1430.0).unwrap();
    let floored_layers = [
        surface(
            1,
            ClientRect::new(0.0, 0.0, 1268.3, 1430.0).unwrap(),
            [1268, 1430],
        ),
        surface(
            2,
            ClientRect::new(0.0, 92.4, 1268.3, 1337.6).unwrap(),
            [1268, 1337],
        ),
    ];
    let floored_plan = NativeWindowPlan::new(2, floored_canvas, 1.0, &floored_layers).unwrap();
    let floored_ff = floored_plan
        .vertices(&floored_plan.layers[1], [1268, 1337])
        .unwrap();
    assert_eq!(floored_ff[0].position, [0.0, 93.0]);
    assert_eq!(floored_ff[3].position, [1268.0, 1430.0]);
    close(floored_ff[0].uv[1], 0.0);
    close(floored_ff[3].uv[1], 1.0);

    // A full-window buffer genuinely 1 px short of an integer canvas must not
    // shrink short of the canvas edge and expose a 1 px transparent seam.
    let short_canvas = ClientRect::new(0.0, 0.0, 1268.0, 1424.0).unwrap();
    let short_layers = [
        surface(1, short_canvas, [1268, 1423]),
        surface(
            2,
            ClientRect::new(0.0, 100.0, 1268.0, 1324.0).unwrap(),
            [1268, 1324],
        ),
    ];
    let short_plan = NativeWindowPlan::new(3, short_canvas, 1.0, &short_layers).unwrap();
    let short_root = short_plan
        .vertices(&short_plan.layers[0], [1268, 1423])
        .unwrap();
    assert_eq!(short_root[0].position, [0.0, 0.0]);
    assert_eq!(short_root[3].position, [1268.0, 1424.0]);
    close(short_root[3].uv[1], 1.0);
}

#[test]
fn registry_bounds_live_plans_and_never_wraps_geometry_revision() {
    let mut registry = NativeWindowRegistry::default();
    for id in 1..=MAX_NATIVE_WINDOW_PLANS as u64 {
        let mut plan = firefox_plan();
        plan.window_id = id;
        plan.texture_id = (NATIVE_WINDOW_TEXTURE_NAMESPACE | id) as i64;
        assert!(registry.upsert(plan).is_some());
    }
    let mut extra = firefox_plan();
    extra.window_id = 500;
    extra.texture_id = (NATIVE_WINDOW_TEXTURE_NAMESPACE | 500) as i64;
    assert!(registry.upsert(extra.clone()).is_none());
    registry.remove((NATIVE_WINDOW_TEXTURE_NAMESPACE | 1) as i64);
    registry.next_revision = u64::MAX;
    assert!(registry.upsert(extra).is_none());
}
