use super::raised_output::RaisedOutput;
use super::*;

#[repr(C)]
struct PaThreadedMainloop {
    _private: [u8; 0],
}

#[repr(C)]
struct PaMainloopApi {
    _private: [u8; 0],
}

#[repr(C)]
struct PaContext {
    _private: [u8; 0],
}

#[repr(C)]
struct PaOperation {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PaChannelMap {
    channels: u8,
    map: [c_int; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PaCVolume {
    channels: u8,
    values: [u32; 32],
}

#[repr(C)]
struct PaServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: PaSampleSpec,
    default_sink_name: *const c_char,
    default_source_name: *const c_char,
    cookie: u32,
    channel_map: PaChannelMap,
}

#[repr(C)]
struct PaSinkInfoPrefix {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    owner_module: u32,
    volume: PaCVolume,
    mute: c_int,
    monitor_source: u32,
    monitor_source_name: *const c_char,
    latency: u64,
    driver: *const c_char,
    flags: c_int,
    proplist: *mut PaProplist,
    configured_latency: u64,
    base_volume: u32,
    state: c_int,
    n_volume_steps: u32,
    card: u32,
    n_ports: u32,
    ports: *mut *mut PaSinkPortInfo,
    active_port: *mut PaSinkPortInfo,
}

#[repr(C)]
struct PaSinkPortInfo {
    name: *const c_char,
    description: *const c_char,
    priority: u32,
    available: c_int,
}

#[repr(C)]
struct PaProplist {
    _private: [u8; 0],
}

#[repr(C)]
struct PaSinkInputInfoPrefix {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    client: u32,
    sink: u32,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    volume: PaCVolume,
    buffer_usec: u64,
    sink_usec: u64,
    resample_method: *const c_char,
    driver: *const c_char,
    mute: c_int,
    proplist: *mut PaProplist,
    corked: c_int,
}

#[repr(C)]
struct PaSourceOutputInfoPrefix {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    client: u32,
    source: u32,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    buffer_usec: u64,
    source_usec: u64,
    resample_method: *const c_char,
    driver: *const c_char,
    proplist: *mut PaProplist,
    corked: c_int,
    volume: PaCVolume,
    mute: c_int,
}

#[repr(C)]
struct PaClientInfo {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    driver: *const c_char,
    proplist: *mut PaProplist,
}

type ClientInfoCallback =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaClientInfo, c_int, *mut c_void)>;
type ContextStateCallback = Option<unsafe extern "C" fn(*mut PaContext, *mut c_void)>;
type ServerInfoCallback =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaServerInfo, *mut c_void)>;
type SinkInfoCallback =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaSinkInfoPrefix, c_int, *mut c_void)>;
type SinkInputInfoCallback =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaSinkInputInfoPrefix, c_int, *mut c_void)>;
type SourceOutputInfoCallback = Option<
    unsafe extern "C" fn(*mut PaContext, *const PaSourceOutputInfoPrefix, c_int, *mut c_void),
>;
type SuccessCallback = Option<unsafe extern "C" fn(*mut PaContext, c_int, *mut c_void)>;
type SubscriptionCallback = Option<unsafe extern "C" fn(*mut PaContext, u32, u32, *mut c_void)>;

