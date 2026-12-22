//! Wayland scene and buffer synchronization into Flutter textures.

use super::*;

fn validate_buffer_update_texture_ids(
    frames: &[ExternalTextureFrame],
    published: &HashSet<i64>,
    scratch: &mut Vec<i64>,
) -> bool {
    scratch.clear();
    scratch.reserve(frames.len());
    for frame in frames {
        if frame.texture_id <= 0 || !published.contains(&frame.texture_id) {
            scratch.clear();
            return false;
        }
        scratch.push(frame.texture_id);
    }
    if scratch.len() > 1 {
        scratch.sort_unstable();
        if scratch.windows(2).any(|pair| pair[0] == pair[1]) {
            scratch.clear();
            return false;
        }
    }
    scratch.clear();
    true
}

fn accept_scene_texture_identifier(texture_id: i64, desired: &mut HashSet<i64>) -> bool {
    texture_id > 0 && desired.insert(texture_id)
}

/// Flutter may still be drawing a scene that names a merged native window
/// image, so `removed` keeps such an image only once its grace period has
/// passed; until then it waits in `retiring`. Publishing it again cancels
/// the retirement.
fn defer_native_texture_retirement(
    removed: &mut Vec<i64>,
    retiring: &mut HashMap<i64, Instant>,
    desired: &HashSet<i64>,
    now: Instant,
) {
    retiring.retain(|texture_id, _| !desired.contains(texture_id));
    removed.retain(|texture_id| {
        !renderer::native_window::is_native_window_texture(*texture_id)
            || *retiring
                .entry(*texture_id)
                .or_insert(now + NATIVE_TEXTURE_RETIREMENT_GRACE)
                <= now
    });
}

/// Every texture a window draws (its own, its client's, its surfaces and
/// popups) under the window's app id, for app looks.
fn texture_apps(windows: &[wire::WindowDescription]) -> HashMap<i64, Arc<str>> {
    let mut apps = HashMap::default();
    for window in windows.iter().filter(|window| !window.app_id.is_empty()) {
        let app: Arc<str> = Arc::from(window.app_id.as_str());
        let textures = std::iter::once(window.texture_id)
            .chain(window.client_texture.map(|client| client.texture_id))
            .chain(window.surfaces.iter().map(|surface| surface.texture_id));
        for texture_id in textures.filter(|texture_id| *texture_id > 0) {
            apps.insert(texture_id as i64, Arc::clone(&app));
        }
    }
    apps
}

fn same_window_textures(a: &wire::WindowDescription, b: &wire::WindowDescription) -> bool {
    a.window_id == b.window_id
        && a.content_kind.is_layer_shell() == b.content_kind.is_layer_shell()
        && a.texture_id == b.texture_id
        && a.client_texture.map(|client| client.texture_id)
            == b.client_texture.map(|client| client.texture_id)
        && a.surfaces.len() == b.surfaces.len()
        && a.surfaces
            .iter()
            .zip(b.surfaces.iter())
            .all(|(sa, sb)| sa.texture_id == sb.texture_id)
}

#[derive(Clone, Copy)]
struct WindowMembershipDiff {
    textures_unchanged: bool,
    apps_unchanged: bool,
}

fn diff_window_membership(
    previous: &[wire::WindowDescription],
    current: &[wire::WindowDescription],
) -> WindowMembershipDiff {
    if previous.len() != current.len() {
        return WindowMembershipDiff {
            textures_unchanged: false,
            apps_unchanged: false,
        };
    }
    let mut apps_unchanged = true;
    let mut order_matched = true;
    for (a, b) in previous.iter().zip(current.iter()) {
        if a.window_id != b.window_id {
            order_matched = false;
            break;
        }
        if !same_window_textures(a, b) {
            return WindowMembershipDiff {
                textures_unchanged: false,
                apps_unchanged: false,
            };
        }
        if a.app_id != b.app_id {
            apps_unchanged = false;
        }
    }
    if order_matched {
        return WindowMembershipDiff {
            textures_unchanged: true,
            apps_unchanged,
        };
    }
    if previous.len() > 64 {
        return WindowMembershipDiff {
            textures_unchanged: false,
            apps_unchanged: false,
        };
    }
    apps_unchanged = true;
    for b in current {
        let Some(a) = previous.iter().find(|a| a.window_id == b.window_id) else {
            return WindowMembershipDiff {
                textures_unchanged: false,
                apps_unchanged: false,
            };
        };
        if !same_window_textures(a, b) {
            return WindowMembershipDiff {
                textures_unchanged: false,
                apps_unchanged: false,
            };
        }
        if a.app_id != b.app_id {
            apps_unchanged = false;
        }
    }
    WindowMembershipDiff {
        textures_unchanged: true,
        apps_unchanged,
    }
}

