//! Desktop-session environment publication and systemd target lifecycle.

use super::*;

const DENIAL_SESSION_TARGET: &str = "denial-session.target";
const GRAPHICAL_SESSION_TARGET: &str = "graphical-session.target";
const SYSTEMD_DBUS_NAME: &str = "org.freedesktop.systemd1";

const PORTAL_DBUS_NAME: &str = "org.freedesktop.impl.portal.desktop.denial";
/// PipeWire's session manager by the alias every one of them takes.
const AUDIO_SESSION_MANAGER: &str = "pipewire-session-manager.service";

/// The session's programs read the person's files, so while an encrypted
/// home is locked they wait: these say what started late.
static TARGET_DEFERRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PORTAL_DEFERRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Start Denial's portal through D-Bus activation, systemd or not, off the
/// frame loop: it connects back to deniald before it owns its names. While
/// an encrypted home is locked it starts with the unlock instead.
pub(super) fn start_portal() {
    if crate::authentication::home_key::locked() {
        PORTAL_DEFERRED.store(true, std::sync::atomic::Ordering::Release);
        return;
    }
    let started = std::thread::Builder::new()
        .name("portal-start".to_owned())
        .spawn(|| {
            let result = crate::bus::blocking_session().and_then(|connection| {
                zbus::blocking::fdo::DBusProxy::new(&connection)?
                    .start_service_by_name(PORTAL_DBUS_NAME.try_into()?, 0)
                    .map_err(zbus::Error::from)
            });
            match result {
                Ok(reply) => info!(?reply, "started the portal"),
                Err(error) => warn!(%error, "could not start the portal"),
            }
        });
    if let Err(error) = started {
        warn!(%error, "could not start the portal");
    }
}

/// The PIN unlocked the encrypted home that was locked when Denial started.
/// The user manager reloads so the person's own units and autostart entries
/// exist, PipeWire's session manager, which ran before it could read their
/// volumes and devices, restarts, and the session target and the portal
/// start. Off the frame loop.
pub(super) fn start_unlocked_session() {
    use std::sync::atomic::Ordering;
    let target = TARGET_DEFERRED.swap(false, Ordering::AcqRel);
    if PORTAL_DEFERRED.swap(false, Ordering::AcqRel) {
        start_portal();
    }
    if !target {
        return;
    }
    let started = std::thread::Builder::new()
        .name("session-start".to_owned())
        .spawn(|| {
            let result = crate::bus::blocking_session()
                .map_err(Box::<dyn Error>::from)
                .and_then(|connection| start_unlocked_target(&connection));
            if let Err(error) = result {
                warn!(%error, "could not start the session after the home unlocked");
            }
        });
    if let Err(error) = started {
        warn!(%error, "could not start the session after the home unlocked");
    }
}

fn start_unlocked_target(connection: &zbus::blocking::Connection) -> Result<(), Box<dyn Error>> {
    let manager = uncached_proxy(
        connection,
        SYSTEMD_DBUS_NAME,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )?;
    let reloaded: Result<(), zbus::Error> = manager.call("Reload", &());
    if let Err(error) = reloaded {
        warn!(%error, "could not reload the user manager after the home unlocked");
    }
    let restarted: Result<zbus::zvariant::OwnedObjectPath, zbus::Error> =
        manager.call("TryRestartUnit", &(AUDIO_SESSION_MANAGER, "replace"));
    if let Err(error) = restarted {
        warn!(%error, "could not restart PipeWire's session manager after the home unlocked");
    }
    let job = start_systemd_graphical_session(connection)?;
    info!(
        target = DENIAL_SESSION_TARGET,
        job = %job,
        "queued the graphical-session target after the home unlocked"
    );
    Ok(())
}

pub(super) fn preserves_predecessor_kms_state(
    runtime_limit: RuntimeLimit,
    no_predecessor: bool,
) -> bool {
    !no_predecessor && runtime_limit != RuntimeLimit::UntilLogout
}

