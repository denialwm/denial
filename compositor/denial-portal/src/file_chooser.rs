//! `org.freedesktop.impl.portal.FileChooser`: Denial's file picker.
//!
//! The xdg-desktop-portal frontend asks through it when an app opens files
//! or a folder, saves a file, or saves several into a folder. Each request
//! starts the Polkit agent program as `PROGRAM --file-chooser`, the dialog
//! Access and the app chooser use, over the same private socket (schema 1).
//! The dialog reads the folders itself; only the question and the answer
//! cross the socket:
//!
//! | Direction | Type | Fields |
//! | --- | --- | --- |
//! | UI → backend | `hello` | `token` |
//! | Backend → UI | `request` | `schema`, `mode` (`open`, `save`, `saveFiles`), `appId`, `title`, `acceptLabel`, `multiple`, `directory`, `filters: [{name, globs, mimes}]`, `filter` (an index into `filters`, or null), `choices: [{id, label, options: [{id, label}], initial}]`, `folder`, `name`, `files` |
//! | UI → backend | `answer` | `grant` true, `paths`, `choices: {id: value}`, `filter` (an index, or null) |
//! | UI → backend | `cancel` | no other fields |
//!
//! Globs are case-sensitive, as the portal has them; a MIME type may end in
//! `/*`. A choice without options is a boolean, `"true"` or `"false"`, and
//! every choice comes with the value it starts at. `folder` is where the
//! dialog opens, `name` the name it suggests for a file to save, `files` the
//! names to save into the folder picked. Paths are text: a folder whose path
//! is not UTF-8 is left out of the request.
//!
//! The answer holds absolute paths: one to save a file, one per name in
//! `files` to save many (the dialog renames one whose name the folder
//! already has), and one or more to open. The backend returns each as a
//! `file://` URI, and none of them unless every path is absolute, without
//! `.` or `..`, and as many as the request takes. The dialog never writes a
//! file; the app does.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use tracing::{info, warn};
use zbus::object_server::ObjectServer;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::access::{self, Outcome, RESPONSE_DENIED, RESPONSE_ENDED, RESPONSE_GRANTED};

/// The largest answer: some thousands of paths, for many files opened at
/// once.
const MAX_ANSWER_BYTES: usize = 1 << 20;
/// How the portal tells a glob from a MIME type in a filter.
const GLOB: u32 = 0;
const MIME: u32 = 1;

/// A filter as the portal has it: its name and its patterns.
type Filter = (String, Vec<(u32, String)>);
/// A choice: id, label, options (id, label), the option it starts at.
type Choice = (String, String, Vec<(String, String)>, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Open,
    Save,
    SaveFiles,
}

impl Mode {
    const fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Save => "save",
            Self::SaveFiles => "saveFiles",
        }
    }
}

pub(crate) struct FileChooserInterface {
    dialog: PathBuf,
}

impl FileChooserInterface {
    pub(crate) fn new(dialog: PathBuf) -> Self {
        Self { dialog }
    }

    async fn choose(
        &self,
        server: &ObjectServer,
        handle: OwnedObjectPath,
        mode: Mode,
        app_id: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let question = Question::new(mode, &options);
        let request = question.request(&app_id, &title);
        let outcome = access::ask_through(
            server,
            &handle,
            &self.dialog,
            "--file-chooser",
            request,
            None,
            MAX_ANSWER_BYTES,
        )
        .await;
        let answer = match outcome {
            Outcome::Ended => return (RESPONSE_ENDED, HashMap::new()),
            Outcome::Answered { granted: false, .. } => return (RESPONSE_DENIED, HashMap::new()),
            Outcome::Answered { answer, .. } => answer,
        };
        let Some(uris) = question.uris(&answer["paths"]) else {
            warn!(app_id = %app_id, mode = mode.name(), "file chooser answered with paths it cannot use");
            return (RESPONSE_ENDED, HashMap::new());
        };
        info!(app_id = %app_id, mode = mode.name(), files = uris.len(), "files chosen");
        let mut results = HashMap::new();
        insert(&mut results, "uris", Value::from(uris));
        if !question.choices.is_empty() {
            insert(
                &mut results,
                "choices",
                Value::from(question.chosen(&answer["choices"])),
            );
        }
        if let Some(filter) = answer["filter"]
            .as_u64()
            .and_then(|index| question.filters.get(usize::try_from(index).ok()?))
        {
            insert(&mut results, "current_filter", Value::from(filter.clone()));
        }
        (RESPONSE_GRANTED, results)
    }
}

