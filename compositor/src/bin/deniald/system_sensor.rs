//! Low-frequency sensor readings from steinerd: the device's orientation, the
//! light around it and whether something is close to its screen.
//!
//! D-Bus is deliberately isolated on a single shared sensor worker thread. The
//! compositor receives only changes worth acting on through calloop, so sensor
//! service activation, reconnects and property reads can never delay a render
//! tick.
//!
//! A claim is held only while the sensor is wanted: steinerd then stops it and
//! the DSP stops sending.

use std::fmt::Debug;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use futures_lite::{StreamExt, future};
use smithay::reexports::calloop::channel::{Channel, Sender, channel};
use tracing::{debug, info, warn};
use zbus::zvariant::OwnedValue;

const SENSOR_SERVICE: &str = "org.steinerd";
const SENSOR_PATH: &str = "/org/steinerd";
const SENSOR_INTERFACE: &str = "org.steinerd.Sensors1";
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// What one of steinerd's sensors reads.
pub(super) trait Reading: Copy + Debug + PartialEq + Send + 'static {
    /// The sensor's name in a claim.
    const SENSOR: &'static str;
    /// The property that says whether the device has it.
    const PRESENT: &'static str;
    /// The property that holds the reading.
    const PROPERTY: &'static str;
    /// Stands where there is no sensor or no service.
    const NONE: Self;
    /// Whether a claim starts with the reading the last one ended on.
    const STARTS_WITH_LAST: bool = true;

    type Value: TryFrom<OwnedValue, Error: Into<zbus::Error>> + Send + Sync + Unpin + 'static;

    fn read(value: Self::Value) -> Self;

    /// Whether the reading is far enough from the last one to act on.
    fn differs(self, _last: Self) -> bool {
        true
    }
}

/// Demand handle for one sensor driven by the shared [`SensorWorker`].
pub(super) struct SystemSensor {
    wanted: Arc<AtomicBool>,
    hub: Arc<HubWake>,
}

impl SystemSensor {
    /// Claims the sensor, or releases it. The last reading stays applied
    /// while the claim is released.
    pub(super) fn set_wanted(&self, wanted: bool) {
        if self.wanted.swap(wanted, Ordering::AcqRel) != wanted {
            self.hub.changed.wake();
        }
    }
}

/// Collects steinerd sensors to run on a single shared OS thread and wakeup FD.
pub(super) struct SensorHub {
    hub: Arc<HubWake>,
    slots: Vec<Box<dyn SensorSlot>>,
}

impl SensorHub {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self {
            hub: Arc::new(HubWake {
                changed: crate::wakeup::Wakeup::new()?,
                closed: AtomicBool::new(false),
            }),
            slots: Vec::new(),
        })
    }

    /// Registers a sensor; it stays unclaimed until `wanted` is true.
    pub(super) fn register<R: Reading>(&mut self, wanted: bool) -> (SystemSensor, Channel<R>) {
        let (events, source) = channel();
        let wanted = Arc::new(AtomicBool::new(wanted));
        let sensor = SystemSensor {
            wanted: Arc::clone(&wanted),
            hub: Arc::clone(&self.hub),
        };
        self.slots.push(Box::new(TypedSensor::<R> {
            wanted,
            events,
            published: None,
            claimed: false,
            closed: false,
        }));
        (sensor, source)
    }

    /// Spawns the single shared `denial-sensors` worker for every registered
    /// sensor.
    pub(super) fn start(self) -> io::Result<SensorWorker> {
        let hub = Arc::clone(&self.hub);
        let worker_hub = Arc::clone(&self.hub);
        let slots = self.slots;
        let worker = thread::Builder::new()
            .name("denial-sensors".into())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("sensors");
                future::block_on(monitor(slots, &worker_hub));
            })?;
        Ok(SensorWorker {
            hub,
            _worker: worker,
        })
    }
}

/// Keeps the shared sensor worker alive for the session.
pub(super) struct SensorWorker {
    hub: Arc<HubWake>,
    _worker: JoinHandle<()>,
}

impl Drop for SensorWorker {
    fn drop(&mut self) {
        self.hub.close();
    }
}

struct HubWake {
    changed: crate::wakeup::Wakeup,
    closed: AtomicBool,
}

impl HubWake {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.changed.wake();
        }
    }

    async fn wait_closed(&self) {
        while !self.is_closed() {
            self.changed.wait().await;
        }
    }
}

trait SensorSlot: Send {
    fn sensor_name(&self) -> &'static str;
    fn present_property(&self) -> &'static str;
    fn value_property(&self) -> &'static str;
    fn starts_with_last(&self) -> bool;

