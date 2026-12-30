//! External-texture ownership, caching, sampling, and producer arbitration.

use super::*;

#[path = "handler.rs"]
mod handler;

use super::native_window::LayerPlacement;
pub(crate) use denial_stagecraft::client_buffer::*;
use denial_stagecraft::native_window_pool::NativeWindowStorage;

pub(in crate::flutter_runtime) use handler::FlutterGlHandler;
pub(crate) use handler::client_formats;

#[derive(Debug, Default)]
pub(in crate::flutter_runtime) struct ExternalTextureResourceBudget {
    live: AtomicUsize,
}

impl ExternalTextureResourceBudget {
    pub(in crate::flutter_runtime) fn try_acquire(
        self: &Arc<Self>,
    ) -> Option<ExternalTextureResourcePermit> {
        self.live
            // This counter bounds ownership but publishes no binding data;
            // Arc and the surrounding mutexes provide that synchronization.
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |live| {
                (live < MAX_LIVE_EXTERNAL_TEXTURE_RESOURCES).then_some(live + 1)
            })
            .ok()?;
        Some(ExternalTextureResourcePermit {
            budget: Arc::clone(self),
        })
    }

    /// Bindings and engine leases alive now.
    pub(in crate::flutter_runtime) fn live(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }
}

pub(in crate::flutter_runtime) struct ExternalTextureResourcePermit {
    budget: Arc<ExternalTextureResourceBudget>,
}

impl Drop for ExternalTextureResourcePermit {
    fn drop(&mut self) {
        let previous = self.budget.live.fetch_sub(1, Ordering::Relaxed);
        debug_assert!(previous != 0, "external texture resource budget underflow");
    }
}

pub(in crate::flutter_runtime) struct ExternalTextureBinding {
    // The EGLImage of an imported dma-buf. It owns its own reference to the
    // storage; holding the client's `Dmabuf` here as well would keep a
    // buffer the client destroyed alive for as long as the binding is cached.
    pub(in crate::flutter_runtime) dmabuf_image: Option<usize>,
    pub(in crate::flutter_runtime) texture: u32,
    /// The texture is bound to GL_TEXTURE_EXTERNAL_OES: the driver samples
    /// this EGL image only as an external texture (linear on NVIDIA).
    pub(in crate::flutter_runtime) external: bool,
    // Cached EGL imports also pin compositor-owned mapped backing storage.
    pub(in crate::flutter_runtime) _owned_shm: Option<ShmTextureFrame>,
    _owned_native: Option<Arc<NativeWindowStorage>>,
    pub(in crate::flutter_runtime) _resource_permit: ExternalTextureResourcePermit,
}

pub(in crate::flutter_runtime) struct RetiredExternalBindingQueue {
    pub(in crate::flutter_runtime) bindings: Mutex<Vec<ExternalTextureBinding>>,
    pub(in crate::flutter_runtime) pending: AtomicBool,
}

impl RetiredExternalBindingQueue {
    pub(in crate::flutter_runtime) fn new() -> Self {
        Self {
            bindings: Mutex::new(Vec::new()),
            pending: AtomicBool::new(false),
        }
    }

    fn push(&self, binding: ExternalTextureBinding) {
        lock(&self.bindings).push(binding);
        // Queue contents are published by the mutex; this is only a fast-path
        // hint for avoiding its acquisition.
        self.pending.store(true, Ordering::Relaxed);
    }
}

pub(in crate::flutter_runtime) struct CachedTextureBinding {
    pub(in crate::flutter_runtime) binding: Option<ExternalTextureBinding>,
    pub(in crate::flutter_runtime) retirements: Arc<RetiredExternalBindingQueue>,
}

impl CachedTextureBinding {
    fn texture(&self) -> u32 {
        self.binding.as_ref().map_or(0, |binding| binding.texture)
    }

    fn external(&self) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|binding| binding.external)
    }

    /// Bytes of the texture an uploaded shared-memory frame fills; zero for
    /// an imported buffer, which owns no storage of its own.
    pub(in crate::flutter_runtime) fn uploaded_bytes(&self) -> u64 {
        self.binding
            .as_ref()
            .and_then(|binding| binding._owned_shm.as_ref())
            .map_or(0, |frame| {
                u64::from(frame.width()) * u64::from(frame.height()) * 4
            })
    }
}

impl Drop for CachedTextureBinding {
    fn drop(&mut self) {
        if let Some(binding) = self.binding.take() {
            self.retirements.push(binding);
        }
    }
}

pub(in crate::flutter_runtime) enum ExternalTextureLeaseResource {
    Dmabuf {
        // The cached EGLImage/texture can outlive an individual Flutter frame,
        // but the producer buffer guard must not: releasing this lease is what
        // eventually permits the producer to recycle its allocation.
        _binding: Arc<CachedTextureBinding>,
        _buffer_guard: Option<ExternalBufferGuard>,
        _resource_permit: ExternalTextureResourcePermit,
    },
    Shm {
        _binding: Arc<CachedTextureBinding>,
        _resource_permit: ExternalTextureResourcePermit,
    },
    /// An app look's copy of the source, which stays leased beside it.
    Graded {
        _source: Box<ExternalTextureLeaseResource>,
        _graded: Arc<CachedTextureBinding>,
    },
}

impl ExternalTextureLeaseResource {
    fn binding(&self) -> Arc<CachedTextureBinding> {
        match self {
            Self::Dmabuf { _binding, .. } | Self::Shm { _binding, .. } => Arc::clone(_binding),
            Self::Graded { _graded, .. } => Arc::clone(_graded),
        }
    }

    fn take_buffer_guard(&mut self) -> Option<ExternalBufferGuard> {
        match self {
            Self::Dmabuf { _buffer_guard, .. } => _buffer_guard.take(),
            Self::Shm { .. } => None,
            Self::Graded { _source, .. } => _source.take_buffer_guard(),
        }
    }
}

struct PreparedExternalTexture {
    texture_id: i64,
    source_generation: u64,
    feedback: Option<crate::surface_feedback::SurfaceFeedback>,
    color: Option<Arc<crate::color_space::SurfaceColor>>,
    width: usize,
    height: usize,
    name: u32,
    /// `name` is a GL_TEXTURE_EXTERNAL_OES texture.
    external: bool,
    resource: ExternalTextureLeaseResource,
    sampled_buffer: Option<ExternalBufferGuard>,
    native_samples: Vec<handler::native_client::NativeInputSample>,
}

type ExternalTextureLeasePool = Mutex<Vec<Box<ExternalTextureLease>>>;

/// The producer buffer of one engine image. The handler takes it back when
/// the texture is unregistered instead of waiting for the engine to retire
/// the image, which Impeller GLES does only when a later frame is rendered.
pub(in crate::flutter_runtime) type LeasedBuffer = Mutex<Option<SampledBufferHold>>;

pub(in crate::flutter_runtime) struct ExternalTextureLease {
    pub(in crate::flutter_runtime) resource: Option<ExternalTextureLeaseResource>,
    buffer: Option<Arc<LeasedBuffer>>,
    pub(in crate::flutter_runtime) pool: Weak<ExternalTextureLeasePool>,
}

impl ExternalTextureLease {
    fn retire(mut lease: Box<Self>) {
        // Release buffer guards and resource permits before making this token
        // reusable. Cached GL bindings remain alive through their cache Arc.
        drop(lease.resource.take());
        drop(lease.buffer.take());
        let Some(pool) = lease.pool.upgrade() else {
            return;
        };
        let mut available = lock(&pool);
        if available.len() < MAX_CACHED_EXTERNAL_TEXTURE_LEASES {
            available.push(lease);
        }
    }
}

struct RecencyEntry<K, V> {
    key: K,
    value: V,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::flutter_runtime) struct RecencyCacheStats {
    pub(in crate::flutter_runtime) hits: u64,
    pub(in crate::flutter_runtime) misses: u64,
    pub(in crate::flutter_runtime) capacity_evictions: u64,
    pub(in crate::flutter_runtime) explicit_removals: u64,
}

/// Tiny bounded LRU used on the raster path. The ring is deliberate: Flutter
/// normally visits external textures in the same order every frame, making
/// each oldest-to-newest rotation O(1), while the bounded linear lookup keeps
/// dma-buf identity as Smithay's Arc identity without a second hash-key model.
pub(in crate::flutter_runtime) struct RecencyCache<K, V> {
    entries: VecDeque<RecencyEntry<K, V>>,
    capacity: usize,
    stats: RecencyCacheStats,
}