impl FlutterRuntime {
    /// Drops cached GL/Vulkan bindings for client dma-bufs that no longer exist.
    pub(crate) fn drop_gone_dmabuf_bindings(&self) {
        self.handler.drop_gone_dmabuf_bindings();
    }

    /// The textures of an app's windows, to sample again after its look changes.
    pub(crate) fn app_texture_ids(&self, app_id: &str) -> Vec<i64> {
        self.handler.app_texture_ids(app_id)
    }

    pub(crate) fn published_window_descriptions(&self) -> &[wire::WindowDescription] {
        self.wire.window_descriptions()
    }
    pub fn sync_wayland_scene(
        &mut self,
        metadata_revision: u64,
        mut windows: Vec<wire::WindowDescription>,
        widgets: Vec<wire::WidgetDescription>,
        split_dividers: Vec<wire::SplitDividerDescription>,
        mut frames: Vec<ExternalTextureFrame>,
        kept_texture_ids: &[u64],
        restored_window_ids: &BTreeSet<u64>,
    ) -> Result<SyncedWaylandScene, Box<dyn Error>> {
        self.changed_texture_scratch.clear();
        self.handler.update_native_window_plans(
            &mut windows,
            &mut frames,
            self.device_pixel_ratio,
            &mut self.changed_texture_scratch,
        );
        self.rebuild_texture_output_membership(&windows);
        self.reinstall_cursor_texture_membership();
        let mut desired = mem::take(&mut self.scene_texture_ids);
        desired.clear();
        desired.reserve(frames.len());
        let supplied_frame_count = frames.len();
        frames.retain(|frame| {
            if !accept_scene_texture_identifier(frame.texture_id, &mut desired) {
                if frame.texture_id <= 0 {
                    warn!(
                        texture_id = frame.texture_id,
                        "discarded a Wayland scene frame with an invalid texture identifier"
                    );
                } else {
                    warn!(
                        texture_id = frame.texture_id,
                        "discarded a duplicate Wayland scene texture frame"
                    );
                }
                return false;
            }
            true
        });
        if frames.len() != supplied_frame_count {
            warn!(
                supplied = supplied_frame_count,
                accepted = frames.len(),
                "recovered from invalid Wayland scene texture bookkeeping"
            );
        }

        for window in &windows {
            if let Some(client) = window.client_texture {
                desired.insert(client.texture_id as i64);
            }
        }
        // Frozen windows keep the frame their textures hold.
        desired.extend(kept_texture_ids.iter().map(|texture_id| *texture_id as i64));
        // Both work collections retain their capacity across client buffer
        // commits; scene synchronization commonly runs at application frame
        // rate even when the window count is unchanged.
        let mut removed = mem::take(&mut self.scene_texture_id_scratch);
        removed.clear();
        removed.reserve(frames.len());
        // Update all sources under one short mutex acquisition. Taking this
        // lock once per surface caused avoidable platform/raster contention
        // for multi-window scenes.
        self.handler
            .set_external_texture_sources(frames.drain(..), &mut self.changed_texture_scratch);
        // A destroyed client buffer republishes the scene, so this runs once
        // per destruction and not on the buffer-only path of every commit.
        self.handler.drop_gone_dmabuf_bindings();
        self.stage_changed_textures();
        for texture_id in &desired {
            if self.registered_external_textures.insert(*texture_id) {
                self.host()
                    .engine()
                    .register_external_texture(*texture_id)?;
            }
        }

        // Publish metadata without authorizing a frame. Dart may express its
        // own AwaitVSync demand, while the matching texture sources remain
        // queued until the KMS frame clock collects the complete transaction.
        let (window_snapshot_changed, windows) = {
            let engine = self
                .host
                .as_ref()
                .expect("Flutter runtime is shutting down")
                .engine();
            let (update, recycled_windows, _recycled_widgets) =
                self.wire.update_windows_widgets_and_dividers(
                    metadata_revision,
                    windows,
                    widgets,
                    split_dividers,
                    restored_window_ids,
                )?;
            let changed = if let Some(update) = update {
                engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, update)?;
                true
            } else {
                false
            };
            (changed, recycled_windows)
        };
        if window_snapshot_changed {
            let current = self.wire.window_descriptions();
            let diff = diff_window_membership(&windows, current);
            if !diff.apps_unchanged {
                self.handler.set_texture_apps(texture_apps(current));
            }
            if !diff.textures_unchanged {
                let next_windows = window_texture_map(current);
                let retired = self
                    .window_close_texture_leases
                    .publish(next_windows, Instant::now());
                if retired.lease_count > 0 {
                    warn!(
                        count = retired.lease_count,
                        limit = MAX_RETAINED_WINDOW_CLOSE_LEASES,
                        "retired old window close-frame leases at the safety limit"
                    );
                }
            }
        }
        removed.extend(
            self.registered_external_textures
                .difference(&desired)
                .filter(|texture_id| {
                    self.screenshot_texture_id != Some(**texture_id)
                        && self.fingerprint_scene.texture != Some(**texture_id)
                        && !self.retains_cursor_texture(**texture_id)
                        && !self
                            .window_close_texture_leases
                            .retains_texture(**texture_id)
                })
                .copied(),
        );
        defer_native_texture_retirement(
            &mut removed,
            &mut self.retiring_native_textures,
            &desired,
            Instant::now(),
        );
        for texture_id in removed.drain(..) {
            self.retiring_native_textures.remove(&texture_id);
            self.unregister_scene_texture(texture_id)?;
        }

