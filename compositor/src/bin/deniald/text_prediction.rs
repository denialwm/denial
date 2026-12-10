//! Word suggestions for the software keyboard.
//!
//! A helper thread owns the predictor, so loading the word lists and walking
//! the trie never delay a frame. The thread starts lazily on the first
//! request so boot and desktop sessions that never open the software keyboard
//! keep no idle predictor thread. The keyboard asks again on every key; only
//! the newest question waits, older ones are dropped unanswered.
//!
//! English is built in. Another language is on when its word list is
//! installed as `denial/dictionaries/<language>.words.gz` in a data
//! directory; an installed English list replaces the built-in one.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use denial_text_prediction::lexicon::{decode, key_char};
use denial_text_prediction::{
    KeyboardLayout, Lexicon, Point, Predictor, SwipeDecoder, SwipeLayout, SwipeSample,
    SwipeWorkspace, Tuning, Typed,
};
use smithay::reexports::calloop::channel::{Channel, Sender, channel};
use tracing::{info, warn};

use crate::wire::{TextPrediction, TextPredictionRequest};

const DICTIONARY_DIRECTORY: &str = "denial/dictionaries";
const DICTIONARY_SUFFIX: &str = ".words.gz";
const ENGLISH: &str = "en";
/// Word lists past the predictor's limit are ignored.
const MAX_LANGUAGES: usize = 8;
/// The layout touches are measured on; offsets come in key pitches, so only
/// its proportions matter. These are the ones the tuning was fitted on.
const LAYOUT_WIDTH: f32 = 632.0;
const LAYOUT_ROW_HEIGHT: f32 = 70.0;

struct QueuedRequest {
    request: TextPredictionRequest,
    xkb_layout: String,
    xkb_variant: String,
    languages: Vec<String>,
}

#[derive(Default)]
struct Inbox {
    queued: Option<QueuedRequest>,
    closed: bool,
}

type Shared = Arc<(Mutex<Inbox>, Condvar)>;

enum WorkerState {
    NotStarted(Sender<TextPrediction>),
    Running(JoinHandle<()>),
    Stopped,
}

pub(super) struct TextPredictionService {
    inbox: Shared,
    worker: Mutex<WorkerState>,
}

impl TextPredictionService {
    pub(super) fn start() -> Result<(Self, Channel<TextPrediction>), std::io::Error> {
        let (answers, source) = channel();
        let inbox = Shared::default();
        Ok((
            Self {
                inbox,
                worker: Mutex::new(WorkerState::NotStarted(answers)),
            },
            source,
        ))
    }

    /// Replaces any question still waiting and starts the worker on first use.
    pub(super) fn ask(
        &self,
        request: TextPredictionRequest,
        xkb_layout: String,
        xkb_variant: String,
        languages: Vec<String>,
    ) {
        let (inbox, wake) = &*self.inbox;
        inbox
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .queued = Some(QueuedRequest {
            request,
            xkb_layout,
            xkb_variant,
            languages,
        });
        self.ensure_worker_started();
        wake.notify_one();
    }

    /// Reloads the active dictionary set on the worker thread if it is already
    /// running, and notifies the shell of the updated language list.
    pub(super) fn sync_languages(
        &self,
        languages: Vec<String>,
        xkb_layout: String,
        xkb_variant: String,
    ) {
        if !matches!(
            *self
                .worker
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            WorkerState::Running(_)
        ) {
            return;
        }
        let (inbox, wake) = &*self.inbox;
        inbox
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .queued = Some(QueuedRequest {
            request: TextPredictionRequest {
                serial: 0,
                word: String::new(),
                touches: Vec::new(),
                manual_capital: false,
                swipe: Vec::new(),
            },
            xkb_layout,
            xkb_variant,
            languages,
        });
        wake.notify_one();
    }

    fn ensure_worker_started(&self) {
        let mut worker = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !matches!(*worker, WorkerState::NotStarted(_)) {
            return;
        }
        let WorkerState::NotStarted(answers) =
            std::mem::replace(&mut *worker, WorkerState::Stopped)
        else {
            return;
        };
        let worker_inbox = self.inbox.clone();
        match thread::Builder::new()
            .name("denial-predict".to_owned())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("text-prediction");
                serve(&worker_inbox, &answers);
            }) {
            Ok(handle) => {
                *worker = WorkerState::Running(handle);
            }
            Err(error) => {
                warn!(%error, "could not start the keyboard word suggestions");
            }
        }
    }

    #[cfg(test)]
    fn is_worker_running(&self) -> bool {
        matches!(
            *self
                .worker
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            WorkerState::Running(_)
        )
    }
}