impl<K: Eq, V: Clone> RecencyCache<K, V> {
    pub(in crate::flutter_runtime) fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "recency cache capacity must be positive");
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
            stats: RecencyCacheStats::default(),
        }
    }

    pub(in crate::flutter_runtime) fn get_by(
        &mut self,
        mut matches: impl FnMut(&K) -> bool,
    ) -> Option<V> {
        let Some(index) = self.entries.iter().position(|entry| matches(&entry.key)) else {
            if cfg!(test) {
                self.stats.misses = self.stats.misses.saturating_add(1);
            }
            return None;
        };
        if cfg!(test) {
            self.stats.hits = self.stats.hits.saturating_add(1);
        }
        let entry = self
            .entries
            .remove(index)
            .expect("located recency entry disappeared");
        let value = entry.value.clone();
        // Entries are stored oldest-to-newest, avoiding a wrapping/saturating
        // logical clock entirely.
        self.entries.push_back(entry);
        Some(value)
    }

    pub(in crate::flutter_runtime) fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(index) = self.entries.iter().position(|entry| entry.key == key) {
            let mut entry = self
                .entries
                .remove(index)
                .expect("located recency entry disappeared");
            let previous = mem::replace(&mut entry.value, value);
            self.entries.push_back(entry);
            return Some(previous);
        }
        self.entries.push_back(RecencyEntry { key, value });
        if self.entries.len() <= self.capacity {
            return None;
        }
        if cfg!(test) {
            self.stats.capacity_evictions = self.stats.capacity_evictions.saturating_add(1);
        }
        Some(
            self.entries
                .pop_front()
                .expect("over-capacity recency cache is non-empty")
                .value,
        )
    }

    /// Retain the most recently used matching entries without changing the
    /// global capacity or evicting another owner's current source.
    pub(in crate::flutter_runtime) fn trim_matching_to(
        &mut self,
        capacity: usize,
        matches: impl Fn(&K) -> bool,
    ) -> Vec<V> {
        assert!(capacity > 0, "matching cache capacity must be positive");
        let mut excess = self
            .entries
            .iter()
            .filter(|entry| matches(&entry.key))
            .count()
            .saturating_sub(capacity);
        self.remove_where(|key| {
            if excess != 0 && matches(key) {
                excess -= 1;
                true
            } else {
                false
            }
        })
    }

    pub(in crate::flutter_runtime) fn remove_where(
        &mut self,
        mut predicate: impl FnMut(&K) -> bool,
    ) -> Vec<V> {
        let mut removed = Vec::new();
        let mut index = 0;
        while index < self.entries.len() {
            if predicate(&self.entries[index].key) {
                removed.push(
                    self.entries
                        .remove(index)
                        .expect("indexed recency entry disappeared")
                        .value,
                );
            } else {
                index += 1;
            }
        }
        if cfg!(test) {
            self.stats.explicit_removals = self
                .stats
                .explicit_removals
                .saturating_add(u64::try_from(removed.len()).unwrap_or(u64::MAX));
        }
        removed
    }

    pub(in crate::flutter_runtime) fn drain(&mut self) -> Vec<V> {
        self.entries.drain(..).map(|entry| entry.value).collect()
    }

    pub(in crate::flutter_runtime) fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|entry| &entry.value)
    }
}

/// Independent bounded buffer rings keyed by Flutter external-texture ID.
///
/// A single global LRU becomes a complete miss stream when several clients'
/// rotating DMA-BUF pools collectively exceed its capacity: Flutter visits
/// the textures in a stable order, so each miss evicts the buffer needed by a
/// later texture in the same frame. Partitioning keeps one busy client from
/// evicting every other client's reusable EGLImages. The compositor-wide
/// `ExternalTextureResourceBudget` remains the hard ownership bound.
pub(in crate::flutter_runtime) struct PartitionedRecencyCache<O, K, V> {
    partitions: HashMap<O, RecencyCache<K, V>>,
    capacity_per_partition: usize,
}

impl<O: Eq + Hash, K: Eq, V: Clone> PartitionedRecencyCache<O, K, V> {
    pub(in crate::flutter_runtime) fn new(capacity_per_partition: usize) -> Self {
        assert!(
            capacity_per_partition > 0,
            "partitioned recency cache capacity must be positive"
        );
        Self {
            partitions: HashMap::default(),
            capacity_per_partition,
        }
    }

    pub(in crate::flutter_runtime) fn get_by(
        &mut self,
        owner: &O,
        matches: impl FnMut(&K) -> bool,
    ) -> Option<V> {
        self.partitions.get_mut(owner)?.get_by(matches)
    }

    pub(in crate::flutter_runtime) fn insert(&mut self, owner: O, key: K, value: V) -> Option<V> {
        let capacity = self.capacity_per_partition;
        self.partitions
            .entry(owner)
            .or_insert_with(|| RecencyCache::new(capacity))
            .insert(key, value)
    }

    /// Entries of every owner, and how many of them match.
    pub(in crate::flutter_runtime) fn count(
        &self,
        mut predicate: impl FnMut(&K) -> bool,
    ) -> (usize, usize) {
        self.partitions
            .values()
            .flat_map(|partition| partition.entries.iter())
            .fold((0, 0), |(all, matching), entry| {
                (all + 1, matching + usize::from(predicate(&entry.key)))
            })
    }

    pub(in crate::flutter_runtime) fn remove(&mut self, owner: &O) -> Vec<V> {
        self.partitions
            .remove(owner)
            .map_or_else(Vec::new, |mut partition| partition.drain())
    }

    /// Removes every matching entry of every owner.
    pub(in crate::flutter_runtime) fn remove_where(
        &mut self,
        mut predicate: impl FnMut(&K) -> bool,
    ) -> Vec<V> {
        self.partitions
            .values_mut()
            .flat_map(|partition| partition.remove_where(&mut predicate))
            .collect()
    }

    pub(in crate::flutter_runtime) fn drain(&mut self) -> Vec<V> {
        self.partitions
            .drain()
            .flat_map(|(_, mut partition)| partition.drain())
            .collect()
    }
}

#[derive(Default)]
pub(in crate::flutter_runtime) struct ExternalTextureSlot {
    pub(in crate::flutter_runtime) current: Option<ExternalTextureSource>,
    pub(in crate::flutter_runtime) queued: Option<ExternalTextureSource>,
    pub(in crate::flutter_runtime) lookahead: Option<ExternalTextureSource>,
    pub(in crate::flutter_runtime) presentation: denial_flutter_engine::ExternalTexturePresentation,
    desired_presentation: denial_flutter_engine::ExternalTexturePresentation,
    queued_presentation: denial_flutter_engine::ExternalTexturePresentation,
    lookahead_presentation: denial_flutter_engine::ExternalTexturePresentation,
    /// How `current` shows in its native window, as committed with it; None
    /// when its commit said nothing, and the window's plan places it.
    pub(in crate::flutter_runtime) layer: Option<LayerPlacement>,
    desired_layer: Option<LayerPlacement>,
    queued_layer: Option<LayerPlacement>,
    lookahead_layer: Option<LayerPlacement>,
    /// `layer` changed since the window's damage was last taken.
    layer_unreported: bool,
    pub(in crate::flutter_runtime) current_sampled: bool,
    pub(in crate::flutter_runtime) expects_sample: bool,
    /// The last frame staged was one no output draws.
    undrawn: bool,
    /// When the two generations before the newest arrived.
    earlier_commits: [Option<Instant>; 2],
    /// The interval of the output that last advanced the slot.
    output_interval: Duration,
    /// The client outruns the output: keep only its newest generation.
    pub(in crate::flutter_runtime) latest_only: bool,
    /// The surface commit of the newest frame queued: a frame's damage
    /// counts only when it follows it.
    last_commit: Option<smithay::backend::renderer::utils::CommitCounter>,
    /// What changed from the generation before `queued`, and before
    /// `lookahead`.
    queued_damage: PixelDamage,
    lookahead_damage: PixelDamage,
    /// What changed in `current` since the engine was last told.
    unreported: PixelDamage,
    /// What changed between the generations that last became `current`.
    pub(in crate::flutter_runtime) history: DamageHistory,
}

impl ExternalTextureSlot {
    pub(in crate::flutter_runtime) fn desired_presentation(
        &self,
    ) -> &denial_flutter_engine::ExternalTexturePresentation {
        &self.desired_presentation
    }

    pub(in crate::flutter_runtime) fn reset_cursor_queue(&mut self) {
        *self = Self {
            desired_presentation: self.desired_presentation,
            desired_layer: self.desired_layer,
            ..Self::default()
        };
    }

    /// A hidden window's frame: no frame clock advances a texture nothing
    /// draws, so the slot would hold the buffers its newest frame replaced
    /// until the window shows again. The newest frame becomes current at
    /// once and the rest go back to the client.
    pub(in crate::flutter_runtime) fn keep_newest(&mut self) -> bool {
        let changed = self.queued.is_some();
        while self.queued.is_some() {
            self.promote();
        }
        changed
    }

    /// Stages a new frame into this slot and returns whether outputs should be
    /// dirtied to composite it.
    ///
    /// A window the shell does not list keeps only its newest buffer: older
    /// buffers and explicit-sync release points go back to the client at once.
    /// Its frames still redraw while an output draws it, as in Recents. Only
    /// frames no output draws leave the outputs alone, so they do not defeat
    /// Stagecraft's retained scene replay; when the window is drawn again (in
    /// workspace overview or on a workspace switch), an unsampled buffer that
    /// arrived meanwhile dirties once so it is never left stale.
    pub(in crate::flutter_runtime) fn stage(
        &mut self,
        source: ExternalTextureSource,
        expects_sample: bool,
        visibility: FrameVisibility,
        presentation: Option<denial_flutter_engine::ExternalTexturePresentation>,
        layer: Option<LayerPlacement>,
        damage: Option<&BufferDamage>,
        now: Instant,
    ) -> bool {
        let undrawn = visibility == FrameVisibility::Undrawn;
        let drawn_again = !undrawn && self.undrawn;
        self.undrawn = undrawn;
        let queued = self.queue(source, expects_sample, presentation, layer, damage, now);
        let kept = visibility != FrameVisibility::Listed && self.keep_newest();
        !undrawn
            && (queued || kept || (drawn_again && self.current.is_some() && !self.current_sampled))
    }

