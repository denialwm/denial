use std::collections::HashMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use smithay::utils::{Logical, Point, Rectangle, Size};
use tracing::warn;

const FORMAT_VERSION: u32 = 3;
const LEGACY_FORMAT_VERSION: u32 = 1;
const UNPROVENANCED_STATE_FORMAT_VERSION: u32 = 2;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_PLACEMENTS: usize = 256;
const MAX_APP_ID_BYTES: usize = 512;
const MAX_CONNECTOR_BYTES: usize = 256;
const MAX_WINDOW_DIMENSION: i32 = 16_384;
const PERSIST_DEBOUNCE: Duration = Duration::from_millis(500);

type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WindowBackend {
    Wayland,
    X11,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct WindowPlacementState {
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub fullscreen: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RestoredWindowPlacement {
    pub geometry: Rectangle<i32, Logical>,
    pub state: WindowPlacementState,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct WindowIdentity {
    backend: WindowBackend,
    #[serde(rename = "appId")]
    app_id: String,
}

impl WindowIdentity {
    pub(super) fn wayland(app_id: &str) -> Option<Self> {
        Self::new(WindowBackend::Wayland, app_id)
    }

    #[cfg(feature = "xwayland")]
    pub(super) fn x11(class: &str) -> Option<Self> {
        Self::new(WindowBackend::X11, class)
    }

    fn new(backend: WindowBackend, app_id: &str) -> Option<Self> {
        let app_id = app_id.trim();
        if app_id.is_empty()
            || app_id.len() > MAX_APP_ID_BYTES
            || app_id.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            backend,
            app_id: app_id.to_owned(),
        })
    }

    pub(super) fn backend(&self) -> WindowBackend {
        self.backend
    }

    pub(super) fn app_id(&self) -> &str {
        &self.app_id
    }

    fn valid(&self) -> bool {
        Self::new(self.backend, &self.app_id).as_ref() == Some(self)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct SavedWindowGeometry {
    output: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    #[serde(flatten)]
    state: WindowPlacementState,
    serial: u64,
}

impl SavedWindowGeometry {
    fn from_global(
        output: &str,
        output_geometry: Rectangle<i32, Logical>,
        geometry: Rectangle<i32, Logical>,
        state: WindowPlacementState,
        serial: u64,
    ) -> Option<Self> {
        if !valid_connector(output) || !valid_size(geometry.size) {
            return None;
        }
        Some(Self {
            output: output.to_owned(),
            x: geometry.loc.x.saturating_sub(output_geometry.loc.x),
            y: geometry.loc.y.saturating_sub(output_geometry.loc.y),
            width: geometry.size.w,
            height: geometry.size.h,
            state,
            serial,
        })
    }

    fn valid(&self) -> bool {
        valid_connector(&self.output)
            && valid_size(Size::from((self.width, self.height)))
            && self.serial > 0
    }

    fn restore(&self, output: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let output_width = output.size.w.max(1);
        let output_height = output.size.h.max(1);
        let size = Size::from((
            self.width.clamp(1, output_width),
            self.height.clamp(1, output_height),
        ));
        let requested = Point::<i32, Logical>::from((
            output.loc.x.saturating_add(self.x),
            output.loc.y.saturating_add(self.y),
        ));
        let maximum_x = output
            .loc
            .x
            .saturating_add(output_width.saturating_sub(size.w));
        let maximum_y = output
            .loc
            .y
            .saturating_add(output_height.saturating_sub(size.h));
        Rectangle::new(
            Point::from((
                requested.x.clamp(output.loc.x, maximum_x),
                requested.y.clamp(output.loc.y, maximum_y),
            )),
            size,
        )
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct PersistedPlacement {
    #[serde(flatten)]
    identity: WindowIdentity,
    #[serde(flatten)]
    geometry: SavedWindowGeometry,
}

#[derive(Debug, Deserialize, Serialize)]
struct PlacementFile {
    version: u32,
    placements: Vec<PersistedPlacement>,
}

struct PersistState {
    pending: Option<Vec<PersistedPlacement>>,
    debounce_until: Option<Instant>,
    flush_requested: bool,
    closing: bool,
    exited: bool,
    generation: u64,
    flushed_generation: u64,
    write_count: u64,
    last_error: Option<String>,
}

impl Default for PersistState {
    fn default() -> Self {
        Self {
            pending: None,
            debounce_until: None,
            flush_requested: false,
            closing: false,
            exited: false,
            generation: 0,
            flushed_generation: 0,
            write_count: 0,
            last_error: None,
        }
    }
}

struct PersistWorker {
    shared: Arc<(Mutex<PersistState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

struct ExitGuard<'a>(&'a (Mutex<PersistState>, Condvar));

impl Drop for ExitGuard<'_> {
    fn drop(&mut self) {
        let (state, changed) = self.0;
        state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .exited = true;
        changed.notify_all();
    }
}

pub(super) struct WindowPlacementStore {
    path: Option<PathBuf>,
    placements: HashMap<WindowIdentity, SavedWindowGeometry>,
    next_serial: u64,
    dirty: bool,
    debounce: Duration,
    writer: Option<PersistWorker>,
}

impl Drop for WindowPlacementStore {
    fn drop(&mut self) {
        let Some(mut writer) = self.writer.take() else {
            return;
        };
        let (state, changed) = &*writer.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.closing = true;
        }
        changed.notify_all();
        if let Some(handle) = writer.handle.take() {
            let _ = handle.join();
        }
    }
}

impl WindowPlacementStore {
    pub(super) fn load(path: Option<PathBuf>) -> StoreResult<Self> {
        let Some(path) = path else {
            return Ok(Self::empty(None));
        };
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::empty(Some(path)));
            }
            Err(error) => return Err(error.into()),
        };
        if file.metadata()?.len() > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "window placement state exceeds the size limit",
            )
            .into());
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "window placement state exceeds the size limit",
            )
            .into());
        }
        let persisted: PlacementFile = serde_json::from_slice(&bytes)?;
        if persisted.version != FORMAT_VERSION
            && persisted.version != LEGACY_FORMAT_VERSION
            && persisted.version != UNPROVENANCED_STATE_FORMAT_VERSION
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported window placement state version {}",
                    persisted.version
                ),
            )
            .into());
        }

        // Version 2 persisted fullscreen/maximized state without recording
        // whether the transition came from the user or from the client. A
        // short-lived game/streaming surface could therefore make the next
        // normal window of the same application restore fullscreen. Preserve
        // its useful output and coordinates, but migrate the ambiguous state
        // flags back to normal. Version 3 state is written only from
        // compositor-owned placement actions.
        let loaded_legacy_format = persisted.version != FORMAT_VERSION;
        let state_has_no_provenance = persisted.version < FORMAT_VERSION;
        let mut records = persisted
            .placements
            .into_iter()
            .map(|mut record| {
                if state_has_no_provenance {
                    record.geometry.state = WindowPlacementState::default();
                }
                record
            })
            .filter(|record| record.identity.valid() && record.geometry.valid())
            .collect::<Vec<_>>();
        records.sort_by_key(|record| record.geometry.serial);
        if records.len() > MAX_PLACEMENTS {
            records.drain(..records.len() - MAX_PLACEMENTS);
        }
        let mut placements = HashMap::with_capacity(records.len());
        let mut next_serial = 0;
        for record in records {
            next_serial = next_serial.max(record.geometry.serial);
            match placements.entry(record.identity) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(record.geometry);
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    if record.geometry.serial >= entry.get().serial {
                        entry.insert(record.geometry);
                    }
                }
            }
        }
        Ok(Self {
            path: Some(path),
            placements,
            next_serial,
            dirty: loaded_legacy_format,
            debounce: PERSIST_DEBOUNCE,
            writer: None,
        })
    }

    pub(super) fn empty(path: Option<PathBuf>) -> Self {
        Self {
            path,
            placements: HashMap::new(),
            next_serial: 0,
            dirty: false,
            debounce: PERSIST_DEBOUNCE,
            writer: None,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.placements.len()
    }

    pub(super) fn restored_placement(
        &self,
        identity: &WindowIdentity,
        outputs: impl IntoIterator<Item = (String, Rectangle<i32, Logical>)>,
        fallback_output: Rectangle<i32, Logical>,
    ) -> Option<RestoredWindowPlacement> {
        let saved = self.placements.get(identity)?;
        let output = outputs
            .into_iter()
            .find_map(|(connector, geometry)| (connector == saved.output).then_some(geometry))
            .unwrap_or(fallback_output);
        Some(RestoredWindowPlacement {
            geometry: saved.restore(output),
            state: saved.state,
        })
    }

    pub(super) fn remember(
        &mut self,
        identity: WindowIdentity,
        output: &str,
        output_geometry: Rectangle<i32, Logical>,
        geometry: Rectangle<i32, Logical>,
        state: WindowPlacementState,
    ) -> StoreResult<bool> {
        let serial = self.next_serial.saturating_add(1).max(1);
        let Some(saved) =
            SavedWindowGeometry::from_global(output, output_geometry, geometry, state, serial)
        else {
            return Ok(false);
        };
        let unchanged = self.placements.get(&identity).is_some_and(|current| {
            current.output == saved.output
                && current.x == saved.x
                && current.y == saved.y
                && current.width == saved.width
                && current.height == saved.height
                && current.state == saved.state
        });
        if unchanged && !self.dirty {
            return Ok(false);
        }
        if !unchanged {
            self.next_serial = serial;
            self.placements.insert(identity, saved);
            if self.placements.len() > MAX_PLACEMENTS
                && let Some(oldest) = self
                    .placements
                    .iter()
                    .min_by_key(|(identity, geometry)| (geometry.serial, *identity))
                    .map(|(identity, _)| identity.clone())
            {
                self.placements.remove(&oldest);
            }
            self.dirty = true;
        }
        self.persist()?;
        Ok(!unchanged)
    }

    /// Forces any pending debounced placement snapshot to disk and waits for
    /// the background writer to finish syncing and renaming it.
    #[allow(dead_code)]
    pub fn flush(&mut self) -> StoreResult<()> {
        let Some(writer) = &self.writer else {
            return Ok(());
        };
        let (state, changed) = &*writer.shared;
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        let target = guard.generation;
        if guard.pending.is_some() || guard.flushed_generation != target {
            guard.flush_requested = true;
            changed.notify_all();
            guard = changed
                .wait_while(guard, |state| {
                    !state.exited && (state.pending.is_some() || state.flushed_generation != target)
                })
                .unwrap_or_else(PoisonError::into_inner);
            if guard.flushed_generation != target {
                return Err(io::Error::other(
                    "window placement background writer stopped before flushing",
                )
                .into());
            }
        }
        if let Some(error) = &guard.last_error {
            return Err(io::Error::other(error.clone()).into());
        }
        Ok(())
    }

    fn persist(&mut self) -> StoreResult<()> {
        let Some(path) = self.path.clone() else {
            self.dirty = false;
            return Ok(());
        };
        if path.parent().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "window placement state path has no parent",
            )
            .into());
        }
        let records = self
            .placements
            .iter()
            .map(|(identity, geometry)| PersistedPlacement {
                identity: identity.clone(),
                geometry: geometry.clone(),
            })
            .collect::<Vec<_>>();
        let debounce = self.debounce;
        let writer = self.ensure_writer(path)?;
        let (state, changed) = &*writer.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending = Some(records);
            guard.debounce_until = Instant::now().checked_add(debounce);
            guard.generation = guard.generation.wrapping_add(1);
        }
        changed.notify_all();
        self.dirty = false;
        Ok(())
    }

    fn ensure_writer(&mut self, path: PathBuf) -> StoreResult<&PersistWorker> {
        if self.writer.is_none() {
            let shared = Arc::new((Mutex::new(PersistState::default()), Condvar::new()));
            let worker_shared = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name("denial-placement-io".into())
                .spawn(move || {
                    crate::cpu_scheduling::normalize_current_worker("placement-io");
                    run_persist_worker(path, &worker_shared);
                })?;
            self.writer = Some(PersistWorker {
                shared,
                handle: Some(handle),
            });
        }
        Ok(self.writer.as_ref().expect("writer initialized above"))
    }
}