struct PulseApi {
    _library: Library,
    mainloop_new: unsafe extern "C" fn() -> *mut PaThreadedMainloop,
    mainloop_free: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_start: unsafe extern "C" fn(*mut PaThreadedMainloop) -> c_int,
    mainloop_stop: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_lock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_unlock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_wait: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    mainloop_get_api: unsafe extern "C" fn(*mut PaThreadedMainloop) -> *mut PaMainloopApi,
    context_new: unsafe extern "C" fn(*mut PaMainloopApi, *const c_char) -> *mut PaContext,
    context_unref: unsafe extern "C" fn(*mut PaContext),
    context_connect:
        unsafe extern "C" fn(*mut PaContext, *const c_char, u32, *const c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut PaContext),
    context_get_state: unsafe extern "C" fn(*const PaContext) -> c_int,
    context_set_state_callback:
        unsafe extern "C" fn(*mut PaContext, ContextStateCallback, *mut c_void),
    context_set_subscribe_callback:
        unsafe extern "C" fn(*mut PaContext, SubscriptionCallback, *mut c_void),
    context_subscribe:
        unsafe extern "C" fn(*mut PaContext, u32, SuccessCallback, *mut c_void) -> *mut PaOperation,
    context_get_server_info:
        unsafe extern "C" fn(*mut PaContext, ServerInfoCallback, *mut c_void) -> *mut PaOperation,
    context_get_sink_info_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        SinkInfoCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_get_sink_info_list:
        unsafe extern "C" fn(*mut PaContext, SinkInfoCallback, *mut c_void) -> *mut PaOperation,
    context_set_default_sink: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_sink_volume_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        *const PaCVolume,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_sink_mute_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        c_int,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_get_sink_input_info_list: unsafe extern "C" fn(
        *mut PaContext,
        SinkInputInfoCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_get_sink_input_info: unsafe extern "C" fn(
        *mut PaContext,
        u32,
        SinkInputInfoCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_sink_input_volume: unsafe extern "C" fn(
        *mut PaContext,
        u32,
        *const PaCVolume,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_sink_input_mute: unsafe extern "C" fn(
        *mut PaContext,
        u32,
        c_int,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_move_sink_input_by_name: unsafe extern "C" fn(
        *mut PaContext,
        u32,
        *const c_char,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    /// A source record has the same layout as a sink record: its
    /// `monitor_source` is the output the source listens to.
    context_get_source_info_list:
        unsafe extern "C" fn(*mut PaContext, SinkInfoCallback, *mut c_void) -> *mut PaOperation,
    context_get_source_output_info_list: unsafe extern "C" fn(
        *mut PaContext,
        SourceOutputInfoCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_default_source: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_source_volume_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        *const PaCVolume,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_source_mute_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        c_int,
        SuccessCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    context_get_client_info: unsafe extern "C" fn(
        *mut PaContext,
        u32,
        ClientInfoCallback,
        *mut c_void,
    ) -> *mut PaOperation,
    operation_cancel: unsafe extern "C" fn(*mut PaOperation),
    operation_get_state: unsafe extern "C" fn(*const PaOperation) -> c_int,
    operation_unref: unsafe extern "C" fn(*mut PaOperation),
    cvolume_avg: unsafe extern "C" fn(*const PaCVolume) -> u32,
    cvolume_set: unsafe extern "C" fn(*mut PaCVolume, u32, u32) -> *mut PaCVolume,
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
}

impl PulseApi {
    fn load() -> Result<Self, String> {
        // SAFETY: the library name is fixed and every copied symbol remains
        // valid because the Library is retained by PulseApi for its lifetime.
        unsafe {
            let library = Library::new("libpulse.so.0")
                .map_err(|error| format!("could not load libpulse.so.0: {error}"))?;
            macro_rules! symbol {
                ($name:literal) => {
                    *library
                        .get(concat!($name, "\0").as_bytes())
                        .map_err(|error| format!("missing libpulse symbol {}: {error}", $name))?
                };
            }
            Ok(Self {
                mainloop_new: symbol!("pa_threaded_mainloop_new"),
                mainloop_free: symbol!("pa_threaded_mainloop_free"),
                mainloop_start: symbol!("pa_threaded_mainloop_start"),
                mainloop_stop: symbol!("pa_threaded_mainloop_stop"),
                mainloop_lock: symbol!("pa_threaded_mainloop_lock"),
                mainloop_unlock: symbol!("pa_threaded_mainloop_unlock"),
                mainloop_wait: symbol!("pa_threaded_mainloop_wait"),
                mainloop_signal: symbol!("pa_threaded_mainloop_signal"),
                mainloop_get_api: symbol!("pa_threaded_mainloop_get_api"),
                context_new: symbol!("pa_context_new"),
                context_unref: symbol!("pa_context_unref"),
                context_connect: symbol!("pa_context_connect"),
                context_disconnect: symbol!("pa_context_disconnect"),
                context_get_state: symbol!("pa_context_get_state"),
                context_set_state_callback: symbol!("pa_context_set_state_callback"),
                context_set_subscribe_callback: symbol!("pa_context_set_subscribe_callback"),
                context_subscribe: symbol!("pa_context_subscribe"),
                context_get_server_info: symbol!("pa_context_get_server_info"),
                context_get_sink_info_by_name: symbol!("pa_context_get_sink_info_by_name"),
                context_get_sink_info_list: symbol!("pa_context_get_sink_info_list"),
                context_set_default_sink: symbol!("pa_context_set_default_sink"),
                context_set_sink_volume_by_name: symbol!("pa_context_set_sink_volume_by_name"),
                context_set_sink_mute_by_name: symbol!("pa_context_set_sink_mute_by_name"),
                context_get_sink_input_info_list: symbol!("pa_context_get_sink_input_info_list"),
                context_get_sink_input_info: symbol!("pa_context_get_sink_input_info"),
                context_set_sink_input_volume: symbol!("pa_context_set_sink_input_volume"),
                context_set_sink_input_mute: symbol!("pa_context_set_sink_input_mute"),
                context_move_sink_input_by_name: symbol!("pa_context_move_sink_input_by_name"),
                context_get_source_info_list: symbol!("pa_context_get_source_info_list"),
                context_get_source_output_info_list: symbol!(
                    "pa_context_get_source_output_info_list"
                ),
                context_set_default_source: symbol!("pa_context_set_default_source"),
                context_set_source_volume_by_name: symbol!("pa_context_set_source_volume_by_name"),
                context_set_source_mute_by_name: symbol!("pa_context_set_source_mute_by_name"),
                context_get_client_info: symbol!("pa_context_get_client_info"),
                operation_cancel: symbol!("pa_operation_cancel"),
                operation_get_state: symbol!("pa_operation_get_state"),
                operation_unref: symbol!("pa_operation_unref"),
                cvolume_avg: symbol!("pa_cvolume_avg"),
                cvolume_set: symbol!("pa_cvolume_set"),
                proplist_gets: symbol!("pa_proplist_gets"),
                _library: library,
            })
        }
    }
}

struct PulseSignal {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
}

struct PulseSubscription {
    commands: SyncSender<AudioCommand>,
}

const PA_SUBSCRIPTION_MASK_SINK: u32 = 1 << 0;
const PA_SUBSCRIPTION_MASK_SOURCE: u32 = 1 << 1;
const PA_SUBSCRIPTION_MASK_SINK_INPUT: u32 = 1 << 2;
const PA_SUBSCRIPTION_MASK_SOURCE_OUTPUT: u32 = 1 << 3;
const PA_SUBSCRIPTION_MASK_SERVER: u32 = 1 << 7;
const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: u32 = 0x0f;
const PA_SUBSCRIPTION_EVENT_TYPE_MASK: u32 = 0x30;
const PA_SUBSCRIPTION_EVENT_CHANGE: u32 = 0x10;
const PA_SUBSCRIPTION_EVENT_SINK: u32 = 0;
const PA_SUBSCRIPTION_EVENT_SOURCE: u32 = 1;
const PA_SUBSCRIPTION_EVENT_SINK_INPUT: u32 = 2;
const PA_SUBSCRIPTION_EVENT_SOURCE_OUTPUT: u32 = 3;
const PA_SUBSCRIPTION_EVENT_SERVER: u32 = 7;
const PA_PORT_AVAILABLE_NO: c_int = 1;
const PA_INVALID_INDEX: u32 = u32::MAX;

unsafe extern "C" fn on_subscription_event(
    _context: *mut PaContext,
    event_type: u32,
    _index: u32,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: PulseConnection retains the subscription allocation until the
    // callback is unregistered and the threaded mainloop has stopped.
    let subscription = unsafe { &*userdata.cast::<PulseSubscription>() };
    match event_type & PA_SUBSCRIPTION_EVENT_FACILITY_MASK {
        PA_SUBSCRIPTION_EVENT_SINK => {
            let _ = subscription.commands.try_send(AudioCommand::ReadLevel);
            if event_type & PA_SUBSCRIPTION_EVENT_TYPE_MASK != PA_SUBSCRIPTION_EVENT_CHANGE {
                let _ = subscription.commands.try_send(AudioCommand::RequestDevices);
            }
        }
        PA_SUBSCRIPTION_EVENT_SERVER => {
            let _ = subscription.commands.try_send(AudioCommand::ReadLevel);
            let _ = subscription.commands.try_send(AudioCommand::RequestDevices);
            let _ = subscription.commands.try_send(AudioCommand::InputsChanged);
        }
        PA_SUBSCRIPTION_EVENT_SOURCE | PA_SUBSCRIPTION_EVENT_SOURCE_OUTPUT => {
            let _ = subscription.commands.try_send(AudioCommand::InputsChanged);
        }
        PA_SUBSCRIPTION_EVENT_SINK_INPUT => {
            let _ = subscription.commands.try_send(AudioCommand::RequestStreams);
        }
        _ => {}
    }
}

unsafe extern "C" fn on_context_state(_context: *mut PaContext, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: PulseConnection pins this allocation until after the context is
    // disconnected and its threaded mainloop has stopped.
    let signal = unsafe { &*userdata.cast::<PulseSignal>() };
    // SAFETY: the callback is invoked by the live mainloop owning this handle.
    unsafe { (signal.signal)(signal.mainloop, 0) };
}

struct PulseConnection {
    api: Arc<PulseApi>,
    mainloop: *mut PaThreadedMainloop,
    context: *mut PaContext,
    signal: Box<PulseSignal>,
    subscription: Box<PulseSubscription>,
    started: bool,
}

impl PulseConnection {
    fn connect(
        api: &Arc<PulseApi>,
        subscription_commands: SyncSender<AudioCommand>,
    ) -> Result<Self, &'static str> {
        // SAFETY: all handles are created and destroyed through the matching
        // libpulse API and remain confined to the audio worker.
        let mut connection = unsafe {
            let mainloop = (api.mainloop_new)();
            if mainloop.is_null() {
                return Err("could not allocate PulseAudio mainloop");
            }
            let application = c"Denial Rust";
            let context = (api.context_new)((api.mainloop_get_api)(mainloop), application.as_ptr());
            if context.is_null() {
                (api.mainloop_free)(mainloop);
                return Err("could not allocate PulseAudio context");
            }
            let mut connection = Self {
                api: Arc::clone(api),
                mainloop,
                context,
                signal: Box::new(PulseSignal {
                    mainloop,
                    signal: api.mainloop_signal,
                }),
                subscription: Box::new(PulseSubscription {
                    commands: subscription_commands,
                }),
                started: false,
            };
            (api.context_set_state_callback)(
                context,
                Some(on_context_state),
                (&mut *connection.signal as *mut PulseSignal).cast(),
            );
            (api.context_set_subscribe_callback)(
                context,
                Some(on_subscription_event),
                (&mut *connection.subscription as *mut PulseSubscription).cast(),
            );
            if (api.context_connect)(context, ptr::null(), 0, ptr::null()) < 0
                || (api.mainloop_start)(mainloop) < 0
            {
                connection.close();
                return Err("could not start PulseAudio connection");
            }
            connection.started = true;
            (api.mainloop_lock)(mainloop);
            while context_state_is_good((api.context_get_state)(context))
                && (api.context_get_state)(context) != PA_CONTEXT_READY
            {
                (api.mainloop_wait)(mainloop);
            }
            let ready = (api.context_get_state)(context) == PA_CONTEXT_READY;
            (api.mainloop_unlock)(mainloop);
            if !ready {
                connection.close();
                return Err("PulseAudio context did not become ready");
            }
            connection
        };

        // SAFETY: see apply_operation.
        let subscribed = apply_operation(api, &connection, |context, done, data| unsafe {
            (api.context_subscribe)(
                context,
                PA_SUBSCRIPTION_MASK_SINK
                    | PA_SUBSCRIPTION_MASK_SOURCE
                    | PA_SUBSCRIPTION_MASK_SINK_INPUT
                    | PA_SUBSCRIPTION_MASK_SOURCE_OUTPUT
                    | PA_SUBSCRIPTION_MASK_SERVER,
                done,
                data,
            )
        });
        if !subscribed {
            connection.close();
            return Err("could not subscribe to PulseAudio state changes");
        }
        info!("Denial Rust audio connected through native libpulse");
        Ok(connection)
    }

    fn close(&mut self) {
        // SAFETY: close is idempotent and destroys handles owned by this value
        // at most once while the retained PulseApi keeps libpulse loaded.
        unsafe {
            if !self.context.is_null() {
                if self.started {
                    (self.api.mainloop_lock)(self.mainloop);
                    (self.api.context_set_state_callback)(self.context, None, ptr::null_mut());
                    (self.api.context_set_subscribe_callback)(self.context, None, ptr::null_mut());
                    (self.api.context_disconnect)(self.context);
                    (self.api.mainloop_unlock)(self.mainloop);
                    (self.api.mainloop_stop)(self.mainloop);
                    self.started = false;
                } else {
                    (self.api.context_set_state_callback)(self.context, None, ptr::null_mut());
                    (self.api.context_set_subscribe_callback)(self.context, None, ptr::null_mut());
                }
                (self.api.context_unref)(self.context);
                self.context = ptr::null_mut();
            }
            if !self.mainloop.is_null() {
                (self.api.mainloop_free)(self.mainloop);
                self.mainloop = ptr::null_mut();
            }
        }
    }
}

impl Drop for PulseConnection {
    fn drop(&mut self) {
        self.close();
    }
}

const PA_CONTEXT_READY: c_int = 4;
const PA_OPERATION_RUNNING: c_int = 0;

fn context_state_is_good(state: c_int) -> bool {
    (0..=PA_CONTEXT_READY).contains(&state)
}

type ProplistGetsFn = unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char;
type CVolumeAvgFn = unsafe extern "C" fn(*const PaCVolume) -> u32;

struct PulseQuery<S, E = ()> {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    extra: E,
    state: Mutex<S>,
}

impl<S> PulseQuery<S> {
    fn new(api: &PulseApi, connection: &PulseConnection, state: S) -> Self {
        Self::with_extra(api, connection, (), state)
    }
}

impl<S, E> PulseQuery<S, E> {
    fn with_extra(api: &PulseApi, connection: &PulseConnection, extra: E, state: S) -> Self {
        Self {
            mainloop: connection.mainloop,
            signal: api.mainloop_signal,
            extra,
            state: Mutex::new(state),
        }
    }

    /// Wakes the worker thread waiting on this query's threaded mainloop.
    ///
    /// # Safety
    /// Must only be called while `self.mainloop` is live (for example from a
    /// PulseAudio callback running on that mainloop).
    unsafe fn signal(&self) {
        // SAFETY: caller guarantees this is the live mainloop associated with the query.
        unsafe { (self.signal)(self.mainloop, 0) };
    }
}

type ServerQuery = PulseQuery<ServerQueryState>;

#[derive(Default)]
struct ServerQueryState {
    done: bool,
    sink: Option<CString>,
    source: Option<CString>,
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

unsafe extern "C" fn on_server_info(
    _context: *mut PaContext,
    info: *const PaServerInfo,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query lives on the waiting worker stack until this callback has
    // completed and the operation is unreferenced.
    let query = unsafe { &*userdata.cast::<ServerQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if !info.is_null() {
        // SAFETY: libpulse owns a valid info record for this callback.
        let sink = unsafe { (*info).default_sink_name };
        if !sink.is_null() {
            // SAFETY: PulseAudio strings are NUL-terminated for callback life.
            state.sink = Some(unsafe { CStr::from_ptr(sink) }.to_owned());
        }
        // SAFETY: as for the sink's name.
        let source = unsafe { (*info).default_source_name };
        if !source.is_null() {
            // SAFETY: PulseAudio strings are NUL-terminated for callback life.
            state.source = Some(unsafe { CStr::from_ptr(source) }.to_owned());
        }
    }
    state.done = true;
    drop(state);
    // SAFETY: this is the live mainloop associated with the query.
    unsafe { query.signal() };
}

type SinkQuery = PulseQuery<SinkQueryState>;

#[derive(Default)]
struct SinkQueryState {
    done: bool,
    sink: Option<PulseSinkState>,
}

struct PulseSinkState {
    index: u32,
    volume: PaCVolume,
    channels: u8,
    muted: bool,
    available: bool,
    port: ActivePort,
}

/// Where an output plays: each port, such as speaker or headphones, keeps a
/// level of its own.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ActivePort {
    /// The output has no ports.
    Portless,
    /// The session manager has yet to choose a port. It puts the saved level
    /// back in the same step.
    Unchosen,
    Chosen(CString),
}

type SinkListQuery = PulseQuery<SinkListQueryState, CString>;

#[derive(Default)]
struct SinkListQueryState {
    done: bool,
    success: bool,
    devices: Vec<AudioDeviceState>,
}

fn pulse_description(value: *const c_char) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: callers pass strings owned by PulseAudio for callback life.
    let value = unsafe { CStr::from_ptr(value) }.to_string_lossy();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn sink_description(info: &PaSinkInfoPrefix, fallback: &CStr) -> String {
    let port_description = if info.active_port.is_null() {
        None
    } else {
        // SAFETY: active_port belongs to this sink-info callback record.
        pulse_description(unsafe { (*info.active_port).description })
    };
    port_description
        .or_else(|| pulse_description(info.description))
        .unwrap_or_else(|| fallback.to_string_lossy().into_owned())
}

fn sink_is_available(info: &PaSinkInfoPrefix) -> bool {
    info.active_port.is_null() || {
        // UNKNOWN is deliberately selectable: many built-in outputs do not
        // implement jack detection. Only an explicit NO means disconnected.
        // SAFETY: `active_port` was checked non-null above and belongs to this callback record.
        unsafe { (*info.active_port).available != PA_PORT_AVAILABLE_NO }
    }
}

fn active_port(info: &PaSinkInfoPrefix) -> ActivePort {
    // SAFETY: a non-null active_port belongs to this callback record.
    match unsafe { info.active_port.as_ref() } {
        Some(port) if !port.name.is_null() => {
            // SAFETY: PulseAudio callback strings are NUL-terminated.
            ActivePort::Chosen(unsafe { CStr::from_ptr(port.name) }.to_owned())
        }
        _ if info.n_ports > 0 => ActivePort::Unchosen,
        _ => ActivePort::Portless,
    }
}

unsafe extern "C" fn on_sink_list(
    _context: *mut PaContext,
    info: *const PaSinkInfoPrefix,
    end_of_list: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the list operation completes.
    let query = unsafe { &*userdata.cast::<SinkListQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if end_of_list < 0 {
        state.done = true;
    } else if end_of_list > 0 {
        state.done = true;
        state.success = true;
    } else if !info.is_null() && state.devices.len() < MAX_AUDIO_DEVICES {
        // SAFETY: libpulse supplies this record and its strings for callback life.
        let info = unsafe { &*info };
        if !info.name.is_null() {
            // SAFETY: PulseAudio callback strings are NUL-terminated.
            let name = unsafe { CStr::from_ptr(info.name) };
            let description = sink_description(info, name);
            state.devices.push(AudioDeviceState {
                id: info.index,
                name: truncate_utf8(
                    name.to_string_lossy().into_owned(),
                    MAX_AUDIO_DEVICE_NAME_BYTES,
                ),
                description: truncate_utf8(description, MAX_AUDIO_DEVICE_DESCRIPTION_BYTES),
                active: name == query.extra.as_c_str(),
                available: sink_is_available(info),
            });
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { query.signal() };
    }
}

unsafe extern "C" fn on_sink_info(
    _context: *mut PaContext,
    info: *const PaSinkInfoPrefix,
    end_of_list: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the operation completes.
    let query = unsafe { &*userdata.cast::<SinkQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if end_of_list != 0 {
        state.done = true;
    } else if !info.is_null() {
        // SAFETY: libpulse supplies a valid ABI-stable prefix for the callback.
        let info = unsafe { &*info };
        let channels = if info.channel_map.channels > 0 {
            info.channel_map.channels
        } else {
            info.volume.channels
        };
        if channels > 0 {
            state.sink = Some(PulseSinkState {
                index: info.index,
                volume: info.volume,
                channels,
                muted: info.mute != 0,
                available: sink_is_available(info),
                port: active_port(info),
            });
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { query.signal() };
    }
}

type SinkInputQuery = PulseQuery<SinkInputQueryState>;

#[derive(Default)]
struct SinkInputQueryState {
    done: bool,
    input: Option<PulseSinkInputState>,
}

struct PulseSinkInputState {
    channels: u8,
    muted: bool,
}

unsafe extern "C" fn on_sink_input_info(
    _context: *mut PaContext,
    info: *const PaSinkInputInfoPrefix,
    end_of_list: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the introspection operation completes.
    let query = unsafe { &*userdata.cast::<SinkInputQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if end_of_list != 0 {
        state.done = true;
    } else if !info.is_null() {
        // SAFETY: libpulse supplies the stable sink-input prefix for callback life.
        let info = unsafe { &*info };
        let channels = if info.channel_map.channels > 0 {
            info.channel_map.channels
        } else {
            info.volume.channels
        };
        if channels > 0 {
            state.input = Some(PulseSinkInputState {
                channels,
                muted: info.mute != 0,
            });
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { query.signal() };
    }
}

struct StreamListFns {
    proplist_gets: ProplistGetsFn,
    cvolume_avg: CVolumeAvgFn,
}

type SinkInputListQuery = PulseQuery<SinkInputListQueryState, StreamListFns>;

#[derive(Default)]
struct SinkInputListQueryState {
    done: bool,
    success: bool,
    streams: Vec<AudioStreamState>,
    /// The client behind each of `streams`.
    clients: Vec<u32>,
}

unsafe extern "C" fn on_sink_input_list(
    _context: *mut PaContext,
    info: *const PaSinkInputInfoPrefix,
    end_of_list: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the list operation completes.
    let query = unsafe { &*userdata.cast::<SinkInputListQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if end_of_list < 0 {
        state.done = true;
    } else if end_of_list > 0 {
        state.done = true;
        state.success = true;
    } else if !info.is_null() && state.streams.len() < MAX_AUDIO_STREAMS {
        // SAFETY: libpulse supplies the stable sink-input prefix for callback life.
        let info = unsafe { &*info };
        // SAFETY: volume is a complete pa_cvolume copied from libpulse.
        let average = unsafe { (query.extra.cvolume_avg)(&info.volume) };
        state.clients.push(info.client);
        state.streams.push(AudioStreamState {
            id: info.index,
            // SAFETY: every inspected string is owned by libpulse for callback life.
            name: unsafe { pulse_stream_name(query.extra.proplist_gets, info.proplist, info.name) },
            // SAFETY: as for the name.
            app_id: unsafe { pulse_stream_app(query.extra.proplist_gets, info.proplist) },
            // SAFETY: as for the name.
            processes: unsafe { pulse_stream_processes(query.extra.proplist_gets, info.proplist) },
            device: info.sink,
            level_percent: ((f64::from(average) / 65_536.0).clamp(0.0, 1.0) * 100.0).round() as u8,
            muted: info.mute != 0,
            active: info.corked == 0,
        });
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { query.signal() };
    }
}

unsafe fn pulse_stream_name(
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    proplist: *const PaProplist,
    fallback: *const c_char,
) -> String {
    let mut selected = ptr::null();
    if !proplist.is_null() {
        for property in [c"application.name", c"media.name", c"application.id"] {
            // SAFETY: proplist and property are valid for the active callback.
            let value = unsafe { proplist_gets(proplist, property.as_ptr()) };
            if !value.is_null() {
                selected = value;
                break;
            }
        }
    }
    if selected.is_null() {
        selected = fallback;
    }
    let name = if selected.is_null() {
        "Unknown application".into()
    } else {
        // SAFETY: selected is a callback-lifetime NUL-terminated PulseAudio string.
        unsafe { CStr::from_ptr(selected) }
            .to_string_lossy()
            .into_owned()
    };
    truncate_utf8(name, MAX_AUDIO_STREAM_NAME_BYTES)
}

/// The text a stream gives for `property`.
///
/// # Safety
/// `proplist` is null or the property list of the active callback's record.
unsafe fn pulse_property(
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    proplist: *const PaProplist,
    property: &CStr,
) -> Option<String> {
    if proplist.is_null() {
        return None;
    }
    // SAFETY: the caller passes a live property list.
    pulse_description(unsafe { proplist_gets(proplist, property.as_ptr()) })
}

/// # Safety
/// As for [`pulse_property`].
unsafe fn pulse_stream_app(
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    proplist: *const PaProplist,
) -> String {
    [c"pipewire.access.portal.app_id", c"application.id"]
        .into_iter()
        // SAFETY: the caller passes a live property list.
        .find_map(|property| unsafe { pulse_property(proplist_gets, proplist, property) })
        .map(|app| truncate_utf8(app, MAX_AUDIO_STREAM_NAME_BYTES))
        .unwrap_or_default()
}

/// The stream's process and its ancestors: a browser plays sound from a child
/// of the process that owns its windows.
///
/// # Safety
/// As for [`pulse_property`].
unsafe fn pulse_stream_processes(
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    proplist: *const PaProplist,
) -> Vec<i32> {
    // SAFETY: the caller passes a live property list.
    let process = unsafe { pulse_property(proplist_gets, proplist, c"application.process.id") }
        .and_then(|process| process.parse::<i32>().ok());
    // SAFETY: as above.
    let binary = unsafe { pulse_property(proplist_gets, proplist, c"application.process.binary") };
    let (Some(process), Some(binary)) = (process, binary) else {
        return Vec::new();
    };
    // A sandboxed app counts its processes from 1, so its number can name
    // another process here: believe it only for the same program.
    let executable = std::fs::read_link(format!("/proc/{process}/exe"));
    if !executable.is_ok_and(|path| path.file_name().is_some_and(|name| name == binary.as_str())) {
        return Vec::new();
    }
    process_ancestry(process)
}

fn process_ancestry(process: i32) -> Vec<i32> {
    const MAX_ANCESTORS: usize = 8;
    let parent = |process: &i32| {
        let stat = std::fs::read_to_string(format!("/proc/{process}/stat")).ok()?;
        // The program's name, in parentheses, may itself contain any of them.
        let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
        parent.parse::<i32>().ok().filter(|parent| *parent > 1)
    };
    std::iter::successors(Some(process), parent)
        .take(MAX_ANCESTORS)
        .collect()
}

fn truncate_utf8(mut value: String, maximum: usize) -> String {
    if value.len() <= maximum {
        return value;
    }
    let mut boundary = maximum;
    while boundary > 0 && !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    value.truncate(boundary);
    value
}

type SuccessQuery = PulseQuery<SuccessQueryState>;

#[derive(Default)]
struct SuccessQueryState {
    done: bool,
    success: bool,
}

unsafe extern "C" fn on_success(_context: *mut PaContext, success: c_int, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the operation completes.
    let query = unsafe { &*userdata.cast::<SuccessQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    state.success = success != 0;
    state.done = true;
    drop(state);
    // SAFETY: this is the live mainloop associated with the query.
    unsafe { query.signal() };
}

fn query_default_sink(api: &PulseApi, connection: &PulseConnection) -> Option<CString> {
    query_defaults(api, connection)?.0
}

fn query_default_source(api: &PulseApi, connection: &PulseConnection) -> Option<CString> {
    query_defaults(api, connection)?.1
}

/// Waits for `operation` to complete while the caller holds the threaded
/// mainloop lock, cancelling it before unreferencing if it has not finished so
/// libpulse cannot invoke the callback with a dangling stack pointer.
///
/// # Safety
/// The caller must hold the threaded mainloop lock for `connection`, and
/// `operation` must be a valid non-null operation created on `connection.context`
/// whose callback userdata stays live until this function returns.
unsafe fn wait_for_operation(
    api: &PulseApi,
    connection: &PulseConnection,
    operation: *mut PaOperation,
    mut done: impl FnMut() -> bool,
) {
    // SAFETY: caller guarantees the mainloop lock is held and operation is valid.
    unsafe {
        while !done()
            && (api.operation_get_state)(operation) == PA_OPERATION_RUNNING
            && context_state_is_good((api.context_get_state)(connection.context))
        {
            (api.mainloop_wait)(connection.mainloop);
        }
        if !done() || (api.operation_get_state)(operation) == PA_OPERATION_RUNNING {
            (api.operation_cancel)(operation);
        }
        (api.operation_unref)(operation);
    }
}

/// Starts a PulseAudio operation under the threaded-mainloop lock and waits
/// until its callback finishes or the connection fails, returning whether the
/// operation started.
fn run_operation<S, E>(
    api: &PulseApi,
    connection: &PulseConnection,
    query: &PulseQuery<S, E>,
    mut is_done: impl FnMut(&S) -> bool,
    start: impl FnOnce(*mut PaContext, *mut c_void) -> *mut PaOperation,
) -> bool {
    // SAFETY: the threaded-mainloop lock serializes the context operation, and
    // wait_for_operation cancels any unfinished operation before returning so
    // `query` remains live on the caller's stack until no callback can run.
    unsafe {
        (api.mainloop_lock)(connection.mainloop);
        let operation = start(
            connection.context,
            (query as *const PulseQuery<S, E>).cast_mut().cast(),
        );
        let started = !operation.is_null();
        if started {
            wait_for_operation(api, connection, operation, || {
                is_done(&lock_unpoisoned(&query.state))
            });
        }
        (api.mainloop_unlock)(connection.mainloop);
        started
    }
}

/// The default output and the default input.
fn query_defaults(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<(Option<CString>, Option<CString>)> {
    let query = ServerQuery::new(api, connection, ServerQueryState::default());
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // live until wait_for_operation finishes or cancels the operation.
            unsafe { (api.context_get_server_info)(context, Some(on_server_info), data) }
        },
    ) {
        return None;
    }
    let mut state = lock_unpoisoned(&query.state);
    Some((state.sink.take(), state.source.take()))
}

fn query_sink(api: &PulseApi, connection: &PulseConnection, sink: &CStr) -> Option<PulseSinkState> {
    let query = SinkQuery::new(api, connection, SinkQueryState::default());
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // and `sink` live until wait_for_operation finishes or cancels it.
            unsafe {
                (api.context_get_sink_info_by_name)(
                    context,
                    sink.as_ptr(),
                    Some(on_sink_info),
                    data,
                )
            }
        },
    ) {
        return None;
    }
    lock_unpoisoned(&query.state).sink.take()
}

fn query_audio_devices(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<Vec<AudioDeviceState>> {
    let default_sink = query_default_sink(api, connection)?;
    let query = SinkListQuery::with_extra(
        api,
        connection,
        default_sink,
        SinkListQueryState {
            devices: Vec::with_capacity(8),
            ..Default::default()
        },
    );
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // live until wait_for_operation finishes or cancels the operation;
            // the callback copies all server-owned strings before returning.
            unsafe { (api.context_get_sink_info_list)(context, Some(on_sink_list), data) }
        },
    ) {
        return None;
    }
    let mut state = lock_unpoisoned(&query.state);
    state
        .devices
        .sort_by_cached_key(|device| device.description.to_lowercase());
    state.success.then(|| std::mem::take(&mut state.devices))
}

fn query_sink_input(
    api: &PulseApi,
    connection: &PulseConnection,
    stream_id: u32,
) -> Option<PulseSinkInputState> {
    let query = SinkInputQuery::new(api, connection, SinkInputQueryState::default());
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // live until wait_for_operation finishes or cancels the operation.
            unsafe {
                (api.context_get_sink_input_info)(
                    context,
                    stream_id,
                    Some(on_sink_input_info),
                    data,
                )
            }
        },
    ) {
        return None;
    }
    lock_unpoisoned(&query.state).input.take()
}

fn query_sink_inputs(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<Vec<AudioStreamState>> {
    let query = SinkInputListQuery::with_extra(
        api,
        connection,
        StreamListFns {
            proplist_gets: api.proplist_gets,
            cvolume_avg: api.cvolume_avg,
        },
        SinkInputListQueryState {
            streams: Vec::with_capacity(16),
            clients: Vec::with_capacity(16),
            ..Default::default()
        },
    );
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // live until wait_for_operation finishes or cancels the operation;
            // the callback never retains server-owned pointers.
            unsafe {
                (api.context_get_sink_input_info_list)(context, Some(on_sink_input_list), data)
            }
        },
    ) {
        return None;
    }
    take_streams(api, connection, &query)
}

fn populate_stream_clients(
    streams: &mut [AudioStreamState],
    clients: &[u32],
    mut query_client: impl FnMut(u32) -> (String, Vec<i32>),
) {
    let mut cache = HashMap::<u32, (String, Vec<i32>)>::new();
    // PipeWire's own clients say who they are once, not on every stream.
    for (stream, &client) in streams.iter_mut().zip(clients) {
        if stream.processes.is_empty() && client != PA_INVALID_INDEX {
            let (app_id, processes) = cache.entry(client).or_insert_with(|| query_client(client));
            stream.processes.clone_from(processes);
            if stream.app_id.is_empty() {
                stream.app_id.clone_from(app_id);
            }
        }
    }
}

/// The streams a finished list query found.
fn take_streams(
    api: &PulseApi,
    connection: &PulseConnection,
    query: &SinkInputListQuery,
) -> Option<Vec<AudioStreamState>> {
    let mut state = lock_unpoisoned(&query.state);
    if !state.success {
        return None;
    }
    let mut streams = std::mem::take(&mut state.streams);
    let clients = std::mem::take(&mut state.clients);
    drop(state);
    populate_stream_clients(&mut streams, &clients, |client| {
        query_client_info(api, connection, client)
    });
    Some(streams)
}

type ClientQuery = PulseQuery<ClientQueryState, ProplistGetsFn>;

#[derive(Default)]
struct ClientQueryState {
    done: bool,
    app_id: String,
    processes: Vec<i32>,
}

unsafe extern "C" fn on_client_info(
    _context: *mut PaContext,
    info: *const PaClientInfo,
    end_of_list: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the operation completes.
    let query = unsafe { &*userdata.cast::<ClientQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if end_of_list != 0 {
        state.done = true;
    } else if !info.is_null() {
        // SAFETY: libpulse supplies this record for callback life.
        unsafe {
            state.app_id = pulse_stream_app(query.extra, (*info).proplist);
            state.processes = pulse_stream_processes(query.extra, (*info).proplist);
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { query.signal() };
    }
}

fn query_client_info(
    api: &PulseApi,
    connection: &PulseConnection,
    client: u32,
) -> (String, Vec<i32>) {
    let query = ClientQuery::with_extra(
        api,
        connection,
        api.proplist_gets,
        ClientQueryState::default(),
    );
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // live until wait_for_operation finishes or cancels the operation.
            unsafe { (api.context_get_client_info)(context, client, Some(on_client_info), data) }
        },
    ) {
        return (String::new(), Vec::new());
    }
    let mut state = lock_unpoisoned(&query.state);
    (
        std::mem::take(&mut state.app_id),
        std::mem::take(&mut state.processes),
    )
}

/// Runs one operation that only answers whether it worked.
fn apply_operation(
    api: &PulseApi,
    connection: &PulseConnection,
    start: impl FnOnce(*mut PaContext, SuccessCallback, *mut c_void) -> *mut PaOperation,
) -> bool {
    let query = SuccessQuery::new(api, connection, SuccessQueryState::default());
    run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| start(context, Some(on_success), data),
    ) && lock_unpoisoned(&query.state).success
}

/// The output last read: the audio service gives one that comes back a new
/// index.
type LastOutput = Option<(u32, ActivePort)>;

/// The level, whether it is muted, and whether it only starts there.
fn read_pulse_state(
    api: &PulseApi,
    connection: &PulseConnection,
    last: &mut LastOutput,
) -> Option<(f64, bool, bool)> {
    let sink = query_default_sink(api, connection)?;
    let state = query_media_volume(api, connection, &sink)?;
    let starts = is_starting_point(last, (state.index, state.port));
    Some((pulse_level(api, &state.volume), state.muted, starts))
}

/// Whether the level read from `output` came with it: another output or port
/// was in use before, or its saved level is still to be put back.
fn is_starting_point(last: &mut LastOutput, output: (u32, ActivePort)) -> bool {
    let starts = output.1 == ActivePort::Unchosen || last.as_ref() != Some(&output);
    *last = Some(output);
    starts
}

/// The output `sink` with the media volume: its own, or the one it goes back
/// to while something raised it.
fn query_media_volume(
    api: &PulseApi,
    connection: &PulseConnection,
    sink: &CStr,
) -> Option<PulseSinkState> {
    let mut state = query_sink(api, connection, sink)?;
    if let Some(raised) = RaisedOutput::of(sink) {
        state.muted = raised.muted;
        for (value, noted) in state.volume.values.iter_mut().zip(&raised.volume) {
            *value = *noted;
        }
    }
    Some(state)
}

fn pulse_volume(api: &PulseApi, channels: u8, level: f64) -> PaCVolume {
    let mut volume = PaCVolume::default();
    // SAFETY: volume is a complete pa_cvolume and the channel count came from
    // a server record.
    unsafe {
        (api.cvolume_set)(
            &mut volume,
            u32::from(channels),
            (level * 65_536.0).round() as u32,
        );
    }
    volume
}

fn pulse_level(api: &PulseApi, volume: &PaCVolume) -> f64 {
    // SAFETY: volume is a complete pa_cvolume copied from libpulse.
    (f64::from(unsafe { (api.cvolume_avg)(volume) }) / 65_536.0).clamp(0.0, 1.0)
}

fn apply_pulse_sink_level(
    api: &PulseApi,
    connection: &PulseConnection,
    sink: &CStr,
    state: &PulseSinkState,
    target: f64,
) -> Option<f64> {
    let target = target.clamp(0.0, MAX_AUDIO_LEVEL);
    let volume = pulse_volume(api, state.channels, target);
    if let Some(mut raised) = RaisedOutput::of(sink) {
        raised.volume = volume.values[..usize::from(volume.channels)].to_vec();
        raised.muted &= target <= 0.0;
        return raised.note().is_ok().then_some(target);
    }
    // SAFETY: see apply_operation.
    let applied = apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_sink_volume_by_name)(context, sink.as_ptr(), &volume, done, data)
    });
    if !applied {
        return None;
    }
    // Raising a level is an explicit request to hear that output.
    if target > 0.0 && state.muted && !mute_pulse_sink(api, connection, sink, false) {
        return None;
    }
    Some(target)
}

fn set_pulse_level(api: &PulseApi, connection: &PulseConnection, target: f64) -> Option<f64> {
    let sink = query_default_sink(api, connection)?;
    let state = query_sink(api, connection, &sink)?;
    apply_pulse_sink_level(api, connection, &sink, &state, target)
}

fn adjust_pulse_level(api: &PulseApi, connection: &PulseConnection, delta: f64) -> Option<f64> {
    let sink = query_default_sink(api, connection)?;
    let state = query_media_volume(api, connection, &sink)?;
    // SAFETY: state.volume is a valid pa_cvolume copied from libpulse.
    let current = f64::from(unsafe { (api.cvolume_avg)(&state.volume) }) / 65_536.0;
    apply_pulse_sink_level(api, connection, &sink, &state, current + delta)
}

fn mute_pulse_sink(api: &PulseApi, connection: &PulseConnection, sink: &CStr, muted: bool) -> bool {
    if let Some(mut raised) = RaisedOutput::of(sink) {
        raised.muted = muted;
        return raised.note().is_ok();
    }
    // SAFETY: see apply_operation.
    apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_sink_mute_by_name)(context, sink.as_ptr(), c_int::from(muted), done, data)
    })
}

