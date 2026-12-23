//! Unified per-surface metadata table and flat single-surface hit-test cache.
//!
//! Consolidates the per-`ObjectId` surface maps that previously lived as
//! separate `HashMap` / `HashSet` fields on `WaylandFrontend` so surface
//! destruction removes every piece of surface metadata in one hash lookup.

use std::cell::Cell;
use denial_stagecraft::fast_map::FastHashMap as HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use smithay::backend::renderer::utils::{CommitCounter, RendererSurfaceStateUserData};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{
    RectangleKind, RegionAttributes, SurfaceAttributes, get_children, with_states,
};

use super::super::flutter_runtime::ShmTextureFrame;
use super::SurfaceCommitKind;
use super::surface_snapshot::rgba_payload_len;

/// Axis-aligned single-surface hit-test cache for the 1000 Hz pointer and
/// touch motion hot path.
///
/// Present only when the surface has no active subsurfaces, has a positive
/// `surface_view.dst`, and either has no custom `input_region` or a single
/// rectangle (or empty) `input_region`. Multi-rect / cutout input regions or
/// surfaces with subsurfaces store `None` and fall back immediately to
/// Smithay's `under_from_surface_tree`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FastRectHit {
    /// `surface_view.offset` in logical coordinates.
    pub(super) origin: Point<i32, Logical>,
    /// Effective hit rectangle relative to `origin` (intersection of
    /// `[0, dst.w) x [0, dst.h)` with any single-rect input region).
    pub(super) rect: Rectangle<i32, Logical>,
}

impl FastRectHit {
    /// Evaluate whether `local_point` hits this flat surface, matching
    /// Smithay's `RendererSurfaceState::contains_point` semantics:
    /// - `p = local_point - origin`
    /// - `p` lies in `[rect.loc.x, rect.loc.x + rect.size.w)` x
    ///   `[rect.loc.y, rect.loc.y + rect.size.h)` (which for integer bounds is
    ///   identical to both `Rectangle<f64>::contains(p)` and
    ///   `RegionAttributes::contains(p.to_i32_floor())`).
    #[inline]
    pub(super) fn contains(self, local_point: Point<f64, Logical>) -> bool {
        let rel_x = local_point.x - f64::from(self.origin.x);
        let rel_y = local_point.y - f64::from(self.origin.y);
        let min_x = f64::from(self.rect.loc.x);
        let min_y = f64::from(self.rect.loc.y);
        let max_x = f64::from(self.rect.loc.x.saturating_add(self.rect.size.w));
        let max_y = f64::from(self.rect.loc.y.saturating_add(self.rect.size.h));
        rel_x >= min_x && rel_x < max_x && rel_y >= min_y && rel_y < max_y
    }

    pub(super) fn from_surface_parts(
        origin: Point<i32, Logical>,
        dst: Size<i32, Logical>,
        input_region: Option<&RegionAttributes>,
    ) -> Option<Self> {
        if dst.w <= 0 || dst.h <= 0 {
            return None;
        }
        let view_rect = Rectangle::from_size(dst);
        let rect = match input_region {
            None => view_rect,
            Some(region) => match region.rects.as_slice() {
                [] => Rectangle::from_size((0, 0).into()),
                [(RectangleKind::Add, r)] => {
                    let left = view_rect.loc.x.max(r.loc.x);
                    let top = view_rect.loc.y.max(r.loc.y);
                    let right = view_rect
                        .loc
                        .x
                        .saturating_add(view_rect.size.w)
                        .min(r.loc.x.saturating_add(r.size.w));
                    let bottom = view_rect
                        .loc
                        .y
                        .saturating_add(view_rect.size.h)
                        .min(r.loc.y.saturating_add(r.size.h));
                    if right > left && bottom > top {
                        Rectangle::new((left, top).into(), (right - left, bottom - top).into())
                    } else {
                        Rectangle::from_size((0, 0).into())
                    }
                }
                [(RectangleKind::Subtract, _)] => Rectangle::from_size((0, 0).into()),
                _ => return None,
            },
        };
        Some(Self { origin, rect })
    }

