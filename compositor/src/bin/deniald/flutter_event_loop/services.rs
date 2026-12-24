//! Workers the Flutter session starts and feeds into the event loop.

use super::*;
use orientation_sensor::Orientation;
use smithay::reexports::calloop::channel::Channel;
use system_sensor::{Reading, SensorHub, SensorWorker, SystemSensor};

pub(super) fn start_notification_server(
    event_loop: &mut EventLoop<'_, RuntimeState>,
) -> Result<Option<NotificationServer>, Box<dyn Error>> {
    let notification_events = Arc::new(Mutex::new(VecDeque::with_capacity(
        NOTIFICATION_EVENT_QUEUE_CAPACITY,
    )));
    let notification_publish_queue = Arc::clone(&notification_events);
    let (notification_sender, notification_source) = channel();
    match NotificationServer::start(move |event, _| {
        let should_wake = {
            let mut queue = notification_publish_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let should_wake = queue.is_empty();
            if queue.len() == NOTIFICATION_EVENT_QUEUE_CAPACITY {
                queue.pop_front();
            }
            queue.push_back(event);
            should_wake
        };
        if should_wake {
            // One calloop message wakes the compositor for the complete
            // coalesced batch; the notification worker never busy-waits.
            let _ = notification_sender.send(());
        }
    }) {
        Ok(server) => {
            let notification_dispatch_queue = Arc::clone(&notification_events);
            event_loop.handle().insert_source(
                notification_source,
                move |event, _, state: &mut RuntimeState| {
                    if let ChannelEvent::Msg(()) = event {
                        let mut queue = notification_dispatch_queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.note_call_notifications(queue.iter());
                        state.play_notification_sounds(queue.iter());
                        state.pending_notification_events.extend(queue.drain(..));
                    }
                },
            )?;
            Ok(Some(server))
        }
        Err(error) => {
            error!(%error, "Denial could not start its notification service");
            Ok(None)
        }
    }
}

/// The device's sensors from steinerd, or iio-sensor-proxy where steinerd is
/// absent, each following what uses it on one shared worker thread.
#[derive(Default)]
pub(super) struct Sensors {
    pub(super) orientation: Option<SystemSensor>,
    pub(super) light: Option<SystemSensor>,
    pub(super) proximity: Option<SystemSensor>,
    _worker: Option<SensorWorker>,
}

pub(super) fn start_sensors(
    event_loop: &mut EventLoop<'_, RuntimeState>,
) -> Result<Sensors, Box<dyn Error>> {
    let mut hub = match SensorHub::new() {
        Ok(hub) => hub,
        Err(error) => {
            warn!(%error, "could not start the sensor worker");
            return Ok(Sensors::default());
        }
    };
    let (orientation, orientation_source) = hub.register(true);
    let (light, light_source) = hub.register(false);
    let (proximity, proximity_source) = hub.register(false);
    let worker = match hub.start() {
        Ok(worker) => worker,
        Err(error) => {
            warn!(%error, "could not start the sensor worker");
            return Ok(Sensors::default());
        }
    };
    insert_sensor_source(
        event_loop,
        orientation_source,
        |state, orientation: Orientation| {
            orientation.update_pending(&mut state.pending_orientation);
            state.wake_orientation.note(orientation);
        },
    )?;
    insert_sensor_source(event_loop, light_source, |state, light| {
        state.automatic_brightness.note(light);
    })?;
    insert_sensor_source(event_loop, proximity_source, |state, near| {
        state.call_proximity.note(near);
    })?;
    Ok(Sensors {
        orientation: Some(orientation),
        light: Some(light),
        proximity: Some(proximity),
        _worker: Some(worker),
    })
}

fn insert_sensor_source<R: Reading>(
    event_loop: &mut EventLoop<'_, RuntimeState>,
    source: Channel<R>,
    note: impl Fn(&mut RuntimeState, R) + 'static,
) -> Result<(), Box<dyn Error>> {
    event_loop.handle().insert_source(
        source,
        move |event, _, state: &mut RuntimeState| {
            if let ChannelEvent::Msg(reading) = event {
                note(state, reading);
            }
        },
    )?;
    Ok(())
}

pub(super) fn start_text_prediction(
    event_loop: &mut EventLoop<'_, RuntimeState>,
) -> Result<Option<text_prediction::TextPredictionService>, Box<dyn Error>> {
    match text_prediction::TextPredictionService::start() {
        Ok((service, source)) => {
            event_loop
                .handle()
                .insert_source(source, |event, _, state: &mut RuntimeState| {
                    if let ChannelEvent::Msg(prediction) = event {
                        state.pending_text_prediction = Some(prediction);
                    }
                })?;
            Ok(Some(service))
        }
        Err(error) => {
            warn!(%error, "could not start the keyboard word suggestions");
            Ok(None)
        }
    }
}