    pub(in crate::flutter_runtime) fn queue(
        &mut self,
        source: ExternalTextureSource,
        expects_sample: bool,
        presentation: Option<denial_flutter_engine::ExternalTexturePresentation>,
        layer: Option<LayerPlacement>,
        damage: Option<&BufferDamage>,
        now: Instant,
    ) -> bool {
        self.expects_sample = expects_sample;
        // What this frame changed after the frame queued before it; anything
        // not known to follow it changed whole.
        let damage = match damage {
            Some(damage) => {
                let follows = damage.since.is_some() && damage.since == self.last_commit;
                self.last_commit = Some(damage.commit);
                match follows {
                    true if damage.rects.is_empty() => PixelDamage::Nothing,
                    true => PixelDamage::Rects(damage.rects.clone()),
                    false => PixelDamage::Whole,
                }
            }
            None => {
                self.last_commit = None;
                PixelDamage::Whole
            }
        };
        // A full scene update places the buffer; a buffer-only one keeps
        // the placement of the commit before it.
        let changed = presentation
            .is_some_and(|next| next != self.desired_presentation || layer != self.desired_layer);
        if let Some(next) = presentation {
            self.desired_presentation = next;
            self.desired_layer = layer;
        }
        let unchanged = self
            .queued
            .as_ref()
            .is_some_and(|candidate| candidate.same_generation(&source))
            || self
                .lookahead
                .as_ref()
                .is_some_and(|candidate| candidate.same_generation(&source))
            || self
                .current
                .as_ref()
                .is_some_and(|candidate| candidate.same_generation(&source));
        if unchanged {
            if !changed {
                return false;
            }
            if self
                .queued
                .as_ref()
                .is_some_and(|candidate| candidate.same_generation(&source))
            {
                self.queued_presentation = self.desired_presentation;
                self.queued_layer = self.desired_layer;
                return true;
            }
            if self
                .lookahead
                .as_ref()
                .is_some_and(|candidate| candidate.same_generation(&source))
            {
                self.lookahead_presentation = self.desired_presentation;
                self.lookahead_layer = self.desired_layer;
                return true;
            }
        }
        // Nothing shows yet, so there is no pacing to keep: a newly mapped
        // surface draws its first buffer in the frame that maps it. Waiting
        // for the next tick drew it empty, and an opaque one also hid the
        // surfaces below it, which showed as a black frame.
        if self.current.is_none() && self.queued.is_none() {
            self.history
                .push(source.generation(), None, PixelDamage::Whole);
            self.current = Some(source);
            self.presentation = self.desired_presentation;
            self.layer_unreported |= self.layer != self.desired_layer;
            self.layer = self.desired_layer;
            self.unreported = PixelDamage::Whole;
            self.current_sampled = false;
            self.earlier_commits = [self.earlier_commits[1], Some(now)];
            return true;
        }
        // Preserve one generation on either side of a tick boundary. The
        // immediate successor is stable; only excess lookahead is latest-only.
        // A client that commits three generations within one output interval
        // outruns the output. One at the output's rate never does, however
        // its commits straddle ticks or the output misses one. It gets one
        // successor, the newest, so it holds one buffer less and renders ahead.
        self.latest_only = self.earlier_commits[0]
            .is_some_and(|first| now.saturating_duration_since(first) < self.output_interval);
        self.earlier_commits = [self.earlier_commits[1], Some(now)];
        if self.queued.is_none() || self.latest_only {
            // Generations dropped here changed pixels too.
            let mut joined = std::mem::take(&mut self.queued_damage);
            joined.join(std::mem::take(&mut self.lookahead_damage));
            joined.join(damage);
            self.queued = Some(source);
            self.queued_presentation = self.desired_presentation;
            self.queued_layer = self.desired_layer;
            self.queued_damage = joined;
            self.lookahead = None;
        } else {
            self.lookahead = Some(source);
            self.lookahead_presentation = self.desired_presentation;
            self.lookahead_layer = self.desired_layer;
            self.lookahead_damage.join(damage);
        }
        true
    }

    pub(in crate::flutter_runtime) fn waiting_for_sample(&self) -> bool {
        self.current.is_some() && !self.current_sampled && self.expects_sample
    }

    /// Marks `current` as sampled when its generation matches. Returns `true`
    /// when an unsampled slot transitions to sampled while a queued successor
    /// is waiting to advance on the next tick.
    pub(in crate::flutter_runtime) fn mark_sampled(&mut self, generation: u64) -> bool {
        if self
            .current
            .as_ref()
            .is_some_and(|source| source.generation() == generation)
        {
            let was_unsampled = !self.current_sampled;
            self.current_sampled = true;
            return was_unsampled && self.queued.is_some();
        }
        false
    }

    pub(in crate::flutter_runtime) fn advance(&mut self, output_interval: Duration) -> bool {
        self.output_interval = output_interval;
        if self.queued.is_none() || self.waiting_for_sample() {
            return false;
        }
        self.promote();
        true
    }

    /// Make the queued frame current.
    fn promote(&mut self) {
        let damage = match self.presentation == self.queued_presentation {
            true => std::mem::take(&mut self.queued_damage),
            false => PixelDamage::Whole,
        };
        if let Some(queued) = &self.queued {
            self.history.push(
                queued.generation(),
                self.current.as_ref().map(ExternalTextureSource::generation),
                damage.clone(),
            );
        }
        self.unreported.join(damage);
        self.current = self.queued.take();
        self.presentation = self.queued_presentation;
        self.layer_unreported |= self.layer != self.queued_layer;
        self.layer = self.queued_layer;
        self.queued = self.lookahead.take();
        self.queued_presentation = self.lookahead_presentation;
        self.queued_layer = self.lookahead_layer;
        self.queued_damage = std::mem::take(&mut self.lookahead_damage);
        self.current_sampled = false;
    }

    /// What changed in `current` since the last call, as unit rects of the
    /// rect the engine paints it into (`[x, y, width, height]`); None when it
    /// changed whole or the mapping is not known. Leaves unreported damage
    /// intact until `take_unit_damage` consumes it.
    pub(in crate::flutter_runtime) fn peek_unit_damage(&self) -> Option<Vec<[f64; 4]>> {
        let rects = match &self.unreported {
            PixelDamage::Nothing => return Some(Vec::new()),
            PixelDamage::Whole => return None,
            PixelDamage::Rects(rects) => rects.as_slice(),
        };
        let (width, height) = self.current.as_ref()?.pixel_size();
        let image = [0.0, 0.0, f64::from(width), f64::from(height)];
        let presentation = &self.presentation;
        // The engine draws `source` into `destination` of a width x height
        // canvas, or the whole image when there is no presentation. A
        // backing strip samples one texel of the image: it may change with
        // any pixel.
        let (source, destination, canvas) = if presentation.width > 0.0 {
            if presentation.background[2] > 0.0 && presentation.background[3] > 0.0 {
                return None;
            }
            (
                presentation.source,
                presentation.destination,
                [presentation.width, presentation.height],
            )
        } else {
            (image, image, [image[2], image[3]])
        };
        if source[2] <= 0.0 || source[3] <= 0.0 || canvas[0] <= 0.0 || canvas[1] <= 0.0 {
            return None;
        }
        let scale = [destination[2] / source[2], destination[3] / source[3]];
        Some(
            rects
                .iter()
                .filter_map(|&[x, y, w, h]| {
                    // A texel beside a change can blend into it when scaled.
                    let left = (f64::from(x) - 1.0).max(source[0]);
                    let top = (f64::from(y) - 1.0).max(source[1]);
                    let right = (f64::from(x + w) + 1.0).min(source[0] + source[2]);
                    let bottom = (f64::from(y + h) + 1.0).min(source[1] + source[3]);
                    (right > left && bottom > top).then(|| {
                        let map_x =
                            |v: f64| (destination[0] + (v - source[0]) * scale[0]) / canvas[0];
                        let map_y =
                            |v: f64| (destination[1] + (v - source[1]) * scale[1]) / canvas[1];
                        let (x0, y0) = (map_x(left), map_y(top));
                        [x0, y0, map_x(right) - x0, map_y(bottom) - y0]
                    })
                })
                .collect(),
        )
    }

    /// What changed in `current` since the last call, as unit rects of the
    /// rect the engine paints it into (`[x, y, width, height]`); None when it
    /// changed whole or the mapping is not known.
    pub(in crate::flutter_runtime) fn take_unit_damage(&mut self) -> Option<Vec<[f64; 4]>> {
        let damage = self.peek_unit_damage();
        self.unreported = PixelDamage::Nothing;
        damage
    }