fn run_persist_worker(path: PathBuf, shared: &(Mutex<PersistState>, Condvar)) {
    let _exit = ExitGuard(shared);
    let (state, changed) = shared;
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if guard.pending.is_none() {
            if guard.closing {
                return;
            }
            guard = changed
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        if !guard.closing
            && !guard.flush_requested
            && let Some(deadline) = guard.debounce_until
        {
            let now = Instant::now();
            if now < deadline {
                let (next_guard, _) = changed
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
                continue;
            }
        }
        let records = guard.pending.take().expect("pending snapshot checked above");
        let target_generation = guard.generation;
        guard.debounce_until = None;
        guard.flush_requested = false;
        drop(guard);

        let result = write_placements(&path, records);

        guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.write_count = guard.write_count.saturating_add(1);
        match result {
            Ok(()) => guard.last_error = None,
            Err(error) => {
                warn!(
                    %error,
                    path = %path.display(),
                    "could not persist window placement state"
                );
                guard.last_error = Some(error.to_string());
            }
        }
        guard.flushed_generation = target_generation;
        changed.notify_all();
    }
}

fn write_placements(path: &Path, mut records: Vec<PersistedPlacement>) -> StoreResult<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "window placement state path has no parent",
        )
        .into());
    };
    fs::create_dir_all(parent)?;
    records.sort_by(|left, right| left.identity.cmp(&right.identity));
    let mut payload = serde_json::to_vec_pretty(&PlacementFile {
        version: FORMAT_VERSION,
        placements: records,
    })?;
    payload.push(b'\n');
    if payload.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "serialized window placement state exceeds the size limit",
        )
        .into());
    }

    let temporary = temporary_path(path);
    let result = (|| -> StoreResult<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(super) fn default_state_path() -> Option<PathBuf> {
    state_path(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

fn state_path(xdg_state_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let state_root = xdg_state_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".local/state"))
        })?;
    Some(state_root.join("denial/window-placements.json"))
}

fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map_or_else(|| OsString::from("window-placements.json"), OsString::from);
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

fn valid_connector(connector: &str) -> bool {
    !connector.is_empty()
        && connector.len() <= MAX_CONNECTOR_BYTES
        && !connector.chars().any(char::is_control)
}

fn valid_size(size: Size<i32, Logical>) -> bool {
    (1..=MAX_WINDOW_DIMENSION).contains(&size.w) && (1..=MAX_WINDOW_DIMENSION).contains(&size.h)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct PlacementFixture {
        dir: PathBuf,
        path: PathBuf,
    }

    impl PlacementFixture {
        fn new() -> Self {
            let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "denial-window-placements-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("window-placements.json");
            Self { dir, path }
        }
    }

    impl Drop for PlacementFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn output_rect() -> Rectangle<i32, Logical> {
        Rectangle::new(Point::from((0, 0)), Size::from((1920, 1080)))
    }

    #[test]
    fn rapid_remembers_coalesce_into_a_single_background_write_on_flush() {
        let fixture = PlacementFixture::new();
        let mut store = WindowPlacementStore::empty(Some(fixture.path.clone()));
        store.debounce = Duration::from_secs(10);
        let identity = WindowIdentity::wayland("org.example.app").unwrap();

        for step in 0..8 {
            let geometry = Rectangle::new(
                Point::from((100 + step * 10, 50 + step * 5)),
                Size::from((800, 600)),
            );
            assert!(
                store
                    .remember(
                        identity.clone(),
                        "DP-1",
                        output_rect(),
                        geometry,
                        WindowPlacementState::default(),
                    )
                    .unwrap()
            );
        }

        // Still debouncing: nothing written to disk yet.
        assert!(!fixture.path.exists());

        store.flush().unwrap();
        let write_count = store
            .writer
            .as_ref()
            .unwrap()
            .shared
            .0
            .lock()
            .unwrap()
            .write_count;
        assert_eq!(write_count, 1);

        let reloaded = WindowPlacementStore::load(Some(fixture.path.clone())).unwrap();
        let restored = reloaded
            .restored_placement(&identity, [("DP-1".to_owned(), output_rect())], output_rect())
            .unwrap();
        assert_eq!(
            restored.geometry,
            Rectangle::new(Point::from((170, 85)), Size::from((800, 600)))
        );
    }

    #[test]
    fn drop_flushes_pending_debounced_snapshot_before_returning() {
        let fixture = PlacementFixture::new();
        let identity = WindowIdentity::wayland("org.example.editor").unwrap();
        let target = Rectangle::new(Point::from((240, 120)), Size::from((900, 700)));
        {
            let mut store = WindowPlacementStore::empty(Some(fixture.path.clone()));
            store.debounce = Duration::from_secs(60);
            store
                .remember(
                    identity.clone(),
                    "eDP-1",
                    output_rect(),
                    target,
                    WindowPlacementState {
                        maximized: true,
                        fullscreen: false,
                    },
                )
                .unwrap();
            assert!(!fixture.path.exists());
        }

        let reloaded = WindowPlacementStore::load(Some(fixture.path.clone())).unwrap();
        let restored = reloaded
            .restored_placement(
                &identity,
                [("eDP-1".to_owned(), output_rect())],
                output_rect(),
            )
            .unwrap();
        assert_eq!(restored.geometry, target);
        assert_eq!(
            restored.state,
            WindowPlacementState {
                maximized: true,
                fullscreen: false,
            }
        );
    }

    #[test]
    fn debounce_window_persists_without_explicit_flush() {
        let fixture = PlacementFixture::new();
        let mut store = WindowPlacementStore::empty(Some(fixture.path.clone()));
        store.debounce = Duration::from_millis(25);
        let identity = WindowIdentity::wayland("org.example.terminal").unwrap();
        let geometry = Rectangle::new(Point::from((40, 60)), Size::from((640, 480)));
        store
            .remember(
                identity.clone(),
                "DP-1",
                output_rect(),
                geometry,
                WindowPlacementState::default(),
            )
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while !fixture.path.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(fixture.path.exists());
        let reloaded = WindowPlacementStore::load(Some(fixture.path.clone())).unwrap();
        let restored = reloaded
            .restored_placement(&identity, [("DP-1".to_owned(), output_rect())], output_rect())
            .unwrap();
        assert_eq!(restored.geometry, geometry);
    }
}