fn session_activation_environment(
    wayland_display: &OsStr,
    x11_display: Option<&OsStr>,
    output_control_socket: Option<&OsStr>,
    qt_platform_theme: Option<&OsStr>,
    polkit_agent: bool,
) -> Result<BTreeMap<&'static str, String>, Box<dyn Error>> {
    let wayland_display = wayland_display
        .to_str()
        .ok_or("Wayland socket name is not valid UTF-8")?;
    let qt_platform_theme = qt_platform_theme
        .unwrap_or_else(|| OsStr::new(DEFAULT_QT_QPA_PLATFORMTHEME))
        .to_str()
        .ok_or("QT_QPA_PLATFORMTHEME is not valid UTF-8")?;
    let mut environment = BTreeMap::from([
        ("DESKTOP_SESSION", String::from("Denial")),
        ("QT_QPA_PLATFORMTHEME", qt_platform_theme.to_owned()),
        ("WAYLAND_DISPLAY", wayland_display.to_owned()),
        ("XDG_CURRENT_DESKTOP", String::from("Denial")),
        ("XDG_SESSION_DESKTOP", String::from("Denial")),
        ("XDG_SESSION_TYPE", String::from("wayland")),
    ]);
    if !polkit_agent {
        // The session's agent service reads this and leaves PolicyKit to
        // whatever else the user runs.
        environment.insert("DENIAL_POLKIT_AGENT", String::from("0"));
    }
    if let Some(x11_display) = x11_display {
        environment.insert(
            "DISPLAY",
            x11_display
                .to_str()
                .ok_or("X11 display name is not valid UTF-8")?
                .to_owned(),
        );
    }
    if let Some(socket) = output_control_socket {
        environment.insert(
            "DENIAL_SOCKET",
            socket
                .to_str()
                .ok_or("Denial control socket path is not valid UTF-8")?
                .to_owned(),
        );
    }
    if let Some(cursor_environment) = crate::xcursor_sentinel::environment() {
        environment.extend(
            cursor_environment
                .into_iter()
                .map(|(name, value)| (name, value.to_owned())),
        );
    }
    Ok(environment)
}