fn insert(results: &mut HashMap<String, OwnedValue>, key: &str, value: Value<'_>) {
    if let Ok(value) = OwnedValue::try_from(value) {
        results.insert(key.to_owned(), value);
    }
}

#[zbus::interface(
    name = "org.freedesktop.impl.portal.FileChooser",
    introspection_docs = false
)]
impl FileChooserInterface {
    #[zbus(name = "OpenFile", out_args("response", "results"))]
    async fn open_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.choose(server, handle, Mode::Open, app_id, title, options)
            .await
    }

    #[zbus(name = "SaveFile", out_args("response", "results"))]
    async fn save_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.choose(server, handle, Mode::Save, app_id, title, options)
            .await
    }

    #[zbus(name = "SaveFiles", out_args("response", "results"))]
    async fn save_files(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        self.choose(server, handle, Mode::SaveFiles, app_id, title, options)
            .await
    }
}

/// What the app asks, read from its options.
#[derive(Debug, Default)]
struct Question {
    mode: Option<Mode>,
    accept_label: String,
    multiple: bool,
    directory: bool,
    filters: Vec<Filter>,
    filter: Option<usize>,
    /// With the value each starts at.
    choices: Vec<Choice>,
    folder: String,
    name: String,
    files: Vec<String>,
}

impl Question {
    fn new(mode: Mode, options: &HashMap<String, OwnedValue>) -> Self {
        fn read<T: TryFrom<OwnedValue>>(
            options: &HashMap<String, OwnedValue>,
            key: &str,
        ) -> Option<T> {
            options
                .get(key)
                .and_then(|value| T::try_from(value.clone()).ok())
        }
        let mut filters: Vec<Filter> = read(options, "filters").unwrap_or_default();
        let current: Option<Filter> = read(options, "current_filter");
        // A current filter alone applies without a list to pick from.
        let filter = match current {
            Some(current) if filters.is_empty() => {
                filters.push(current);
                Some(0)
            }
            Some(current) => filters.iter().position(|filter| *filter == current),
            None => None,
        };
        let choices = read::<Vec<Choice>>(options, "choices")
            .unwrap_or_default()
            .into_iter()
            .map(|(id, label, choices, initial)| {
                let initial = starting_value(&choices, initial);
                (id, label, choices, initial)
            })
            .collect();
        let path = |key| read::<Vec<u8>>(options, key).map(|bytes| path_from_bytes(&bytes));
        let mut folder = path("current_folder").flatten().unwrap_or_default();
        let mut name = read::<String>(options, "current_name").unwrap_or_default();
        // Saving a file it has: there, under its own name.
        if mode == Mode::Save
            && let Some(Some(file)) = path("current_file")
        {
            let file = Path::new(&file);
            if let (Some(parent), Some(own)) = (file.parent(), file.file_name()) {
                folder = parent.to_string_lossy().into_owned();
                name = own.to_string_lossy().into_owned();
            }
        }
        let files = read::<Vec<Vec<u8>>>(options, "files")
            .unwrap_or_default()
            .iter()
            .filter_map(|bytes| path_from_bytes(bytes))
            .collect();
        Self {
            mode: Some(mode),
            accept_label: without_mnemonics(
                &read::<String>(options, "accept_label").unwrap_or_default(),
            ),
            multiple: mode == Mode::Open && read(options, "multiple").unwrap_or(false),
            directory: mode == Mode::Open && read(options, "directory").unwrap_or(false),
            filters: if mode == Mode::SaveFiles {
                Vec::new()
            } else {
                filters
            },
            filter: if mode == Mode::SaveFiles {
                None
            } else {
                filter
            },
            choices,
            folder,
            name: if mode == Mode::Save {
                name
            } else {
                String::new()
            },
            files: if mode == Mode::SaveFiles {
                files
            } else {
                Vec::new()
            },
        }
    }

