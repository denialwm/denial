//! Which client textures the composer left out of the last frame it drew for
//! each output: hidden whole under opaque draws above them. The Wayland side
//! gives a window it cannot see one frame callback a second instead of one
//! per refresh, so a client nobody sees stops drawing frames nobody shows.
//!
//! A texture is hidden when the last composed frame of some output hid it
//! under opaque draws and no output's last composed frame showed it. A
//! texture off an output is not hidden there: another output shows it. An
//! output whose last frame the composer did not draw hides nothing and keeps
//! showing what its last composed frame showed, until the output is gone.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

struct View {
    view_id: i64,
    shown: Vec<i64>,
    hidden: Vec<i64>,
}

static VIEWS: Mutex<Vec<View>> = Mutex::new(Vec::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn views() -> std::sync::MutexGuard<'static, Vec<View>> {
    VIEWS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Monotonic counter bumped whenever composed visibility changes.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Read-only view of the composer's latest visibility records, held under one
/// lock acquisition so callers can run batched queries without allocating.
pub struct Views<'a>(&'a [View]);

impl Views<'_> {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn has_hidden(&self) -> bool {
        self.0.iter().any(|view| !view.hidden.is_empty())
    }

    pub fn has_shown(&self) -> bool {
        self.0.iter().any(|view| !view.shown.is_empty())
    }

    pub fn is_shown(&self, texture_id: i64) -> bool {
        self.0.iter().any(|view| view.shown.contains(&texture_id))
    }

    pub fn is_hidden(&self, texture_id: i64) -> bool {
        self.0.iter().any(|view| view.hidden.contains(&texture_id))
    }

    /// Whether every texture visited by `visit` is hidden: at least one is
    /// hidden somewhere and none is shown anywhere.
    pub fn all_hidden_by(&self, visit: impl FnOnce(&mut dyn FnMut(i64))) -> bool {
        if !self.has_hidden() {
            return false;
        }
        let mut any_hidden = false;
        let mut any_shown = false;
        visit(&mut |texture_id| {
            if any_shown {
                return;
            }
            if self.is_shown(texture_id) {
                any_shown = true;
            } else if !any_hidden && self.is_hidden(texture_id) {
                any_hidden = true;
            }
        });
        any_hidden && !any_shown
    }

    /// Whether no output's last composed frame showed any texture visited by
    /// `visit`. False when no output is accounted for or no texture is visited.
    pub fn unseen_by(&self, visit: impl FnOnce(&mut dyn FnMut(i64))) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let mut any_texture = false;
        let mut any_shown = false;
        visit(&mut |texture_id| {
            any_texture = true;
            if !any_shown && self.is_shown(texture_id) {
                any_shown = true;
            }
        });
        any_texture && !any_shown
    }

    /// Whether no output's last composed frame showed a texture `belongs`
    /// accepts. False when no output is accounted for: nothing is known then.
    pub fn none_shown(&self, mut belongs: impl FnMut(i64) -> bool) -> bool {
        !self.0.is_empty()
            && !self
                .0
                .iter()
                .any(|view| view.shown.iter().any(|&texture_id| belongs(texture_id)))
    }

    /// Whether some output's last composed frame showed a texture visited by
    /// `visit`.
    pub fn seen_by(&self, visit: impl FnOnce(&mut dyn FnMut(i64))) -> bool {
        if !self.has_shown() {
            return false;
        }
        let mut any_shown = false;
        visit(&mut |texture_id| {
            if !any_shown && self.is_shown(texture_id) {
                any_shown = true;
            }
        });
        any_shown
    }
}