fn toggle_pulse_mute(api: &PulseApi, connection: &PulseConnection) -> Option<()> {
    let sink = query_default_sink(api, connection)?;
    let state = query_media_volume(api, connection, &sink)?;
    mute_pulse_sink(api, connection, &sink, !state.muted).then_some(())
}

fn mute_pulse_stream(
    api: &PulseApi,
    connection: &PulseConnection,
    stream_id: u32,
    muted: bool,
) -> bool {
    // SAFETY: see apply_operation.
    apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_sink_input_mute)(context, stream_id, c_int::from(muted), done, data)
    })
}

fn set_pulse_stream_level(
    api: &PulseApi,
    connection: &PulseConnection,
    stream_id: u32,
    target: f64,
) -> Option<()> {
    let state = query_sink_input(api, connection, stream_id)?;
    let target = target.clamp(0.0, 1.0);
    let volume = pulse_volume(api, state.channels, target);
    // SAFETY: see apply_operation.
    let applied = apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_sink_input_volume)(context, stream_id, &volume, done, data)
    });
    if !applied {
        return None;
    }
    if target > 0.0 && state.muted && !mute_pulse_stream(api, connection, stream_id, false) {
        return None;
    }
    Some(())
}

fn move_pulse_stream(
    api: &PulseApi,
    connection: &PulseConnection,
    stream_id: u32,
    sink: &CStr,
) -> bool {
    // SAFETY: see apply_operation.
    apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_move_sink_input_by_name)(context, stream_id, sink.as_ptr(), done, data)
    })
}

