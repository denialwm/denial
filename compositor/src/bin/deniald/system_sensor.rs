//! Low-frequency sensor readings from steinerd: the device's orientation, the
//! light around it and whether something is close to its screen. Where
//! steinerd is absent, iio-sensor-proxy stands in for it.
//!
//! D-Bus is deliberately isolated on a single shared sensor worker thread. The
//! compositor receives only changes worth acting on through calloop, so sensor
//! service activation, reconnects and property reads can never delay a render
//! tick.
//!
//! A claim is held only while the sensor is wanted: the service then stops it
//! and the DSP stops sending.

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

const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// The services that read sensors, steinerd first.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Service {
    Steinerd,
    SensorProxy,
}

impl Service {
    const ALL: [Self; 2] = [Self::Steinerd, Self::SensorProxy];

    const fn destination(self) -> &'static str {
        match self {
            Self::Steinerd => "org.steinerd",
            Self::SensorProxy => "net.hadess.SensorProxy",
        }
    }

    const fn path(self) -> &'static str {
        match self {
            Self::Steinerd => "/org/steinerd",
            Self::SensorProxy => "/net/hadess/SensorProxy",
        }
    }

    const fn interface(self) -> &'static str {
        match self {
            Self::Steinerd => "org.steinerd.Sensors1",
            Self::SensorProxy => "net.hadess.SensorProxy",
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Steinerd => "steinerd",
            Self::SensorProxy => "iio-sensor-proxy",
        }
    }
}

/// The same sensor under iio-sensor-proxy.
pub(super) struct ProxySensor {
    pub(super) claim: &'static str,
    pub(super) release: &'static str,
    pub(super) present: &'static str,
    pub(super) property: &'static str,
    /// A property that must hold this value for the readings to mean what
    /// steinerd's do.
    pub(super) requires: Option<(&'static str, &'static str)>,
}

/// How one sensor is claimed, released and read under one service.
#[derive(Clone, Copy)]
struct SensorCalls {
    claim: &'static str,
    release: &'static str,
    /// steinerd names the sensor in a claim; iio-sensor-proxy has methods
    /// for each.
    argument: Option<&'static str>,
    present: &'static str,
    property: &'static str,
    requires: Option<(&'static str, &'static str)>,
    starts_with_last: bool,
}

/// What one of steinerd's sensors reads.
pub(super) trait Reading: Copy + Debug + PartialEq + Send + 'static {
    /// The sensor's name in a claim.
    const SENSOR: &'static str;
    /// The property that says whether the device has it.
    const PRESENT: &'static str;
    /// The property that holds the reading.
    const PROPERTY: &'static str;
    /// The same sensor where iio-sensor-proxy stands in for steinerd. Its
    /// value has the type `Value` too.
    const PROXY: ProxySensor;
    /// Stands where there is no sensor or no service.
    const NONE: Self;
    /// Whether a steinerd claim starts with the reading the last one ended
    /// on. An iio-sensor-proxy claim returns after the sensor's first
    /// reading, so it always starts with the one it reads then.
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
    /// while the claim is released. True when this starts a claim.
    pub(super) fn set_wanted(&self, wanted: bool) -> bool {
        let changed = self.wanted.swap(wanted, Ordering::AcqRel) != wanted;
        if changed {
            self.hub.changed.wake();
        }
        changed && wanted
    }
}

/// Collects sensors to run on a single shared OS thread and wakeup FD.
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
            unreadable: false,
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
    fn calls(&self, service: Service) -> SensorCalls;

    fn wanted(&self) -> bool;
    fn is_claimed(&self) -> bool;
    /// Claimed or released. A release also forgets that the readings could
    /// not be used.
    fn set_claimed(&mut self, claimed: bool);
    /// Claimed, but its readings mean something else and are never sent;
    /// the service was told to release it.
    fn is_unreadable(&self) -> bool;
    fn set_unreadable(&mut self);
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
    unreadable: bool,
    closed: bool,
}