    /// The size of the canvas `take_unit_damage` is a unit of: the
    /// presentation's, or the current image's.
    pub(in crate::flutter_runtime) fn canvas_size(&self) -> Option<[f64; 2]> {
        if self.presentation.width > 0.0 {
            return Some([self.presentation.width, self.presentation.height]);
        }
        let (width, height) = self.current.as_ref()?.pixel_size();
        Some([f64::from(width), f64::from(height)])
    }

    /// Whether `current` changed since its damage was last taken.
    pub(in crate::flutter_runtime) fn has_unreported_damage(&self) -> bool {
        self.unreported != PixelDamage::Nothing
    }

    /// Whether `current` shows elsewhere in its native window than when
    /// this was last asked: the window then changed whole.
    pub(in crate::flutter_runtime) fn take_layer_change(&mut self) -> bool {
        std::mem::take(&mut self.layer_unreported)
    }

    pub(in crate::flutter_runtime) fn layer_changed(&self) -> bool {
        self.layer_unreported
    }

    pub(in crate::flutter_runtime) fn has_queued(&self) -> bool {
        self.queued.is_some()
    }

    /// Returns the matching source, presentation, and layer if this slot holds
    /// the client surface behind a `Direct` frame (matched by `ScanoutLatch`
    /// identity when present, otherwise by exact `Dmabuf` identity).
    pub(in crate::flutter_runtime) fn match_direct_source(
        &self,
        dmabuf: &Dmabuf,
        latch: Option<&Arc<denial_kms::client_release::ScanoutLatch>>,
    ) -> Option<(
        &ExternalTextureSource,
        denial_flutter_engine::ExternalTexturePresentation,
        Option<LayerPlacement>,
    )> {
        let candidates = [
            (self.current.as_ref(), self.presentation, self.layer),
            (
                self.queued.as_ref(),
                self.queued_presentation,
                self.queued_layer,
            ),
            (
                self.lookahead.as_ref(),
                self.lookahead_presentation,
                self.lookahead_layer,
            ),
        ];
        for (source, presentation, layer) in candidates {
            let Some(source) = source else {
                continue;
            };
            let ExternalTextureSource::Dmabuf {
                dmabuf: slot_dmabuf,
                buffer_guard,
                ..
            } = source
            else {
                continue;
            };
            let matched = match latch {
                Some(latch) => buffer_guard
                    .as_ref()
                    .and_then(ExternalBufferGuard::latch)
                    .is_some_and(|slot_latch| Arc::ptr_eq(slot_latch, latch)),
                None => slot_dmabuf == dmabuf,
            };
            if matched {
                return Some((source, presentation, layer));
            }
        }
        None
    }

    /// Peeks the next unsampled source that would become active on this tick
    /// without mutating slot state.
    pub(in crate::flutter_runtime) fn peek_bypass_source(
        &self,
    ) -> Option<(
        &ExternalTextureSource,
        denial_flutter_engine::ExternalTexturePresentation,
        Option<LayerPlacement>,
        bool,
    )> {
        if self.queued.is_some() && !self.waiting_for_sample() {
            Some((
                self.queued.as_ref().expect("checked queued source"),
                self.queued_presentation,
                self.queued_layer,
                true,
            ))
        } else if self.current.is_some() && !self.current_sampled {
            Some((
                self.current.as_ref().expect("checked current source"),
                self.presentation,
                self.layer,
                false,
            ))
        } else {
            None
        }
    }

    /// Validates the next pending frame against `baseline`, advances the slot
    /// if needed, marks it sampled, and returns the candidate plus whether a
    /// further queued successor still waits for the following output tick.
    /// Leaves the slot completely untouched if any check fails.
    pub(in crate::flutter_runtime) fn try_consume_bypass(
        &mut self,
        baseline: &DirectBypassBaseline,
        output_interval: Duration,
    ) -> Option<(DirectBypassCandidate, bool)> {
        let (expected_revision, needs_advance) = {
            let (source, presentation, layer, needs_advance) = self.peek_bypass_source()?;
            let ExternalTextureSource::Dmabuf {
                dmabuf,
                buffer_guard: Some(guard),
                revision,
                color,
                opaque,
                ..
            } = source
            else {
                return None;
            };
            if guard.owned_native().is_some()
                || dmabuf.y_inverted()
                || AllocatorBuffer::format(dmabuf) != baseline.format
                || (dmabuf.width(), dmabuf.height()) != baseline.size
                || presentation != baseline.presentation
                || layer != baseline.layer
                || *color != baseline.color
                || *opaque != baseline.opaque
            {
                return None;
            }
            (*revision, needs_advance)
        };
        if needs_advance {
            let advanced = self.advance(output_interval);
            debug_assert!(advanced, "peeked queued bypass source failed to advance");
        }
        let Some(ExternalTextureSource::Dmabuf {
            dmabuf,
            buffer_guard: Some(guard),
            revision,
            feedback,
            ..
        }) = self.current.as_ref()
        else {
            return None;
        };
        if *revision != expected_revision {
            return None;
        }
        let candidate = DirectBypassCandidate {
            dmabuf: dmabuf.clone(),
            guard: guard.clone(),
            feedback: feedback.clone(),
        };
        let woke_queued = self.mark_sampled(expected_revision);
        let more_queued = woke_queued || (self.has_queued() && !self.waiting_for_sample());
        Some((candidate, more_queued))
    }
}

pub(in crate::flutter_runtime) struct SampledBufferHold {
    texture_id: i64,
    generation: u64,
    _buffer_guard: ExternalBufferGuard,
}

type SampledBufferBatchPool = Mutex<Vec<Vec<SampledBufferHold>>>;

pub struct SampledBufferHoldBatch {
    holds: Option<Vec<SampledBufferHold>>,
    pool: Weak<SampledBufferBatchPool>,
}

impl SampledBufferHoldBatch {
    pub(in crate::flutter_runtime) fn len(&self) -> usize {
        self.holds.as_ref().map_or(0, Vec::len)
    }

    pub(in crate::flutter_runtime) fn texture_generations(
        &self,
    ) -> impl Iterator<Item = (i64, u64)> + '_ {
        self.holds
            .iter()
            .flatten()
            .map(|hold| (hold.texture_id, hold.generation))
    }

    /// Let `fence`, the submission that sampled this batch, release its
    /// client buffers without waiting for the event loop to see it.
    pub(in crate::flutter_runtime) fn sampled_by(&mut self, fence: &Arc<OwnedFd>) {
        for hold in self.holds.iter_mut().flatten() {
            hold._buffer_guard.sampled_by(fence);
        }
    }
}

impl std::fmt::Debug for SampledBufferHoldBatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SampledBufferHoldBatch")
            .field("len", &self.holds.as_ref().map_or(0, std::vec::Vec::len))
            .finish()
    }
}

