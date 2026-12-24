//! Denial never dies because memory ran out.
//!
//! Every open window goes with the compositor, so neither the kernel's OOM
//! killer nor systemd-oomd may pick it, whatever else is running. Only root
//! can grant that: at startup Denial asks systemd for the packaged
//! `denial-protect@.service`, which exempts this process, what started it and
//! Xwayland, and the login scope they run in.
//!
//! The exemption is Denial's alone. A launched application gets the score the
//! user's systemd services have, and a scope of its own, so the program that
//! used up the memory is the one that goes.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use tracing::{debug, info, warn};

const SYSTEMD: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";

/// Asks for the exemption in the background; the session does not wait.
pub(super) fn protect_session() {
    // Without systemd there is no systemd-oomd, and the kernel still takes
    // every launched application before Denial.
    if !Path::new("/run/systemd/system").is_dir() {
        return;
    }
    match denial_platform::services::spawn(async {
        match start_protection().await {
            Ok(()) => info!("asked systemd to protect the session from running out of memory"),
            Err(error) => warn!(%error, "the session is not protected from running out of memory"),
        }
    }) {
        Ok(task) => task.detach(),
        Err(error) => warn!(%error, "could not ask systemd to protect the session"),
    }
}

fn systemd_manager(
    connection: &zbus::blocking::Connection,
) -> zbus::Result<zbus::blocking::Proxy<'_>> {
    zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(connection)
        .destination(SYSTEMD)?
        .path(SYSTEMD_PATH)?
        .interface(SYSTEMD_MANAGER)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

async fn start_protection() -> zbus::Result<()> {
    mark_own_control_group();
    let connection = crate::bus::system().await?;
    let manager = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&connection)
        .destination(SYSTEMD)?
        .path(SYSTEMD_PATH)?
        .interface(SYSTEMD_MANAGER)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let unit = format!("denial-protect@{}.service", std::process::id());
    let _: zbus::zvariant::OwnedObjectPath = manager.call("StartUnit", &(unit, "replace")).await?;
    Ok(())
}

/// Marks Denial's control group as one systemd-oomd spares. That works where
/// Denial runs as a service of the user's, whose group the user owns; the
/// protection service marks a login's scope itself.
fn mark_own_control_group() {
    let Some(group) = control_group("self") else {
        return;
    };
    let Ok(path) = std::ffi::CString::new(format!("/sys/fs/cgroup{group}")) else {
        return;
    };
    // SAFETY: both names are NUL-terminated and the value is one byte long.
    // Refused for a group root owns, which is fine.
    unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"user.oomd_omit".as_ptr(),
            b"1".as_ptr().cast(),
            1,
            0,
        );
    }
}

/// What systemd gives the user's own services. Raising it is always allowed,
/// and a launch never fails over it.
const APPLICATION_SCORE: &[u8] = b"200";

/// Takes the inherited exemption away from a launched application. Runs in
/// its child between fork and exec: syscalls only, no allocation.
pub(super) fn drop_in_child() {
    // SAFETY: a constant NUL-terminated path, and a write from a constant
    // slice to the descriptor just opened.
    unsafe {
        let file = libc::open(
            c"/proc/self/oom_score_adj".as_ptr(),
            libc::O_WRONLY | libc::O_CLOEXEC,
        );
        if file >= 0 {
            libc::write(
                file,
                APPLICATION_SCORE.as_ptr().cast(),
                APPLICATION_SCORE.len(),
            );
            libc::close(file);
        }
    }
}

/// [`drop_in_child`] for a child that already runs its own program, where a
/// hook between fork and exec is not worth a fork.
pub(super) fn drop_for_child(pid: u32) {
    if let Err(error) = fs::write(format!("/proc/{pid}/oom_score_adj"), APPLICATION_SCORE) {
        // It has ended, or it keeps the exemption until it does.
        debug!(pid, %error, "could not take the memory exemption from a child");
    }
}

/// Moves launched applications out of Denial's exempt login scope.
pub(super) struct ApplicationScopes {
    /// The user's systemd manager, where there is one.
    manager: Option<zbus::blocking::Connection>,
}

impl ApplicationScopes {
    pub(super) fn connect() -> Self {
        let available = std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|runtime| Path::new(&runtime).join("systemd").is_dir());
        let manager = available
            .then(crate::bus::blocking_session)
            .and_then(|connection| {
                connection
                    .inspect_err(|error| warn!(%error, "applications stay in Denial's login scope"))
                    .ok()
            });
        Self { manager }
    }

    /// Gives a just-launched application its own scope. `name` is its desktop
    /// file or program. The caller has not reaped `pid` yet.
    pub(super) fn place(&self, pid: u32, name: &str) {
        let Some(connection) = &self.manager else {
            return;
        };
        let unit = scope_name(pid, name);
        let result = start_scope(connection, &format!("{unit}.scope"), name, vec![pid])
            .and_then(|()| move_early_descendants(connection, pid, name, &unit));
        if let Err(error) = result
            // A program that already ended needs no scope.
            && fs::read_link(format!("/proc/{pid}/exe")).is_ok()
        {
            warn!(pid, name, %error, "an application stays in Denial's login scope");
        }
    }
}