fn set_pulse_output_device(api: &PulseApi, connection: &PulseConnection, name: &str) -> Option<()> {
    let sink = CString::new(name).ok()?;
    let sink_state = query_sink(api, connection, &sink)?;
    if !sink_state.available {
        // Keep the existing default without treating a disconnected jack as
        // a failed Pulse connection. The refreshed device snapshot will
        // reconcile any client that attempted the unavailable selection.
        return Some(());
    }
    let previous = query_default_sink(api, connection)
        .and_then(|previous| query_sink(api, connection, &previous))
        .map(|previous| previous.index);
    let streams = query_sink_inputs(api, connection).unwrap_or_default();

    // SAFETY: see apply_operation.
    let selected = apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_default_sink)(context, sink.as_ptr(), done, data)
    });
    if !selected {
        return None;
    }

    // A default sink affects new streams. Move what was playing on the previous
    // one as well, so the selection is audible immediately; an app sent to an
    // output of its own stays there.
    for stream in streams {
        if previous.is_none_or(|previous| previous == stream.device) {
            let _ = move_pulse_stream(api, connection, stream.id, &sink);
        }
    }
    Some(())
}

type SourceListQuery = PulseQuery<SourceListQueryState, Option<CString>>;

#[derive(Default)]
struct SourceListQueryState {
    done: bool,
    success: bool,
    devices: Vec<AudioDeviceState>,
    active: Option<PulseSinkState>,
}

