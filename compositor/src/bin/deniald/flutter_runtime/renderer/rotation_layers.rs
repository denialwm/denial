//! Android's screen rotation (WM Shell `ScreenRotationAnimation`, the
//! `screen_rotate_{plus,minus}_90` and `screen_rotate_180` animations and
//! the `config_screen_rotation_*` durations of AOSP `frameworks/base`).
//!
//! The output first shows the frame it showed before the turn (the
//! snapshot) while the shell and the windows lay out at the new size, then
//! the snapshot turns out at its own size and fades while the new layout,
//! drawn at its final geometry from the start, turns in from the old angle
//! and fades in. Both turn about the output's centre, a quarter or half turn
//! apart, over black; neither is stretched.

use std::f64::consts::FRAC_PI_2;
use std::time::Duration;

/// How long the snapshot may wait for the windows on screen to draw at
/// their new size: `WindowManagerService.WINDOW_FREEZE_TIMEOUT_DURATION`.
pub(crate) const ROTATION_HOLD_LIMIT: Duration = Duration::from_millis(2000);

/// Frames an output presents under the snapshot before the windows'
/// configures are trusted: the first may still hold the shell's old layout,
/// and the shell configures its windows while it builds the next.
pub(crate) const ROTATION_HOLD_FRAMES: u32 = 2;

/// `config_screen_rotation_total_90` and `config_screen_rotation_total_180`.
const TURN_90: Duration = Duration::from_millis(283);
const TURN_180: Duration = Duration::from_millis(383);
/// `config_screen_rotation_fade_out`.
const FADE_OUT: Duration = Duration::from_millis(116);
/// `config_screen_rotation_fade_in_delay` and `config_screen_rotation_fade_in`.
const FADE_IN_DELAY: Duration = Duration::from_millis(83);
const FADE_IN: Duration = Duration::from_millis(200);

/// The longest a rotation may last, its hold included, before it ends
/// anyway: an output that stops presenting cannot keep it running.
pub(crate) const ROTATION_LIMIT: Duration =
    Duration::from_millis(ROTATION_HOLD_LIMIT.as_millis() as u64 + 383 + 500);

/// A CSS `cubic-bezier(x1, y1, x2, y2)`: Android's `pathInterpolator`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CubicBezier {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
}

impl CubicBezier {
    const fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// The curve's y where its x is `x`, which is clamped to [0, 1].
    fn at(self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        let axis = |a: f64, b: f64, t: f64| {
            let u = 1.0 - t;
            3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
        };
        // x(t) rises monotonically on [0, 1] when both control x lie in
        // [0, 1]: bisection always converges.
        let (mut low, mut high) = (0.0_f64, 1.0_f64);
        let mut t = x;
        for _ in 0..40 {
            let error = axis(self.x1, self.x2, t) - x;
            if error.abs() < 1e-9 {
                break;
            }
            if error > 0.0 {
                high = t;
            } else {
                low = t;
            }
            t = 0.5 * (low + high);
        }
        axis(self.y1, self.y2, t)
    }
}

/// `screen_rotation`: the turn of both layers.
const TURN_CURVE: CubicBezier = CubicBezier::new(0.2, 0.0, 0.0, 1.0);
/// `screen_rotation_alpha_out`: the snapshot fading out.
const FADE_OUT_CURVE: CubicBezier = CubicBezier::new(0.57, 0.0, 0.71, 0.43);
/// `screen_rotation_alpha_in`: the new layout fading in.
const FADE_IN_CURVE: CubicBezier = CubicBezier::new(0.15, 0.45, 0.33, 1.0);

fn progress(elapsed: Duration, delay: Duration, duration: Duration) -> f64 {
    elapsed.saturating_sub(delay).as_secs_f64() / duration.as_secs_f64()
}

/// One layer's place on the output: its turn about the output's centre in
/// Flutter's target coordinates (Y down, as `source_to_target_transform`),
/// and its opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RotationLayer {
    pub(crate) angle: f64,
    pub(crate) opacity: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RotationSample {
    /// The snapshot, drawn over the new layout.
    pub(crate) old: RotationLayer,
    /// The new layout, drawn over black.
    pub(crate) new: RotationLayer,
    /// The animation is over: the output shows its frames as they are.
    pub(crate) complete: bool,
}

