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
        unsafe {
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

            (api.mainloop_lock)(mainloop);
            let query = SuccessQuery {
                mainloop,
                signal: api.mainloop_signal,
                state: Mutex::new(SuccessQueryState {
                    done: false,
                    success: false,
                }),
            };
            let operation = (api.context_subscribe)(
                context,
                PA_SUBSCRIPTION_MASK_SINK
                    | PA_SUBSCRIPTION_MASK_SOURCE
                    | PA_SUBSCRIPTION_MASK_SINK_INPUT
                    | PA_SUBSCRIPTION_MASK_SOURCE_OUTPUT
                    | PA_SUBSCRIPTION_MASK_SERVER,
                Some(on_success),
                (&query as *const SuccessQuery).cast_mut().cast(),
            );
            let subscribed = wait_for_success(api, &connection, operation, &query);
            (api.mainloop_unlock)(mainloop);
            if !subscribed {
                connection.close();
                return Err("could not subscribe to PulseAudio state changes");
            }
            info!("Denial Rust audio connected through native libpulse");
            Ok(connection)
        }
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

struct ServerQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    state: Mutex<ServerQueryState>,
}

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
    unsafe { (query.signal)(query.mainloop, 0) };
}

struct SinkQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    state: Mutex<SinkQueryState>,
}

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
}

struct SinkListQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    default_sink: CString,
    state: Mutex<SinkListQueryState>,
}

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
        unsafe { (*info.active_port).available != PA_PORT_AVAILABLE_NO }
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
                active: name == query.default_sink.as_c_str(),
                available: sink_is_available(info),
            });
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { (query.signal)(query.mainloop, 0) };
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
            });
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { (query.signal)(query.mainloop, 0) };
    }
}

struct SinkInputQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    state: Mutex<SinkInputQueryState>,
}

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
        unsafe { (query.signal)(query.mainloop, 0) };
    }
}

struct SinkInputListQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    cvolume_avg: unsafe extern "C" fn(*const PaCVolume) -> u32,
    state: Mutex<SinkInputListQueryState>,
}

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
        let average = unsafe { (query.cvolume_avg)(&info.volume) };
        state.clients.push(info.client);
        state.streams.push(AudioStreamState {
            id: info.index,
            // SAFETY: every inspected string is owned by libpulse for callback life.
            name: unsafe { pulse_stream_name(query.proplist_gets, info.proplist, info.name) },
            // SAFETY: as for the name.
            app_id: unsafe { pulse_stream_app(query.proplist_gets, info.proplist) },
            // SAFETY: as for the name.
            processes: unsafe { pulse_stream_processes(query.proplist_gets, info.proplist) },
            device: info.sink,
            level_percent: ((f64::from(average) / 65_536.0).clamp(0.0, 1.0) * 100.0).round() as u8,
            muted: info.mute != 0,
        });
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { (query.signal)(query.mainloop, 0) };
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

struct SuccessQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    state: Mutex<SuccessQueryState>,
}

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
    unsafe { (query.signal)(query.mainloop, 0) };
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