impl Drop for SampledBufferHoldBatch {
    fn drop(&mut self) {
        let Some(mut holds) = self.holds.take() else {
            return;
        };
        // RendererBufferGuard destruction may emit wl_buffer.release and, for
        // wp_linux_drm_syncobj_v1 clients a submission did not sample, signal
        // the matching release point.
        // Batches are deliberately dropped by the compositor event loop only
        // after the Flutter render fence signals, never by the raster thread.
        holds.clear();
        let Some(pool) = self.pool.upgrade() else {
            return;
        };
        let mut available = lock(&pool);
        if available.len() < MAX_RECYCLED_SAMPLED_BUFFER_BATCHES {
            available.push(holds);
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::flutter_runtime) enum FlutterProducerState {
    Idle,
    Requested,
    Rasterizing,
    Preparing,
}

impl FlutterProducerState {
    const fn as_u8(self) -> u8 {
        self as u8
    }

    fn from_u8(value: u8) -> Self {
        match value {
            value if value == Self::Requested.as_u8() => Self::Requested,
            value if value == Self::Rasterizing.as_u8() => Self::Rasterizing,
            value if value == Self::Preparing.as_u8() => Self::Preparing,
            _ => Self::Idle,
        }
    }
}

/// Serializes display authorization with Flutter's asynchronous UI/raster
/// pipeline. `OnVsync` can legitimately produce no raster task, so a
/// reservation cannot remain `Requested` forever; conversely, releasing it
/// immediately from a render-thread marker races ahead of the UI thread that
/// will enqueue the real raster task.
pub(in crate::flutter_runtime) struct ProducerArbiter {
    state: AtomicU8,
}

impl ProducerArbiter {
    pub(in crate::flutter_runtime) fn new() -> Self {
        Self {
            state: AtomicU8::new(FlutterProducerState::Idle.as_u8()),
        }
    }

    pub(in crate::flutter_runtime) fn try_request(&self) -> bool {
        self.state
            .compare_exchange(
                FlutterProducerState::Idle.as_u8(),
                FlutterProducerState::Requested.as_u8(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub(in crate::flutter_runtime) fn cancel_request(&self) {
        self.state
            .store(FlutterProducerState::Idle.as_u8(), Ordering::Release);
    }

    pub(in crate::flutter_runtime) fn begin_raster(&self) -> bool {
        // A raster task may begin after a no-raster timeout won its Requested
        // -> Idle race. Claim Idle as well so that late work still excludes a
        // second producer until present()/raster_idle() closes it.
        loop {
            let state = FlutterProducerState::from_u8(self.state.load(Ordering::Acquire));
            if !matches!(
                state,
                FlutterProducerState::Idle | FlutterProducerState::Requested
            ) {
                return false;
            }
            if self
                .state
                .compare_exchange(
                    state.as_u8(),
                    FlutterProducerState::Rasterizing.as_u8(),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return true;
            }
        }
    }

    pub(in crate::flutter_runtime) fn begin_present(&self) {
        self.state
            .store(FlutterProducerState::Preparing.as_u8(), Ordering::Release);
    }

    pub(in crate::flutter_runtime) fn finish(&self) -> FlutterProducerState {
        FlutterProducerState::from_u8(
            self.state
                .swap(FlutterProducerState::Idle.as_u8(), Ordering::AcqRel),
        )
    }
}

/// Where a client's new frame would show.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FrameVisibility {
    /// The shell lists its window as visible: outputs take its frames one per
    /// refresh.
    #[default]
    Listed,
    /// The shell does not list its window, but an output may still draw it:
    /// Recents draws an app that takes no input.
    Unlisted,
    /// The shell does not list its window, and no output's last frame showed
    /// it: a new frame changes nothing on a screen.
    Undrawn,
}

#[derive(Clone)]
pub(crate) struct ExternalTextureFrame {
    pub texture_id: i64,
    /// Full scene updates supply presentation; buffer-only updates retain it.
    pub presentation: Option<denial_flutter_engine::ExternalTexturePresentation>,
    source: ExternalTextureSource,
    pub(crate) expects_sample: bool,
    pub(crate) visibility: FrameVisibility,
    /// What changed since the surface's previous frame; None: unknown.
    pub(crate) damage: Option<BufferDamage>,
    /// How a native window shows this buffer, set with `presentation`.
    pub(in crate::flutter_runtime) layer: Option<LayerPlacement>,
}

impl ExternalTextureFrame {
    pub(in crate::flutter_runtime) fn plane_cursor_image(&self) -> Option<ShmTextureFrame> {
        let ExternalTextureSource::Shm(image) = &self.source else {
            return None;
        };
        (image.feedback.is_none()
            && image
                .color
                .as_deref()
                .is_none_or(|color| !color.needs_pass(crate::output_color::scene_encoding()))
            && self.presentation.is_none_or(|p| p.width == 0.0))
        .then(|| image.clone())
    }

    pub(crate) fn set_feedback(&mut self, token: Option<crate::surface_feedback::SurfaceFeedback>) {
        match &mut self.source {
            ExternalTextureSource::Dmabuf { feedback, .. } => *feedback = token,
            ExternalTextureSource::Shm(frame) => frame.feedback = token,
        }
    }
    pub(crate) fn set_damage(&mut self, damage: BufferDamage) {
        self.damage = Some(damage);
    }

    pub(crate) fn with_feedback(
        mut self,
        token: Option<crate::surface_feedback::SurfaceFeedback>,
    ) -> Self {
        self.set_feedback(token);
        self
    }

    /// What the committed surface says about its pixels.
    pub(crate) fn set_color(&mut self, value: Option<Arc<crate::color_space::SurfaceColor>>) {
        match &mut self.source {
            ExternalTextureSource::Dmabuf { color, .. } => *color = value,
            ExternalTextureSource::Shm(frame) => frame.color = value,
        }
    }

    pub(crate) fn with_color(
        mut self,
        value: Option<Arc<crate::color_space::SurfaceColor>>,
    ) -> Self {
        self.set_color(value);
        self
    }

    pub(in crate::flutter_runtime) fn color(
        &self,
    ) -> Option<Arc<crate::color_space::SurfaceColor>> {
        self.source.color()
    }

    /// Whether the surface declared these pixels opaque: see
    /// `ExternalTextureSource::opaque`.
    pub(crate) fn set_opaque(&mut self, value: bool) {
        match &mut self.source {
            ExternalTextureSource::Dmabuf { opaque, .. } => *opaque = value,
            ExternalTextureSource::Shm(frame) => frame.opaque = value,
        }
    }

    pub(crate) fn with_opaque(mut self, value: bool) -> Self {
        self.set_opaque(value);
        self
    }

    pub(crate) fn from_dmabuf(
        texture_id: i64,
        dmabuf: Dmabuf,
        buffer_guard: RendererBufferGuard,
        release: Option<Arc<crate::client_release::ClientRelease>>,
        latched: crate::client_release::Latched,
        revision: u64,
        expects_sample: bool,
    ) -> Self {
        Self {
            texture_id,
            presentation: None,
            source: ExternalTextureSource::Dmabuf {
                dmabuf,
                buffer_guard: Some(ExternalBufferGuard::Wayland {
                    _guard: buffer_guard,
                    release,
                    acquire: latched.acquire,
                    latch: latched.latch,
                }),
                revision,
                feedback: None,
                color: None,
                opaque: false,
            },
            expects_sample,
            visibility: FrameVisibility::Listed,
            damage: None,
            layer: None,
        }
    }

    pub(crate) fn from_owned_dmabuf(texture_id: i64, dmabuf: Dmabuf, revision: u64) -> Self {
        Self {
            texture_id,
            presentation: None,
            source: ExternalTextureSource::Dmabuf {
                dmabuf,
                buffer_guard: None,
                revision,
                feedback: None,
                color: None,
                opaque: false,
            },
            expects_sample: false,
            visibility: FrameVisibility::Listed,
            damage: None,
            layer: None,
        }
    }

    pub(crate) fn from_shm(texture_id: i64, frame: ShmTextureFrame, expects_sample: bool) -> Self {
        let source = if let Some(storage) = &frame.rgba.mapped {
            ExternalTextureSource::Dmabuf {
                dmabuf: storage.dmabuf().clone(),
                revision: frame.revision,
                feedback: frame.feedback.clone(),
                color: frame.color.clone(),
                opaque: frame.opaque,
                buffer_guard: Some(ExternalBufferGuard::OwnedShm { frame }),
            }
        } else {
            ExternalTextureSource::Shm(frame)
        };
        Self {
            texture_id,
            presentation: None,
            source,
            expects_sample,
            visibility: FrameVisibility::Listed,
            damage: None,
            layer: None,
        }
    }
}

pub(crate) struct SyncedWaylandScene {
    pub(crate) windows: Vec<wire::WindowDescription>,
    pub(crate) textures: Vec<ExternalTextureFrame>,
    pub(crate) window_snapshot_changed: bool,
}

pub(in crate::flutter_runtime) unsafe extern "C" fn retire_external_texture(
    user_data: *mut c_void,
) {
    if user_data.is_null() {
        return;
    }
    let retired = contain_ffi_unwind(|| {
        // SAFETY: every non-null pointer installed in FlutterOpenGLTexture was
        // produced by Box::into_raw exactly once for this callback. Reclaiming
        // it inside the guard also contains panics from field destructors.
        ExternalTextureLease::retire(unsafe {
            Box::from_raw(user_data.cast::<ExternalTextureLease>())
        });
    });
    if !retired {
        // Logging is also Rust code invoked from the C trampoline, so keep it
        // inside the same no-unwind discipline.
        let _ = contain_ffi_unwind(|| {
            error!("panic while retiring a Flutter external texture lease");
        });
    }
}

pub(in crate::flutter_runtime) fn contain_ffi_unwind(callback: impl FnOnce()) -> bool {
    match catch_unwind(AssertUnwindSafe(callback)) {
        Ok(()) => true,
        Err(payload) => {
            // A `panic_any` payload owns arbitrary user code in Drop. Dropping
            // it after catch_unwind could start a second unwind across C.
            mem::forget(payload);
            false
        }
    }
}

#[cfg(test)]
mod cache_retirement_tests {
    use super::*;

    #[test]
    fn cursor_fallback_uses_the_latest_frame_even_when_stagecraft_never_sampled() {
        let mut slot = ExternalTextureSlot::default();
        let source = |revision| {
            ExternalTextureSource::Shm(
                ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 255]).unwrap(),
            )
        };
        let presentation = denial_flutter_engine::ExternalTexturePresentation {
            width: 32.,
            height: 32.,
            ..Default::default()
        };
        let now = Instant::now();
        slot.queue(source(1), true, Some(presentation), None, None, now);
        slot.queue(source(2), true, None, None, None, now);
        assert!(!slot.advance(Duration::from_millis(7)));
        slot.reset_cursor_queue();
        slot.queue(source(3), true, None, None, None, now);
        assert_eq!(slot.current.as_ref().unwrap().generation(), 3);
        assert_eq!(slot.presentation, presentation);
        assert!(!slot.has_queued());
    }

    #[test]
    fn a_hidden_window_keeps_only_its_newest_frame() {
        let mut slot = ExternalTextureSlot::default();
        let source = |revision| {
            ExternalTextureSource::Shm(
                ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 255]).unwrap(),
            )
        };
        let now = Instant::now();
        slot.queue(source(1), true, None, None, None, now);
        slot.queue(source(2), true, None, None, None, now);
        // Shown but not yet sampled: the second frame waits for the first.
        assert_eq!(slot.current.as_ref().unwrap().generation(), 1);
        assert!(slot.has_queued());
        // The window hides: its queued frame becomes current at once.
        slot.queue(source(2), false, None, None, None, now);
        assert!(slot.keep_newest());
        assert_eq!(slot.current.as_ref().unwrap().generation(), 2);
        assert!(!slot.has_queued());
        // A hidden window's new frames replace the old one at once.
        slot.queue(source(3), false, None, None, None, now);
        slot.queue(source(4), false, None, None, None, now);
        assert!(slot.keep_newest());
        assert_eq!(slot.current.as_ref().unwrap().generation(), 4);
        assert!(!slot.has_queued());
    }

