//! Letting an app back in without a question: `persist_mode` and
//! `restore_data`, which ScreenCast and RemoteDesktop share.
//!
//! An app asks that its session persist. When the user agrees, Start returns
//! `restore_data`, a value of ours that names what they allowed. The
//! xdg-desktop-portal frontend keeps it, while the app runs or for good,
//! gives the app a token for it, and hands it back with the app's next
//! session. The frontend forgets it when that session's Start returns none,
//! so a session let back in returns it again.

use std::collections::HashMap;

use zbus::zvariant::{OwnedValue, Value};

type Results = HashMap<String, OwnedValue>;

/// Who wrote the data, and how it reads. Another backend's is ignored.
const VENDOR: &str = "Denial";
const VERSION: u32 = 1;

/// How long an app asks to be let back in for, as the portals number it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Persist {
    #[default]
    No = 0,
    WhileRunning = 1,
    Always = 2,
}

impl Persist {
    pub(crate) fn asked(options: &Results) -> Self {
        match options
            .get("persist_mode")
            .and_then(|value| u32::try_from(value).ok())
        {
            Some(1) => Self::WhileRunning,
            Some(2) => Self::Always,
            _ => Self::No,
        }
    }
}

/// What an earlier session was allowed, if the app came with any and Denial
/// can read it.
pub(crate) fn restored<T: TryFrom<OwnedValue>>(options: &Results) -> Option<T> {
    allowed(options.get("restore_data")?.clone())
}

/// What `data`, as the frontend keeps it, allows, if Denial can read it.
pub(crate) fn allowed<T: TryFrom<OwnedValue>>(data: OwnedValue) -> Option<T> {
    let (vendor, version, data) = <(String, u32, OwnedValue)>::try_from(bare(data)?).ok()?;
    if vendor != VENDOR || version != VERSION {
        return None;
    }
    T::try_from(bare(data)?).ok()
}

/// A value out of the variant around it, if there is one.
fn bare(value: OwnedValue) -> Option<OwnedValue> {
    match Value::from(value) {
        Value::Value(value) => OwnedValue::try_from(*value).ok(),
        value => OwnedValue::try_from(value).ok(),
    }
}

/// Has the frontend keep `allowed` for as long as the app asked.
pub(crate) fn keep(results: &mut Results, persist: Persist, allowed: Value<'static>) {
    if persist == Persist::No {
        return;
    }
    if let Ok(data) = OwnedValue::try_from(Value::from((VENDOR, VERSION, allowed))) {
        results.insert("persist_mode".to_owned(), OwnedValue::from(persist as u32));
        results.insert("restore_data".to_owned(), data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(vendor: &'static str, version: u32) -> Results {
        let data = Value::from((vendor, version, Value::from(3u32)));
        HashMap::from([(
            "restore_data".to_owned(),
            OwnedValue::try_from(data).unwrap(),
        )])
    }

    #[test]
    fn what_was_kept_comes_back() {
        let mut results = Results::new();
        keep(&mut results, Persist::Always, Value::from(3u32));
        assert_eq!(Persist::asked(&results), Persist::Always);
        assert_eq!(results["restore_data"].value_signature(), "(suv)");
        assert_eq!(restored::<u32>(&results), Some(3));
        // An app that does not ask to persist is not kept.
        let mut results = Results::new();
        keep(&mut results, Persist::No, Value::from(3u32));
        assert!(results.is_empty());
    }

    #[test]
    fn only_data_of_ours_is_read() {
        assert_eq!(restored::<u32>(&data(VENDOR, VERSION)), Some(3));
        assert_eq!(restored::<u32>(&data("wlroots", VERSION)), None);
        assert_eq!(restored::<u32>(&data(VENDOR, VERSION + 1)), None);
        // Another interface's data.
        assert_eq!(restored::<Vec<String>>(&data(VENDOR, VERSION)), None);
        assert_eq!(restored::<u32>(&Results::new()), None);
        let nonsense = HashMap::from([("restore_data".to_owned(), OwnedValue::from(1u32))]);
        assert_eq!(restored::<u32>(&nonsense), None);
    }

    #[test]
    fn an_unknown_mode_does_not_persist() {
        let mode = |mode: u32| {
            Persist::asked(&HashMap::from([(
                "persist_mode".to_owned(),
                OwnedValue::from(mode),
            )]))
        };
        assert_eq!(mode(0), Persist::No);
        assert_eq!(mode(1), Persist::WhileRunning);
        assert_eq!(mode(2), Persist::Always);
        assert_eq!(mode(3), Persist::No);
        assert_eq!(Persist::asked(&Results::new()), Persist::No);
    }
}
