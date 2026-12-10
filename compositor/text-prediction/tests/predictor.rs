//! Behaviour on the shipped word list, and an accuracy floor on a small
//! message corpus. The full benchmark runs with `denial-predict bench`.

use std::sync::OnceLock;

use denial_text_prediction::bench::{self, Options, Swiper, Typist};
use denial_text_prediction::{
    KeyboardLayout, Lexicon, Point, Predictor, SwipeDecoder, Tuning, Typed,
};

fn predictor() -> &'static Predictor {
    static PREDICTOR: OnceLock<Predictor> = OnceLock::new();
    PREDICTOR.get_or_init(|| {
        let lexicon =
            Lexicon::load(&denial_text_prediction::default_dictionary()).expect("word list");
        Predictor::new(
            lexicon,
            KeyboardLayout::phone(632.0, 70.0),
            Tuning::default(),
        )
    })
}

fn committed(text: &str) -> String {
    predictor()
        .predict(Typed::plain(text))
        .committed()
        .to_owned()
}

#[test]
fn common_typos_are_fixed() {
    for (typed, expected) in [
        ("teh", "the"),
        ("thw", "the"),
        ("wierd", "weird"),
        ("becuase", "because"),
        ("recieve", "receive"),
    ] {
        assert_eq!(committed(typed), expected, "{typed}");
    }
}

#[test]
fn apostrophes_and_capitals_are_restored() {
    for (typed, expected) in [
        ("dont", "don't"),
        ("youre", "you're"),
        ("im", "I'm"),
        ("i", "I"),
        ("ive", "I've"),
        ("monday", "Monday"),
        ("alot", "a lot"),
    ] {
        assert_eq!(committed(typed), expected, "{typed}");
    }
}

#[test]
fn valid_words_stay() {
    for word in ["hello", "its", "were", "well", "us", "form", "Hello"] {
        assert_eq!(committed(word), word);
    }
}

#[test]
fn typed_capitals_mark_names() {
    let name = Typed {
        text: "Logix",
        touches: &[],
        manual_capital: true,
    };
    assert_eq!(predictor().predict(name).committed(), "Logix");
    let typo = Typed {
        text: "Alicce",
        touches: &[],
        manual_capital: true,
    };
    assert_eq!(predictor().predict(typo).committed(), "Alice");
}

#[test]
fn touch_points_decide_between_neighbours() {
    // "thr" with the last touch on the r/e border reads as "the"; centred
    // on r it may stay a prefix of "three" or "through".
    let layout = &predictor().layout;
    let e = layout.center(b'e').unwrap();
    let r = layout.center(b'r').unwrap();
    let border = Point::new((e.x + r.x) / 2.0 + 1.0, r.y);
    let touches = [layout.center(b't'), layout.center(b'h'), Some(border)];
    let prediction = predictor().predict(Typed {
        text: "thr",
        touches: &touches,
        manual_capital: false,
    });
    assert_eq!(prediction.committed(), "the");
}

#[test]
fn completions_offer_the_word_early() {
    let prediction = predictor().predict(Typed::plain("tomor"));
    assert!(
        prediction.strip(3).any(|word| word == "tomorrow"),
        "{prediction:?}"
    );
}

#[test]
fn message_corpus_accuracy_floor() {
    let text = include_str!("data/messages.txt");
    let samples = bench::corpus_samples(text, &predictor().lexicon);
    assert!(samples.len() > 600);
    let options = Options {
        seed: 7,
        threads: 2,
        completions: true,
        keep_failures: 10,
    };
    let report = bench::run(predictor(), &Typist::default(), &samples, &options);
    eprintln!("{}", report.summary());
    for failure in report.false_corrections.iter().chain(&report.missed_fixes) {
        eprintln!(
            "  {} -> {} (typed {})",
            failure.target, failure.committed, failure.typed
        );
    }
    assert!(report.accuracy() >= 0.97, "{}", report.summary());
    assert!(
        report.false_correction_rate() <= 0.01,
        "{}",
        report.summary()
    );
    assert!(report.strip_rate() >= 0.98, "{}", report.summary());
}

#[test]
fn swipe_decodes_common_words_and_alternative_layouts() {
    let pred = predictor();
    let decoder = SwipeDecoder::bundled(&pred.layout).expect("bundled swipe model");
    let mut ws = decoder.workspace();
    let swiper = Swiper {
        noise: 0.16,
        ..Swiper::default()
    };
    for (idx, word) in ["hello", "tomorrow", "because", "keyboard", "don't"]
        .into_iter()
        .enumerate()
    {
        let path = bench::simulate_swipe(&pred.layout, &swiper, word, 42, idx as u64);
        let result = decoder.predict(&path, &pred.lexicon, &mut ws);
        assert_eq!(
            result.best.as_deref(),
            Some(word),
            "qwerty swipe for {word:?}: {result:?}"
        );
    }

    // Verify zero-shot generalization on AZERTY using the exact same weights.
    let azerty = KeyboardLayout::named("azerty", 632.0, 70.0).expect("azerty");
    let az_decoder = SwipeDecoder::bundled(&azerty).expect("bundled swipe model");
    for (idx, word) in ["hello", "tomorrow", "because", "keyboard"]
        .into_iter()
        .enumerate()
    {
        let path = bench::simulate_swipe(&azerty, &swiper, word, 42, idx as u64);
        let result = az_decoder.predict(&path, &pred.lexicon, &mut ws);
        assert_eq!(
            result.best.as_deref(),
            Some(word),
            "azerty swipe for {word:?}: {result:?}"
        );
    }
}

#[test]
fn swipe_message_corpus_accuracy_floor() {
    let pred = predictor();
    let decoder = SwipeDecoder::bundled(&pred.layout).expect("bundled swipe model");
    let text = include_str!("data/messages.txt");
    let samples = bench::corpus_samples(text, &pred.lexicon);
    let options = Options {
        seed: 7,
        threads: 2,
        completions: false,
        keep_failures: 10,
    };
    let report = bench::run_swipe(
        &decoder,
        &pred.lexicon,
        &pred.layout,
        &Swiper::default(),
        &samples,
        &options,
    );
    eprintln!("swipe: {}", report.summary());
    for failure in &report.failures {
        eprintln!(
            "  {} -> {} (strip [{}])",
            failure.target, failure.predicted, failure.strip
        );
    }
    assert!(report.top1_rate() >= 0.94, "{}", report.summary());
    assert!(report.top3_rate() >= 0.985, "{}", report.summary());
}