        self.scene_texture_ids = desired;
        self.scene_texture_id_scratch = removed;
        Ok(SyncedWaylandScene {
            windows,
            textures: frames,
            window_snapshot_changed,
        })
    }

    /// Attempts to replace sources for published textures without aborting on
    /// stale or duplicate identifiers. Returns `false` when the caller should
    /// fall back to a full scene rebuild.
    pub fn try_sync_wayland_buffers(
        &mut self,
        mut frames: Vec<ExternalTextureFrame>,
    ) -> (bool, Vec<ExternalTextureFrame>) {
        let mut texture_ids = mem::take(&mut self.scene_texture_id_scratch);
        let valid =
            validate_buffer_update_texture_ids(&frames, &self.scene_texture_ids, &mut texture_ids);
        self.scene_texture_id_scratch = texture_ids;
        if !valid {
            frames.clear();
            return (false, frames);
        }

        self.changed_texture_scratch.clear();
        self.handler
            .set_external_texture_sources(frames.drain(..), &mut self.changed_texture_scratch);
        self.stage_changed_textures();
        (true, frames)
    }

    fn unregister_scene_texture(&mut self, texture_id: i64) -> Result<(), Box<dyn Error>> {
        self.unregister_external_texture(texture_id)?;
        self.pending_frame_texture_ids
            .retain(|pending| *pending != texture_id);
        self.registered_external_textures.remove(&texture_id);
        Ok(())
    }

    /// Unregisters the retiring merged native window images whose grace
    /// period has passed and which the scene has not published again.
    pub(super) fn expire_retiring_native_textures(
        &mut self,
        now: Instant,
    ) -> Result<(), Box<dyn Error>> {
        if !self
            .retiring_native_textures
            .values()
            .any(|deadline| *deadline <= now)
        {
            return Ok(());
        }
        let due = self
            .retiring_native_textures
            .iter()
            .filter(|(_, deadline)| **deadline <= now)
            .map(|(texture_id, _)| *texture_id)
            .collect::<Vec<_>>();
        for texture_id in due {
            self.retiring_native_textures.remove(&texture_id);
            if self.scene_texture_ids.contains(&texture_id)
                || !self.registered_external_textures.contains(&texture_id)
                || self.window_close_texture_leases.retains_texture(texture_id)
            {
                continue;
            }
            self.unregister_scene_texture(texture_id)?;
        }
        Ok(())
    }

    pub(crate) fn native_client_composition_stats(&self) -> serde_json::Value {
        self.handler.native_client_composition_stats()
    }

    pub(crate) fn take_native_window_fallback(&self) -> bool {
        self.handler.take_native_window_fallback()
    }

    pub fn synced_window_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.wire.window_ids()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_texture_identifiers_reject_non_positive_and_duplicate_values() {
        let mut desired = HashSet::default();
        assert!(!accept_scene_texture_identifier(-1, &mut desired));
        assert!(!accept_scene_texture_identifier(0, &mut desired));
        assert!(accept_scene_texture_identifier(37, &mut desired));
        assert!(accept_scene_texture_identifier(39, &mut desired));
        assert!(!accept_scene_texture_identifier(39, &mut desired));
        assert!(accept_scene_texture_identifier(41, &mut desired));
        assert_eq!(desired, HashSet::from_iter([37, 39, 41]));
    }

    #[test]
    fn merged_native_images_retire_after_the_grace_period() {
        const MERGED: i64 = (1 << 62) | 26;
        const SURFACE: i64 = 41;
        let start = Instant::now();
        let mut retiring = HashMap::default();

        // A surface texture leaves at once; the merged image waits.
        let mut removed = vec![SURFACE, MERGED];
        defer_native_texture_retirement(&mut removed, &mut retiring, &HashSet::default(), start);
        assert_eq!(removed, [SURFACE]);
        assert!(retiring.contains_key(&MERGED));

        // Later scene syncs inside the grace period keep it.
        let mut removed = vec![MERGED];
        let early = start + NATIVE_TEXTURE_RETIREMENT_GRACE / 2;
        defer_native_texture_retirement(&mut removed, &mut retiring, &HashSet::default(), early);
        assert!(removed.is_empty());

        let mut removed = vec![MERGED];
        let due = start + NATIVE_TEXTURE_RETIREMENT_GRACE;
        defer_native_texture_retirement(&mut removed, &mut retiring, &HashSet::default(), due);
        assert_eq!(removed, [MERGED]);
    }

    #[test]
    fn republishing_a_merged_native_image_cancels_its_retirement() {
        const MERGED: i64 = (1 << 62) | 26;
        let start = Instant::now();
        let mut retiring = HashMap::default();
        let mut removed = vec![MERGED];
        defer_native_texture_retirement(&mut removed, &mut retiring, &HashSet::default(), start);
        assert!(retiring.contains_key(&MERGED));

        let mut removed = Vec::new();
        let desired = HashSet::from_iter([MERGED]);
        defer_native_texture_retirement(&mut removed, &mut retiring, &desired, start);
        assert!(retiring.is_empty());

        // Leaving again starts a new grace period.
        let later = start + NATIVE_TEXTURE_RETIREMENT_GRACE;
        let mut removed = vec![MERGED];
        defer_native_texture_retirement(&mut removed, &mut retiring, &HashSet::default(), later);
        assert!(removed.is_empty());
    }

    #[test]
    fn buffer_update_validation_rejects_stale_non_positive_and_duplicate_textures() {
        let shm = |texture_id| {
            ExternalTextureFrame::from_shm(
                texture_id,
                ShmTextureFrame::new_owned(1, 1, 1, vec![0, 0, 0, 255]).unwrap(),
                true,
            )
        };
        let published = HashSet::from_iter([10, 20, 30]);
        let mut scratch = Vec::new();

        assert!(validate_buffer_update_texture_ids(
            &[],
            &published,
            &mut scratch
        ));
        assert!(validate_buffer_update_texture_ids(
            &[shm(20)],
            &published,
            &mut scratch
        ));
        assert!(validate_buffer_update_texture_ids(
            &[shm(30), shm(10), shm(20)],
            &published,
            &mut scratch
        ));
        assert!(!validate_buffer_update_texture_ids(
            &[shm(0)],
            &published,
            &mut scratch
        ));
        assert!(!validate_buffer_update_texture_ids(
            &[shm(99)],
            &published,
            &mut scratch
        ));
        assert!(!validate_buffer_update_texture_ids(
            &[shm(10), shm(20), shm(10)],
            &published,
            &mut scratch
        ));
        assert!(scratch.is_empty());
    }
}