unsafe extern "C" fn on_source_list(
    _context: *mut PaContext,
    info: *const PaSinkInfoPrefix,
    end_of_list: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the list operation completes.
    let query = unsafe { &*userdata.cast::<SourceListQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if end_of_list != 0 {
        state.done = true;
        state.success = end_of_list > 0;
    } else if !info.is_null() && state.devices.len() < MAX_AUDIO_DEVICES {
        // SAFETY: libpulse supplies this record and its strings for callback life.
        let info = unsafe { &*info };
        // What listens to an output is no microphone.
        if !info.name.is_null() && info.monitor_source == PA_INVALID_INDEX {
            // SAFETY: PulseAudio callback strings are NUL-terminated.
            let name = unsafe { CStr::from_ptr(info.name) };
            let active = query.extra.as_deref() == Some(name);
            if active {
                state.active = Some(PulseSinkState {
                    index: info.index,
                    volume: info.volume,
                    channels: info.volume.channels,
                    muted: info.mute != 0,
                    available: sink_is_available(info),
                    port: active_port(info),
                });
            }
            state.devices.push(AudioDeviceState {
                id: info.index,
                name: truncate_utf8(
                    name.to_string_lossy().into_owned(),
                    MAX_AUDIO_DEVICE_NAME_BYTES,
                ),
                description: truncate_utf8(
                    sink_description(info, name),
                    MAX_AUDIO_DEVICE_DESCRIPTION_BYTES,
                ),
                active,
                available: sink_is_available(info),
            });
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { query.signal() };
    }
}

/// The microphones, and the state of the one in use.
fn query_sources(
    api: &PulseApi,
    connection: &PulseConnection,
    default_source: Option<&CStr>,
) -> Option<(Vec<AudioDeviceState>, Option<PulseSinkState>)> {
    let default_source = default_source
        .map(CStr::to_owned)
        .or_else(|| query_default_source(api, connection));
    let query = SourceListQuery::with_extra(
        api,
        connection,
        default_source,
        SourceListQueryState::default(),
    );
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // live until wait_for_operation finishes or cancels the operation.
            unsafe { (api.context_get_source_info_list)(context, Some(on_source_list), data) }
        },
    ) {
        return None;
    }
    let mut state = lock_unpoisoned(&query.state);
    state
        .devices
        .sort_by_cached_key(|device| device.description.to_lowercase());
    state
        .success
        .then(|| (std::mem::take(&mut state.devices), state.active.take()))
}