    fn wanted(&self) -> bool;
    fn is_claimed(&self) -> bool;
    fn set_claimed(&mut self, claimed: bool);
    fn is_closed(&self) -> bool;
    fn mark_closed(&mut self);
    fn reset_published(&mut self);

    fn publish_value(&mut self, value: OwnedValue) -> Result<Result<(), zbus::Error>, ()>;
    fn publish_none(&mut self) -> Result<(), ()>;
}

struct TypedSensor<R: Reading> {
    wanted: Arc<AtomicBool>,
    events: Sender<R>,
    published: Option<R>,
    claimed: bool,
    closed: bool,
}

impl<R: Reading> SensorSlot for TypedSensor<R> {
    fn sensor_name(&self) -> &'static str {
        R::SENSOR
    }

    fn present_property(&self) -> &'static str {
        R::PRESENT
    }

    fn value_property(&self) -> &'static str {
        R::PROPERTY
    }

    fn starts_with_last(&self) -> bool {
        R::STARTS_WITH_LAST
    }

    fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }

    fn is_claimed(&self) -> bool {
        self.claimed
    }

    fn set_claimed(&mut self, claimed: bool) {
        self.claimed = claimed;
    }

    fn is_closed(&self) -> bool {
        self.closed
    }

    fn mark_closed(&mut self) {
        self.closed = true;
    }

    fn reset_published(&mut self) {
        self.published = None;
    }

    fn publish_value(&mut self, value: OwnedValue) -> Result<Result<(), zbus::Error>, ()> {
        match R::Value::try_from(value) {
            Ok(typed) => {
                let reading = R::read(typed);
                publish(&self.events, &mut self.published, reading).map(Ok)
            }
            Err(error) => Ok(Err(error.into())),
        }
    }

    fn publish_none(&mut self) -> Result<(), ()> {
        publish(&self.events, &mut self.published, R::NONE)
    }
}

async fn monitor(mut slots: Vec<Box<dyn SensorSlot>>, hub: &HubWake) {
    loop {
        if !wait_until_any_wanted(&slots, hub).await {
            return;
        }
        match monitor_bus(&mut slots, hub).await {
            MonitorResult::Closed => return,
            MonitorResult::Disconnected(error) => {
                if !publish_none_all(&mut slots) {
                    return;
                }
                debug!(%error, "system bus is unavailable to sensors");
                future::or(hub.wait_closed(), async {
                    async_io::Timer::after(RECONNECT_DELAY).await;
                })
                .await;
                if hub.is_closed() {
                    return;
                }
            }
        }
    }
}

async fn wait_until_any_wanted(slots: &[Box<dyn SensorSlot>], hub: &HubWake) -> bool {
    loop {
        if hub.is_closed() || !any_open(slots) {
            return false;
        }
        if any_wanted(slots) {
            return true;
        }
        hub.changed.wait().await;
    }
}

fn any_open(slots: &[Box<dyn SensorSlot>]) -> bool {
    slots.iter().any(|slot| !slot.is_closed())
}

fn any_wanted(slots: &[Box<dyn SensorSlot>]) -> bool {
    slots
        .iter()
        .any(|slot| !slot.is_closed() && slot.wanted())
}

fn any_claimed(slots: &[Box<dyn SensorSlot>]) -> bool {
    slots.iter().any(|slot| slot.is_claimed())
}

fn needs_reconcile(slots: &[Box<dyn SensorSlot>]) -> bool {
    slots.iter().any(|slot| {
        let should_claim = !slot.is_closed() && slot.wanted();
        slot.is_claimed() != should_claim
    })
}

fn publish_none_all(slots: &mut [Box<dyn SensorSlot>]) -> bool {
    for slot in slots.iter_mut() {
        if !slot.is_closed() && slot.publish_none().is_err() {
            slot.mark_closed();
        }
    }
    any_open(slots)
}

enum MonitorResult {
    Closed,
    Disconnected(String),
}

enum ServiceResult {
    Closed,
    Idle,
    Disconnected(String),
    Failed(String),
    OwnerChanged { present: bool },
}

enum Wake<C, O> {
    Change(Option<C>),
    Owner(Option<O>),
    Demand,
}

enum OwnerWait<O> {
    Closed,
    Owner(Option<O>),
}