/// The animation of one output whose transform changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RotationTurn {
    /// Where the new layout starts, as a turn from its final place: where
    /// the old layout was.
    start_angle: f64,
    turn: Duration,
}

impl RotationTurn {
    /// `delta` is the shortest turn between the output's old and new
    /// transforms in quarter turns (`shortest_rotation_delta`).
    pub(crate) fn new(delta: i8) -> Option<Self> {
        let turn = match delta.unsigned_abs() {
            1 => TURN_90,
            2 => TURN_180,
            _ => return None,
        };
        Some(Self {
            start_angle: -f64::from(delta) * FRAC_PI_2,
            turn,
        })
    }

    pub(crate) fn duration(&self) -> Duration {
        self.turn.max(FADE_IN_DELAY + FADE_IN).max(FADE_OUT)
    }

    /// The snapshot alone, where the old frame was, while the shell and
    /// the windows lay out at the new size.
    pub(crate) fn held(&self) -> RotationSample {
        RotationSample {
            old: RotationLayer {
                angle: 0.0,
                opacity: 1.0,
            },
            new: RotationLayer {
                angle: self.start_angle,
                opacity: 0.0,
            },
            complete: false,
        }
    }

    pub(crate) fn sample(&self, elapsed: Duration) -> RotationSample {
        let turned = TURN_CURVE.at(progress(elapsed, Duration::ZERO, self.turn));
        let new_angle = self.start_angle * (1.0 - turned);
        RotationSample {
            // Both layers turn together, a quarter or half turn apart.
            old: RotationLayer {
                angle: new_angle - self.start_angle,
                opacity: 1.0 - FADE_OUT_CURVE.at(progress(elapsed, Duration::ZERO, FADE_OUT)),
            },
            new: RotationLayer {
                angle: new_angle,
                opacity: if elapsed < FADE_IN_DELAY {
                    0.0
                } else {
                    FADE_IN_CURVE.at(progress(elapsed, FADE_IN_DELAY, FADE_IN))
                },
            },
            complete: elapsed >= self.duration(),
        }
    }
}