/// The default output and the default input.
fn query_defaults(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<(Option<CString>, Option<CString>)> {
    // SAFETY: the threaded mainloop lock serializes every context operation;
    // the stack query stays live until wait_for_operation finishes or cancels it.
    unsafe {
        let query = ServerQuery {
            mainloop: connection.mainloop,
            signal: api.mainloop_signal,
            state: Mutex::new(ServerQueryState {
                done: false,
                sink: None,
                source: None,
            }),
        };
        (api.mainloop_lock)(connection.mainloop);
        let operation = (api.context_get_server_info)(
            connection.context,
            Some(on_server_info),
            (&query as *const ServerQuery).cast_mut().cast(),
        );
        if operation.is_null() {
            (api.mainloop_unlock)(connection.mainloop);
            return None;
        }
        wait_for_operation(api, connection, operation, || {
            lock_unpoisoned(&query.state).done
        });
        (api.mainloop_unlock)(connection.mainloop);
        let mut state = lock_unpoisoned(&query.state);
        Some((state.sink.take(), state.source.take()))
    }
}

fn query_sink(api: &PulseApi, connection: &PulseConnection, sink: &CStr) -> Option<PulseSinkState> {
    // SAFETY: see query_defaults; the same ownership and locking rules
    // apply to this introspection operation.
    unsafe {
        let query = SinkQuery {
            mainloop: connection.mainloop,
            signal: api.mainloop_signal,
            state: Mutex::new(SinkQueryState {
                done: false,
                sink: None,
            }),
        };
        (api.mainloop_lock)(connection.mainloop);
        let operation = (api.context_get_sink_info_by_name)(
            connection.context,
            sink.as_ptr(),
            Some(on_sink_info),
            (&query as *const SinkQuery).cast_mut().cast(),
        );
        if operation.is_null() {
            (api.mainloop_unlock)(connection.mainloop);
            return None;
        }
        wait_for_operation(api, connection, operation, || {
            lock_unpoisoned(&query.state).done
        });
        (api.mainloop_unlock)(connection.mainloop);
        lock_unpoisoned(&query.state).sink.take()
    }
}

fn query_audio_devices(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<Vec<AudioDeviceState>> {
    let default_sink = query_default_sink(api, connection)?;
    // SAFETY: the threaded-mainloop lock serializes the list operation and
    // the callback copies all server-owned strings before returning.
    unsafe {
        let query = SinkListQuery {
            mainloop: connection.mainloop,
            signal: api.mainloop_signal,
            default_sink,
            state: Mutex::new(SinkListQueryState {
                done: false,
                success: false,
                devices: Vec::with_capacity(8),
            }),
        };
        (api.mainloop_lock)(connection.mainloop);
        let operation = (api.context_get_sink_info_list)(
            connection.context,
            Some(on_sink_list),
            (&query as *const SinkListQuery).cast_mut().cast(),
        );
        if operation.is_null() {
            (api.mainloop_unlock)(connection.mainloop);
            return None;
        }
        wait_for_operation(api, connection, operation, || {
            lock_unpoisoned(&query.state).done
        });
        (api.mainloop_unlock)(connection.mainloop);
        let mut state = lock_unpoisoned(&query.state);
        state
            .devices
            .sort_by_cached_key(|device| device.description.to_lowercase());
        state.success.then(|| std::mem::take(&mut state.devices))
    }
}

fn query_sink_input(
    api: &PulseApi,
    connection: &PulseConnection,
    stream_id: u32,
) -> Option<PulseSinkInputState> {
    // SAFETY: the threaded-mainloop lock serializes this operation and the
    // stack query stays live until wait_for_operation finishes or cancels it.
    unsafe {
        let query = SinkInputQuery {
            mainloop: connection.mainloop,
            signal: api.mainloop_signal,
            state: Mutex::new(SinkInputQueryState {
                done: false,
                input: None,
            }),
        };
        (api.mainloop_lock)(connection.mainloop);
        let operation = (api.context_get_sink_input_info)(
            connection.context,
            stream_id,
            Some(on_sink_input_info),
            (&query as *const SinkInputQuery).cast_mut().cast(),
        );
        if operation.is_null() {
            (api.mainloop_unlock)(connection.mainloop);
            return None;
        }
        wait_for_operation(api, connection, operation, || {
            lock_unpoisoned(&query.state).done
        });
        (api.mainloop_unlock)(connection.mainloop);
        lock_unpoisoned(&query.state).input.take()
    }
}

fn query_sink_inputs(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<Vec<AudioStreamState>> {
    // SAFETY: the threaded-mainloop lock serializes this operation and the
    // callback never retains any server-owned pointers.
    unsafe {
        let query = SinkInputListQuery {
            mainloop: connection.mainloop,
            signal: api.mainloop_signal,
            proplist_gets: api.proplist_gets,
            cvolume_avg: api.cvolume_avg,
            state: Mutex::new(SinkInputListQueryState {
                done: false,
                success: false,
                streams: Vec::with_capacity(16),
                clients: Vec::with_capacity(16),
            }),
        };
        (api.mainloop_lock)(connection.mainloop);
        let operation = (api.context_get_sink_input_info_list)(
            connection.context,
            Some(on_sink_input_list),
            (&query as *const SinkInputListQuery).cast_mut().cast(),
        );
        if operation.is_null() {
            (api.mainloop_unlock)(connection.mainloop);
            return None;
        }
        wait_for_operation(api, connection, operation, || {
            lock_unpoisoned(&query.state).done
        });
        (api.mainloop_unlock)(connection.mainloop);
        take_streams(api, connection, &query)
    }
}

fn wait_for_success(
    api: &PulseApi,
    connection: &PulseConnection,
    operation: *mut PaOperation,
    query: &SuccessQuery,
) -> bool {
    if operation.is_null() {
        return false;
    }
    // SAFETY: caller holds the threaded mainloop lock; query stays alive until
    // wait_for_operation finishes or cancels the operation.
    unsafe {
        wait_for_operation(api, connection, operation, || {
            lock_unpoisoned(&query.state).done
        });
    }
    lock_unpoisoned(&query.state).success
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
    // PipeWire's own clients say who they are once, not on every stream.
    for (stream, client) in streams.iter_mut().zip(clients) {
        if stream.processes.is_empty() && client != PA_INVALID_INDEX {
            name_stream_client(api, connection, client, stream);
        }
    }
    Some(streams)
}

struct ClientQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    state: Mutex<ClientQueryState>,
}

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
            state.app_id = pulse_stream_app(query.proplist_gets, (*info).proplist);
            state.processes = pulse_stream_processes(query.proplist_gets, (*info).proplist);
        }
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { (query.signal)(query.mainloop, 0) };
    }
}