/// Run visibility queries under a single lock acquisition.
pub fn with_views<R>(f: impl FnOnce(Views<'_>) -> R) -> R {
    let guard = views();
    f(Views(&guard))
}

/// The composer drew a frame of `view_id`: `shown` textures have a draw that
/// changes pixels, `hidden` ones were in the scene and changed none.
pub fn composed(view_id: i64, shown: &[i64], hidden: &[i64]) {
    let mut views = views();
    let (index, is_new) = match views.iter().position(|view| view.view_id == view_id) {
        Some(index) => (index, false),
        None => {
            views.push(View {
                view_id,
                shown: Vec::new(),
                hidden: Vec::new(),
            });
            (views.len() - 1, true)
        }
    };
    let view = &mut views[index];
    if is_new || view.shown.as_slice() != shown || view.hidden.as_slice() != hidden {
        view.shown.clear();
        view.shown.extend_from_slice(shown);
        view.hidden.clear();
        view.hidden.extend_from_slice(hidden);
        GENERATION.fetch_add(1, Ordering::Release);
    }
}

/// `view_id` showed a frame the composer did not draw: what it hides is
/// unknown. What it showed last stays shown, so a client on that output
/// keeps its frames until the composer draws the output again.
pub fn forget(view_id: i64) {
    if let Some(view) = views().iter_mut().find(|view| view.view_id == view_id)
        && !view.hidden.is_empty()
    {
        view.hidden.clear();
        GENERATION.fetch_add(1, Ordering::Release);
    }
}

/// Only the views `exists` accepts are left. An output that is gone shows and
/// hides nothing, and no later frame of it would say so. Called while no
/// engine draws, so that none brings it back.
pub fn retain_views(mut exists: impl FnMut(i64) -> bool) {
    let mut views = views();
    let before = views.len();
    views.retain(|view| exists(view.view_id));
    if views.len() != before {
        GENERATION.fetch_add(1, Ordering::Release);
    }
}

/// Whether the textures of `texture_ids` (a window's surfaces) are all
/// hidden: one is left out somewhere and none is shown anywhere. Surfaces the
/// scene does not hold, such as a root that only carries its subsurfaces,
/// count for neither.
pub fn all_hidden(texture_ids: &[i64]) -> bool {
    with_views(|views| {
        views.all_hidden_by(|each| {
            for &id in texture_ids {
                each(id);
            }
        })
    })
}

/// Whether no output's last composed frame showed any texture of
/// `texture_ids`, whether the scene held them or not. False while the
/// composer accounts for no output, as when GLES draws every frame: then
/// nothing is known.
pub fn unseen(texture_ids: &[i64]) -> bool {
    with_views(|views| {
        views.unseen_by(|each| {
            for &id in texture_ids {
                each(id);
            }
        })
    })
}

/// Whether some output's last composed frame showed a texture of
/// `texture_ids`. False while the composer accounts for no output: then
/// nothing is known.
pub fn seen(texture_ids: &[i64]) -> bool {
    with_views(|views| {
        views.seen_by(|each| {
            for &id in texture_ids {
                each(id);
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test: the record is process-wide.
    #[test]
    fn hidden_only_where_no_output_shows_it() {
        composed(1, &[10], &[20, 30]);
        assert!(all_hidden(&[20]));
        assert!(!all_hidden(&[10]));
        assert!(!all_hidden(&[40]));
        assert!(!all_hidden(&[]));
        // A root the scene does not hold, carrying a hidden subsurface.
        assert!(all_hidden(&[40, 20]));
        // A popup of the hidden window shows.
        assert!(!all_hidden(&[20, 10]));
        // Another output shows the texture.
        composed(2, &[30], &[]);
        assert!(!all_hidden(&[30]));
        // The composer did not draw output 1's frame.
        forget(1);
        assert!(!all_hidden(&[20]));
        // Output 2 hid 10 under an opaque window, but output 1, whose last
        // frame the composer did not draw, showed it last.
        composed(2, &[], &[10]);
        assert!(!all_hidden(&[10]));
        // Unseen: shown by no output, held in a scene or not.
        assert!(!unseen(&[10]));
        assert!(unseen(&[20]));
        assert!(unseen(&[50]));
        assert!(!unseen(&[]));
        assert!(seen(&[10]));
        assert!(!seen(&[20]));
        assert!(!seen(&[]));
        let none_shown = |ids: &[i64]| with_views(|views| views.none_shown(|id| ids.contains(&id)));
        assert!(!none_shown(&[10, 20]));
        assert!(none_shown(&[20, 50]));
        // Output 1 is unplugged: what it showed last is on no screen, and
        // what it hid is hidden nowhere.
        composed(1, &[10], &[20]);
        composed(2, &[30], &[]);
        assert!(!none_shown(&[10]));
        assert!(all_hidden(&[20]));
        let known = generation();
        retain_views(|view_id| view_id == 2);
        assert!(none_shown(&[10]));
        assert!(!seen(&[10]));
        assert!(!all_hidden(&[20]));
        assert!(seen(&[30]));
        assert_ne!(generation(), known);
        // The same outputs again change nothing.
        let known = generation();
        retain_views(|view_id| view_id == 2);
        assert_eq!(generation(), known);
        retain_views(|_| false);
    }
}