    fn request(&self, app_id: &str, title: &str) -> Json {
        json!({
            "type": "request",
            "schema": access::SCHEMA,
            "mode": self.mode.map_or("open", Mode::name),
            "appId": app_id,
            "title": title,
            "acceptLabel": self.accept_label,
            "multiple": self.multiple,
            "directory": self.directory,
            "filters": self.filters.iter().map(|(name, patterns)| {
                let of = |kind| patterns
                    .iter()
                    .filter(|(k, _)| *k == kind)
                    .map(|(_, pattern)| pattern.as_str())
                    .collect::<Vec<_>>();
                json!({"name": name, "globs": of(GLOB), "mimes": of(MIME)})
            }).collect::<Vec<_>>(),
            "filter": self.filter,
            "choices": self.choices.iter().map(|(id, label, options, initial)| json!({
                "id": id,
                "label": label,
                "options": options.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
                "initial": initial,
            })).collect::<Vec<_>>(),
            "folder": self.folder,
            "name": self.name,
            "files": self.files,
        })
    }

    /// The answer's paths as `file://` URIs, if it holds as many as the
    /// question takes and each is one.
    fn uris(&self, paths: &Json) -> Option<Vec<String>> {
        let paths = paths.as_array()?;
        let count = paths.len();
        let fits = match self.mode? {
            Mode::Open if self.multiple => count >= 1,
            Mode::Open | Mode::Save => count == 1,
            Mode::SaveFiles => count == self.files.len(),
        };
        if !fits {
            return None;
        }
        paths
            .iter()
            .map(|path| file_uri(Path::new(path.as_str()?)))
            .collect()
    }

    /// Every choice the app offered, as the user left it.
    fn chosen(&self, answered: &Json) -> Vec<(String, String)> {
        self.choices
            .iter()
            .map(|(id, _, options, initial)| {
                let value = answered[id.as_str()]
                    .as_str()
                    .filter(|value| {
                        if options.is_empty() {
                            matches!(*value, "true" | "false")
                        } else {
                            options.iter().any(|(option, _)| option == value)
                        }
                    })
                    .unwrap_or(initial);
                (id.clone(), value.to_owned())
            })
            .collect()
    }
}

/// The value a choice starts at: the one the app names, else "false" for a
/// switch and the first option for the others.
fn starting_value(options: &[(String, String)], initial: String) -> String {
    if options.is_empty() {
        return if initial == "true" {
            initial
        } else {
            "false".to_owned()
        };
    }
    if options.iter().any(|(id, _)| *id == initial) {
        return initial;
    }
    options
        .first()
        .map(|(id, _)| id.clone())
        .unwrap_or_default()
}

/// A path the portal sends as bytes, nul-terminated or not, as text; `None`
/// when it is not UTF-8.
fn path_from_bytes(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    OsStr::from_bytes(&bytes[..end])
        .to_str()
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
}

/// "_Open" reads "Open"; "__" is an underscore.
fn without_mnemonics(label: &str) -> String {
    let mut text = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c == '_' {
            if let Some(next) = chars.next() {
                text.push(next);
            }
        } else {
            text.push(c);
        }
    }
    text
}

