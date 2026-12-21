use super::*;
use futures_lite::{StreamExt, future};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::sync::atomic::{AtomicU64, Ordering};

const SUSPEND_MODE_DIRECTORY: &str = "denial";
const SLEEP_MONITOR_RECONNECT_DELAY: Duration = Duration::from_secs(2);
static SUSPEND_MODE_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) async fn run_session_worker(commands: async_channel::Receiver<SessionCommand>) {
    while let Ok(command) = commands.recv().await {
        match command {
            SessionCommand::SetSuspendMode(mode) => {
                if let Err(error) = synchronize_suspend_mode(mode) {
                    warn!(%error, "could not publish the selected suspend mode");
                }
            }
            SessionCommand::Power {
                action,
                interactive,
            } => {
                // Spawn power requests independently on the shared async
                // executor so an interactive polkit wait never delays suspend
                // mode updates or shutdown cleanup.
                let spawned = denial_platform::services::spawn(async move {
                    if let Err(error) = perform_power_action(action, interactive).await {
                        warn!(%error, ?action, "system power action failed");
                    }
                });
                match spawned {
                    Ok(task) => task.detach(),
                    Err(error) => warn!(%error, ?action, "could not schedule system power action"),
                }
            }
            SessionCommand::Stop => break,
        }
    }
    if let Err(error) = remove_suspend_mode_marker() {
        warn!(%error, "could not remove the suspend mode marker");
    }
}

pub(super) async fn run_sleep_monitor(shared: Arc<SleepMonitorShared>) {
    while !shared.stopping() {
        if let Err(error) = monitor_sleep_transitions(&shared).await
            && !shared.stopping()
        {
            warn!(%error, "logind sleep monitoring is unavailable; retrying");
        }
        shared.set_sleep_block_inhibited(false);
        shared.release_delay_inhibitor();
        shared.release_shutdown_delay_inhibitor();
        shared.release_power_key_inhibitor();
        future::race(shared.stopped(), async {
            async_io::Timer::after(SLEEP_MONITOR_RECONNECT_DELAY).await;
        })
        .await;
    }
}