unsafe extern "C" fn on_source_output_list(
    _context: *mut PaContext,
    info: *const PaSourceOutputInfoPrefix,
    end_of_list: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: query remains live until the list operation completes.
    let query = unsafe { &*userdata.cast::<SinkInputListQuery>() };
    let mut state = lock_unpoisoned(&query.state);
    if end_of_list != 0 {
        state.done = true;
        state.success = end_of_list > 0;
    } else if !info.is_null() && state.streams.len() < MAX_AUDIO_STREAMS {
        // SAFETY: libpulse supplies the stable source-output prefix for callback life.
        let info = unsafe { &*info };
        state.clients.push(info.client);
        // SAFETY: every inspected value is owned by libpulse for callback life.
        state.streams.push(unsafe {
            AudioStreamState {
                id: info.index,
                name: pulse_stream_name(query.extra.proplist_gets, info.proplist, info.name),
                app_id: pulse_stream_app(query.extra.proplist_gets, info.proplist),
                processes: pulse_stream_processes(query.extra.proplist_gets, info.proplist),
                device: info.source,
                level_percent: ((f64::from((query.extra.cvolume_avg)(&info.volume)) / 65_536.0)
                    .clamp(0.0, 1.0)
                    * 100.0)
                    .round() as u8,
                muted: info.mute != 0,
                active: info.corked == 0,
            }
        });
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { query.signal() };
    }
}

fn query_source_outputs(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<Vec<AudioStreamState>> {
    let query = SinkInputListQuery::with_extra(
        api,
        connection,
        StreamListFns {
            proplist_gets: api.proplist_gets,
            cvolume_avg: api.cvolume_avg,
        },
        SinkInputListQueryState::default(),
    );
    if !run_operation(
        api,
        connection,
        &query,
        |state| state.done,
        |context, data| {
            // SAFETY: run_operation holds the mainloop lock and keeps `query`
            // live until wait_for_operation finishes or cancels the operation.
            unsafe {
                (api.context_get_source_output_info_list)(
                    context,
                    Some(on_source_output_list),
                    data,
                )
            }
        },
    ) {
        return None;
    }
    take_streams(api, connection, &query)
}

/// What plays to the user or records from them now. `playing` are the
/// output streams when they were just read.
fn read_audio_activity(
    api: &PulseApi,
    connection: &PulseConnection,
    playing: Option<Vec<AudioStreamState>>,
) -> Option<AudioActivity> {
    let playing = match playing {
        Some(playing) => playing,
        None => query_sink_inputs(api, connection)?,
    };
    let (microphones, _) = query_sources(api, connection, None)?;
    let recording = query_source_outputs(api, connection)?;
    Some(audio_activity(playing, recording, &microphones))
}

/// Of every output and input stream, those the user hears or that record
/// from `microphones`: not paused, not muted, and playing above silence.
fn audio_activity(
    mut playing: Vec<AudioStreamState>,
    mut recording: Vec<AudioStreamState>,
    microphones: &[AudioDeviceState],
) -> AudioActivity {
    playing.retain(|stream| stream.active && !stream.muted && stream.level_percent > 0);
    // A screen recorder or a visualizer listens to an output, not to the user.
    recording.retain(|stream| {
        stream.active
            && !stream.muted
            && microphones.iter().any(|device| device.id == stream.device)
    });
    AudioActivity { playing, recording }
}

fn read_pulse_inputs(api: &PulseApi, connection: &PulseConnection) -> Option<AudioInputState> {
    let (devices, active) = query_sources(api, connection, None)?;
    let mut streams = query_source_outputs(api, connection)?;
    // A screen recorder or a visualizer listens to an output, not to the user.
    streams.retain(|stream| devices.iter().any(|device| device.id == stream.device));
    Some(AudioInputState {
        level_percent: active.as_ref().map_or(0, |active| {
            (pulse_level(api, &active.volume) * 100.0).round() as u8
        }),
        muted: active.is_some_and(|active| active.muted),
        devices,
        streams,
    })
}

/// Applies one change. What it names may be gone by now, so a refusal says
/// nothing about the connection: the state read afterwards tells what is true.
fn apply_audio_change(api: &PulseApi, connection: &PulseConnection, change: &AudioChange) {
    match change {
        AudioChange::Mute {
            target: AudioTarget::Output,
            muted,
        } => {
            if let Some(sink) = query_default_sink(api, connection) {
                mute_pulse_sink(api, connection, &sink, *muted);
            }
        }
        AudioChange::Mute {
            target: AudioTarget::Stream(stream_id),
            muted,
        } => {
            mute_pulse_stream(api, connection, *stream_id, *muted);
        }
        AudioChange::Mute {
            target: AudioTarget::Input,
            muted,
        } => {
            if let Some(source) = query_default_source(api, connection) {
                mute_pulse_source(api, connection, &source, *muted);
            }
        }
        AudioChange::StreamDevice { stream_id, name } => {
            if let Ok(sink) = CString::new(name.as_str()) {
                move_pulse_stream(api, connection, *stream_id, &sink);
            }
        }
        AudioChange::InputDevice { name } => {
            if let Ok(source) = CString::new(name.as_str()) {
                // SAFETY: see apply_operation.
                apply_operation(api, connection, |context, done, data| unsafe {
                    (api.context_set_default_source)(context, source.as_ptr(), done, data)
                });
            }
        }
        AudioChange::InputLevel { percent } => {
            let Some(source) = query_default_source(api, connection) else {
                return;
            };
            let Some((_, Some(active))) = query_sources(api, connection, Some(&source)) else {
                return;
            };
            let volume = pulse_volume(api, active.channels, f64::from(*percent) / 100.0);
            // SAFETY: see apply_operation.
            apply_operation(api, connection, |context, done, data| unsafe {
                (api.context_set_source_volume_by_name)(
                    context,
                    source.as_ptr(),
                    &volume,
                    done,
                    data,
                )
            });
        }
    }
}

fn mute_pulse_source(
    api: &PulseApi,
    connection: &PulseConnection,
    source: &CStr,
    muted: bool,
) -> bool {
    // SAFETY: see apply_operation.
    apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_source_mute_by_name)(
            context,
            source.as_ptr(),
            c_int::from(muted),
            done,
            data,
        )
    })
}

