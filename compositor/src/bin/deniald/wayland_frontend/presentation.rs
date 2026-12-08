use std::time::Duration;
use std::time::Instant;

use smithay::desktop::{PopupManager, Window, utils::SurfacePresentationFeedback};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Time;
use smithay::utils::{Clock, Monotonic};
use smithay::wayland::compositor::SurfaceData;
use smithay::wayland::compositor::{
    SurfaceAttributes, TraversalAction, with_surface_tree_downward,
};
use smithay::wayland::presentation::{PresentationState, Refresh};
use smithay::wayland::seat::WaylandFocus;

use super::RuntimeState;

#[cfg(test)]
#[path = "presentation_tests.rs"]
mod tests;

#[derive(Default)]
struct SurfaceFeedbackState(std::sync::Mutex<Option<crate::surface_feedback::SurfaceFeedback>>);

pub(super) fn capture_surface_feedback(surface: &WlSurface) {
    smithay::wayland::compositor::with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(SurfaceFeedbackState::default);
        let feedback = SurfacePresentationFeedback::from_states(
            states,
            wp_presentation_feedback::Kind::empty(),
        );
        *states
            .data_map
            .get::<SurfaceFeedbackState>()
            .unwrap()
            .0
            .lock()
            .unwrap() = feedback.map(crate::surface_feedback::SurfaceFeedback::new);
    });
}

// Tree traversal already holds the surface lock. Accept its supplied state
// instead of a WlSurface so feedback lookup cannot recursively acquire it.
pub(super) fn surface_feedback(
    states: &SurfaceData,
) -> Option<crate::surface_feedback::SurfaceFeedback> {
    states
        .data_map
        .get::<SurfaceFeedbackState>()?
        .0
        .lock()
        .unwrap()
        .clone()
}

/// Keeps frame scheduling and presentation feedback on their distinct
/// protocol boundaries.
///
/// `wl_surface.frame` tells a client when it is useful to start producing the
/// *next* frame and is dispatched by Denial's output timeline.
/// `wp_presentation` follows the sampled source generation through rendering and
/// submission until that exact output buffer completes its page flip.
pub(super) struct PresentationTracker {
    _state: PresentationState,
    clock: Clock<Monotonic>,
    clock_id: u32,
    sequence: u64,
    timeline_instant_anchor: Instant,
    timeline_clock_anchor: Duration,
}

impl PresentationTracker {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        let clock = Clock::<Monotonic>::new();
        let clock_id = clock.id() as u32;
        let timeline_instant_anchor = Instant::now();
        let timeline_clock_anchor = clock.now().into();
        let state = PresentationState::new::<RuntimeState>(display, clock_id);
        Self {
            _state: state,
            clock,
            clock_id,
            sequence: 0,
            timeline_instant_anchor,
            timeline_clock_anchor,
        }
    }

    pub(super) fn monotonic_now(&self) -> Duration {
        self.clock.now().into()
    }

    pub(super) fn timeline_time(&self, deadline: Instant) -> Duration {
        timeline_time_from_anchor(
            self.timeline_instant_anchor,
            self.timeline_clock_anchor,
            deadline,
        )
    }

    pub(super) fn presented_sampled(
        &mut self,
        output: &Output,
        sampled: &[crate::surface_feedback::SurfaceFeedback],
        edge: Option<Duration>,
        observation_delay: Duration,
        kernel_sequence: Option<u64>,
    ) -> bool {
        let sequence = kernel_sequence.unwrap_or_else(|| {
            self.sequence = next_presentation_sequence(self.sequence);
            self.sequence
        });
        let presented_at: Time<Monotonic> = edge
            .unwrap_or_else(|| {
                let now: Duration = self.clock.now().into();
                now.saturating_sub(observation_delay)
            })
            .into();
        let mut delivered = false;
        for token in sampled {
            if let Some(mut feedback) = token.take() {
                feedback.presented(
                    output,
                    self.clock_id,
                    presented_at,
                    output_refresh(output),
                    sequence,
                    wp_presentation_feedback::Kind::Vsync,
                );
                delivered = true;
            }
        }
        delivered
    }
}

fn timeline_time_from_anchor(
    instant_anchor: Instant,
    clock_anchor: Duration,
    deadline: Instant,
) -> Duration {
    if deadline >= instant_anchor {
        clock_anchor.saturating_add(deadline.duration_since(instant_anchor))
    } else {
        clock_anchor.saturating_sub(instant_anchor.duration_since(deadline))
    }
}

/// Advance every outstanding client frame callback on one output-timeline tick.
/// The returned count lets the caller avoid refreshing and flushing an idle
/// Wayland space.
pub(super) fn send_window_frame_callbacks(window: &Window, callback_time: Duration) -> usize {
    let Some(root) = window.wl_surface() else {
        return 0;
    };
    let callback_millis = callback_time.as_millis() as u32;
    let mut sent = send_surface_frame_callbacks(&root, callback_millis);
    for (popup, _) in PopupManager::popups_for_surface(&root) {
        sent = sent.saturating_add(send_surface_frame_callbacks(
            popup.wl_surface(),
            callback_millis,
        ));
    }
    sent
}

pub(super) fn send_surface_frame_callbacks(root: &WlSurface, callback_millis: u32) -> usize {
    let mut sent = 0usize;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(callback_millis);
                sent = sent.saturating_add(1);
            }
        },
        |_, _, &()| true,
    );
    sent
}

fn output_refresh(output: &Output) -> Refresh {
    output
        .current_mode()
        .and_then(|mode| refresh_interval(mode.refresh))
        .map(Refresh::fixed)
        .unwrap_or(Refresh::Unknown)
}

fn refresh_interval(refresh_millihz: i32) -> Option<Duration> {
    let refresh_millihz = u64::try_from(refresh_millihz).ok()?;
    (refresh_millihz > 0).then(|| Duration::from_nanos(1_000_000_000_000 / refresh_millihz))
}

const fn next_presentation_sequence(current: u64) -> u64 {
    current.wrapping_add(1)
}