async fn monitor_sleep_transitions(shared: &Arc<SleepMonitorShared>) -> Result<(), String> {
    let connection = denial_platform::bus::system()
        .await
        .map_err(|error| format!("could not connect to the system bus: {error}"))?;
    let manager = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&connection)
        .destination("org.freedesktop.login1")
        .and_then(|builder| builder.path("/org/freedesktop/login1"))
        .and_then(|builder| builder.interface("org.freedesktop.login1.Manager"))
        .map_err(|error| format!("could not open the logind manager: {error}"))?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("could not open the logind manager: {error}"))?;
    let properties = zbus::fdo::PropertiesProxy::builder(&connection)
        .destination("org.freedesktop.login1")
        .and_then(|builder| builder.path("/org/freedesktop/login1"))
        .map_err(|error| format!("could not open logind properties: {error}"))?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("could not open logind properties: {error}"))?;
    let mut property_changes = properties
        .receive_properties_changed()
        .await
        .map_err(|error| format!("could not subscribe to logind PropertiesChanged: {error}"))?;
    match read_sleep_block_inhibited(&manager).await {
        Ok(inhibited) => shared.set_sleep_block_inhibited(inhibited),
        Err(error) => warn!(%error, "could not read initial logind BlockInhibited state"),
    }
    if let Err(error) = acquire_power_key_inhibitor(&manager, shared).await {
        warn!(%error, "could not acquire the logind power-key inhibitor");
    }
    let mut signals = manager
        .receive_signal("PrepareForSleep")
        .await
        .map_err(|error| format!("could not subscribe to PrepareForSleep: {error}"))?;
    if let Err(error) = acquire_sleep_delay(&manager, shared).await {
        warn!(%error, "could not acquire the logind sleep delay inhibitor");
    }
    let mut shutdown_signals = manager
        .receive_signal("PrepareForShutdown")
        .await
        .map_err(|error| format!("could not subscribe to PrepareForShutdown: {error}"))?;
    if let Err(error) = acquire_shutdown_delay(&manager, shared).await {
        warn!(%error, "could not acquire the logind shutdown delay inhibitor");
    }

    loop {
        if shared.stopping() {
            return Ok(());
        }
        let signal = future::race(
            async { Some(LogindSignal::Sleep(signals.next().await)) },
            future::race(
                async { Some(LogindSignal::Shutdown(shutdown_signals.next().await)) },
                future::race(
                    async { Some(LogindSignal::PropertiesChanged(property_changes.next().await)) },
                    async {
                        shared.stopped().await;
                        None
                    },
                ),
            ),
        )
        .await;
        let message = match signal {
            None => return Ok(()),
            Some(LogindSignal::Sleep(message)) => message,
            Some(LogindSignal::Shutdown(message)) => {
                let message =
                    message.ok_or_else(|| "PrepareForShutdown stream ended".to_owned())?;
                let preparing = message
                    .body()
                    .deserialize::<bool>()
                    .map_err(|error| format!("could not decode PrepareForShutdown: {error}"))?;
                if preparing {
                    info!("logind is about to power off or reboot");
                    shared.publish(SleepTransition::ShuttingDown);
                } else if let Err(error) = acquire_shutdown_delay(&manager, shared).await {
                    // A cancelled shutdown: be ready for the next one.
                    warn!(%error, "could not reacquire the logind shutdown delay inhibitor");
                }
                continue;
            }
            Some(LogindSignal::PropertiesChanged(signal)) => {
                let signal =
                    signal.ok_or_else(|| "logind PropertiesChanged stream ended".to_owned())?;
                handle_manager_properties_changed(&manager, shared, signal).await;
                continue;
            }
        };
        let message = message.ok_or_else(|| "PrepareForSleep stream ended".to_owned())?;
        let preparing = message
            .body()
            .deserialize::<bool>()
            .map_err(|error| format!("could not decode PrepareForSleep: {error}"))?;
        if preparing {
            shared.publish(SleepTransition::Preparing);
            info!("logind requested sleep preparation");
        } else {
            // Arm the next cycle before publishing resume. The compositor may
            // finish processing this event immediately and must not release
            // the newly acquired inhibitor as if it belonged to the old one.
            if let Err(error) = acquire_sleep_delay(&manager, shared).await {
                warn!(%error, "could not reacquire the logind sleep delay inhibitor");
            }
            shared.publish(SleepTransition::Resumed);
            info!("logind completed the sleep transition");
        }
    }
}

async fn acquire_sleep_delay(
    manager: &zbus::Proxy<'_>,
    shared: &SleepMonitorShared,
) -> Result<(), String> {
    let inhibitor: zbus::zvariant::OwnedFd = manager
        .call(
            "Inhibit",
            &(
                "sleep",
                "Denial",
                "Secure the compositor session before system sleep",
                "delay",
            ),
        )
        .await
        .map_err(|error| format!("logind Inhibit failed: {error}"))?;
    shared.install_delay_inhibitor(inhibitor.into());
    Ok(())
}

enum LogindSignal {
    Sleep(Option<zbus::Message>),
    Shutdown(Option<zbus::Message>),
    PropertiesChanged(Option<zbus::fdo::PropertiesChanged>),
}

fn block_inhibited_holds_sleep(inhibited: &str) -> bool {
    inhibited.split(':').any(|token| token == "sleep")
}

async fn read_sleep_block_inhibited(manager: &zbus::Proxy<'_>) -> Result<bool, String> {
    let inhibited: String = manager
        .get_property("BlockInhibited")
        .await
        .map_err(|error| format!("could not read logind BlockInhibited: {error}"))?;
    Ok(block_inhibited_holds_sleep(&inhibited))
}