/// Follows all registered sensors for as long as one system bus connection
/// lives. A missing or failed sensor service is never polled: the worker
/// sleeps until steinerd gains a new owner, which also covers a later start.
async fn monitor_bus(slots: &mut [Box<dyn SensorSlot>], hub: &HubWake) -> MonitorResult {
    let connection = match crate::bus::system().await {
        Ok(connection) => connection,
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    let proxy = match zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&connection)
        .destination(SENSOR_SERVICE)
        .and_then(|builder| builder.path(SENSOR_PATH))
        .and_then(|builder| builder.interface(SENSOR_INTERFACE))
        .map(|builder| builder.cache_properties(zbus::proxy::CacheProperties::No))
    {
        Ok(builder) => match builder.build().await {
            Ok(proxy) => proxy,
            Err(error) => return MonitorResult::Disconnected(error.to_string()),
        },
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    let properties_proxy = match zbus::fdo::PropertiesProxy::builder(&connection)
        .destination(SENSOR_SERVICE)
        .and_then(|builder| builder.path(SENSOR_PATH))
        .map(|builder| builder.cache_properties(zbus::proxy::CacheProperties::No))
    {
        Ok(builder) => match builder.build().await {
            Ok(proxy) => proxy,
            Err(error) => return MonitorResult::Disconnected(error.to_string()),
        },
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    // Subscribe before the first claim, so an owner which appears while a
    // claim fails still wakes the worker.
    let mut owners = match proxy.receive_owner_changed().await {
        Ok(owners) => owners,
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    loop {
        if !wait_until_any_wanted(slots, hub).await {
            return MonitorResult::Closed;
        }
        // Discard stale owner notifications that arrived while idle.
        while let Some(event) = future::poll_once(owners.next()).await {
            if event.is_none() {
                return MonitorResult::Disconnected("system bus closed".to_owned());
            }
        }
        let present = match follow_sensors(&proxy, &properties_proxy, &mut owners, slots, hub).await
        {
            ServiceResult::Closed => return MonitorResult::Closed,
            ServiceResult::Idle => continue,
            ServiceResult::Disconnected(error) => return MonitorResult::Disconnected(error),
            ServiceResult::Failed(error) => {
                debug!(%error, "sensor service is unavailable");
                false
            }
            ServiceResult::OwnerChanged { present } => present,
        };
        if !publish_none_all(slots) {
            return MonitorResult::Closed;
        }
        if present {
            continue;
        }
        loop {
            let wake = future::or(
                async {
                    hub.wait_closed().await;
                    OwnerWait::Closed
                },
                async { OwnerWait::Owner(owners.next().await) },
            )
            .await;
            match wake {
                OwnerWait::Closed => return MonitorResult::Closed,
                OwnerWait::Owner(None) => {
                    return MonitorResult::Disconnected("system bus closed".to_owned());
                }
                OwnerWait::Owner(Some(Some(_))) => break,
                OwnerWait::Owner(Some(None)) => {}
            }
        }
    }
}

async fn follow_sensors<O>(
    proxy: &zbus::Proxy<'_>,
    properties_proxy: &zbus::fdo::PropertiesProxy<'_>,
    owners: &mut O,
    slots: &mut [Box<dyn SensorSlot>],
    hub: &HubWake,
) -> ServiceResult
where
    O: futures_lite::Stream<Item = Option<zbus::names::UniqueName<'static>>> + Unpin,
{
    let mut property_changes = match properties_proxy.receive_properties_changed().await {
        Ok(stream) => stream,
        Err(error) => return ServiceResult::Failed(error.to_string()),
    };

    loop {
        if hub.is_closed() || !any_open(slots) {
            release_all(proxy, slots).await;
            return ServiceResult::Closed;
        }
        if let Err(error) = reconcile_claims(proxy, slots).await {
            release_all(proxy, slots).await;
            return ServiceResult::Failed(error);
        }
        if !any_open(slots) {
            release_all(proxy, slots).await;
            return ServiceResult::Closed;
        }
        if !any_claimed(slots) {
            return ServiceResult::Idle;
        }
        if needs_reconcile(slots) {
            continue;
        }

        let sensor = future::race(
            async { Wake::Change(property_changes.next().await) },
            async { Wake::Owner(owners.next().await) },
        );
        let demand_changed = async {
            hub.changed.wait().await;
            Wake::Demand
        };
        match future::or(demand_changed, sensor).await {
            Wake::Demand => continue,
            Wake::Change(Some(signal)) => {
                if let Err(error) = handle_property_signal(proxy, slots, signal).await {
                    release_all(proxy, slots).await;
                    return ServiceResult::Failed(error);
                }
            }
            Wake::Change(None) => {
                release_all(proxy, slots).await;
                return ServiceResult::Failed("sensor signal stream ended".to_owned());
            }
            // A new owner has no claim to release; the bus closing is seen
            // again by the caller's owner stream.
            Wake::Owner(Some(owner)) => {
                clear_claims(slots);
                return ServiceResult::OwnerChanged {
                    present: owner.is_some(),
                };
            }
            Wake::Owner(None) => {
                clear_claims(slots);
                return ServiceResult::Disconnected("system bus closed".to_owned());
            }
        }
    }
}

async fn reconcile_claims(
    proxy: &zbus::Proxy<'_>,
    slots: &mut [Box<dyn SensorSlot>],
) -> Result<(), String> {
    for slot in slots.iter_mut() {
        let should_claim = !slot.is_closed() && slot.wanted();
        if should_claim && !slot.is_claimed() {
            if let Err(error) = proxy.call::<_, _, ()>("Claim", &(slot.sensor_name(),)).await {
                return Err(error.to_string());
            }
            slot.set_claimed(true);
            let present = proxy
                .get_property::<bool>(slot.present_property())
                .await
                .unwrap_or(false);
            if slot.starts_with_last() || !present {
                let published = if present {
                    match proxy
                        .get_property::<OwnedValue>(slot.value_property())
                        .await
                    {
                        Ok(value) => match slot.publish_value(value) {
                            Ok(Ok(())) => Ok(()),
                            Ok(Err(_)) => slot.publish_none(),
                            Err(()) => Err(()),
                        },
                        Err(_) => slot.publish_none(),
                    }
                } else {
                    slot.publish_none()
                };
                if published.is_err() {
                    slot.mark_closed();
                    let _ = proxy
                        .call::<_, _, ()>("Release", &(slot.sensor_name(),))
                        .await;
                    slot.set_claimed(false);
                    continue;
                }
            }
            if present {
                info!(sensor = slot.sensor_name(), "claimed a system sensor");
            }
        } else if !should_claim && slot.is_claimed() {
            let _ = proxy
                .call::<_, _, ()>("Release", &(slot.sensor_name(),))
                .await;
            slot.set_claimed(false);
            // The next claim starts with its own first reading.
            slot.reset_published();
        }
    }
    Ok(())
}

async fn handle_property_signal(
    proxy: &zbus::Proxy<'_>,
    slots: &mut [Box<dyn SensorSlot>],
    signal: zbus::fdo::PropertiesChanged,
) -> Result<(), String> {
    let args = match signal.args() {
        Ok(args) => args,
        Err(error) => {
            debug!(%error, "could not decode sensor property signal");
            return Ok(());
        }
    };
    if args.interface_name.as_str() != SENSOR_INTERFACE {
        return Ok(());
    }
    for slot in slots.iter_mut() {
        if slot.is_closed() || !slot.is_claimed() {
            continue;
        }
        let property = slot.value_property();
        let owned = if let Some(value) = args.changed_properties.get(&property) {
            match OwnedValue::try_from(value) {
                Ok(owned) => Some(owned),
                Err(error) => {
                    warn!(%error, sensor = slot.sensor_name(), "could not read a sensor update");
                    return Err(error.to_string());
                }
            }
        } else if args
            .invalidated_properties
            .iter()
            .any(|name| *name == property)
        {
            match proxy.get_property::<OwnedValue>(property).await {
                Ok(owned) => Some(owned),
                Err(error) => {
                    warn!(%error, sensor = slot.sensor_name(), "could not read a sensor update");
                    return Err(error.to_string());
                }
            }
        } else {
            None
        };
        if let Some(owned) = owned {
            match slot.publish_value(owned) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    warn!(%error, sensor = slot.sensor_name(), "could not read a sensor update");
                    return Err(error.to_string());
                }
                Err(()) => {
                    slot.mark_closed();
                    let _ = proxy
                        .call::<_, _, ()>("Release", &(slot.sensor_name(),))
                        .await;
                    slot.set_claimed(false);
                }
            }
        }
    }
    Ok(())
}

async fn release_all(proxy: &zbus::Proxy<'_>, slots: &mut [Box<dyn SensorSlot>]) {
    for slot in slots.iter_mut() {
        if slot.is_claimed() {
            let _ = proxy
                .call::<_, _, ()>("Release", &(slot.sensor_name(),))
                .await;
            slot.set_claimed(false);
            slot.reset_published();
        }
    }
}

fn clear_claims(slots: &mut [Box<dyn SensorSlot>]) {
    for slot in slots.iter_mut() {
        slot.set_claimed(false);
    }
}

fn publish<R: Reading>(
    events: &Sender<R>,
    published: &mut Option<R>,
    reading: R,
) -> Result<(), ()> {
    if published.is_some_and(|last| last == reading || !reading.differs(last)) {
        return Ok(());
    }
    events.send(reading).map_err(|_| ())?;
    *published = Some(reading);
    Ok(())
}