fn systemd_environment_assignments(environment: &BTreeMap<&'static str, String>) -> Vec<String> {
    environment
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect()
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct SystemdEnvironmentRestore {
    names: Vec<String>,
    assignments: Vec<String>,
}

fn systemd_environment_restore(
    published_environment: &BTreeMap<&'static str, String>,
    manager_environment: &[String],
) -> SystemdEnvironmentRestore {
    let names = published_environment
        .keys()
        .map(|name| (*name).to_owned())
        .collect();
    let assignments = manager_environment
        .iter()
        .filter(|assignment| {
            assignment
                .split_once('=')
                .is_some_and(|(name, _)| published_environment.contains_key(name))
        })
        .cloned()
        .collect();
    SystemdEnvironmentRestore { names, assignments }
}

fn uncached_proxy<'a, P>(
    connection: &zbus::blocking::Connection,
    destination: &'static str,
    path: P,
    interface: &'static str,
) -> Result<zbus::blocking::Proxy<'a>, zbus::Error>
where
    P: TryInto<zbus::zvariant::ObjectPath<'a>>,
    P::Error: Into<zbus::Error>,
{
    zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'a>>::new(connection)
        .destination(destination)?
        .path(path)?
        .interface(interface)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

fn update_dbus_activation_environment(
    connection: &zbus::blocking::Connection,
    environment: &BTreeMap<&'static str, String>,
) -> Result<(), zbus::Error> {
    let proxy = uncached_proxy(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )?;
    proxy.call("UpdateActivationEnvironment", environment)
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum SessionActivation {
    Dbus,
    Systemd(SystemdEnvironmentRestore),
}

impl SessionActivation {
    pub(super) fn into_systemd_restore(self) -> Option<SystemdEnvironmentRestore> {
        match self {
            Self::Dbus => None,
            Self::Systemd(restore) => Some(restore),
        }
    }
}

fn systemd_user_manager_runtime_available(runtime_dir: Option<&OsStr>) -> bool {
    let Some(runtime_dir) = runtime_dir else {
        return false;
    };
    let runtime_dir = Path::new(runtime_dir);
    runtime_dir.is_absolute() && runtime_dir.join("systemd").is_dir()
}

fn update_systemd_activation_environment(
    connection: &zbus::blocking::Connection,
    environment: &BTreeMap<&'static str, String>,
) -> Result<(), zbus::Error> {
    let proxy = uncached_proxy(
        connection,
        SYSTEMD_DBUS_NAME,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )?;
    proxy.call(
        "SetEnvironment",
        &systemd_environment_assignments(environment),
    )
}

fn current_systemd_activation_environment(
    connection: &zbus::blocking::Connection,
) -> Result<Vec<String>, zbus::Error> {
    let proxy = uncached_proxy(
        connection,
        SYSTEMD_DBUS_NAME,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )?;
    proxy.get_property("Environment")
}

fn restore_systemd_activation_environment(
    connection: &zbus::blocking::Connection,
    restore: &SystemdEnvironmentRestore,
) -> Result<(), zbus::Error> {
    let proxy = uncached_proxy(
        connection,
        SYSTEMD_DBUS_NAME,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )?;
    proxy.call(
        "UnsetAndSetEnvironment",
        &(restore.names.as_slice(), restore.assignments.as_slice()),
    )
}

fn change_systemd_graphical_session(
    connection: &zbus::blocking::Connection,
    method: &'static str,
    target: &'static str,
) -> Result<zbus::zvariant::OwnedObjectPath, zbus::Error> {
    let proxy = uncached_proxy(
        connection,
        SYSTEMD_DBUS_NAME,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )?;
    proxy.call(method, &(target, "replace"))
}

fn start_systemd_graphical_session(
    connection: &zbus::blocking::Connection,
) -> Result<zbus::zvariant::OwnedObjectPath, zbus::Error> {
    change_systemd_graphical_session(connection, "StartUnit", DENIAL_SESSION_TARGET)
}

pub(super) fn stop_systemd_graphical_session(
    restore: &SystemdEnvironmentRestore,
) -> Result<(), Box<dyn Error>> {
    let connection = crate::bus::blocking_session()?;
    let stop = change_systemd_graphical_session(&connection, "StopUnit", GRAPHICAL_SESSION_TARGET);
    let restore = restore_systemd_activation_environment(&connection, restore);
    match (stop, restore) {
        (Ok(_), Ok(())) => Ok(()),
        (Err(stop), Ok(())) => Err(format!(
            "could not stop {GRAPHICAL_SESSION_TARGET} through systemd: {stop}"
        )
        .into()),
        (Ok(_), Err(restore)) => {
            Err(format!("could not restore the pre-Denial systemd environment: {restore}").into())
        }
        (Err(stop), Err(restore)) => Err(format!(
            "could not stop {GRAPHICAL_SESSION_TARGET} through systemd: {stop}; could not restore the pre-Denial systemd environment: {restore}"
        )
        .into()),
    }
}

/// How long a new login waits for the previous session's units to stop.
const PREVIOUS_SESSION_STOP_LIMIT: Duration = Duration::from_secs(20);
const PREVIOUS_SESSION_STOP_POLL: Duration = Duration::from_millis(100);

/// One entry of the systemd manager's `ListJobs`: id, unit, type, state,
/// job path, unit path.
type SystemdJob = (
    u32,
    String,
    String,
    String,
    zbus::zvariant::OwnedObjectPath,
    zbus::zvariant::OwnedObjectPath,
);

fn stop_job_ids(jobs: &[SystemdJob]) -> BTreeSet<u32> {
    jobs.iter()
        .filter(|(_, _, job_type, ..)| job_type == "stop")
        .map(|(id, ..)| *id)
        .collect()
}

/// A lingering user manager outlives a login. Stopping the graphical session
/// at logout only queues jobs, and the slowest unit can keep them waiting for
/// its stop timeout. A start request from the next login replaces whatever
/// is still queued, so units that stop after the target, such as the
/// authentication agent, would keep serving the session that ended. The new
/// session therefore starts only once the previous one has stopped: stop the
/// Denial session target if it is still up, then wait, bounded, for the
/// manager's stop jobs to finish.
pub(super) fn finish_previous_graphical_session() -> Result<(), Box<dyn Error>> {
    if !systemd_user_manager_runtime_available(std::env::var_os("XDG_RUNTIME_DIR").as_deref()) {
        return Ok(());
    }
    let connection = crate::bus::blocking_session()?;
    let manager = uncached_proxy(
        &connection,
        SYSTEMD_DBUS_NAME,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )?;
    let target: zbus::zvariant::OwnedObjectPath =
        manager.call("LoadUnit", &(DENIAL_SESSION_TARGET,))?;
    let target = uncached_proxy(
        &connection,
        SYSTEMD_DBUS_NAME,
        target,
        "org.freedesktop.systemd1.Unit",
    )?;
    let target_state: String = target.get_property("ActiveState")?;
    if !matches!(target_state.as_str(), "inactive" | "failed") {
        let _: zbus::zvariant::OwnedObjectPath =
            manager.call("StopUnit", &(GRAPHICAL_SESSION_TARGET, "replace"))?;
    }
    let jobs: Vec<SystemdJob> = manager.call("ListJobs", &())?;
    let stopping = stop_job_ids(&jobs);
    if stopping.is_empty() {
        return Ok(());
    }
    info!(
        target_state,
        jobs = stopping.len(),
        "waiting for the previous graphical session to stop"
    );
    let started = Instant::now();
    loop {
        let jobs: Vec<SystemdJob> = manager.call("ListJobs", &())?;
        let pending: Vec<&str> = jobs
            .iter()
            .filter(|(id, ..)| stopping.contains(id))
            .map(|(_, unit, ..)| unit.as_str())
            .collect();
        if pending.is_empty() {
            info!(
                waited_ms = started.elapsed().as_millis(),
                "the previous graphical session has stopped"
            );
            return Ok(());
        }
        if started.elapsed() >= PREVIOUS_SESSION_STOP_LIMIT {
            return Err(format!(
                "the previous graphical session was still stopping after {} s: {}",
                PREVIOUS_SESSION_STOP_LIMIT.as_secs(),
                pending.join(", ")
            )
            .into());
        }
        std::thread::sleep(PREVIOUS_SESSION_STOP_POLL);
    }
}

pub(super) fn publish_session_activation_environment(
    wayland_display: &OsStr,
    x11_display: Option<&OsStr>,
    output_control_socket: Option<&OsStr>,
    polkit_agent: bool,
) -> Result<SessionActivation, Box<dyn Error>> {
    let qt_platform_theme = std::env::var_os("QT_QPA_PLATFORMTHEME");
    let mut environment = session_activation_environment(
        wayland_display,
        x11_display,
        output_control_socket,
        qt_platform_theme.as_deref(),
        polkit_agent,
    )?;
    // Session programs that look different on a phone, such as the
    // authentication prompt, follow the shell's profile. Always set, so a
    // desktop session does not inherit a phone's.
    environment.insert(
        "DENIAL_SHELL_PROFILE",
        denial_core::environment::var("DENIAL_SHELL_PROFILE")
            .unwrap_or_else(|_| String::from("desktop")),
    );
    let connection = crate::bus::blocking_session()?;
    update_dbus_activation_environment(&connection, &environment)?;

    if !systemd_user_manager_runtime_available(std::env::var_os("XDG_RUNTIME_DIR").as_deref()) {
        info!(
            wayland_display = ?wayland_display,
            x11_display = ?x11_display,
            "published the compositor session to D-Bus activation; no systemd user manager runtime is available"
        );
        return Ok(SessionActivation::Dbus);
    }

    // NameHasOwner is deliberately not used as a capability test here. The
    // user manager can already be running while its well-known D-Bus name is
    // still activatable or being acquired during an early login. Sending the
    // manager calls directly lets D-Bus synchronize that startup instead of
    // permanently selecting the D-Bus-only path from a transient snapshot.
    let manager_environment =
        current_systemd_activation_environment(&connection).map_err(|error| {
            format!("could not snapshot the pre-Denial systemd environment: {error}")
        })?;
    let restore = systemd_environment_restore(&environment, &manager_environment);
    update_systemd_activation_environment(&connection, &environment).map_err(|error| {
        format!("could not publish the session environment to systemd: {error}")
    })?;
    if crate::authentication::home_key::locked() {
        TARGET_DEFERRED.store(true, std::sync::atomic::Ordering::Release);
        info!(
            wayland_display = ?wayland_display,
            target = DENIAL_SESSION_TARGET,
            "published the compositor session; its graphical-session target waits for the encrypted home"
        );
        return Ok(SessionActivation::Systemd(restore));
    }
    let job = match start_systemd_graphical_session(&connection) {
        Ok(job) => job,
        Err(start_error) => {
            let message = match restore_systemd_activation_environment(&connection, &restore) {
                Ok(()) => {
                    format!(
                        "could not start {DENIAL_SESSION_TARGET} through systemd: {start_error}"
                    )
                }
                Err(restore_error) => format!(
                    "could not start {DENIAL_SESSION_TARGET} through systemd: {start_error}; could not restore the pre-Denial systemd environment: {restore_error}"
                ),
            };
            return Err(message.into());
        }
    };
    info!(
        wayland_display = ?wayland_display,
        x11_display = ?x11_display,
        target = DENIAL_SESSION_TARGET,
        job = %job,
        "published the compositor session and queued its graphical-session target"
    );
    Ok(SessionActivation::Systemd(restore))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_published_only_when_xwayland_is_active() {
        let wayland = OsStr::new("wayland-7");
        let x11 = OsStr::new(":3");
        let with_xwayland =
            session_activation_environment(wayland, Some(x11), None, None, true).unwrap();
        let without_xwayland =
            session_activation_environment(wayland, None, None, None, true).unwrap();

        assert_eq!(with_xwayland.get("DISPLAY").map(String::as_str), Some(":3"));
        assert!(!without_xwayland.contains_key("DISPLAY"));
        assert!(!without_xwayland.contains_key("DENIAL_POLKIT_AGENT"));
        let no_agent = session_activation_environment(wayland, None, None, None, false).unwrap();
        assert_eq!(
            no_agent.get("DENIAL_POLKIT_AGENT").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            without_xwayland.get("WAYLAND_DISPLAY").map(String::as_str),
            Some("wayland-7")
        );
        assert!(!with_xwayland.contains_key("DENIAL_GPU_CACHE_DIR"));
        assert!(!with_xwayland.contains_key("DENIAL_INTERNAL_MESA_SHADER_CACHE"));
        assert!(!with_xwayland.contains_key("MESA_SHADER_CACHE_DIR"));
    }

    #[test]
    fn systemd_restore_replaces_only_the_environment_denial_publishes() {
        let published = BTreeMap::from([
            ("QT_QPA_PLATFORMTHEME", String::from("xdgdesktopportal")),
            ("WAYLAND_DISPLAY", String::from("wayland-7")),
            ("XDG_CURRENT_DESKTOP", String::from("Denial")),
        ]);
        let manager = vec![
            String::from("HOME=/home/test"),
            String::from("QT_QPA_PLATFORMTHEME=kde"),
            String::from("WAYLAND_DISPLAY=wayland-2"),
            String::from("XDG_CURRENT_DESKTOP=KDE"),
            String::from("UNCHANGED=value=with=equals"),
        ];

        assert_eq!(
            systemd_environment_restore(&published, &manager),
            SystemdEnvironmentRestore {
                names: vec![
                    String::from("QT_QPA_PLATFORMTHEME"),
                    String::from("WAYLAND_DISPLAY"),
                    String::from("XDG_CURRENT_DESKTOP"),
                ],
                assignments: vec![
                    String::from("QT_QPA_PLATFORMTHEME=kde"),
                    String::from("WAYLAND_DISPLAY=wayland-2"),
                    String::from("XDG_CURRENT_DESKTOP=KDE"),
                ],
            }
        );
    }

    #[test]
    fn only_stop_jobs_hold_back_the_next_session() {
        let job = |id: u32, unit: &str, job_type: &str| -> SystemdJob {
            (
                id,
                unit.to_owned(),
                job_type.to_owned(),
                String::from("waiting"),
                zbus::zvariant::OwnedObjectPath::try_from(format!(
                    "/org/freedesktop/systemd1/job/{id}"
                ))
                .unwrap(),
                zbus::zvariant::OwnedObjectPath::try_from("/org/freedesktop/systemd1/unit/x")
                    .unwrap(),
            )
        };
        let jobs = [
            job(7, "denial-polkit-agent.service", "stop"),
            job(8, "graphical-session.target", "stop"),
            job(9, "app-foot.scope", "start"),
        ];

        assert_eq!(stop_job_ids(&jobs), BTreeSet::from([7, 8]));
        assert!(stop_job_ids(&[]).is_empty());
    }

    #[test]
    fn systemd_restore_unsets_published_names_that_were_previously_absent() {
        let published = BTreeMap::from([
            ("QT_QPA_PLATFORMTHEME", String::from("xdgdesktopportal")),
            ("XDG_CURRENT_DESKTOP", String::from("Denial")),
        ]);
        let manager = vec![String::from("HOME=/home/test")];

        assert_eq!(
            systemd_environment_restore(&published, &manager),
            SystemdEnvironmentRestore {
                names: vec![
                    String::from("QT_QPA_PLATFORMTHEME"),
                    String::from("XDG_CURRENT_DESKTOP"),
                ],
                assignments: Vec::new(),
            }
        );
    }
}