    #[test]
    fn undrawn_stage_keeps_newest_without_dirtying_outputs() {
        let mut slot = ExternalTextureSlot::default();
        let source = |revision| {
            ExternalTextureSource::Shm(
                ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 255]).unwrap(),
            )
        };
        let now = Instant::now();

        // Visible first frame dirties outputs.
        assert!(slot.stage(
            source(1),
            true,
            FrameVisibility::Listed,
            None,
            None,
            None,
            now
        ));
        slot.current_sampled = true;

        // Hidden commits promote to current immediately without dirtying.
        let s2 = source(2);
        let s3 = source(3);
        assert!(!slot.stage(s2, false, FrameVisibility::Undrawn, None, None, None, now));
        assert_eq!(slot.current.as_ref().unwrap().generation(), 2);
        assert!(!slot.has_queued());
        assert!(!slot.stage(
            s3.clone(),
            false,
            FrameVisibility::Undrawn,
            None,
            None,
            None,
            now
        ));
        assert_eq!(slot.current.as_ref().unwrap().generation(), 3);
        assert!(!slot.has_queued());

        // Becoming visible again with an unsampled buffer dirties once.
        assert!(slot.stage(
            s3.clone(),
            true,
            FrameVisibility::Listed,
            None,
            None,
            None,
            now
        ));
        assert!(!slot.stage(s3, true, FrameVisibility::Listed, None, None, None, now));

        // If raster already sampled the latest buffer before visibility sync,
        // becoming visible does not spuriously dirty again.
        let s4 = source(4);
        assert!(!slot.stage(
            s4.clone(),
            false,
            FrameVisibility::Undrawn,
            None,
            None,
            None,
            now
        ));
        slot.current_sampled = true;
        assert!(!slot.stage(s4, true, FrameVisibility::Listed, None, None, None, now));

        // Unsampled non-hidden textures (such as cursor or screenshot frames)
        // never trigger spurious dirtying on unchanged generations.
        let mut cursor_slot = ExternalTextureSlot::default();
        let s10 = source(10);
        assert!(cursor_slot.stage(
            s10.clone(),
            false,
            FrameVisibility::Listed,
            None,
            None,
            None,
            now
        ));
        assert!(!cursor_slot.stage(s10, false, FrameVisibility::Listed, None, None, None, now));
    }

    #[test]
    fn a_drawn_window_the_shell_does_not_list_redraws_on_every_frame() {
        let mut slot = ExternalTextureSlot::default();
        let frames: Vec<_> = (0..=6)
            .map(|revision| {
                ExternalTextureSource::Shm(
                    ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 255]).unwrap(),
                )
            })
            .collect();
        let source = |revision: u64| frames[revision as usize].clone();
        let now = Instant::now();
        let mut stage = |revision, visibility| {
            let listed = visibility == FrameVisibility::Listed;
            let dirtied = slot.stage(source(revision), listed, visibility, None, None, None, now);
            (dirtied, slot.current.as_ref().unwrap().generation())
        };
        assert_eq!(stage(1, FrameVisibility::Listed), (true, 1));
        // Recents opens: the app takes no input, and its preview keeps moving.
        for revision in 2..6 {
            assert_eq!(stage(revision, FrameVisibility::Unlisted), (true, revision));
        }
        // Its preview has left the screen: nothing redraws for it.
        assert_eq!(stage(6, FrameVisibility::Undrawn), (false, 6));
        // Drawn again, still not listed: the frame that arrived meanwhile
        // shows, although the client sends no newer one.
        assert_eq!(stage(6, FrameVisibility::Unlisted), (true, 6));
        // The same frame again redraws nothing once it was drawn.
        slot.current_sampled = true;
        assert!(!slot.stage(
            source(6),
            false,
            FrameVisibility::Unlisted,
            None,
            None,
            None,
            now
        ));
    }

    #[test]
    fn slot_reports_client_damage_only_while_commits_follow() {
        use smithay::backend::renderer::utils::CommitCounter;
        let interval = Duration::from_millis(7);
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let source = |revision| {
            ExternalTextureSource::Shm(
                ShmTextureFrame::new_owned(100, 50, revision, vec![0; 100 * 50 * 4]).unwrap(),
            )
        };
        let damage = |since: Option<usize>, commit: usize, rects: Vec<[i32; 4]>| BufferDamage {
            since: since.map(CommitCounter::from),
            commit: CommitCounter::from(commit),
            rects,
        };
        let tick = |slot: &mut ExternalTextureSlot| {
            slot.current_sampled = true;
            slot.advance(interval);
        };
        let take = |slot: &mut ExternalTextureSlot| {
            slot.take_unit_damage().map(|rects| {
                rects
                    .into_iter()
                    .map(|rect| rect.map(|value| (value * 1e6).round() / 1e6))
                    .collect::<Vec<_>>()
            })
        };
        let mut slot = ExternalTextureSlot::default();
        // The first buffer is new as a whole.
        slot.queue(
            source(1),
            true,
            None,
            None,
            Some(&damage(None, 1, vec![])),
            at(0),
        );
        assert_eq!(take(&mut slot), None);
        assert_eq!(take(&mut slot), Some(vec![]));

        // A following commit damages its rect, one texel wider, in unit
        // coordinates of the image.
        slot.queue(
            source(2),
            true,
            None,
            None,
            Some(&damage(Some(1), 2, vec![[10, 10, 8, 8]])),
            at(8),
        );
        tick(&mut slot);
        assert_eq!(take(&mut slot), Some(vec![[0.09, 0.18, 0.1, 0.2]]));

        // Two frames between takes join.
        slot.queue(
            source(3),
            true,
            None,
            None,
            Some(&damage(Some(2), 3, vec![[0, 0, 9, 4]])),
            at(16),
        );
        tick(&mut slot);
        slot.queue(
            source(4),
            true,
            None,
            None,
            Some(&damage(Some(3), 4, vec![[90, 45, 10, 5]])),
            at(24),
        );
        tick(&mut slot);
        assert_eq!(
            take(&mut slot),
            Some(vec![[0.0, 0.0, 0.1, 0.1], [0.89, 0.88, 0.11, 0.12]])
        );

        // A missed commit, or a frame without damage, changes it whole.
        slot.queue(
            source(5),
            true,
            None,
            None,
            Some(&damage(Some(5), 6, vec![[0, 0, 1, 1]])),
            at(32),
        );
        tick(&mut slot);
        assert_eq!(take(&mut slot), None);
        slot.queue(source(6), true, None, None, None, at(40));
        tick(&mut slot);
        assert_eq!(take(&mut slot), None);
    }

    #[test]
    fn slot_keeps_a_jittered_successor_but_only_the_newest_of_a_fast_client() {
        let interval = Duration::from_millis(7);
        let start = Instant::now();
        let at = |micros| start + Duration::from_micros(micros);
        let source = |revision| {
            ExternalTextureSource::Shm(
                ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 255]).unwrap(),
            )
        };
        let generations = |slot: &ExternalTextureSlot| {
            [&slot.current, &slot.queued, &slot.lookahead]
                .map(|source| source.as_ref().map(ExternalTextureSource::generation))
        };
        let tick = |slot: &mut ExternalTextureSlot| {
            slot.current_sampled = true;
            slot.advance(interval)
        };
        let mut slot = ExternalTextureSlot::default();
        // The first buffer shows at once; there is nothing to pace against.
        slot.queue(source(1), true, None, None, None, at(0));
        assert_eq!(generations(&slot), [Some(1), None, None]);
        assert!(!tick(&mut slot));

        // Commits at the output's rate keep the successor through a straddled
        // tick and through missed ones.
        slot.queue(source(2), true, None, None, None, at(6_900));
        slot.queue(source(3), true, None, None, None, at(7_100));
        assert_eq!(generations(&slot), [Some(1), Some(2), Some(3)]);
        slot.queue(source(4), true, None, None, None, at(14_000));
        assert!(!slot.latest_only);
        assert_eq!(generations(&slot), [Some(1), Some(2), Some(4)]);
        assert!(tick(&mut slot));
        assert!(tick(&mut slot));
        assert_eq!(generations(&slot), [Some(4), None, None]);

        // Three commits within one interval: only the newest stays queued,
        // and later fast commits replace it.
        for (revision, micros) in [(5, 20_000), (6, 22_000), (7, 24_000), (8, 26_000)] {
            slot.queue(source(revision), true, None, None, None, at(micros));
        }
        assert!(slot.latest_only);
        assert_eq!(generations(&slot), [Some(4), Some(8), None]);

        // Back at the output's rate, the successor is kept again.
        assert!(tick(&mut slot));
        slot.queue(source(9), true, None, None, None, at(33_000));
        slot.queue(source(10), true, None, None, None, at(40_000));
        assert!(!slot.latest_only);
        assert_eq!(generations(&slot), [Some(8), Some(9), Some(10)]);
    }

    #[test]
    fn unsampled_slot_waits_for_sample_and_wakes_when_sampled_with_queued_frame() {
        let interval = Duration::from_millis(16);
        let start = Instant::now();
        let source = |revision| {
            ExternalTextureSource::Shm(
                ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 255]).unwrap(),
            )
        };
        let mut slot = ExternalTextureSlot::default();
        slot.queue(source(1), true, None, None, None, start);
        slot.queue(source(2), true, None, None, None, start + interval);

        // Current frame 1 has not been sampled yet: advance refuses to promote
        // and reports waiting_for_sample so hidden textures do not re-dirty
        // outputs on every tick.
        assert!(!slot.advance(interval));
        assert!(slot.has_queued());
        assert!(slot.waiting_for_sample());

        // Stale generation does not wake or unlock promotion.
        assert!(!slot.mark_sampled(99));
        assert!(slot.waiting_for_sample());

        // Sampling the current generation unlocks the queued successor once.
        assert!(slot.mark_sampled(1));
        assert!(!slot.waiting_for_sample());
        assert!(!slot.mark_sampled(1));

        // The next tick promotes generation 2 and empties the queue.
        assert!(slot.advance(interval));
        assert_eq!(
            slot.current.as_ref().map(ExternalTextureSource::generation),
            Some(2)
        );
        assert!(!slot.has_queued());
    }

    #[test]
    fn owned_snapshot_survives_cache_eviction_retirement_and_reader_fence() {
        let frame = ShmTextureFrame::new_owned(1, 1, 9, vec![1, 2, 3, 4]).unwrap();
        let storage = Arc::downgrade(&frame.rgba);
        let guard = ExternalBufferGuard::OwnedShm {
            frame: frame.clone(),
        };
        let reader_fence = guard.clone();
        assert_eq!(guard.owned_shm().unwrap().revision, 9);
        let budget = Arc::new(ExternalTextureResourceBudget::default());
        let retirements = Arc::new(RetiredExternalBindingQueue::new());
        let binding = Arc::new(CachedTextureBinding {
            binding: Some(ExternalTextureBinding {
                dmabuf_image: None,
                texture: 43,
                external: false,
                _owned_shm: Some(frame),
                _owned_native: None,
                _resource_permit: budget.try_acquire().unwrap(),
            }),
            retirements: Arc::clone(&retirements),
        });
        let image_lease = Arc::clone(&binding);
        let mut cache = RecencyCache::new(1);
        cache.insert((7, 9), binding);
        drop(cache.drain());
        drop(guard);
        assert!(storage.upgrade().is_some());
        drop(image_lease);
        assert_eq!(lock(&retirements.bindings).len(), 1);
        assert!(storage.upgrade().is_some());
        // Real retirement deletes the GL texture/EGLImage before dropping
        // this ownership record. A sampled-reader fence remains independent.
        lock(&retirements.bindings).clear();
        assert!(storage.upgrade().is_some());
        drop(reader_fence);
        assert!(storage.upgrade().is_none());
        assert_eq!(budget.live.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn obsolete_shm_revision_retires_only_after_its_last_image_lease() {
        let retirements = Arc::new(RetiredExternalBindingQueue::new());
        let budget = Arc::new(ExternalTextureResourceBudget::default());
        let binding = Arc::new(CachedTextureBinding {
            binding: Some(ExternalTextureBinding {
                dmabuf_image: None,
                _owned_shm: None,
                _owned_native: None,
                texture: 41,
                external: false,
                _resource_permit: budget.try_acquire().unwrap(),
            }),
            retirements: Arc::clone(&retirements),
        });
        let image_lease = Arc::clone(&binding);
        let mut cache = RecencyCache::new(MAX_CACHED_SHM_BINDINGS);
        cache.insert((1, 1), binding);
        // Reusing this stand-in also ensures removal does not destroy another
        // surface's cache entry while pruning the busy surface's revisions.
        let other = Arc::new(CachedTextureBinding {
            binding: Some(ExternalTextureBinding {
                dmabuf_image: None,
                _owned_shm: None,
                _owned_native: None,
                texture: 42,
                external: false,
                _resource_permit: budget.try_acquire().unwrap(),
            }),
            retirements: Arc::clone(&retirements),
        });
        cache.insert((2, 1), Arc::clone(&other));
        for revision in 2..=4 {
            cache.insert((1, revision), Arc::clone(&other));
        }
        drop(
            cache.trim_matching_to(MAX_CACHED_SHM_REVISIONS_PER_TEXTURE, |(owner, _)| {
                *owner == 1
            }),
        );
        assert!(cache.get_by(|key| *key == (1, 1)).is_none());
        assert!(cache.get_by(|key| *key == (2, 1)).is_some());
        assert!(!retirements.pending.load(Ordering::Relaxed));
        assert_eq!(budget.live.load(Ordering::Relaxed), 2);
        drop(image_lease);
        assert!(retirements.pending.load(Ordering::Relaxed));
        let mut pending = lock(&retirements.bindings);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].texture, 41);
        pending.clear(); // Stand-in GL reclamation releases its permit.
        assert_eq!(budget.live.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn dmabuf_binding_leaves_the_cache_with_its_client_buffer() {
        use smithay::backend::allocator::{Fourcc, Modifier, dmabuf::DmabufFlags};

        // Identity-only handles: nothing here reaches EGL.
        let buffer = || {
            let mut builder = Dmabuf::builder(
                (64, 64),
                Fourcc::Argb8888,
                Modifier::Linear,
                DmabufFlags::empty(),
            );
            let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
            assert!(builder.add_plane(fd, 0, 64 * 4));
            builder.build().unwrap()
        };
        let retirements = Arc::new(RetiredExternalBindingQueue::new());
        let budget = Arc::new(ExternalTextureResourceBudget::default());
        let binding = |texture| {
            Arc::new(CachedTextureBinding {
                binding: Some(ExternalTextureBinding {
                    dmabuf_image: Some(1),
                    _owned_shm: None,
                    _owned_native: None,
                    texture,
                    external: false,
                    _resource_permit: budget.try_acquire().unwrap(),
                }),
                retirements: Arc::clone(&retirements),
            })
        };
        let mut cache = PartitionedRecencyCache::new(MAX_CACHED_DMABUF_BINDINGS_PER_TEXTURE);
        let (destroyed, shown, other_window) = (buffer(), buffer(), buffer());
        cache.insert(1, destroyed.weak(), binding(41));
        cache.insert(1, shown.weak(), binding(42));
        cache.insert(2, other_window.weak(), binding(43));

        // Every buffer is alive: nothing leaves, whatever its age.
        assert!(cache.remove_where(WeakDmabuf::is_gone).is_empty());

        // The cache alone must not keep a client buffer alive.
        let gone = destroyed.weak();
        drop(destroyed);
        assert!(gone.is_gone());
        drop(cache.remove_where(WeakDmabuf::is_gone));
        let retired = lock(&retirements.bindings);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].texture, 41);
        drop(retired);

        let shown_key = shown.weak();
        let other_key = other_window.weak();
        assert!(cache.get_by(&1, |key| *key == gone).is_none());
        assert_eq!(
            cache.get_by(&1, |key| *key == shown_key).unwrap().texture(),
            42
        );
        assert_eq!(
            cache.get_by(&2, |key| *key == other_key).unwrap().texture(),
            43
        );
    }

    #[test]
    fn matching_limit_preserves_recency_and_global_capacity() {
        let mut cache = RecencyCache::new(5);
        for revision in 1..=4 {
            cache.insert((1, revision), revision);
        }
        cache.insert((2, 1), 9);
        assert_eq!(cache.get_by(|key| *key == (1, 1)), Some(1));
        assert_eq!(cache.trim_matching_to(3, |(owner, _)| *owner == 1), vec![2]);
        assert_eq!(cache.get_by(|key| *key == (2, 1)), Some(9));
        cache.insert((3, 1), 10);
        assert_eq!(cache.insert((4, 1), 11), Some(3));
        assert_eq!(cache.entries.len(), 5);
    }

    #[test]
    fn direct_bypass_consumes_compatible_dmabuf_and_tracks_sampled_and_guards() {
        use smithay::backend::allocator::dmabuf::DmabufFlags;

        let make_dmabuf =
            |w: u32, h: u32, fourcc: Fourcc, modifier: Modifier, flags: DmabufFlags| {
                let mut builder = Dmabuf::builder((w as i32, h as i32), fourcc, modifier, flags);
                let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
                assert!(builder.add_plane(fd, 0, w * 4));
                builder.build().unwrap()
            };
        let make_source = |dmabuf: Dmabuf,
                           revision: u64,
                           color: Option<Arc<crate::color_space::SurfaceColor>>,
                           opaque: bool| {
            let shm = ShmTextureFrame::new_owned(1, 1, revision, vec![0, 0, 0, 255]).unwrap();
            let guard_ref = Arc::downgrade(&shm.rgba);
            let source = ExternalTextureSource::Dmabuf {
                dmabuf,
                buffer_guard: Some(ExternalBufferGuard::OwnedShm { frame: shm }),
                revision,
                feedback: None,
                color,
                opaque,
            };
            (source, guard_ref)
        };

        let now = Instant::now();
        let interval = Duration::from_millis(16);
        let mut slot = ExternalTextureSlot::default();
        let dmabuf1 = make_dmabuf(
            64,
            64,
            Fourcc::Argb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let (src1, guard1_weak) = make_source(dmabuf1.clone(), 1, None, true);
        assert!(slot.queue(src1, true, None, None, None, now));
        assert!(!slot.current_sampled);
        assert!(slot.match_direct_source(&dmabuf1, None).is_some());
        // Mark initial Flutter-rendered direct frame as sampled.
        assert!(!slot.mark_sampled(1));
        assert!(slot.current_sampled);

        let baseline = DirectBypassBaseline {
            texture_id: 7,
            merged_texture_id: None,
            metadata_revision: 3,
            format: AllocatorBuffer::format(&dmabuf1),
            size: (64, 64),
            presentation: denial_flutter_engine::ExternalTexturePresentation::default(),
            layer: None,
            color: None,
            opaque: true,
            desktop_lut_generation: crate::output_color::desktop_lut_generation(),
            desktop_look_present: crate::output_color::desktop_look_present(),
            correction_enabled: crate::output_color::correction_enabled(),
            hdr_generation: crate::output_color::hdr_generation(),
            scene_encoding: crate::output_color::scene_encoding(),
        };

        // Nothing queued and current already sampled -> not eligible.
        assert!(slot.try_consume_bypass(&baseline, interval).is_none());

        // Queue a compatible successor DMA-BUF and a lookahead successor.
        let dmabuf2 = make_dmabuf(
            64,
            64,
            Fourcc::Argb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let dmabuf3 = make_dmabuf(
            64,
            64,
            Fourcc::Argb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let (src2, guard2_weak) = make_source(dmabuf2.clone(), 2, None, true);
        let (src3, _guard3_weak) = make_source(dmabuf3.clone(), 3, None, true);
        assert!(slot.queue(src2, true, None, None, None, now + interval));
        assert!(slot.queue(src3, true, None, None, None, now + interval * 2));

        // First bypass advances src2 -> current, releases src1's slot ref,
        // marks current_sampled = true, and reports more_queued = true for src3.
        let (candidate2, more_queued) = slot
            .try_consume_bypass(&baseline, interval)
            .expect("compatible dmabuf must bypass");
        assert_eq!(candidate2.dmabuf, dmabuf2);
        assert!(slot.current_sampled);
        assert!(more_queued);
        // src1 was replaced by src2 in slot.current and had no external hold.
        assert!(guard1_weak.upgrade().is_none());
        // src2's guard stays alive while both slot.current and candidate2 hold it.
        assert!(guard2_weak.upgrade().is_some());

        // Second bypass advances src3 -> current; src2 stays alive ONLY via
        // candidate2 (mirroring KMS scanning_direct holding the buffer until flip).
        let (candidate3, more_queued) = slot
            .try_consume_bypass(&baseline, interval)
            .expect("lookahead dmabuf must bypass");
        assert_eq!(candidate3.dmabuf, dmabuf3);
        assert!(slot.current_sampled);
        assert!(!more_queued);
        assert!(guard2_weak.upgrade().is_some());
        // Dropping candidate2 (as handle_completions replaces scanning_direct)
        // releases src2's buffer guard cleanly without leaking.
        drop(candidate2);
        assert!(guard2_weak.upgrade().is_none());
        drop(candidate3);

        // Format mismatch -> fallback without mutating queued state.
        let wrong_fourcc = make_dmabuf(
            64,
            64,
            Fourcc::Xrgb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let (bad_fmt, _) = make_source(wrong_fourcc, 4, None, true);
        assert!(slot.queue(bad_fmt, true, None, None, None, now + interval * 3));
        assert!(slot.try_consume_bypass(&baseline, interval).is_none());
        assert!(slot.has_queued());
        assert!(slot.current_sampled);

        // Size mismatch -> fallback.
        let mut slot_size = ExternalTextureSlot::default();
        let (s1, _) = make_source(dmabuf1.clone(), 1, None, true);
        assert!(slot_size.queue(s1, true, None, None, None, now));
        slot_size.mark_sampled(1);
        let wrong_size = make_dmabuf(
            128,
            64,
            Fourcc::Argb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let (s2, _) = make_source(wrong_size, 2, None, true);
        assert!(slot_size.queue(s2, true, None, None, None, now + interval));
        assert!(slot_size.try_consume_bypass(&baseline, interval).is_none());

        // Modifier mismatch -> fallback.
        let mut slot_mod = ExternalTextureSlot::default();
        let (m1, _) = make_source(dmabuf1.clone(), 1, None, true);
        assert!(slot_mod.queue(m1, true, None, None, None, now));
        slot_mod.mark_sampled(1);
        let wrong_mod = make_dmabuf(
            64,
            64,
            Fourcc::Argb8888,
            Modifier::Invalid,
            DmabufFlags::empty(),
        );
        let (m2, _) = make_source(wrong_mod, 2, None, true);
        assert!(slot_mod.queue(m2, true, None, None, None, now + interval));
        assert!(slot_mod.try_consume_bypass(&baseline, interval).is_none());

        // Y-inverted buffer -> fallback.
        let mut slot_inv = ExternalTextureSlot::default();
        let (i1, _) = make_source(dmabuf1.clone(), 1, None, true);
        assert!(slot_inv.queue(i1, true, None, None, None, now));
        slot_inv.mark_sampled(1);
        let inverted = make_dmabuf(
            64,
            64,
            Fourcc::Argb8888,
            Modifier::Linear,
            DmabufFlags::Y_INVERT,
        );
        let (i2, _) = make_source(inverted, 2, None, true);
        assert!(slot_inv.queue(i2, true, None, None, None, now + interval));
        assert!(slot_inv.try_consume_bypass(&baseline, interval).is_none());

        // Color space change -> fallback.
        let mut slot_color = ExternalTextureSlot::default();
        let (c1, _) = make_source(dmabuf1.clone(), 1, None, true);
        assert!(slot_color.queue(c1, true, None, None, None, now));
        slot_color.mark_sampled(1);
        let ycbcr_color = Some(Arc::new(crate::color_space::SurfaceColor {
            description: None,
            alpha: Default::default(),
            ycbcr: Some((2, 2)),
        }));
        let (c2, _) = make_source(dmabuf2.clone(), 2, ycbcr_color, true);
        assert!(slot_color.queue(c2, true, None, None, None, now + interval));
        assert!(slot_color.try_consume_bypass(&baseline, interval).is_none());

        // Opaque flag change -> fallback.
        let mut slot_opaque = ExternalTextureSlot::default();
        let (o1, _) = make_source(dmabuf1.clone(), 1, None, true);
        assert!(slot_opaque.queue(o1, true, None, None, None, now));
        slot_opaque.mark_sampled(1);
        let (o2, _) = make_source(dmabuf2.clone(), 2, None, false);
        assert!(slot_opaque.queue(o2, true, None, None, None, now + interval));
        assert!(
            slot_opaque
                .try_consume_bypass(&baseline, interval)
                .is_none()
        );

        // Presentation/transform/crop change -> fallback.
        let mut slot_pres = ExternalTextureSlot::default();
        let (p1, _) = make_source(dmabuf1.clone(), 1, None, true);
        assert!(slot_pres.queue(p1, true, None, None, None, now));
        slot_pres.mark_sampled(1);
        let (p2, _) = make_source(dmabuf2, 2, None, true);
        let changed_presentation = denial_flutter_engine::ExternalTexturePresentation {
            width: 64.0,
            height: 64.0,
            source: [0.0, 0.0, 32.0, 32.0],
            destination: [0.0, 0.0, 64.0, 64.0],
            ..Default::default()
        };
        assert!(slot_pres.queue(
            p2,
            true,
            Some(changed_presentation),
            None,
            None,
            now + interval
        ));
        assert!(slot_pres.try_consume_bypass(&baseline, interval).is_none());

        // SHM buffer -> fallback.
        let mut slot_shm = ExternalTextureSlot::default();
        let (h1, _) = make_source(dmabuf1, 1, None, true);
        assert!(slot_shm.queue(h1, true, None, None, None, now));
        slot_shm.mark_sampled(1);
        let shm2 = ShmTextureFrame::new_owned(64, 64, 2, vec![0; 64 * 64 * 4]).unwrap();
        assert!(slot_shm.queue(
            ExternalTextureSource::Shm(shm2),
            true,
            None,
            None,
            None,
            now + interval
        ));
        assert!(slot_shm.try_consume_bypass(&baseline, interval).is_none());
    }
}
