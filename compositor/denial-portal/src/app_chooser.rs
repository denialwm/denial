//! `org.freedesktop.impl.portal.AppChooser`: Denial's "open with" dialog.
//!
//! The xdg-desktop-portal frontend asks through it when a link or file has
//! more than one app that opens it and no remembered answer. Each request
//! starts the Polkit agent program as `PROGRAM --app-chooser`, the same
//! overlay as Access, over the same private socket (schema 1):
//!
//! | Direction | Type | Fields |
//! | --- | --- | --- |
//! | UI → backend | `hello` | `token` |
//! | Backend → UI | `request` | `schema`, `appId`, `choices` (desktop ids without `.desktop`), `lastChoice`, `contentType`, `uri`, `filename` |
//! | Backend → UI | `choices` | `choices`: the list changed while the dialog is up |
//! | UI → backend | `answer` | `grant` true, `choices: {app, always}` |
//! | UI → backend | `cancel` | no other fields |
//!
//! The frontend counts each choice in the permission store's
//! `desktop-used-apps` table and skips the dialog once a caller picked the
//! same app `threshold` times in a row. "Always" sets that threshold to one
//! and makes the app the default in `mimeapps.list`, for every program that
//! does not go through the portal; "Just once" sets the count back, so the
//! dialog asks again next time.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tracing::{info, warn};
use zbus::object_server::ObjectServer;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::access::{self, Outcome, RESPONSE_DENIED, RESPONSE_ENDED, RESPONSE_GRANTED};

/// The frontend's table of remembered choices, keyed by content type, one
/// entry per calling app: `[app, count, threshold]`.
const USED_APPS_TABLE: &str = "desktop-used-apps";
/// The frontend's own threshold when an entry names none.
const DEFAULT_THRESHOLD: &str = "3";
const DEFAULTS_GROUP: &str = "[Default Applications]";

/// The apps a request currently offers, and where their updates go.
struct Pending {
    choices: Vec<String>,
    updates: async_channel::Sender<serde_json::Value>,
}

pub(crate) struct AppChooserInterface {
    dialog: PathBuf,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
}

impl AppChooserInterface {
    pub(crate) fn new(dialog: PathBuf) -> Self {
        Self {
            dialog,
            pending: Arc::default(),
        }
    }
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.AppChooser",
    introspection_docs = false
)]
impl AppChooserInterface {
    #[allow(clippy::too_many_arguments)]
    #[zbus(name = "ChooseApplication", out_args("response", "results"))]
    async fn choose_application(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        choices: Vec<String>,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let text = |key: &str| {
            options
                .get(key)
                .and_then(|value| String::try_from(value.clone()).ok())
                .unwrap_or_default()
        };
        let content_type = text("content_type");
        let request = json!({
            "type": "request",
            "schema": access::SCHEMA,
            "appId": app_id,
            "choices": choices,
            "lastChoice": text("last_choice"),
            "contentType": content_type,
            "uri": text("uri"),
            "filename": text("filename"),
        });
        let (updates, updated) = async_channel::unbounded();
        let key = handle.as_str().to_owned();
        self.pending
            .lock()
            .unwrap()
            .insert(key.clone(), Pending { choices, updates });
        let outcome = access::ask_through(
            server,
            &handle,
            &self.dialog,
            "--app-chooser",
            request,
            Some(updated),
            access::MAX_MESSAGE_BYTES,
        )
        .await;
        let offered = self
            .pending
            .lock()
            .unwrap()
            .remove(&key)
            .map(|pending| pending.choices)
            .unwrap_or_default();
        let (chosen, always) = match outcome {
            Outcome::Ended => return (RESPONSE_ENDED, HashMap::new()),
            Outcome::Answered { granted: false, .. } => return (RESPONSE_DENIED, HashMap::new()),
            Outcome::Answered { selected, .. } => (
                selected.get("app").cloned().unwrap_or_default(),
                selected
                    .get("always")
                    .is_some_and(|always| always == "true"),
            ),
        };
        // Only an app the frontend offered: it launches whatever comes back.
        if !offered.contains(&chosen) {
            warn!(app_id = %app_id, chosen = %chosen, "app chooser answered with an app it was not offered");
            return (RESPONSE_ENDED, HashMap::new());
        }
        info!(app_id = %app_id, content_type = %content_type, chosen = %chosen, always, "app chosen");
        if !content_type.is_empty() {
            if let Err(error) = remember(connection, &app_id, &content_type, &chosen, always).await
            {
                warn!(%error, "could not remember the chosen app");
            }
            if always && let Err(error) = set_default_app(&content_type, &chosen) {
                warn!(%error, "could not make the chosen app the default");
            }
        }
        let mut results = HashMap::new();
        if let Ok(value) = OwnedValue::try_from(Value::from(chosen)) {
            results.insert("choice".to_owned(), value);
        }
        // The dialog cannot mint a token of its own; the caller's one stands.
        if let Some(token) = options.get("activation_token") {
            results.insert("activation_token".to_owned(), token.clone());
        }
        (RESPONSE_GRANTED, results)
    }