fn name_stream_client(
    api: &PulseApi,
    connection: &PulseConnection,
    client: u32,
    stream: &mut AudioStreamState,
) {
    let query = ClientQuery {
        mainloop: connection.mainloop,
        signal: api.mainloop_signal,
        proplist_gets: api.proplist_gets,
        state: Mutex::default(),
    };
    run_list(
        api,
        connection,
        || lock_unpoisoned(&query.state).done,
        |context| {
            // SAFETY: the query lives through run_list's wait.
            unsafe {
                (api.context_get_client_info)(
                    context,
                    client,
                    Some(on_client_info),
                    (&query as *const ClientQuery).cast_mut().cast(),
                )
            }
        },
    );
    let mut state = lock_unpoisoned(&query.state);
    stream.processes = std::mem::take(&mut state.processes);
    if stream.app_id.is_empty() {
        stream.app_id = std::mem::take(&mut state.app_id);
    }
}

/// Runs one operation that only answers whether it worked.
fn apply_operation(
    api: &PulseApi,
    connection: &PulseConnection,
    start: impl FnOnce(*mut PaContext, SuccessCallback, *mut c_void) -> *mut PaOperation,
) -> bool {
    let query = SuccessQuery {
        mainloop: connection.mainloop,
        signal: api.mainloop_signal,
        state: Mutex::new(SuccessQueryState {
            done: false,
            success: false,
        }),
    };
    // SAFETY: the threaded-mainloop lock serializes the context operation, and
    // the query and everything `start` borrows live through the wait.
    unsafe { (api.mainloop_lock)(connection.mainloop) };
    let operation = start(
        connection.context,
        Some(on_success),
        (&query as *const SuccessQuery).cast_mut().cast(),
    );
    let applied = wait_for_success(api, connection, operation, &query);
    // SAFETY: balances the lock acquired above.
    unsafe { (api.mainloop_unlock)(connection.mainloop) };
    applied
}

