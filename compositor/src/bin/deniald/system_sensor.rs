//! Low-frequency sensor readings from steinerd: the device's orientation, the
//! light around it and whether something is close to its screen.
//!
//! D-Bus is deliberately isolated on a helper thread per sensor. The
//! compositor receives only changes worth acting on through calloop, so sensor
//! service activation, reconnects and property reads can never delay a render
//! tick.
//!
//! A claim is held only while the sensor is wanted: steinerd then stops it and
//! the DSP stops sending.

use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use futures_lite::{StreamExt, future};
use smithay::reexports::calloop::channel::{Channel, Sender, channel};
use tracing::{debug, info, warn};
use zbus::blocking::Proxy;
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

pub(super) struct SystemSensor {
    demand: Arc<Demand>,
    _worker: JoinHandle<()>,
}

impl SystemSensor {
    /// The sensor stays unclaimed until it is `wanted`, at first or later.
    pub(super) fn start<R: Reading>(wanted: bool) -> Result<(Self, Channel<R>), std::io::Error> {
        let (events, source) = channel();
        let demand = Arc::new(Demand {
            wanted: AtomicBool::new(wanted),
            changed: crate::wakeup::Wakeup::new()?,
        });
        let worker_demand = Arc::clone(&demand);
        let worker = thread::Builder::new()
            .name(format!("denial-{}", R::SENSOR))
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker(R::SENSOR);
                monitor(events, &worker_demand);
            })?;
        Ok((
            Self {
                demand,
                _worker: worker,
            },
            source,
        ))
    }

    /// Claims the sensor, or releases it. The last reading stays applied
    /// while the claim is released.
    pub(super) fn set_wanted(&self, wanted: bool) {
        if self.demand.wanted.swap(wanted, Ordering::AcqRel) != wanted {
            self.demand.changed.wake();
        }
    }
}

struct Demand {
    wanted: AtomicBool,
    changed: crate::wakeup::Wakeup,
}

impl Demand {
    fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }

    fn wait_until_wanted(&self) {
        while !self.wanted() {
            future::block_on(self.changed.wait());
        }
    }
}

fn monitor<R: Reading>(events: Sender<R>, demand: &Demand) {
    let mut published = None;
    loop {
        demand.wait_until_wanted();
        match monitor_bus(&events, &mut published, demand) {
            MonitorResult::Closed => return,
            MonitorResult::Disconnected(error) => {
                if publish(&events, &mut published, R::NONE).is_err() {
                    return;
                }
                debug!(%error, "system bus is unavailable to a sensor");
                thread::sleep(RECONNECT_DELAY);
            }
        }
    }
}

enum MonitorResult {
    Closed,
    Disconnected(String),
}

enum SensorResult {
    Closed,
    Failed(String),
    OwnerChanged { present: bool },
    Unwanted,
}

enum Wake<C, O> {
    Change(Option<C>),
    Owner(Option<O>),
    Demand,
}

/// Follows the sensor for as long as one system bus connection lives. A
/// missing or failed sensor service is never polled: the worker sleeps until
/// steinerd gains a new owner, which also covers a later start.
fn monitor_bus<R: Reading>(
    events: &Sender<R>,
    published: &mut Option<R>,
    demand: &Demand,
) -> MonitorResult {
    let connection = match crate::bus::blocking_system() {
        Ok(connection) => connection,
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    let proxy = match Proxy::new(&connection, SENSOR_SERVICE, SENSOR_PATH, SENSOR_INTERFACE) {
        Ok(proxy) => proxy,
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    // Subscribe before the first claim, so an owner which appears while a
    // claim fails still wakes the worker.
    let mut owners = match future::block_on(proxy.inner().receive_owner_changed()) {
        Ok(owners) => owners,
        Err(error) => return MonitorResult::Disconnected(error.to_string()),
    };
    loop {
        demand.wait_until_wanted();
        let present = match follow_sensor(&proxy, &mut owners, events, published, demand) {
            SensorResult::Closed => return MonitorResult::Closed,
            SensorResult::Unwanted => {
                // The next claim starts with its own first reading.
                *published = None;
                continue;
            }
            SensorResult::Failed(error) => {
                debug!(%error, sensor = R::SENSOR, "sensor service is unavailable");
                false
            }
            SensorResult::OwnerChanged { present } => present,
        };
        if publish(events, published, R::NONE).is_err() {
            return MonitorResult::Closed;
        }
        if present {
            continue;
        }
        loop {
            match future::block_on(owners.next()) {
                None => return MonitorResult::Disconnected("system bus closed".to_owned()),
                Some(Some(_)) => break,
                Some(None) => {}
            }
        }
    }
}

fn follow_sensor<R: Reading, O>(
    proxy: &Proxy<'_>,
    owners: &mut O,
    events: &Sender<R>,
    published: &mut Option<R>,
    demand: &Demand,
) -> SensorResult
where
    O: futures_lite::Stream<Item = Option<zbus::names::UniqueName<'static>>> + Unpin,
{
    let mut changes = future::block_on(
        proxy
            .inner()
            .receive_property_changed::<R::Value>(R::PROPERTY),
    );
    if let Err(error) = proxy.call::<_, _, ()>("Claim", &(R::SENSOR,)) {
        return SensorResult::Failed(error.to_string());
    }

    let present = proxy.get_property::<bool>(R::PRESENT).unwrap_or(false);
    if R::STARTS_WITH_LAST || !present {
        let initial = if present {
            proxy
                .get_property::<R::Value>(R::PROPERTY)
                .map_or(R::NONE, R::read)
        } else {
            R::NONE
        };
        if publish(events, published, initial).is_err() {
            drop(changes);
            let _ = proxy.call::<_, _, ()>("Release", &(R::SENSOR,));
            return SensorResult::Closed;
        }
    }
    if present {
        info!(sensor = R::SENSOR, "claimed a system sensor");
    }

    let result = loop {
        let sensor = future::race(async { Wake::Change(changes.next().await) }, async {
            Wake::Owner(owners.next().await)
        });
        let demand_changed = async {
            demand.changed.wait().await;
            Wake::Demand
        };
        let wake = future::block_on(future::or(demand_changed, sensor));
        let change = match wake {
            Wake::Demand if demand.wanted() => continue,
            Wake::Demand => break SensorResult::Unwanted,
            Wake::Change(Some(change)) => change,
            Wake::Change(None) => {
                break SensorResult::Failed("sensor signal stream ended".to_owned());
            }
            // A new owner has no claim to release; the bus closing is seen
            // again by the caller's owner stream.
            Wake::Owner(Some(owner)) => {
                return SensorResult::OwnerChanged {
                    present: owner.is_some(),
                };
            }
            Wake::Owner(None) => return SensorResult::Failed("system bus closed".to_owned()),
        };
        let reading = match future::block_on(change.get()) {
            Ok(value) => R::read(value),
            Err(error) => {
                warn!(%error, sensor = R::SENSOR, "could not read a sensor update");
                break SensorResult::Failed(error.to_string());
            }
        };
        if publish(events, published, reading).is_err() {
            break SensorResult::Closed;
        }
    };
    drop(changes);
    let _ = proxy.call::<_, _, ()>("Release", &(R::SENSOR,));
    result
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