impl Drop for TextPredictionService {
    fn drop(&mut self) {
        let (inbox, wake) = &*self.inbox;
        inbox
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closed = true;
        wake.notify_one();
        let worker = match std::mem::replace(
            self.worker
                .get_mut()
                .unwrap_or_else(|error| error.into_inner()),
            WorkerState::Stopped,
        ) {
            WorkerState::Running(handle) => Some(handle),
            WorkerState::NotStarted(_) | WorkerState::Stopped => None,
        };
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

struct LoadedEngine {
    predictor: Option<Predictor>,
    swipe: Option<(SwipeDecoder, SwipeWorkspace)>,
    languages: Vec<String>,
    requested_languages: Vec<String>,
    xkb_layout: String,
    xkb_variant: String,
}

impl LoadedEngine {
    fn sync_layout(&mut self, layout: &str, variant: &str) {
        if self.xkb_layout == layout && self.xkb_variant == variant {
            return;
        }
        let keyboard = KeyboardLayout::for_xkb(layout, variant, LAYOUT_WIDTH, LAYOUT_ROW_HEIGHT);
        if let Some((decoder, _)) = self.swipe.as_mut() {
            decoder.layout = SwipeLayout::from_keyboard(&keyboard);
        }
        if let Some(predictor) = self.predictor.as_mut() {
            predictor.layout = keyboard;
        }
        self.xkb_layout.clear();
        self.xkb_layout.push_str(layout);
        self.xkb_variant.clear();
        self.xkb_variant.push_str(variant);
    }
}

fn serve(inbox: &Shared, answers: &Sender<TextPrediction>) {
    let (inbox, wake) = &**inbox;
    let mut loaded: Option<LoadedEngine> = None;
    loop {
        let mut queued = {
            let mut guard = inbox.lock().unwrap_or_else(|error| error.into_inner());
            loop {
                if guard.closed {
                    return;
                }
                if let Some(queued) = guard.queued.take() {
                    break queued;
                }
                guard = wake.wait(guard).unwrap_or_else(|error| error.into_inner());
            }
        };
        let mut reused_swipe = None;
        if loaded
            .as_ref()
            .is_some_and(|ready| ready.requested_languages != queued.languages)
        {
            reused_swipe = loaded.take().and_then(|ready| ready.swipe);
        }
        let engine = match loaded.as_mut() {
            Some(ready) => ready,
            None => {
                let started = Instant::now();
                let ready = match load(
                    &queued.languages,
                    &queued.xkb_layout,
                    &queued.xkb_variant,
                    reused_swipe.take(),
                ) {
                    Ok(ready) => ready,
                    Err(error) => {
                        warn!(%error, "the keyboard has no word suggestions");
                        return;
                    }
                };
                info!(
                    languages = ?ready.languages,
                    words = ready
                        .predictor
                        .as_ref()
                        .map_or(0, |predictor| predictor.lexicon.len()),
                    swipe_ready = ready.swipe.is_some(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "keyboard word suggestions ready"
                );
                let mut guard = inbox.lock().unwrap_or_else(|error| error.into_inner());
                if guard.closed {
                    return;
                }
                if let Some(newer) = guard.queued.take() {
                    if newer.languages != ready.requested_languages {
                        queued = newer;
                        drop(guard);
                        let swipe = ready.swipe;
                        let Ok(reloaded) = load(
                            &queued.languages,
                            &queued.xkb_layout,
                            &queued.xkb_variant,
                            swipe,
                        ) else {
                            return;
                        };
                        loaded.insert(reloaded)
                    } else {
                        queued = newer;
                        drop(guard);
                        loaded.insert(ready)
                    }
                } else {
                    drop(guard);
                    loaded.insert(ready)
                }
            }
        };
        engine.sync_layout(&queued.xkb_layout, &queued.xkb_variant);
        let reply = if !queued.request.swipe.is_empty() {
            answer_swipe(engine, queued.request)
        } else if let Some(predictor) = engine.predictor.as_ref() {
            answer(predictor, &engine.languages, queued.request)
        } else {
            TextPrediction {
                serial: queued.request.serial,
                word: queued.request.word,
                correction: None,
                suggestions: Vec::new(),
                languages: engine.languages.clone(),
            }
        };
        if answers.send(reply).is_err() {
            return;
        }
    }
}

fn answer_swipe(engine: &mut LoadedEngine, request: TextPredictionRequest) -> TextPrediction {
    let (Some(predictor), Some((decoder, ws))) =
        (engine.predictor.as_ref(), engine.swipe.as_mut())
    else {
        return TextPrediction {
            serial: request.serial,
            word: String::new(),
            correction: None,
            suggestions: Vec::new(),
            languages: engine.languages.clone(),
        };
    };
    let path: Vec<SwipeSample> = request
        .swipe
        .iter()
        .map(|s| SwipeSample {
            x: s.x,
            y: s.y,
            ms: s.ms,
        })
        .collect();
    let prediction = decoder.predict(&path, &predictor.lexicon, ws);
    TextPrediction {
        serial: request.serial,
        word: String::new(),
        correction: prediction.best,
        suggestions: prediction.suggestions,
        languages: engine.languages.clone(),
    }
}

fn answer(
    predictor: &Predictor,
    languages: &[String],
    request: TextPredictionRequest,
) -> TextPrediction {
    let touches: Vec<Option<Point>> = request
        .word
        .chars()
        .zip(
            request
                .touches
                .iter()
                .copied()
                .chain(std::iter::repeat(None)),
        )
        .map(|(character, offset)| {
            let (dx, dy) = offset?;
            predictor.layout.touch_at(key_char(character)?, dx, dy)
        })
        .collect();
    let prediction = predictor.predict(Typed {
        text: &request.word,
        touches: &touches,
        manual_capital: request.manual_capital,
    });
    TextPrediction {
        serial: request.serial,
        word: request.word,
        correction: prediction.correction,
        suggestions: prediction.suggestions,
        languages: languages.to_vec(),
    }
}

/// Loads only the requested languages (up to `MAX_LANGUAGES`), using installed
/// dictionaries and falling back to the built-in English list for `"en"`.
fn load(
    requested: &[String],
    xkb_layout: &str,
    xkb_variant: &str,
    reused_swipe: Option<(SwipeDecoder, SwipeWorkspace)>,
) -> Result<LoadedEngine, String> {
    let requested_languages = requested.to_vec();
    if requested.is_empty() {
        return Ok(LoadedEngine {
            predictor: None,
            swipe: reused_swipe,
            languages: Vec::new(),
            requested_languages,
            xkb_layout: xkb_layout.to_owned(),
            xkb_variant: xkb_variant.to_owned(),
        });
    }
    let installed = installed_dictionaries();
    let mut languages = Vec::new();
    let mut texts = Vec::new();
    for language in requested.iter().take(MAX_LANGUAGES) {
        if languages.contains(language) {
            continue;
        }
        if let Some((_, path)) = installed.iter().find(|(known, _)| known == language) {
            match read(path) {
                Ok(text) => {
                    languages.push(language.clone());
                    texts.push(text);
                }
                Err(error) => warn!(%error, %language, "skipping a keyboard word list"),
            }
        } else if language == ENGLISH {
            match decode(denial_text_prediction::ENGLISH_WORDS) {
                Ok(text) => {
                    languages.push(ENGLISH.to_owned());
                    texts.push(text);
                }
                Err(error) => return Err(error.to_string()),
            }
        } else {
            warn!(%language, "requested keyboard word list is not installed");
        }
    }
    if texts.is_empty() {
        return Ok(LoadedEngine {
            predictor: None,
            swipe: reused_swipe,
            languages: Vec::new(),
            requested_languages,
            xkb_layout: xkb_layout.to_owned(),
            xkb_variant: xkb_variant.to_owned(),
        });
    }
    let lexicon = Lexicon::parse_all(&texts).map_err(|error| error.to_string())?;
    let layout = KeyboardLayout::for_xkb(xkb_layout, xkb_variant, LAYOUT_WIDTH, LAYOUT_ROW_HEIGHT);
    let swipe = match reused_swipe {
        Some((mut decoder, ws)) => {
            decoder.layout = SwipeLayout::from_keyboard(&layout);
            Some((decoder, ws))
        }
        None => match SwipeDecoder::bundled(&layout) {
            Ok(decoder) => {
                let ws = decoder.workspace();
                Some((decoder, ws))
            }
            Err(error) => {
                warn!(%error, "could not load built-in swipe model");
                None
            }
        },
    };
    Ok(LoadedEngine {
        predictor: Some(Predictor::new(lexicon, layout, Tuning::default())),
        swipe,
        languages,
        requested_languages,
        xkb_layout: xkb_layout.to_owned(),
        xkb_variant: xkb_variant.to_owned(),
    })
}

fn read(path: &PathBuf) -> Result<String, String> {
    std::fs::read(path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| decode(&bytes).map_err(|error| error.to_string()))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// One list per language, the first data directory holding it winning.
fn installed_dictionaries() -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for directory in data_directories() {
        let Ok(entries) = std::fs::read_dir(directory.join(DICTIONARY_DIRECTORY)) else {
            continue;
        };
        let mut names: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let language = name.strip_suffix(DICTIONARY_SUFFIX)?;
                let valid = !language.is_empty()
                    && language.len() <= 16
                    && language
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
                valid.then(|| (language.to_owned(), entry.path()))
            })
            .collect();
        names.sort();
        for (language, path) in names {
            if !found.iter().any(|(known, _)| *known == language) {
                found.push((language, path));
            }
        }
    }
    found.sort();
    found
}

fn data_directories() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share")));
    home.into_iter()
        .chain(
            system
                .split(':')
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
        )
        .chain(beside)
        .filter(|path| path.is_absolute())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_with_the_built_in_english_list() {
        let lexicon =
            Lexicon::parse_all(&[decode(denial_text_prediction::ENGLISH_WORDS).unwrap()]).unwrap();
        let predictor = Predictor::new(
            lexicon,
            KeyboardLayout::phone(LAYOUT_WIDTH, LAYOUT_ROW_HEIGHT),
            Tuning::default(),
        );
        let languages = vec![ENGLISH.to_owned()];
        let request = TextPredictionRequest {
            serial: 3,
            word: "becuase".into(),
            touches: vec![
                Some((0.0, 0.0)),
                None,
                Some((0.1, -0.1)),
                Some((0.0, 0.0)),
                None,
                None,
                None,
            ],
            manual_capital: false,
            swipe: Vec::new(),
        };
        let prediction = answer(&predictor, &languages, request);
        assert_eq!(prediction.serial, 3);
        assert_eq!(prediction.correction.as_deref(), Some("because"));
        assert_eq!(prediction.languages, ["en"]);
    }