fn read_pulse_state(api: &PulseApi, connection: &PulseConnection) -> Option<(f64, bool)> {
    let sink = query_default_sink(api, connection)?;
    let state = query_sink(api, connection, &sink)?;
    Some((pulse_level(api, &state.volume), state.muted))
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

fn set_pulse_level(api: &PulseApi, connection: &PulseConnection, target: f64) -> Option<f64> {
    let sink = query_default_sink(api, connection)?;
    let state = query_sink(api, connection, &sink)?;
    let target = target.clamp(0.0, MAX_AUDIO_LEVEL);
    let volume = pulse_volume(api, state.channels, target);
    // SAFETY: see apply_operation.
    let applied = apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_sink_volume_by_name)(context, sink.as_ptr(), &volume, done, data)
    });
    if !applied {
        return None;
    }
    // Raising a level is an explicit request to hear that output.
    if target > 0.0 && state.muted && !mute_pulse_sink(api, connection, &sink, false) {
        return None;
    }
    Some(target.clamp(0.0, 1.0))
}

fn adjust_pulse_level(api: &PulseApi, connection: &PulseConnection, delta: f64) -> Option<f64> {
    let sink = query_default_sink(api, connection)?;
    let state = query_sink(api, connection, &sink)?;
    // SAFETY: state.volume is a valid pa_cvolume copied from libpulse.
    let current = unsafe { (api.cvolume_avg)(&state.volume) } as f64 / 65_536.0;
    let target = (current + delta).clamp(0.0, MAX_AUDIO_LEVEL);
    set_pulse_level(api, connection, target)
}

fn mute_pulse_sink(api: &PulseApi, connection: &PulseConnection, sink: &CStr, muted: bool) -> bool {
    // SAFETY: see apply_operation.
    apply_operation(api, connection, |context, done, data| unsafe {
        (api.context_set_sink_mute_by_name)(context, sink.as_ptr(), c_int::from(muted), done, data)
    })
}