/// `path` as a `file://` URI, percent-encoded; `None` unless it is absolute
/// and each of its parts is a name: no `.`, `..` or empty part.
fn file_uri(path: &Path) -> Option<String> {
    let bytes = path.as_os_str().as_bytes();
    let plain = bytes.first() == Some(&b'/')
        && bytes[1..]
            .split(|byte| *byte == b'/')
            .all(|part| !matches!(part, b"" | b"." | b".."));
    if !plain {
        return None;
    }
    let mut uri = String::from("file://");
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(entries: Vec<(&str, Value<'static>)>) -> HashMap<String, OwnedValue> {
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), OwnedValue::try_from(value).unwrap()))
            .collect()
    }

    fn images() -> Filter {
        (
            "Images".to_owned(),
            vec![(GLOB, "*.png".to_owned()), (MIME, "image/*".to_owned())],
        )
    }

    #[test]
    fn a_path_becomes_a_percent_encoded_file_uri() {
        assert_eq!(
            file_uri(Path::new("/home/me/Photos 2026/été#1.png")).as_deref(),
            Some("file:///home/me/Photos%202026/%C3%A9t%C3%A9%231.png")
        );
        assert_eq!(file_uri(Path::new("relative/file")), None);
        assert_eq!(file_uri(Path::new("/home/me/../etc/passwd")), None);
        assert_eq!(file_uri(Path::new("/home/./me")), None);
        assert_eq!(file_uri(Path::new("/")), None);
        assert_eq!(file_uri(Path::new("/home//me")), None);
        assert_eq!(file_uri(Path::new("/home/me/")), None);
    }

    #[test]
    fn an_answer_holds_as_many_paths_as_the_question_takes() {
        let open = Question::new(Mode::Open, &HashMap::new());
        assert_eq!(
            open.uris(&json!(["/home/me/a.txt"])),
            Some(vec!["file:///home/me/a.txt".to_owned()])
        );
        assert_eq!(open.uris(&json!(["/a", "/b"])), None);
        assert_eq!(open.uris(&json!([])), None);
        assert_eq!(open.uris(&json!(["a.txt"])), None);

        let many = Question::new(Mode::Open, &options(vec![("multiple", Value::from(true))]));
        assert_eq!(
            many.uris(&json!(["/a", "/b"])).map(|uris| uris.len()),
            Some(2)
        );

        let files = vec![b"one.txt\0".to_vec(), b"two.txt".to_vec()];
        let save_files = Question::new(
            Mode::SaveFiles,
            &options(vec![("files", Value::from(files))]),
        );
        assert_eq!(save_files.files, ["one.txt", "two.txt"]);
        assert_eq!(save_files.uris(&json!(["/d/one.txt"])), None);
        assert!(
            save_files
                .uris(&json!(["/d/one.txt", "/d/two (1).txt"]))
                .is_some()
        );
        // Only opening takes several, or a folder.
        let save = Question::new(
            Mode::Save,
            &options(vec![
                ("multiple", Value::from(true)),
                ("directory", Value::from(true)),
            ]),
        );
        assert!(!save.multiple && !save.directory);
        assert_eq!(save.uris(&json!(["/a", "/b"])), None);
    }

    #[test]
    fn the_request_carries_filters_choices_and_where_to_start() {
        let text = ("Text".to_owned(), vec![(GLOB, "*.txt".to_owned())]);
        let choices = vec![
            (
                "encoding".to_owned(),
                "Encoding".to_owned(),
                vec![
                    ("utf8".to_owned(), "Unicode".to_owned()),
                    ("latin15".to_owned(), "Western".to_owned()),
                ],
                String::new(),
            ),
            (
                "reencode".to_owned(),
                "Reencode".to_owned(),
                Vec::new(),
                String::new(),
            ),
        ];
        let question = Question::new(
            Mode::Save,
            &options(vec![
                ("filters", Value::from(vec![images(), text.clone()])),
                ("current_filter", Value::from(text)),
                ("choices", Value::from(choices)),
                ("accept_label", Value::from("_Save")),
                ("current_name", Value::from("ignored.txt")),
                (
                    "current_file",
                    Value::from(b"/home/me/notes.txt\0".to_vec()),
                ),
            ]),
        );
        let request = question.request("org.example.App", "Save notes");
        assert_eq!(request["mode"], "save");
        assert_eq!(request["acceptLabel"], "Save");
        assert_eq!(request["filters"][0]["globs"], json!(["*.png"]));
        assert_eq!(request["filters"][0]["mimes"], json!(["image/*"]));
        assert_eq!(request["filter"], 1);
        assert_eq!(request["choices"][0]["initial"], "utf8");
        assert_eq!(request["choices"][1]["initial"], "false");
        assert_eq!(request["folder"], "/home/me");
        assert_eq!(request["name"], "notes.txt");

        // Every choice comes back, an unknown answer as it started.
        assert_eq!(
            question.chosen(&json!({"encoding": "latin15", "reencode": "maybe"})),
            [
                ("encoding".to_owned(), "latin15".to_owned()),
                ("reencode".to_owned(), "false".to_owned()),
            ]
        );
    }

    #[test]
    fn a_current_filter_alone_applies() {
        let question = Question::new(
            Mode::Open,
            &options(vec![("current_filter", Value::from(images()))]),
        );
        assert_eq!(question.filters, [images()]);
        assert_eq!(question.filter, Some(0));
    }

    #[test]
    fn labels_and_paths_read_as_text() {
        assert_eq!(without_mnemonics("_Open"), "Open");
        assert_eq!(without_mnemonics("Save __as"), "Save _as");
        assert_eq!(path_from_bytes(b"/home/me\0").as_deref(), Some("/home/me"));
        assert_eq!(path_from_bytes(b"/home/me").as_deref(), Some("/home/me"));
        assert_eq!(path_from_bytes(b"\0"), None);
        assert_eq!(path_from_bytes(b"/home/\xff"), None);
    }
}