/// The map from a pixel of an output buffer (`gl_FragCoord`: x, then the
/// row in memory order) to the texture coordinate of an output-sized layer
/// turned by `angle`, `[u row, v row]` each `[x, row, 1]`.
///
/// `angle` turns in screen coordinates, clockwise when positive. Scanout reads
/// row 0 at the top of the panel, so memory rows run down the screen as well
/// and a layer pixel is found by turning back by `angle`.
pub(crate) fn layer_uv(angle: f64, width: f64, height: f64) -> [[f32; 3]; 2] {
    let (sin, cos) = angle.sin_cos();
    let (center_x, center_y) = (0.5 * width, 0.5 * height);
    let u = [
        cos / width,
        sin / width,
        0.5 - (cos * center_x + sin * center_y) / width,
    ];
    let v = [
        -sin / height,
        cos / height,
        0.5 - (cos * center_y - sin * center_x) / height,
    ];
    [u.map(|value| value as f32), v.map(|value| value as f32)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn curves_follow_android_interpolators() {
        for curve in [TURN_CURVE, FADE_OUT_CURVE, FADE_IN_CURVE] {
            assert!(curve.at(0.0).abs() < 1e-6);
            assert!((curve.at(1.0) - 1.0).abs() < 1e-6);
            let mut last = 0.0;
            for step in 1..=100 {
                let value = curve.at(f64::from(step) / 100.0);
                assert!(value >= last - 1e-9, "{curve:?} falls at {step}");
                last = value;
            }
        }
        // Fast out, slow in: most of the turn happens early.
        assert!(TURN_CURVE.at(0.25) > 0.6);
        // The snapshot keeps most of its opacity until late in its fade.
        assert!(FADE_OUT_CURVE.at(0.5) < 0.25);
        // At t = 0.5 the turn curve passes (0.2, 0.5).
        assert!((TURN_CURVE.at(0.2) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn quarter_turn_keyframes_match_aosp() {
        let turn = RotationTurn::new(-1).unwrap();
        assert_eq!(turn.duration(), ms(283));
        let start = turn.sample(Duration::ZERO);
        assert_eq!(start.old.opacity, 1.0);
        assert_eq!(start.new.opacity, 0.0);
        assert_eq!(start.old.angle, 0.0);
        assert!((start.new.angle - FRAC_PI_2).abs() < 1e-9);
        // The snapshot is gone after 116 ms; the new layout starts to show
        // after 83 ms.
        assert!(turn.sample(ms(116)).old.opacity.abs() < 1e-6);
        assert!(turn.sample(ms(100)).old.opacity > 0.0);
        assert_eq!(turn.sample(ms(83)).new.opacity, 0.0);
        assert!(turn.sample(ms(90)).new.opacity > 0.0);
        let end = turn.sample(ms(283));
        assert!(end.complete);
        assert!((end.new.opacity - 1.0).abs() < 1e-6);
        assert!(end.new.angle.abs() < 1e-6);
        assert!((end.old.angle + FRAC_PI_2).abs() < 1e-6);
        assert!(!turn.sample(ms(282)).complete);
        // The layers stay a quarter turn apart throughout.
        for at in [0, 20, 50, 116, 200, 283] {
            let sample = turn.sample(ms(at));
            assert!((sample.new.angle - sample.old.angle - FRAC_PI_2).abs() < 1e-9);
        }
    }

    #[test]
    fn half_turn_takes_longer() {
        let turn = RotationTurn::new(2).unwrap();
        assert_eq!(turn.duration(), ms(383));
        assert!(!turn.sample(ms(300)).complete);
        assert!(turn.sample(ms(383)).complete);
        let start = turn.sample(Duration::ZERO);
        assert!((start.new.angle.abs() - std::f64::consts::PI).abs() < 1e-9);
        assert!(RotationTurn::new(0).is_none());
    }

    #[test]
    fn held_shows_the_snapshot_alone() {
        let held = RotationTurn::new(1).unwrap().held();
        assert_eq!(held.old.opacity, 1.0);
        assert_eq!(held.old.angle, 0.0);
        assert_eq!(held.new.opacity, 0.0);
        assert!(!held.complete);
    }

    #[test]
    fn a_counter_clockwise_turn_takes_the_top_edge_to_the_left() {
        // Landscape to `Rotate90`, a counter-clockwise turn.
        let end = RotationTurn::new(-1).unwrap().sample(TURN_90);
        let (width, height) = (3048.0, 2032.0);
        let at = |[u, v]: [[f32; 3]; 2], x: f64, row: f64| {
            [u, v].map(|line| {
                f64::from(line[0]) * x + f64::from(line[1]) * row + f64::from(line[2])
            })
        };
        // The middle of the old frame's top edge ends left of the centre.
        let [u, v] = at(
            layer_uv(end.old.angle, width, height),
            (width - height) / 2.0,
            height / 2.0,
        );
        assert!((u - 0.5).abs() < 1e-5 && v.abs() < 1e-5, "{u} {v}");
        // The new frame, whose top is the panel's left edge, starts with it
        // along the old frame's top.
        let start = RotationTurn::new(-1).unwrap().sample(Duration::ZERO);
        let [u, v] = at(
            layer_uv(start.new.angle, width, height),
            width / 2.0,
            (height - width) / 2.0,
        );
        assert!(u.abs() < 1e-5 && (v - 0.5).abs() < 1e-5, "{u} {v}");
    }

    #[test]
    fn unturned_layer_maps_each_pixel_onto_itself() {
        let [u, v] = layer_uv(0.0, 4.0, 2.0);
        assert_eq!(u, [0.25, 0.0, 0.0]);
        assert_eq!(v, [0.0, 0.5, 0.0]);
    }
}