    #[test]
    fn shutdown_before_first_request_exits_cleanly() {
        let (service, _source) = TextPredictionService::start().unwrap();
        assert!(!service.is_worker_running());
        drop(service);
    }

    #[test]
    fn first_request_spawns_worker_lazily_and_answers() {
        use std::time::Duration;

        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::calloop::channel::Event as ChannelEvent;

        let (service, source) = TextPredictionService::start().unwrap();
        assert!(!service.is_worker_running());

        let mut event_loop: EventLoop<'_, Option<TextPrediction>> = EventLoop::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(source, |event, _, received| {
                if let ChannelEvent::Msg(prediction) = event {
                    *received = Some(prediction);
                }
            })
            .unwrap();

        service.ask(
            TextPredictionRequest {
                serial: 7,
                word: "becuase".into(),
                touches: Vec::new(),
                manual_capital: false,
                swipe: Vec::new(),
            },
            "us".into(),
            String::new(),
            vec![ENGLISH.to_owned()],
        );
        assert!(service.is_worker_running());

        let mut received = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while received.is_none() && Instant::now() < deadline {
            event_loop
                .dispatch(Duration::from_millis(50), &mut received)
                .unwrap();
        }
        let prediction = received.expect("lazy text prediction worker should answer first request");
        assert_eq!(prediction.serial, 7);
        assert_eq!(prediction.correction.as_deref(), Some("because"));
        drop(service);
    }

    #[test]
    fn swipe_request_decodes_word_through_bundled_model() {
        let mut engine = load(&[ENGLISH.to_owned()], "us", "", None).expect("load engine");
        let swiper = denial_text_prediction::bench::Swiper {
            noise: 0.12,
            ..Default::default()
        };
        let path = denial_text_prediction::bench::simulate_swipe(
            &engine.predictor.as_ref().expect("predictor").layout,
            &swiper,
            "hello",
            42,
            1,
        );
        let wire_swipe = path
            .into_iter()
            .map(|s| crate::wire::SwipeSample {
                x: s.x,
                y: s.y,
                ms: s.ms,
            })
            .collect();
        let reply = answer_swipe(
            &mut engine,
            TextPredictionRequest {
                serial: 9,
                word: String::new(),
                touches: Vec::new(),
                manual_capital: false,
                swipe: wire_swipe,
            },
        );
        assert_eq!(reply.serial, 9);
        assert!(reply.word.is_empty());
        assert_eq!(reply.correction.as_deref(), Some("hello"));
    }

    #[test]
    fn empty_language_list_disables_predictions_cleanly() {
        let engine = load(&[], "us", "", None).expect("load empty engine");
        assert!(engine.predictor.is_none());
        assert!(engine.languages.is_empty());
    }
}