    #[zbus(name = "UpdateChoices")]
    fn update_choices(&self, handle: OwnedObjectPath, choices: Vec<String>) {
        let mut pending = self.pending.lock().unwrap();
        if let Some(pending) = pending.get_mut(handle.as_str()) {
            let _ = pending
                .updates
                .try_send(json!({"type": "choices", "choices": choices}));
            pending.choices = choices;
        }
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

/// Writes the entry the frontend reads back when it counts this choice,
/// before it does: "always" leaves it at its threshold, "just once" one
/// below it.
async fn remember(
    connection: &zbus::Connection,
    caller: &str,
    content_type: &str,
    chosen: &str,
    always: bool,
) -> zbus::Result<()> {
    let permissions: Vec<&str> = if always {
        vec![chosen, "1", "1"]
    } else {
        vec![chosen, "0", DEFAULT_THRESHOLD]
    };
    connection
        .call_method(
            Some("org.freedesktop.impl.portal.PermissionStore"),
            "/org/freedesktop/impl/portal/PermissionStore",
            Some("org.freedesktop.impl.portal.PermissionStore"),
            "SetPermission",
            &(USED_APPS_TABLE, true, content_type, caller, permissions),
        )
        .await
        .map(drop)
}

/// `$XDG_CONFIG_HOME/mimeapps.list`.
fn mimeapps_path() -> io::Result<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|config| config.join("mimeapps.list"))
        .ok_or_else(|| io::Error::other("neither XDG_CONFIG_HOME nor HOME is set"))
}

fn set_default_app(content_type: &str, chosen: &str) -> io::Result<()> {
    let path = mimeapps_path()?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let updated = with_default(&text, content_type, &format!("{chosen}.desktop"));
    let folder = path
        .parent()
        .ok_or_else(|| io::Error::other("no config folder"))?;
    std::fs::create_dir_all(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    io::Write::write_all(&mut file, updated.as_bytes())?;
    file.persist(&path).map_err(|error| error.error)?;
    Ok(())
}

/// `text` with `key=value` in its `[Default Applications]` group, in place
/// of any value the key had there; the group is added when it is missing.
fn with_default(text: &str, key: &str, value: &str) -> String {
    let entry = format!("{key}={value}");
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let Some(start) = lines.iter().position(|line| line.trim() == DEFAULTS_GROUP) else {
        if lines.last().is_some_and(|line| !line.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(DEFAULTS_GROUP.to_owned());
        lines.push(entry);
        return lines.join("\n") + "\n";
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with('['))
        .map_or(lines.len(), |offset| start + 1 + offset);
    let existing = (start + 1..end).find(|&index| {
        lines[index]
            .split_once('=')
            .is_some_and(|(name, _)| name.trim() == key)
    });
    match existing {
        Some(index) => lines[index] = entry,
        None => {
            // After the group's last entry, before blank lines that close it.
            let mut at = end;
            while at > start + 1 && lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            lines.insert(at, entry);
        }
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_lands_in_its_group() {
        assert_eq!(
            with_default("", "x-scheme-handler/tg", "a.desktop"),
            "[Default Applications]\nx-scheme-handler/tg=a.desktop\n"
        );
        let text = "[Added Associations]\ntext/plain=b.desktop;\n";
        assert_eq!(
            with_default(text, "x-scheme-handler/tg", "a.desktop"),
            "[Added Associations]\ntext/plain=b.desktop;\n\n[Default Applications]\nx-scheme-handler/tg=a.desktop\n"
        );
    }

    #[test]
    fn a_default_replaces_the_old_one_and_keeps_the_rest() {
        let text = "[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/tg=old.desktop\n\n[Added Associations]\nx-scheme-handler/tg=old.desktop;\n";
        assert_eq!(
            with_default(text, "x-scheme-handler/tg", "new.desktop"),
            "[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/tg=new.desktop\n\n[Added Associations]\nx-scheme-handler/tg=old.desktop;\n"
        );
        let added = with_default(text, "x-scheme-handler/upi", "bank.desktop");
        assert!(added.starts_with(
            "[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/tg=old.desktop\nx-scheme-handler/upi=bank.desktop\n\n[Added Associations]"
        ));
    }
}