    /// Inspect `surface` on commit to determine whether it qualifies for the
    /// O(1) flat rect fast path.
    pub(super) fn compute_for_surface(surface: &WlSurface) -> Option<Self> {
        if !get_children(surface).is_empty() {
            return None;
        }
        with_states(surface, |states| {
            let view = states
                .data_map
                .get::<RendererSurfaceStateUserData>()?
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .view()?;
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            let input_region = attrs.current().input_region.as_ref();
            Self::from_surface_parts(view.offset, view.dst, input_region)
        })
    }
}

/// Previous SHM frame kept as a double-buffer spare so steady-state partial
/// damage commits can reclaim its `Vec<u8>` via `Arc::try_unwrap` once the
/// renderer has moved on to the newer frame.
pub(super) struct SurfaceShmSpare {
    pub(super) frame: ShmTextureFrame,
    /// Clipped buffer-coordinate damage rects `[x, y, w, h]` applied after
    /// `frame` was built. `None` means a full copy is required if reused.
    pub(super) accumulated_damage: Option<Vec<[u32; 4]>>,
}

/// Per-surface SHM snapshot state, including commit tracking for partial
/// damage extraction and an optional double-buffer spare.
pub(super) struct SurfaceShmState {
    pub(super) frame: ShmTextureFrame,
    pub(super) snapshot_commit: Option<CommitCounter>,
    pub(super) spare: Option<SurfaceShmSpare>,
    /// Buffer-coordinate rects `[x, y, w, h]` where `frame` may be out of date:
    /// the client drew them, but an opaque child covered them, so they were
    /// not copied. They are copied once nothing opaque covers them.
    pub(super) uncopied: Vec<[u32; 4]>,
}

impl SurfaceShmState {
    pub(super) fn tracked_bytes(&self) -> usize {
        let current = rgba_payload_len(self.frame.width(), self.frame.height())
            .expect("validated SHM frame dimensions must fit usize");
        let spare = self
            .spare
            .as_ref()
            .map(|spare| {
                rgba_payload_len(spare.frame.width(), spare.frame.height())
                    .expect("validated SHM frame dimensions must fit usize")
            })
            .unwrap_or(0);
        current.saturating_add(spare)
    }
}

/// Unified per-surface state stored in `SurfaceTable`.
#[derive(Default)]
pub(super) struct SurfaceRecord {
    pub(super) stable_id: Option<u64>,
    pub(super) input_root_id: Option<u64>,
    pub(super) has_buffer: bool,
    pub(super) pending_shm_snapshot: bool,
    pub(super) pending_commit: Option<SurfaceCommitKind>,
    pub(super) shm: Option<SurfaceShmState>,
    pub(super) buffer_revision: Option<u64>,
    pub(super) hidden_frame_at: Option<Instant>,
    pub(super) damage_commit: Cell<Option<CommitCounter>>,
    pub(super) fast_rect_hit: Option<FastRectHit>,
}

impl SurfaceRecord {
    fn is_empty(&self) -> bool {
        self.stable_id.is_none()
            && self.input_root_id.is_none()
            && !self.has_buffer
            && !self.pending_shm_snapshot
            && self.pending_commit.is_none()
            && self.shm.is_none()
            && self.buffer_revision.is_none()
            && self.hidden_frame_at.is_none()
            && self.damage_commit.get().is_none()
            && self.fast_rect_hit.is_none()
    }

    /// Clears transient state on unmap while keeping `stable_id` intact.
    fn clear_transient(&mut self) -> Option<SurfaceShmState> {
        self.has_buffer = false;
        self.pending_shm_snapshot = false;
        self.pending_commit = None;
        self.buffer_revision = None;
        self.hidden_frame_at = None;
        self.damage_commit.set(None);
        self.fast_rect_hit = None;
        self.shm.take()
    }
}

/// Single authoritative per-surface table keyed by Wayland `ObjectId`.
pub(super) struct SurfaceTable<K = ObjectId>
where
    K: Eq + Hash,
{
    records: HashMap<K, SurfaceRecord>,
}