/// Programs an application started before its scope existed are still in
/// Denial's group. Whatever it starts once it has moved is born in the scope.
/// systemd adds no process to a running scope, so the early ones get another.
fn move_early_descendants(
    connection: &zbus::blocking::Connection,
    pid: u32,
    name: &str,
    unit: &str,
) -> zbus::Result<()> {
    // Exponential backoff capped at ~63 ms total instead of stalling the child
    // reaper for 200 ms with 100 fixed 2 ms sleeps.
    const MOVE_WAIT_MS: &[u64] = &[1, 2, 4, 8, 16, 16, 16];
    const ATTEMPTS: u32 = 3;
    let Some(own) = control_group("self") else {
        return Ok(());
    };
    for &delay_ms in MOVE_WAIT_MS {
        if control_group(pid).as_deref() != Some(own.as_str()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(delay_ms));
    }
    // One that ended before systemd looked fails the request: look again.
    let mut result = Ok(());
    for attempt in 1..=ATTEMPTS {
        let mut pids = Vec::new();
        collect_descendants(pid, &mut pids);
        pids.retain(|pid| control_group(pid).as_deref() == Some(own.as_str()));
        if pids.is_empty() {
            return Ok(());
        }
        result = start_scope(connection, &format!("{unit}-{attempt}.scope"), name, pids);
        if result.is_ok() {
            break;
        }
    }
    result
}

fn control_group(process: impl std::fmt::Display) -> Option<String> {
    let contents = fs::read_to_string(format!("/proc/{process}/cgroup")).ok()?;
    contents
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::to_owned)
}

fn start_scope(
    connection: &zbus::blocking::Connection,
    unit: &str,
    name: &str,
    pids: Vec<u32>,
) -> zbus::Result<()> {
    use zbus::zvariant::{OwnedObjectPath, Value};

    let manager = systemd_manager(connection)?;
    let properties = [
        ("Description", Value::from(name)),
        ("Slice", Value::from("app.slice")),
        ("PIDs", Value::from(pids)),
        // Losing one program, such as a compiler in a terminal, must not
        // take the rest of its scope down.
        ("OOMPolicy", Value::from("continue")),
        ("CollectMode", Value::from("inactive-or-failed")),
    ];
    let auxiliary: [(&str, Vec<(&str, Value<'_>)>); 0] = [];
    let _: OwnedObjectPath = manager.call(
        "StartTransientUnit",
        &(unit, "fail", &properties[..], &auxiliary[..]),
    )?;
    Ok(())
}

/// The scope's name without its suffix. Portals read an application's identity from names that start with `app-`;
/// Denial's launches keep the one they have.
fn scope_name(pid: u32, name: &str) -> String {
    let name = name.strip_suffix(".desktop").unwrap_or(name);
    let name: String = name
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' => character,
            _ => '_',
        })
        .take(128)
        .collect();
    format!("denial-{name}-{pid}")
}

fn collect_descendants(pid: u32, pids: &mut Vec<u32>) {
    const LIMIT: usize = 256;
    for child in children(pid).unwrap_or_default() {
        if pids.len() >= LIMIT {
            return;
        }
        if !pids.contains(&child) {
            pids.push(child);
            collect_descendants(child, pids);
        }
    }
}

fn children(pid: u32) -> io::Result<Vec<u32>> {
    let mut children = Vec::new();
    for task in fs::read_dir(format!("/proc/{pid}/task"))? {
        let list = fs::read_to_string(task?.path().join("children"))?;
        children.extend(
            list.split_whitespace()
                .filter_map(|pid| pid.parse::<u32>().ok()),
        );
    }
    Ok(children)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn a_launched_application_is_killable() {
        let cat = std::env::var("DENIAL_TEST_CAT").unwrap_or_else(|_| "cat".to_owned());
        let mut command = Command::new(cat);
        command.arg("/proc/self/oom_score_adj");
        // SAFETY: the hook makes syscalls only.
        unsafe {
            command.pre_exec(|| {
                drop_in_child();
                Ok(())
            });
        }
        let output = command.output().unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "200");
    }

    #[test]
    fn a_running_child_is_killable() {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        drop_for_child(child.id());
        let score = fs::read_to_string(format!("/proc/{}/oom_score_adj", child.id()));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(score.unwrap().trim(), "200");
    }

    #[test]
    fn scope_names_hold_the_application_and_its_pid() {
        assert_eq!(
            scope_name(7, "org.kde.dolphin.desktop"),
            "denial-org.kde.dolphin-7"
        );
        assert_eq!(scope_name(8, "/opt/My App/run@1"), "denial-run_1-8");
    }

    #[test]
    fn descendants_come_along() {
        let mut shell = Command::new("sh")
            .args(["-c", "sleep 30 & echo; wait"])
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut byte = [0_u8];
        io::Read::read_exact(shell.stdout.as_mut().unwrap(), &mut byte).unwrap();
        let mut pids = vec![shell.id()];
        collect_descendants(shell.id(), &mut pids);
        // SAFETY: the shell leads a process group of its own.
        unsafe { libc::kill(-(shell.id() as i32), libc::SIGKILL) };
        shell.wait().unwrap();
        // Kernels without CONFIG_PROC_CHILDREN list none.
        if Path::new("/proc/self/task")
            .read_dir()
            .unwrap()
            .next()
            .is_some_and(|task| task.unwrap().path().join("children").exists())
        {
            assert_eq!(pids.len(), 2);
        }
    }
}