pub(super) fn run_audio_worker(
    commands: Receiver<AudioCommand>,
    events: SystemControlEventSender,
    subscription_commands: SyncSender<AudioCommand>,
) {
    let api = PulseApi::load()
        .inspect_err(|error| {
            warn!(%error, "native media audio controls are unavailable");
        })
        .ok()
        .map(Arc::new);
    let mut calls = call_volume::CallVolume::default();
    let mut connection: Option<PulseConnection> = None;
    let mut last_output = None;
    let mut failure_latched = false;
    // Nobody hears about microphones before someone asked for them.
    let mut inputs_watched = false;
    let mut activity_watched = false;
    let mut activity = AudioActivity::default();
    'worker: while let Ok(first) = commands.recv() {
        let mut level = None;
        let mut delta = 0.0;
        let mut adjusted = false;
        let mut toggle_mute = false;
        let mut state_requested = false;
        let mut request_serial = 0;
        let mut streams_requested = false;
        let mut stream_levels = HashMap::<u32, f64>::new();
        let mut devices_requested = false;
        let mut selected_device = None;
        let mut inputs_requested = false;
        let mut activity_requested = false;
        let mut call_volume_read = false;
        let mut call_volume_set = None;
        let mut changes = Vec::new();

        let mut absorb = |command: AudioCommand| -> bool {
            match command {
                AudioCommand::ReadLevel => state_requested = true,
                AudioCommand::SetLevel {
                    level: next,
                    request_serial: serial,
                } => {
                    level = Some(next.clamp(0.0, MAX_AUDIO_LEVEL));
                    delta = 0.0;
                    adjusted = false;
                    request_serial = serial;
                    state_requested = true;
                }
                AudioCommand::SetCallVolume(step) => {
                    calls.handle(call_volume::Change::Set(step), &events);
                }
                AudioCommand::ReadCallVolume => {
                    call_volume_read = true;
                }
                AudioCommand::SetAnyCallVolume(step) => {
                    call_volume_set = Some(step);
                    call_volume_read = false;
                }
                AudioCommand::AdjustCallOnly(up) => {
                    calls.handle(call_volume::Change::Step(up), &events);
                }
                AudioCommand::Adjust(next) => {
                    if calls.handle(call_volume::Change::Step(next > 0.0), &events) {
                        return true;
                    }
                    adjusted = true;
                    if let Some(current) = level.as_mut() {
                        *current = (*current + next).clamp(0.0, MAX_AUDIO_LEVEL);
                    } else {
                        delta = (delta + next).clamp(-MAX_AUDIO_LEVEL, MAX_AUDIO_LEVEL);
                    }
                    request_serial = 0;
                    state_requested = true;
                }
                AudioCommand::ToggleMute => {
                    toggle_mute = !toggle_mute;
                    state_requested = true;
                    request_serial = 0;
                }
                AudioCommand::RequestStreams => {
                    streams_requested = true;
                    activity_requested |= activity_watched;
                }
                AudioCommand::SetStreamLevel { stream_id, level } => {
                    stream_levels.insert(stream_id, level.clamp(0.0, 1.0));
                    streams_requested = true;
                }
                AudioCommand::RequestDevices => devices_requested = true,
                AudioCommand::SetDevice { name } => {
                    selected_device = Some(name);
                    devices_requested = true;
                    state_requested = true;
                    streams_requested = true;
                }
                AudioCommand::RequestInputs => {
                    inputs_watched = true;
                    inputs_requested = true;
                }
                AudioCommand::InputsChanged => {
                    inputs_requested |= inputs_watched;
                    activity_requested |= activity_watched;
                }
                AudioCommand::WatchActivity => {
                    activity_watched = true;
                    activity_requested = true;
                }
                AudioCommand::Change(change) => {
                    match &change {
                        AudioChange::Mute {
                            target: AudioTarget::Output,
                            ..
                        } => state_requested = true,
                        AudioChange::Mute {
                            target: AudioTarget::Stream(_),
                            ..
                        }
                        | AudioChange::StreamDevice { .. } => streams_requested = true,
                        AudioChange::Mute {
                            target: AudioTarget::Input,
                            ..
                        }
                        | AudioChange::InputDevice { .. }
                        | AudioChange::InputLevel { .. } => {
                            inputs_watched = true;
                            inputs_requested = true;
                        }
                    }
                    changes.push(change);
                }
                AudioCommand::Stop => return false,
            }
            true
        };

        if !absorb(first) {
            break;
        }
        while let Ok(command) = commands.try_recv() {
            if !absorb(command) {
                break 'worker;
            }
        }
        if let Some(step) = call_volume_set {
            calls.set_any(step, &events);
        } else if call_volume_read {
            calls.read(&events);
        }
        if !(state_requested
            || streams_requested
            || devices_requested
            || inputs_requested
            || activity_requested)
        {
            continue;
        }
        let Some(api) = &api else { continue };
        if connection.is_none() {
            match PulseConnection::connect(api, subscription_commands.clone()) {
                Ok(active) => {
                    last_output = None;
                    // Read at once, so that whatever moves it next is a change.
                    if let Some((level, muted, starting_point)) =
                        read_pulse_state(api, &active, &mut last_output)
                    {
                        events.try_send(SystemControlEvent::AudioLevel {
                            level,
                            muted,
                            from_key: false,
                            limit_reached: false,
                            request_serial: 0,
                            starting_point,
                        });
                    }
                    connection = Some(active);
                }
                Err(error) => {
                    if !std::mem::replace(&mut failure_latched, true) {
                        warn!(%error, "native audio connection failed");
                    }
                    continue;
                }
            }
        }
        let Some(active) = connection.as_ref() else {
            continue;
        };
        let mut operation_failed = false;
        if let Some(level) = level {
            operation_failed |= set_pulse_level(api, active, level).is_none();
        }
        if !operation_failed && delta != 0.0 {
            operation_failed |= adjust_pulse_level(api, active, delta).is_none();
        }
        if !operation_failed && toggle_mute {
            operation_failed |= toggle_pulse_mute(api, active).is_none();
        }
        if !operation_failed {
            for (stream_id, stream_level) in stream_levels {
                if set_pulse_stream_level(api, active, stream_id, stream_level).is_none() {
                    // A stream can legitimately disappear between the UI
                    // snapshot and this write. Refresh the list without
                    // discarding the otherwise healthy Pulse connection.
                    streams_requested = true;
                }
            }
        }
        if !operation_failed && let Some(name) = selected_device {
            operation_failed |= set_pulse_output_device(api, active, &name).is_none();
        }
        if !operation_failed {
            for change in &changes {
                apply_audio_change(api, active, change);
            }
        }
        if !operation_failed && state_requested {
            // Set or muted from here, it changed whatever output it is.
            let changed_here = adjusted
                || toggle_mute
                || level.is_some()
                || changes.iter().any(|change| {
                    matches!(
                        change,
                        AudioChange::Mute {
                            target: AudioTarget::Output,
                            ..
                        }
                    )
                });
            if let Some((level, muted, starts)) = read_pulse_state(api, active, &mut last_output) {
                events.try_send(SystemControlEvent::AudioLevel {
                    level,
                    muted,
                    from_key: adjusted,
                    limit_reached: adjusted && (level <= 0.0 || level >= 1.0),
                    request_serial,
                    starting_point: starts && !changed_here,
                });
            } else {
                operation_failed = true;
            }
        }
        let mut playing = None;
        if !operation_failed && streams_requested {
            if let Some(streams) = query_sink_inputs(api, active) {
                if activity_requested {
                    playing = Some(streams.clone());
                }
                events.try_send(SystemControlEvent::AudioStreams(streams));
            } else {
                operation_failed = true;
            }
        }
        if !operation_failed && activity_requested {
            match read_audio_activity(api, active, playing) {
                Some(now) => {
                    if now != activity {
                        activity = now;
                        events.try_send(SystemControlEvent::AudioActivity(activity.clone()));
                    }
                }
                None => operation_failed = true,
            }
        }
        if !operation_failed && devices_requested {
            if let Some(devices) = query_audio_devices(api, active) {
                events.try_send(SystemControlEvent::AudioDevices(devices));
            } else {
                operation_failed = true;
            }
        }
        if !operation_failed && inputs_requested {
            if let Some(inputs) = read_pulse_inputs(api, active) {
                events.try_send(SystemControlEvent::AudioInputs(inputs));
            } else {
                operation_failed = true;
            }
        }
        if operation_failed {
            if !std::mem::replace(&mut failure_latched, true) {
                warn!("native PulseAudio operation failed; reconnecting");
            }
            // Without the audio service nothing is heard.
            if activity.holds_sleep() {
                activity = AudioActivity::default();
                events.try_send(SystemControlEvent::AudioActivity(activity.clone()));
            }
            if let Some(mut active) = connection.take() {
                active.close();
            }
        } else {
            failure_latched = false;
        }
    }
    if let Some(mut active) = connection {
        active.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn only_streams_the_user_hears_or_that_record_them_hold_sleep() {
        let playing = vec![
            test_stream(1, "music", Vec::new()),
            AudioStreamState {
                active: false,
                ..test_stream(2, "paused", Vec::new())
            },
            AudioStreamState {
                muted: true,
                ..test_stream(3, "muted", Vec::new())
            },
            AudioStreamState {
                level_percent: 0,
                ..test_stream(4, "silent", Vec::new())
            },
        ];
        let recording = vec![
            AudioStreamState {
                device: 7,
                ..test_stream(5, "recorder", Vec::new())
            },
            AudioStreamState {
                device: 8,
                ..test_stream(6, "visualizer", Vec::new())
            },
        ];
        let microphone = AudioDeviceState {
            id: 7,
            name: "mic".to_owned(),
            description: "Microphone".to_owned(),
            active: true,
            available: true,
        };
        let activity = audio_activity(playing, recording, &[microphone]);
        let apps = |streams: &[AudioStreamState]| {
            streams
                .iter()
                .map(|stream| stream.app_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(apps(&activity.playing), ["music"]);
        assert_eq!(apps(&activity.recording), ["recorder"]);
        assert!(activity.holds_sleep());
        assert!(!AudioActivity::default().holds_sleep());
    }

    #[test]
    fn a_level_that_comes_with_an_output_is_a_starting_point() {
        let speaker = || ActivePort::Chosen(c"[Out] Speaker".to_owned());
        let headphones = || ActivePort::Chosen(c"[Out] Headphones".to_owned());
        let mut last = None;
        assert!(is_starting_point(&mut last, (40, speaker())));
        assert!(!is_starting_point(&mut last, (40, speaker())));
        assert!(is_starting_point(&mut last, (40, headphones())));
        assert!(!is_starting_point(&mut last, (40, headphones())));
        // The session manager starts again: the output comes back without a
        // port, moves, and gets its port and its saved level in one step.
        assert!(is_starting_point(&mut last, (90, ActivePort::Unchosen)));
        assert!(is_starting_point(&mut last, (90, ActivePort::Unchosen)));
        assert!(is_starting_point(&mut last, (90, speaker())));
        assert!(!is_starting_point(&mut last, (90, speaker())));
        assert!(is_starting_point(&mut last, (91, ActivePort::Portless)));
        assert!(!is_starting_point(&mut last, (91, ActivePort::Portless)));
    }

    fn test_stream(id: u32, app_id: &str, processes: Vec<i32>) -> AudioStreamState {
        AudioStreamState {
            id,
            name: format!("stream-{id}"),
            app_id: app_id.to_owned(),
            processes,
            device: 1,
            level_percent: 100,
            muted: false,
            active: true,
        }
    }

    unsafe extern "C" fn count_signal(mainloop: *mut PaThreadedMainloop, _wait: c_int) {
        if mainloop.is_null() {
            return;
        }
        // SAFETY: tests pass a live `&AtomicUsize` pointer through `mainloop`.
        let counter = unsafe { &*mainloop.cast::<AtomicUsize>() };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn fake_proplist_gets(
        _proplist: *const PaProplist,
        key: *const c_char,
    ) -> *const c_char {
        if key.is_null() {
            return ptr::null();
        }
        // SAFETY: callers pass static NUL-terminated property names.
        let key = unsafe { CStr::from_ptr(key) };
        if key == c"application.id" {
            c"org.example.client".as_ptr()
        } else {
            ptr::null()
        }
    }

    #[test]
    fn populate_stream_clients_memoizes_and_preserves_app_id_precedence() {
        let mut streams = vec![
            test_stream(1, "org.example.per_stream", Vec::new()),
            test_stream(2, "", Vec::new()),
            test_stream(3, "", Vec::new()),
            test_stream(4, "org.example.override", Vec::new()),
            test_stream(5, "", vec![999]),
            test_stream(6, "", Vec::new()),
        ];
        let clients = [42, 42, 7, 7, 42, PA_INVALID_INDEX];
        let mut lookups = Vec::new();

        populate_stream_clients(&mut streams, &clients, |client| {
            lookups.push(client);
            match client {
                42 => ("org.example.client42".to_owned(), vec![100, 10]),
                7 => ("org.example.client7".to_owned(), vec![200]),
                other => panic!("unexpected client lookup {other}"),
            }
        });

        assert_eq!(lookups, vec![42, 7]);
        assert_eq!(streams[0].app_id, "org.example.per_stream");
        assert_eq!(streams[0].processes, vec![100, 10]);
        assert_eq!(streams[1].app_id, "org.example.client42");
        assert_eq!(streams[1].processes, vec![100, 10]);
        assert_eq!(streams[2].app_id, "org.example.client7");
        assert_eq!(streams[2].processes, vec![200]);
        assert_eq!(streams[3].app_id, "org.example.override");
        assert_eq!(streams[3].processes, vec![200]);
        assert_eq!(streams[4].app_id, "");
        assert_eq!(streams[4].processes, vec![999]);
        assert_eq!(streams[5].app_id, "");
        assert!(streams[5].processes.is_empty());
    }

    #[test]
    fn on_success_updates_pulse_query_and_signals() {
        let signals = AtomicUsize::new(0);
        let query = SuccessQuery {
            mainloop: (&signals as *const AtomicUsize).cast_mut().cast(),
            signal: count_signal,
            extra: (),
            state: Mutex::default(),
        };
        let userdata = (&query as *const SuccessQuery).cast_mut().cast();

        // SAFETY: `query` and `signals` remain live for the callback invocation.
        unsafe { on_success(ptr::null_mut(), 1, userdata) };

        let state = lock_unpoisoned(&query.state);
        assert!(state.done);
        assert!(state.success);
        assert_eq!(signals.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn on_source_list_handles_absent_and_present_default_source() {
        let mut volume = PaCVolume {
            channels: 2,
            values: [0; 32],
        };
        volume.values[0] = 65_536;
        volume.values[1] = 65_536;

        let make_source = |index: u32, name: &'static CStr, monitor_source: u32| PaSinkInfoPrefix {
            name: name.as_ptr(),
            index,
            description: name.as_ptr(),
            sample_spec: PaSampleSpec::default(),
            channel_map: PaChannelMap::default(),
            owner_module: 0,
            volume,
            mute: 0,
            monitor_source,
            monitor_source_name: ptr::null(),
            latency: 0,
            driver: ptr::null(),
            flags: 0,
            proplist: ptr::null_mut(),
            configured_latency: 0,
            base_volume: 65_536,
            state: 0,
            n_volume_steps: 0,
            card: 0,
            n_ports: 0,
            ports: ptr::null_mut(),
            active_port: ptr::null_mut(),
        };

        let monitor = make_source(1, c"speaker.monitor", 9);
        let mic = make_source(2, c"mic.usb", PA_INVALID_INDEX);

        let signals = AtomicUsize::new(0);
        let query_without_default = SourceListQuery {
            mainloop: (&signals as *const AtomicUsize).cast_mut().cast(),
            signal: count_signal,
            extra: None,
            state: Mutex::default(),
        };
        let userdata = (&query_without_default as *const SourceListQuery)
            .cast_mut()
            .cast();
        // SAFETY: query, signals, and stack source records stay live across callbacks.
        unsafe {
            on_source_list(ptr::null_mut(), &monitor, 0, userdata);
            on_source_list(ptr::null_mut(), &mic, 0, userdata);
            assert_eq!(signals.load(Ordering::Relaxed), 0);
            on_source_list(ptr::null_mut(), ptr::null(), 1, userdata);
        }
        {
            let state = lock_unpoisoned(&query_without_default.state);
            assert!(state.done);
            assert!(state.success);
            assert!(state.active.is_none());
            assert_eq!(state.devices.len(), 1);
            assert_eq!(state.devices[0].name, "mic.usb");
            assert!(!state.devices[0].active);
            assert_eq!(signals.load(Ordering::Relaxed), 1);
        }

        let signals = AtomicUsize::new(0);
        let query_with_default = SourceListQuery {
            mainloop: (&signals as *const AtomicUsize).cast_mut().cast(),
            signal: count_signal,
            extra: Some(c"mic.usb".to_owned()),
            state: Mutex::default(),
        };
        let userdata = (&query_with_default as *const SourceListQuery)
            .cast_mut()
            .cast();
        // SAFETY: query, signals, and stack source record stay live across callbacks.
        unsafe {
            on_source_list(ptr::null_mut(), &mic, 0, userdata);
            on_source_list(ptr::null_mut(), ptr::null(), 1, userdata);
        }
        let state = lock_unpoisoned(&query_with_default.state);
        assert!(state.done);
        assert!(state.success);
        assert_eq!(state.devices.len(), 1);
        assert!(state.devices[0].active);
        assert_eq!(state.active.as_ref().map(|active| active.index), Some(2));
        assert_eq!(state.active.as_ref().map(|active| active.channels), Some(2));
        assert_eq!(signals.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn on_client_info_captures_app_id_and_signals_on_end() {
        let signals = AtomicUsize::new(0);
        let query = ClientQuery {
            mainloop: (&signals as *const AtomicUsize).cast_mut().cast(),
            signal: count_signal,
            extra: fake_proplist_gets,
            state: Mutex::default(),
        };
        let userdata = (&query as *const ClientQuery).cast_mut().cast();
        let mut fake_proplist = 0u8;
        let info = PaClientInfo {
            index: 42,
            name: c"client".as_ptr(),
            owner_module: 0,
            driver: ptr::null(),
            proplist: (&mut fake_proplist as *mut u8).cast::<PaProplist>(),
        };

        // SAFETY: query, signals, and info remain live across callbacks;
        // fake_proplist_gets ignores the opaque proplist pointer.
        unsafe {
            on_client_info(ptr::null_mut(), &info, 0, userdata);
            assert_eq!(signals.load(Ordering::Relaxed), 0);
            on_client_info(ptr::null_mut(), ptr::null(), 1, userdata);
        }

        let state = lock_unpoisoned(&query.state);
        assert!(state.done);
        assert_eq!(state.app_id, "org.example.client");
        assert!(state.processes.is_empty());
        assert_eq!(signals.load(Ordering::Relaxed), 1);
    }
}