impl<K: Eq + Hash> Default for SurfaceTable<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash> SurfaceTable<K> {
    pub(super) fn new() -> Self {
        Self {
            records: HashMap::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.records.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub(super) fn stable_id(&self, key: &K) -> Option<u64> {
        self.records.get(key).and_then(|record| record.stable_id)
    }

    pub(super) fn set_stable_id(&mut self, key: K, id: u64) {
        self.records.entry(key).or_default().stable_id = Some(id);
    }

    pub(super) fn input_root_id(&self, key: &K) -> Option<u64> {
        self.records
            .get(key)
            .and_then(|record| record.input_root_id)
    }

    pub(super) fn set_input_root_id(&mut self, key: K, window_id: u64) {
        self.records.entry(key).or_default().input_root_id = Some(window_id);
    }

    pub(super) fn remove_input_root_id(&mut self, key: &K) {
        if let Some(record) = self.records.get_mut(key) {
            record.input_root_id = None;
            if record.is_empty() {
                self.records.remove(key);
            }
        }
    }

    pub(super) fn clear_input_root_ids(&mut self) {
        self.records.retain(|_, record| {
            record.input_root_id = None;
            !record.is_empty()
        });
    }

    pub(super) fn has_buffer(&self, key: &K) -> bool {
        self.records
            .get(key)
            .is_some_and(|record| record.has_buffer)
    }

    pub(super) fn set_has_buffer(&mut self, key: K, has_buffer: bool) {
        if has_buffer {
            self.records.entry(key).or_default().has_buffer = true;
        } else if let Some(record) = self.records.get_mut(&key) {
            record.has_buffer = false;
            if record.is_empty() {
                self.records.remove(&key);
            }
        }
    }

    pub(super) fn mark_pending_shm_snapshot(&mut self, key: K) {
        self.records.entry(key).or_default().pending_shm_snapshot = true;
    }

    pub(super) fn has_pending_shm_snapshot(&self, key: &K) -> bool {
        self.records
            .get(key)
            .is_some_and(|record| record.pending_shm_snapshot)
    }

    /// Whether part of the surface's SHM snapshot is out of date under an
    /// opaque child.
    pub(super) fn has_uncopied_shm(&self, key: &K) -> bool {
        self.records
            .get(key)
            .and_then(|record| record.shm.as_ref())
            .is_some_and(|shm| !shm.uncopied.is_empty())
    }

    pub(super) fn take_pending_shm_snapshot(&mut self, key: &K) -> bool {
        let Some(record) = self.records.get_mut(key) else {
            return false;
        };
        let was_pending = std::mem::replace(&mut record.pending_shm_snapshot, false);
        if was_pending && record.is_empty() {
            self.records.remove(key);
        }
        was_pending
    }

    pub(super) fn clear_pending_shm_snapshot(&mut self, key: &K) {
        let _ = self.take_pending_shm_snapshot(key);
    }

    pub(super) fn pending_commit(&self, key: &K) -> Option<SurfaceCommitKind> {
        self.records
            .get(key)
            .and_then(|record| record.pending_commit)
    }

    pub(super) fn has_pending_commit(&self, key: &K) -> bool {
        self.pending_commit(key).is_some()
    }

    pub(super) fn queue_commit(&mut self, key: K, kind: SurfaceCommitKind) {
        let slot = &mut self.records.entry(key).or_default().pending_commit;
        *slot = Some(match *slot {
            Some(existing) => existing.merge(kind),
            None => kind,
        });
    }

    pub(super) fn take_pending_commit(&mut self, key: &K) -> Option<SurfaceCommitKind> {
        let record = self.records.get_mut(key)?;
        let kind = record.pending_commit.take();
        if kind.is_some() && record.is_empty() {
            self.records.remove(key);
        }
        kind
    }

    pub(super) fn shm_frame(&self, key: &K) -> Option<&ShmTextureFrame> {
        self.records
            .get(key)
            .and_then(|record| record.shm.as_ref().map(|shm| &shm.frame))
    }

    pub(super) fn has_shm_frame(&self, key: &K) -> bool {
        self.shm_frame(key).is_some()
    }

    pub(super) fn take_shm_state(&mut self, key: &K) -> Option<SurfaceShmState> {
        let record = self.records.get_mut(key)?;
        let shm = record.shm.take();
        if shm.is_some() && record.is_empty() {
            self.records.remove(key);
        }
        shm
    }

    pub(super) fn set_shm_state(
        &mut self,
        key: K,
        state: SurfaceShmState,
    ) -> Option<SurfaceShmState> {
        self.records.entry(key).or_default().shm.replace(state)
    }

    pub(super) fn buffer_revision(&self, key: &K) -> Option<u64> {
        self.records
            .get(key)
            .and_then(|record| record.buffer_revision)
    }

    pub(super) fn set_buffer_revision(&mut self, key: K, revision: u64) {
        self.records.entry(key).or_default().buffer_revision = Some(revision);
    }

    pub(super) fn clear_buffer_revision(&mut self, key: &K) {
        if let Some(record) = self.records.get_mut(key) {
            record.buffer_revision = None;
            if record.is_empty() {
                self.records.remove(key);
            }
        }
    }

    /// Updates the surface's last built texture-frame commit counter without
    /// requiring `&mut self` (interior mutability via `Cell`).
    pub(super) fn replace_damage_commit(
        &self,
        key: &K,
        commit: CommitCounter,
    ) -> Option<CommitCounter> {
        self.records
            .get(key)
            .and_then(|record| record.damage_commit.replace(Some(commit)))
    }

    pub(super) fn hidden_frame_waits(&mut self, key: K, now: Instant, interval: Duration) -> bool {
        if self
            .records
            .get(&key)
            .and_then(|record| record.hidden_frame_at)
            .is_some_and(|last| now.saturating_duration_since(last) < interval)
        {
            return true;
        }
        self.records.entry(key).or_default().hidden_frame_at = Some(now);
        false
    }

    pub(super) fn clear_hidden_frame(&mut self, key: &K) {
        if let Some(record) = self.records.get_mut(key) {
            record.hidden_frame_at = None;
            if record.is_empty() {
                self.records.remove(key);
            }
        }
    }

    pub(super) fn fast_rect_hit(&self, key: &K) -> Option<FastRectHit> {
        self.records
            .get(key)
            .and_then(|record| record.fast_rect_hit)
    }

    pub(super) fn set_fast_rect_hit(&mut self, key: K, hit: Option<FastRectHit>) {
        if let Some(hit) = hit {
            self.records.entry(key).or_default().fast_rect_hit = Some(hit);
        } else if let Some(record) = self.records.get_mut(&key) {
            record.fast_rect_hit = None;
            if record.is_empty() {
                self.records.remove(&key);
            }
        }
    }

    /// Clear all transient state for `key` (on unmap) while preserving its
    /// `stable_id`. Returns any SHM state that was detached.
    pub(super) fn clear_transient(&mut self, key: &K) -> Option<SurfaceShmState> {
        let record = self.records.get_mut(key)?;
        let shm = record.clear_transient();
        if record.is_empty() {
            self.records.remove(key);
        }
        shm
    }

    /// Single-call complete removal on surface destruction, guaranteeing no
    /// per-surface metadata can leak across maps.
    pub(super) fn remove(&mut self, key: &K) -> Option<SurfaceRecord> {
        self.records.remove(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_table_insert_lookup_clear_transient_and_single_remove() {
        let mut table: SurfaceTable<u64> = SurfaceTable::new();
        assert!(table.is_empty());

        table.set_stable_id(10, 42);
        table.set_input_root_id(10, 99);
        table.set_has_buffer(10, true);
        table.mark_pending_shm_snapshot(10);
        table.queue_commit(10, SurfaceCommitKind::BufferOnly);
        table.set_buffer_revision(10, 7);
        let hit = FastRectHit {
            origin: Point::from((4, 8)),
            rect: Rectangle::from_size((100, 50).into()),
        };
        table.set_fast_rect_hit(10, Some(hit));
        let shm_frame = ShmTextureFrame::new_owned(2, 2, 1, vec![0; 16]).unwrap();
        table.set_shm_state(
            10,
            SurfaceShmState {
                frame: shm_frame,
                snapshot_commit: Some(CommitCounter::from(3usize)),
                spare: None,
                uncopied: Vec::new(),
            },
        );
        let now = Instant::now();
        assert!(!table.hidden_frame_waits(10, now, Duration::from_secs(1)));
        assert!(table.hidden_frame_waits(10, now, Duration::from_secs(1)));
        assert_eq!(table.replace_damage_commit(&10, CommitCounter::from(5usize)), None);
        assert_eq!(
            table.replace_damage_commit(&10, CommitCounter::from(6usize)),
            Some(CommitCounter::from(5usize))
        );

        assert_eq!(table.len(), 1);
        assert_eq!(table.stable_id(&10), Some(42));
        assert_eq!(table.input_root_id(&10), Some(99));
        assert!(table.has_buffer(&10));
        assert!(table.has_pending_commit(&10));
        assert!(table.has_shm_frame(&10));
        assert_eq!(table.buffer_revision(&10), Some(7));
        assert_eq!(table.fast_rect_hit(&10), Some(hit));

        // clear_transient drops transient state while keeping stable_id.
        let detached_shm = table.clear_transient(&10);
        assert!(detached_shm.is_some());
        assert_eq!(table.stable_id(&10), Some(42));
        assert!(!table.has_buffer(&10));
        assert!(!table.has_pending_commit(&10));
        assert!(!table.has_shm_frame(&10));
        assert_eq!(table.buffer_revision(&10), None);
        assert_eq!(table.fast_rect_hit(&10), None);
        assert_eq!(
            table.replace_damage_commit(&10, CommitCounter::from(1usize)),
            None
        );

        // Single remove() cleans every field atomically with zero leaks.
        let removed = table.remove(&10).expect("record must exist");
        assert_eq!(removed.stable_id, Some(42));
        assert!(table.is_empty());
        assert_eq!(table.stable_id(&10), None);
        assert_eq!(table.input_root_id(&10), None);
        assert!(!table.has_buffer(&10));
    }

    #[test]
    fn fast_rect_hit_handles_default_single_rect_empty_and_falls_back_on_custom_regions() {
        // Default (no custom input region): exact half-open [origin, origin + dst).
        let default_hit =
            FastRectHit::from_surface_parts(Point::from((10, 20)), (100, 50).into(), None)
                .expect("default surface uses fast rect");
        assert!(default_hit.contains(Point::from((10.0, 20.0))));
        assert!(default_hit.contains(Point::from((109.999, 69.999))));
        assert!(!default_hit.contains(Point::from((9.999, 20.0))));
        assert!(!default_hit.contains(Point::from((110.0, 20.0))));
        assert!(!default_hit.contains(Point::from((10.0, 70.0))));
        assert!(!default_hit.contains(Point::from((f64::NAN, 30.0))));

        // Single-rect Add input region intersects with view bounds.
        let single_region = RegionAttributes {
            rects: vec![(
                RectangleKind::Add,
                Rectangle::new((15, -5).into(), (200, 30).into()),
            )],
        };
        let clipped = FastRectHit::from_surface_parts(
            Point::from((0, 0)),
            (100, 50).into(),
            Some(&single_region),
        )
        .expect("single-rect input region uses fast rect");
        assert_eq!(clipped.rect, Rectangle::new((15, 0).into(), (85, 25).into()));
        assert!(clipped.contains(Point::from((15.0, 0.0))));
        assert!(clipped.contains(Point::from((99.9, 24.9))));
        assert!(!clipped.contains(Point::from((14.9, 10.0))));
        assert!(!clipped.contains(Point::from((50.0, 25.0))));

        // Empty input region (click-through): fast rect is empty and always misses.
        let empty_region = RegionAttributes { rects: Vec::new() };
        let empty_hit = FastRectHit::from_surface_parts(
            Point::from((0, 0)),
            (100, 50).into(),
            Some(&empty_region),
        )
        .expect("empty input region uses fast rect");
        assert!(!empty_hit.contains(Point::from((50.0, 25.0))));

        // Multi-rect / cutout custom input region returns None -> falls back to Smithay tree walk.
        let cutout_region = RegionAttributes {
            rects: vec![
                (RectangleKind::Add, Rectangle::from_size((100, 50).into())),
                (
                    RectangleKind::Subtract,
                    Rectangle::new((20, 10).into(), (20, 20).into()),
                ),
            ],
        };
        assert_eq!(
            FastRectHit::from_surface_parts(
                Point::from((0, 0)),
                (100, 50).into(),
                Some(&cutout_region)
            ),
            None
        );

        // Zero-sized surface returns None.
        assert_eq!(
            FastRectHit::from_surface_parts(Point::from((0, 0)), (0, 50).into(), None),
            None
        );
    }
}