async fn handle_manager_properties_changed(
    manager: &zbus::Proxy<'_>,
    shared: &SleepMonitorShared,
    signal: zbus::fdo::PropertiesChanged,
) {
    let args = match signal.args() {
        Ok(args) => args,
        Err(error) => {
            warn!(%error, "could not decode logind PropertiesChanged");
            return;
        }
    };
    if args.interface_name.as_str() != "org.freedesktop.login1.Manager" {
        return;
    }
    if let Some(value) = args.changed_properties.get("BlockInhibited") {
        match value.downcast_ref::<&str>() {
            Ok(inhibited) => {
                shared.set_sleep_block_inhibited(block_inhibited_holds_sleep(inhibited));
            }
            Err(error) => {
                warn!(%error, "could not decode logind BlockInhibited value");
            }
        }
        return;
    }
    if args
        .invalidated_properties
        .iter()
        .any(|name| *name == "BlockInhibited")
    {
        match read_sleep_block_inhibited(manager).await {
            Ok(inhibited) => shared.set_sleep_block_inhibited(inhibited),
            Err(error) => warn!(%error, "could not refresh invalidated logind BlockInhibited"),
        }
    }
}

async fn acquire_shutdown_delay(
    manager: &zbus::Proxy<'_>,
    shared: &SleepMonitorShared,
) -> Result<(), String> {
    let inhibitor: zbus::zvariant::OwnedFd = manager
        .call(
            "Inhibit",
            &(
                "shutdown",
                "Denial",
                "Let apps quit while their display is still there",
                "delay",
            ),
        )
        .await
        .map_err(|error| format!("logind Inhibit failed: {error}"))?;
    shared.install_shutdown_delay_inhibitor(inhibitor.into());
    Ok(())
}

async fn acquire_power_key_inhibitor(
    manager: &zbus::Proxy<'_>,
    shared: &SleepMonitorShared,
) -> Result<(), String> {
    let inhibitor: zbus::zvariant::OwnedFd = manager
        .call(
            "Inhibit",
            &(
                "handle-power-key",
                "Denial",
                "Handle the physical power button through Denial settings",
                "block",
            ),
        )
        .await
        .map_err(|error| format!("logind power-key Inhibit failed: {error}"))?;
    shared.install_power_key_inhibitor(inhibitor.into());
    Ok(())
}

fn synchronize_suspend_mode(mode: crate::idle_policy::SuspendMode) -> Result<(), String> {
    let path = suspend_mode_path()?;
    synchronize_suspend_mode_at(&path, mode)
}

fn remove_suspend_mode_marker() -> Result<(), String> {
    let path = suspend_mode_path()?;
    remove_suspend_mode_marker_at(&path)
}

fn suspend_mode_path() -> Result<PathBuf, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "XDG_RUNTIME_DIR is required for suspend mode selection".to_owned())?;
    if !runtime.is_absolute() {
        return Err("XDG_RUNTIME_DIR must be absolute for suspend mode selection".to_owned());
    }
    let session = std::env::var("XDG_SESSION_ID")
        .map_err(|_| "XDG_SESSION_ID is required for suspend mode selection".to_owned())?;
    if session.is_empty()
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err("XDG_SESSION_ID is invalid for suspend mode selection".to_owned());
    }
    Ok(runtime
        .join(SUSPEND_MODE_DIRECTORY)
        .join(format!("suspend-mode-{session}")))
}

fn synchronize_suspend_mode_at(
    path: &Path,
    mode: crate::idle_policy::SuspendMode,
) -> Result<(), String> {
    let Some(value) = mode.kernel_value() else {
        return remove_suspend_mode_marker_at(path);
    };
    let parent = path
        .parent()
        .ok_or_else(|| "suspend mode marker has no parent directory".to_owned())?;
    match fs::symlink_metadata(parent) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "suspend mode marker parent {} is not a directory",
                parent.display()
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(parent).map_err(|error| {
                format!(
                    "could not create suspend mode marker directory {}: {error}",
                    parent.display()
                )
            })?
        }
        Err(error) => {
            return Err(format!(
                "could not inspect suspend mode marker directory {}: {error}",
                parent.display()
            ));
        }
    }
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|error| {
        format!(
            "could not secure suspend mode marker directory {}: {error}",
            parent.display()
        )
    })?;
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir()) {
        return Err(format!(
            "suspend mode marker {} is a directory",
            path.display()
        ));
    }
    let sequence = SUSPEND_MODE_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".suspend-mode-{}-{sequence}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| {
            format!(
                "could not create temporary suspend mode marker {}: {error}",
                temporary.display()
            )
        })?;
    let result = (|| -> io::Result<()> {
        writeln!(file, "{value}")?;
        file.sync_data()?;
        fs::rename(&temporary, path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not commit suspend mode marker {}: {error}",
            path.display()
        ));
    }
    Ok(())
}