impl<R: Reading> SensorSlot for TypedSensor<R> {
    fn sensor_name(&self) -> &'static str {
        R::SENSOR
    }

    fn calls(&self, service: Service) -> SensorCalls {
        sensor_calls::<R>(service)
    }

    fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }

    fn is_claimed(&self) -> bool {
        self.claimed
    }

    fn set_claimed(&mut self, claimed: bool) {
        self.claimed = claimed;
        if !claimed {
            self.unreadable = false;
        }
    }

    fn is_unreadable(&self) -> bool {
        self.unreadable
    }

    fn set_unreadable(&mut self) {
        self.unreadable = true;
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

fn sensor_calls<R: Reading>(service: Service) -> SensorCalls {
    match service {
        Service::Steinerd => SensorCalls {
            claim: "Claim",
            release: "Release",
            argument: Some(R::SENSOR),
            present: R::PRESENT,
            property: R::PROPERTY,
            requires: None,
            starts_with_last: R::STARTS_WITH_LAST,
        },
        Service::SensorProxy => SensorCalls {
            claim: R::PROXY.claim,
            release: R::PROXY.release,
            argument: None,
            present: R::PROXY.present,
            property: R::PROXY.property,
            requires: R::PROXY.requires,
            starts_with_last: true,
        },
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
    slots.iter().any(|slot| !slot.is_closed() && slot.wanted())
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
    /// The service followed gained or lost an owner, or a service before it
    /// gained one: choose again.
    OwnerChanged,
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

/// One sensor service's method and property proxies.
struct ServiceProxies<'a> {
    service: Service,
    proxy: zbus::Proxy<'a>,
    properties: zbus::fdo::PropertiesProxy<'a>,
}

impl<'a> ServiceProxies<'a> {
    async fn new(connection: &zbus::Connection, service: Service) -> zbus::Result<Self> {
        let proxy = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(connection)
            .destination(service.destination())?
            .path(service.path())?
            .interface(service.interface())?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        let properties = zbus::fdo::PropertiesProxy::builder(connection)
            .destination(service.destination())?
            .path(service.path())?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        Ok(Self {
            service,
            proxy,
            properties,
        })
    }

    async fn call(&self, method: &str, argument: Option<&str>) -> zbus::Result<()> {
        match argument {
            Some(sensor) => self.proxy.call::<_, _, ()>(method, &(sensor,)).await,
            None => self.proxy.call::<_, _, ()>(method, &()).await,
        }
    }

    async fn release(&self, slot: &mut dyn SensorSlot) {
        let calls = slot.calls(self.service);
        let _ = self.call(calls.release, calls.argument).await;
        slot.set_claimed(false);
    }
}

/// Follows all registered sensors for as long as one system bus connection
/// lives, through steinerd, or iio-sensor-proxy where steinerd does not
/// answer. A missing or failed sensor service is never polled: the worker
/// sleeps until one of them gains a new owner, which also covers a later
/// start, and steinerd takes over from iio-sensor-proxy when it starts.
async fn monitor_bus(slots: &mut [Box<dyn SensorSlot>], hub: &HubWake) -> MonitorResult {
    match crate::bus::system().await {
        Ok(connection) => follow_bus(&connection, slots, hub).await,
        Err(error) => MonitorResult::Disconnected(error.to_string()),
    }
}

async fn follow_bus(
    connection: &zbus::Connection,
    slots: &mut [Box<dyn SensorSlot>],
    hub: &HubWake,
) -> MonitorResult {
    let mut services = Vec::with_capacity(Service::ALL.len());
    for service in Service::ALL {
        match ServiceProxies::new(connection, service).await {
            Ok(proxies) => services.push(proxies),
            Err(error) => return MonitorResult::Disconnected(error.to_string()),
        }
    }
    // Subscribe before the first claim, so an owner which appears while a
    // claim fails still wakes the worker.
    let steinerd_owners = match services[0].proxy.receive_owner_changed().await {
        Ok(owners) => owners,
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    let proxy_owners = match services[1].proxy.receive_owner_changed().await {
        Ok(owners) => owners,
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    let mut owners = steinerd_owners
        .map(|owner| (Service::Steinerd, owner))
        .or(proxy_owners.map(|owner| (Service::SensorProxy, owner)));
    'choose: loop {
        if !wait_until_any_wanted(slots, hub).await {
            return MonitorResult::Closed;
        }
        // Discard stale owner notifications that arrived while idle.
        while let Some(event) = future::poll_once(owners.next()).await {
            if event.is_none() {
                return MonitorResult::Disconnected("system bus closed".to_owned());
            }
        }
        for proxies in &services {
            match follow_sensors(proxies, &mut owners, slots, hub).await {
                ServiceResult::Closed => return MonitorResult::Closed,
                ServiceResult::Idle => continue 'choose,
                ServiceResult::Disconnected(error) => return MonitorResult::Disconnected(error),
                ServiceResult::Failed(error) => {
                    debug!(%error, service = proxies.service.name(), "sensor service is unavailable");
                }
                ServiceResult::OwnerChanged => {
                    if !publish_none_all(slots) {
                        return MonitorResult::Closed;
                    }
                    continue 'choose;
                }
            }
            if !publish_none_all(slots) {
                return MonitorResult::Closed;
            }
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
                OwnerWait::Owner(Some((_, Some(_)))) => continue 'choose,
                OwnerWait::Owner(Some((_, None))) => {}
            }
        }
    }
}

async fn follow_sensors<O>(
    proxies: &ServiceProxies<'_>,
    owners: &mut O,
    slots: &mut [Box<dyn SensorSlot>],
    hub: &HubWake,
) -> ServiceResult
where
    O: futures_lite::Stream<Item = (Service, Option<zbus::names::UniqueName<'static>>)> + Unpin,
{
    let mut property_changes = match proxies.properties.receive_properties_changed().await {
        Ok(stream) => stream,
        Err(error) => return ServiceResult::Failed(error.to_string()),
    };

    loop {
        if hub.is_closed() || !any_open(slots) {
            release_all(proxies, slots).await;
            return ServiceResult::Closed;
        }
        if let Err(error) = reconcile_claims(proxies, slots).await {
            release_all(proxies, slots).await;
            return ServiceResult::Failed(error);
        }
        if !any_open(slots) {
            release_all(proxies, slots).await;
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
                if let Err(error) = handle_property_signal(proxies, slots, signal).await {
                    release_all(proxies, slots).await;
                    return ServiceResult::Failed(error);
                }
            }
            Wake::Change(None) => {
                release_all(proxies, slots).await;
                return ServiceResult::Failed("sensor signal stream ended".to_owned());
            }
            // A new owner has no claim to release; the bus closing is seen
            // again by the caller's owner stream.
            Wake::Owner(Some((service, _))) if service == proxies.service => {
                clear_claims(slots);
                return ServiceResult::OwnerChanged;
            }
            Wake::Owner(Some((service, Some(_)))) if service < proxies.service => {
                info!(
                    from = proxies.service.name(),
                    to = service.name(),
                    "sensor service started; moving the sensors to it"
                );
                release_all(proxies, slots).await;
                return ServiceResult::OwnerChanged;
            }
            Wake::Owner(Some(_)) => {}
            Wake::Owner(None) => {
                clear_claims(slots);
                return ServiceResult::Disconnected("system bus closed".to_owned());
            }
        }
    }
}

async fn reconcile_claims(
    proxies: &ServiceProxies<'_>,
    slots: &mut [Box<dyn SensorSlot>],
) -> Result<(), String> {
    let proxy = &proxies.proxy;
    for slot in slots.iter_mut() {
        let calls = slot.calls(proxies.service);
        let should_claim = !slot.is_closed() && slot.wanted();
        if should_claim && !slot.is_claimed() {
            if let Err(error) = proxies.call(calls.claim, calls.argument).await {
                return Err(error.to_string());
            }
            slot.set_claimed(true);
            let mut present = proxy
                .get_property::<bool>(calls.present)
                .await
                .unwrap_or(false);
            if present && let Some((property, expected)) = calls.requires {
                let value = proxy.get_property::<String>(property).await;
                if value.as_deref() != Ok(expected) {
                    debug!(
                        sensor = slot.sensor_name(),
                        service = proxies.service.name(),
                        property,
                        "sensor readings are not usable"
                    );
                    // The service stops the sensor; the claim stays held
                    // here so it is not made again until the next release.
                    let _ = proxies.call(calls.release, calls.argument).await;
                    slot.set_unreadable();
                    present = false;
                }
            }
            if calls.starts_with_last || !present {
                let published = if present {
                    match proxy.get_property::<OwnedValue>(calls.property).await {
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
                    proxies.release(slot.as_mut()).await;
                    continue;
                }
            }
            if present {
                info!(
                    sensor = slot.sensor_name(),
                    service = proxies.service.name(),
                    "claimed a system sensor"
                );
            }
        } else if !should_claim && slot.is_claimed() {
            proxies.release(slot.as_mut()).await;
            // The next claim starts with its own first reading.
            slot.reset_published();
        }
    }
    Ok(())
}

async fn handle_property_signal(
    proxies: &ServiceProxies<'_>,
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
    if args.interface_name.as_str() != proxies.service.interface() {
        return Ok(());
    }
    for slot in slots.iter_mut() {
        if slot.is_closed() || !slot.is_claimed() || slot.is_unreadable() {
            continue;
        }
        let property = slot.calls(proxies.service).property;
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
            match proxies.proxy.get_property::<OwnedValue>(property).await {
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
                    proxies.release(slot.as_mut()).await;
                }
            }
        }
    }
    Ok(())
}

async fn release_all(proxies: &ServiceProxies<'_>, slots: &mut [Box<dyn SensorSlot>]) {
    for slot in slots.iter_mut() {
        if slot.is_claimed() {
            proxies.release(slot.as_mut()).await;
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Instant;

    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::calloop::channel::Event;

    use super::*;
    use crate::automatic_brightness::Light;
    use crate::orientation_sensor::Orientation;

    type Log = Arc<Mutex<Vec<&'static str>>>;

    struct Steinerd {
        log: Log,
        orientation: String,
    }

    #[zbus::interface(name = "org.steinerd.Sensors1")]
    impl Steinerd {
        fn claim(&self, sensor: String) {
            self.log.lock().unwrap().push(match sensor.as_str() {
                "orientation" => "steinerd claim orientation",
                _ => "steinerd claim other",
            });
        }
        fn release(&self, sensor: String) {
            self.log.lock().unwrap().push(match sensor.as_str() {
                "orientation" => "steinerd release orientation",
                _ => "steinerd release other",
            });
        }
        #[zbus(property)]
        fn has_orientation(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn orientation(&self) -> String {
            self.orientation.clone()
        }
        #[zbus(property)]
        fn has_light(&self) -> bool {
            false
        }
    }

    struct SensorProxy {
        log: Log,
        orientation: String,
        level: f64,
    }

    #[zbus::interface(name = "net.hadess.SensorProxy")]
    impl SensorProxy {
        fn claim_accelerometer(&self) {
            self.log.lock().unwrap().push("proxy claim accelerometer");
        }
        fn release_accelerometer(&self) {
            self.log.lock().unwrap().push("proxy release accelerometer");
        }
        fn claim_light(&self) {
            self.log.lock().unwrap().push("proxy claim light");
        }
        fn release_light(&self) {
            self.log.lock().unwrap().push("proxy release light");
        }
        #[zbus(property)]
        fn has_accelerometer(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn accelerometer_orientation(&self) -> String {
            self.orientation.clone()
        }
        #[zbus(property)]
        fn has_ambient_light(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn light_level_unit(&self) -> String {
            "vendor".to_owned()
        }
        #[zbus(property)]
        fn light_level(&self) -> f64 {
            self.level
        }
    }

    #[derive(Default)]
    struct Received {
        orientations: Vec<Orientation>,
        lights: Vec<Light>,
    }

    fn count(log: &Log, entry: &str) -> usize {
        log.lock().unwrap().iter().filter(|e| **e == entry).count()
    }

    #[test]
    fn iio_sensor_proxy_stands_in_while_steinerd_is_absent() {
        // compositor-test runs the bus services on a private session bus.
        if std::env::var_os("DENIAL_SENSOR_TEST_BUS").is_none() {
            return;
        }
        let log = Log::default();
        let proxy_service = zbus::blocking::connection::Builder::session()
            .unwrap()
            .serve_at(
                "/net/hadess/SensorProxy",
                SensorProxy {
                    log: Arc::clone(&log),
                    orientation: "normal".to_owned(),
                    level: 300.0,
                },
            )
            .unwrap()
            .name("net.hadess.SensorProxy")
            .unwrap()
            .build()
            .unwrap();
        let proxy_object = proxy_service
            .object_server()
            .interface::<_, SensorProxy>("/net/hadess/SensorProxy")
            .unwrap();

        let mut hub = SensorHub::new().unwrap();
        let (orientation, orientation_source) = hub.register::<Orientation>(true);
        let (light, light_source) = hub.register::<Light>(true);
        let SensorHub { hub: wake, slots } = hub;
        let worker_wake = Arc::clone(&wake);
        let worker = thread::spawn(move || {
            let mut slots = slots;
            future::block_on(async {
                let connection = zbus::Connection::session().await.unwrap();
                matches!(
                    follow_bus(&connection, &mut slots, &worker_wake).await,
                    MonitorResult::Closed
                )
            })
        });

        let mut event_loop = EventLoop::<Received>::try_new().unwrap();
        let handle = event_loop.handle();
        handle
            .insert_source(orientation_source, |event, _, received| {
                if let Event::Msg(reading) = event {
                    received.orientations.push(reading);
                }
            })
            .unwrap();
        handle
            .insert_source(light_source, |event, _, received| {
                if let Event::Msg(reading) = event {
                    received.lights.push(reading);
                }
            })
            .unwrap();
        let mut received = Received::default();
        let mut until = |what: &str, done: &dyn Fn(&Received) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done(&received) {
                assert!(Instant::now() < deadline, "timed out: {what}");
                event_loop
                    .dispatch(Duration::from_millis(20), &mut received)
                    .unwrap();
            }
        };
        let last_is = |want: Orientation| move |r: &Received| r.orientations.last() == Some(&want);

        // steinerd is absent: iio-sensor-proxy reads, but its vendor units
        // never reach automatic brightness.
        until("proxy claims", &|r: &Received| {
            r.orientations.last() == Some(&Orientation::Normal)
                && count(&log, "proxy release light") == 1
        });
        assert_eq!(count(&log, "proxy claim accelerometer"), 1);
        // Vendor units: the sensor is let go at once.
        assert_eq!(count(&log, "proxy release light"), 1);
        let emit = |level: f64, orientation: &str| {
            {
                let mut fake = proxy_object.get_mut();
                fake.level = level;
                fake.orientation = orientation.to_owned();
            }
            future::block_on(async {
                let fake = proxy_object.get();
                let emitter = proxy_object.signal_emitter();
                fake.light_level_changed(emitter).await.unwrap();
                fake.accelerometer_orientation_changed(emitter)
                    .await
                    .unwrap();
            });
        };
        emit(900.0, "left-up");
        until("proxy change", &last_is(Orientation::LeftUp));

        // steinerd takes over when it starts.
        let steinerd = zbus::blocking::connection::Builder::session()
            .unwrap()
            .serve_at(
                "/org/steinerd",
                Steinerd {
                    log: Arc::clone(&log),
                    orientation: "right-up".to_owned(),
                },
            )
            .unwrap()
            .name("org.steinerd")
            .unwrap()
            .build()
            .unwrap();
        until("steinerd orientation", &last_is(Orientation::RightUp));
        assert_eq!(count(&log, "proxy release accelerometer"), 1);
        assert_eq!(count(&log, "proxy release light"), 2);
        assert_eq!(count(&log, "steinerd claim orientation"), 1);

        // iio-sensor-proxy stands in again when steinerd goes.
        steinerd.release_name("org.steinerd").unwrap();
        // The light sensor is claimed after the orientation is read; unwanted
        // before that, it would never be claimed, nor released.
        until("proxy again", &|r: &Received| {
            r.orientations.last() == Some(&Orientation::LeftUp)
                && count(&log, "proxy release light") == 3
        });
        assert_eq!(count(&log, "proxy claim accelerometer"), 2);

        orientation.set_wanted(false);
        light.set_wanted(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while count(&log, "proxy release accelerometer") < 2
            || count(&log, "proxy release light") < 4
        {
            assert!(Instant::now() < deadline, "timed out: release");
            thread::sleep(Duration::from_millis(20));
        }
        wake.close();
        assert!(worker.join().unwrap());

        event_loop.dispatch(Duration::ZERO, &mut received).unwrap();
        assert!(!received.lights.is_empty());
        assert!(received.lights.iter().all(|light| *light == Light::NONE));
    }
}