fn toggle_pulse_mute(api: &PulseApi, connection: &PulseConnection) -> Option<()> {
    let sink = query_default_sink(api, connection)?;
    let state = query_sink(api, connection, &sink)?;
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

struct SourceListQuery {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    default_source: Option<CString>,
    state: Mutex<SourceListQueryState>,
}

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
            let active = query.default_source.as_deref() == Some(name);
            if active {
                state.active = Some(PulseSinkState {
                    index: info.index,
                    volume: info.volume,
                    channels: info.volume.channels,
                    muted: info.mute != 0,
                    available: sink_is_available(info),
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
        unsafe { (query.signal)(query.mainloop, 0) };
    }
}

/// The microphones, and the state of the one in use.
fn query_sources(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<(Vec<AudioDeviceState>, Option<PulseSinkState>)> {
    let query = SourceListQuery {
        mainloop: connection.mainloop,
        signal: api.mainloop_signal,
        default_source: query_default_source(api, connection),
        state: Mutex::default(),
    };
    run_list(
        api,
        connection,
        || lock_unpoisoned(&query.state).done,
        |context| {
            // SAFETY: the query lives through run_list's wait.
            unsafe {
                (api.context_get_source_info_list)(
                    context,
                    Some(on_source_list),
                    (&query as *const SourceListQuery).cast_mut().cast(),
                )
            }
        },
    );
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
        // SAFETY: every inspected value is owned by libpulse for callback life.
        state.clients.push(info.client);
        state.streams.push(unsafe {
            AudioStreamState {
                id: info.index,
                name: pulse_stream_name(query.proplist_gets, info.proplist, info.name),
                app_id: pulse_stream_app(query.proplist_gets, info.proplist),
                processes: pulse_stream_processes(query.proplist_gets, info.proplist),
                device: info.source,
                level_percent: ((f64::from((query.cvolume_avg)(&info.volume)) / 65_536.0)
                    .clamp(0.0, 1.0)
                    * 100.0)
                    .round() as u8,
                muted: info.mute != 0,
            }
        });
    }
    let done = state.done;
    drop(state);
    if done {
        // SAFETY: this is the live mainloop associated with the query.
        unsafe { (query.signal)(query.mainloop, 0) };
    }
}

fn query_source_outputs(
    api: &PulseApi,
    connection: &PulseConnection,
) -> Option<Vec<AudioStreamState>> {
    let query = SinkInputListQuery {
        mainloop: connection.mainloop,
        signal: api.mainloop_signal,
        proplist_gets: api.proplist_gets,
        cvolume_avg: api.cvolume_avg,
        state: Mutex::new(SinkInputListQueryState {
            done: false,
            success: false,
            streams: Vec::new(),
            clients: Vec::new(),
        }),
    };
    run_list(
        api,
        connection,
        || lock_unpoisoned(&query.state).done,
        |context| {
            // SAFETY: the query lives through run_list's wait.
            unsafe {
                (api.context_get_source_output_info_list)(
                    context,
                    Some(on_source_output_list),
                    (&query as *const SinkInputListQuery).cast_mut().cast(),
                )
            }
        },
    );
    take_streams(api, connection, &query)
}

/// Starts a list operation and waits until its callback reports the end.
fn run_list(
    api: &PulseApi,
    connection: &PulseConnection,
    done: impl Fn() -> bool,
    start: impl FnOnce(*mut PaContext) -> *mut PaOperation,
) {
    // SAFETY: the threaded-mainloop lock serializes the context operation.
    unsafe {
        (api.mainloop_lock)(connection.mainloop);
        let operation = start(connection.context);
        if !operation.is_null() {
            wait_for_operation(api, connection, operation, done);
        }
        (api.mainloop_unlock)(connection.mainloop);
    }
}

fn read_pulse_inputs(api: &PulseApi, connection: &PulseConnection) -> Option<AudioInputState> {
    let (devices, active) = query_sources(api, connection)?;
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
            let Some((_, Some(active))) = query_sources(api, connection) else {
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
    let mut failure_latched = false;
    // Nobody hears about microphones before someone asked for them.
    let mut inputs_watched = false;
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
        let mut changes = Vec::new();

        let mut absorb = |command: AudioCommand| -> bool {
            match command {
                AudioCommand::ReadLevel => state_requested = true,
                AudioCommand::SetLevel {
                    level: next,
                    request_serial: serial,
                } => {
                    level = Some(next.clamp(0.0, 1.0));
                    delta = 0.0;
                    adjusted = false;
                    request_serial = serial;
                    state_requested = true;
                }
                AudioCommand::SetCallVolume(step) => {
                    calls.handle(call_volume::Change::Set(step), &events);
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
                AudioCommand::RequestStreams => streams_requested = true,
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
                AudioCommand::InputsChanged => inputs_requested |= inputs_watched,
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
        if !(state_requested || streams_requested || devices_requested || inputs_requested) {
            continue;
        }
        let Some(api) = &api else { continue };
        if connection.is_none() {
            match PulseConnection::connect(api, subscription_commands.clone()) {
                Ok(active) => connection = Some(active),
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
            if let Some((level, muted)) = read_pulse_state(api, active) {
                let _ = events.try_send(SystemControlEvent::AudioLevel {
                    level,
                    muted,
                    from_key: adjusted,
                    limit_reached: adjusted && (level <= 0.0 || level >= 1.0),
                    request_serial,
                });
            } else {
                operation_failed = true;
            }
        }
        if !operation_failed && streams_requested {
            if let Some(streams) = query_sink_inputs(api, active) {
                let _ = events.try_send(SystemControlEvent::AudioStreams(streams));
            } else {
                operation_failed = true;
            }
        }
        if !operation_failed && devices_requested {
            if let Some(devices) = query_audio_devices(api, active) {
                let _ = events.try_send(SystemControlEvent::AudioDevices(devices));
            } else {
                operation_failed = true;
            }
        }
        if !operation_failed && inputs_requested {
            if let Some(inputs) = read_pulse_inputs(api, active) {
                let _ = events.try_send(SystemControlEvent::AudioInputs(inputs));
            } else {
                operation_failed = true;
            }
        }
        if operation_failed {
            if !std::mem::replace(&mut failure_latched, true) {
                warn!("native PulseAudio operation failed; reconnecting");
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