fn remove_suspend_mode_marker_at(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Err(format!(
            "suspend mode marker {} is a directory",
            path.display()
        )),
        Ok(_) => fs::remove_file(path).map_err(|error| {
            format!(
                "could not remove suspend mode marker {}: {error}",
                path.display()
            )
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "could not inspect suspend mode marker {}: {error}",
            path.display()
        )),
    }
}

async fn perform_power_action(
    action: crate::idle_policy::PowerButtonAction,
    interactive: bool,
) -> Result<(), String> {
    let method = action
        .logind_method()
        .ok_or_else(|| "DPMS is not a logind power action".to_owned())?;
    let connection = denial_platform::bus::system()
        .await
        .map_err(|error| format!("could not connect to the system bus: {error}"))?;
    if interactive {
        // An interactive logind action may wait for a polkit prompt longer than
        // the shared bus method timeout. Send the call and match its reply
        // serial directly so it still reuses the shared system connection.
        let mut builder = zbus::Message::method_call("/org/freedesktop/login1", method)
            .and_then(|builder| builder.destination("org.freedesktop.login1"))
            .and_then(|builder| builder.interface("org.freedesktop.login1.Manager"))
            .map_err(|error| format!("could not build logind {method} call: {error}"))?;
        if let Some(sender) = connection.unique_name() {
            builder = builder
                .sender(sender)
                .map_err(|error| format!("could not build logind {method} call: {error}"))?;
        }
        let request = builder
            .build(&interactive)
            .map_err(|error| format!("could not build logind {method} call: {error}"))?;
        let serial = request.primary_header().serial_num();
        let mut replies = zbus::MessageStream::from(&connection);
        connection
            .send(&request)
            .await
            .map_err(|error| format!("logind {method} failed: {error}"))?;
        loop {
            let message = replies
                .next()
                .await
                .ok_or_else(|| format!("logind {method} failed: system bus closed"))?
                .map_err(|error| format!("logind {method} failed: {error}"))?;
            if message.header().reply_serial() != Some(serial) {
                continue;
            }
            match message.message_type() {
                zbus::message::Type::MethodReturn => return Ok(()),
                zbus::message::Type::Error => {
                    let error: zbus::Error = message.into();
                    return Err(format!("logind {method} failed: {error}"));
                }
                _ => continue,
            }
        }
    }
    let manager = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&connection)
        .destination("org.freedesktop.login1")
        .and_then(|builder| builder.path("/org/freedesktop/login1"))
        .and_then(|builder| builder.interface("org.freedesktop.login1.Manager"))
        .map_err(|error| format!("could not open the logind manager: {error}"))?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("could not open the logind manager: {error}"))?;
    let _: () = manager
        .call(method, &interactive)
        .await
        .map_err(|error| format!("logind {method} failed: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_suspend_mode_is_published_and_system_default_removes_it() {
        let root = std::env::temp_dir().join(format!(
            "denial-suspend-mode-{}-{}",
            std::process::id(),
            SUSPEND_MODE_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let marker = root.join("denial/suspend-mode-test");

        synchronize_suspend_mode_at(&marker, crate::idle_policy::SuspendMode::Deep).unwrap();
        assert_eq!(fs::read_to_string(&marker).unwrap(), "deep\n");
        assert_eq!(
            fs::metadata(marker.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        synchronize_suspend_mode_at(&marker, crate::idle_policy::SuspendMode::SystemDefault)
            .unwrap();
        assert!(!marker.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn block_inhibited_tokens_match_sleep_exactly() {
        assert!(!block_inhibited_holds_sleep(""));
        assert!(!block_inhibited_holds_sleep("handle-power-key"));
        assert!(!block_inhibited_holds_sleep("handle-suspend-key"));
        assert!(!block_inhibited_holds_sleep("shutdown:idle:sleep-mode"));
        assert!(block_inhibited_holds_sleep("sleep"));
        assert!(block_inhibited_holds_sleep("shutdown:sleep:idle"));
        assert!(block_inhibited_holds_sleep("handle-power-key:sleep"));
    }
}
