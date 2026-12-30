use super::*;
use crate::notification_server::Notification;

const PHONE: Policy<'static> = Policy {
    tone: "",
    phone: true,
    do_not_disturb: false,
    on_call: false,
};
const DESKTOP: Policy<'static> = Policy {
    phone: false,
    ..PHONE
};

fn event(kind: NotificationEventKind, change: impl FnOnce(&mut Notification)) -> NotificationEvent {
    let mut notification = crate::notification_server::test_notification();
    change(&mut notification);
    NotificationEvent {
        kind,
        notification_id: notification.id,
        notification: Some(notification),
        close_reason: 0,
    }
}

fn added(change: impl FnOnce(&mut Notification)) -> NotificationEvent {
    event(NotificationEventKind::Added, change)
}

fn message(notification: &mut Notification) {
    notification.sound_file = "/tones/Message.wav".into();
}

/// The sounds as a setting has them.
fn sounds(event: &NotificationEvent, policy: Policy<'_>) -> Vec<String> {
    sounds_for(event, policy)
        .iter()
        .map(|sound| match sound {
            Sound::File(file) => file.display().to_string(),
            Sound::Denial(name) => format!("{DENIAL_PREFIX}{name}"),
        })
        .collect()
}

#[test]
fn a_phone_plays_the_tone_or_its_default() {
    let plain = added(|_| {});
    assert_eq!(sounds(&plain, PHONE), [DEFAULT_TONE]);
    let chosen = Policy {
        tone: "denial:Bloom",
        ..PHONE
    };
    // The default stands in for a file that is gone.
    assert_eq!(sounds(&plain, chosen), ["denial:Bloom", DEFAULT_TONE]);
    let none = Policy {
        tone: "none",
        ..PHONE
    };
    assert!(sounds(&plain, none).is_empty());
}

#[test]
fn a_desktop_is_silent_until_a_tone_is_set() {
    let chosen = Policy {
        tone: "denial:Bloom",
        ..DESKTOP
    };
    let none = Policy {
        tone: "none",
        ..DESKTOP
    };
    for event in [added(|_| {}), added(message)] {
        assert!(sounds(&event, DESKTOP).is_empty());
        assert!(sounds(&event, none).is_empty());
    }
    assert_eq!(sounds(&added(|_| {}), chosen), ["denial:Bloom"]);
    assert_eq!(
        sounds(&added(message), chosen),
        ["/tones/Message.wav", "denial:Bloom"]
    );
}

#[test]
fn a_notification_s_own_file_comes_first() {
    assert_eq!(
        sounds(&added(message), PHONE),
        ["/tones/Message.wav", DEFAULT_TONE]
    );
    // The notification tone being off says nothing about messages.
    let none = Policy {
        tone: "none",
        ..PHONE
    };
    assert_eq!(sounds(&added(message), none), ["/tones/Message.wav"]);
    let named = |name: &'static str| added(move |event| event.sound_name = name.into());
    assert_eq!(
        sounds(&named("denial:Message"), PHONE),
        ["denial:Message", DEFAULT_TONE]
    );
    // Another program's names are not Denial's tones.
    assert_eq!(sounds(&named("message-new-instant"), PHONE), [DEFAULT_TONE]);
    let relative = added(|notification| notification.sound_file = "Message.wav".into());
    assert_eq!(sounds(&relative, PHONE), [DEFAULT_TONE]);
}

#[test]
fn an_update_sounds_only_with_its_own_file() {
    let update = |change: fn(&mut Notification)| event(NotificationEventKind::Replaced, change);
    assert!(sounds(&update(|_| {}), PHONE).is_empty());
    assert!(!sounds(&update(message), PHONE).is_empty());
    // The same words again are a message all the same.
    let same = update(|notification| {
        message(notification);
        notification.alert = false;
    });
    assert!(!sounds(&same, PHONE).is_empty());
}

#[test]
fn a_sender_can_say_whether_a_post_sounds() {
    for kind in [
        NotificationEventKind::Added,
        NotificationEventKind::Replaced,
    ] {
        let says = |sound| {
            event(kind, move |notification| {
                notification.alert = false;
                notification.sound = Some(sound);
            })
        };
        let chosen = Policy {
            tone: "denial:Bubble",
            ..PHONE
        };
        assert_eq!(sounds(&says(true), chosen)[0], "denial:Bubble");
        assert!(sounds(&says(false), chosen).is_empty());
        let do_not_disturb = Policy {
            do_not_disturb: true,
            ..chosen
        };
        assert!(sounds(&says(true), do_not_disturb).is_empty());
    }
}

#[test]
fn quiet_repeated_and_closed_notifications_are_silent() {
    let quiet = added(|notification| {
        message(notification);
        notification.alert = false;
    });
    assert!(sounds(&quiet, PHONE).is_empty());
    let closed = NotificationEvent {
        kind: NotificationEventKind::Closed,
        notification: None,
        notification_id: 1,
        close_reason: 1,
    };
    assert!(sounds(&closed, PHONE).is_empty());
}

#[test]
fn suppressed_calls_and_alarms_are_silent() {
    let suppressed = added(|notification| {
        message(notification);
        notification.suppress_sound = true;
    });
    assert!(sounds(&suppressed, PHONE).is_empty());
    for category in ["call.incoming", "call", "alarm.ringing"] {
        let ringing = added(|notification| {
            message(notification);
            notification.category = category.into();
        });
        assert!(sounds(&ringing, PHONE).is_empty(), "{category}");
    }
    // A missed alarm says so.
    let missed = added(|notification| notification.category = "alarm".into());
    assert!(!sounds(&missed, PHONE).is_empty());
}

#[test]
fn do_not_disturb_and_a_call_silence_everything() {
    for policy in [
        Policy {
            do_not_disturb: true,
            ..PHONE
        },
        Policy {
            on_call: true,
            ..PHONE
        },
    ] {
        assert!(sounds(&added(|_| {}), policy).is_empty());
        assert!(sounds(&added(message), policy).is_empty());
    }
}

#[test]
fn the_players_get_the_sound_as_it_is() {
    let arguments = |command: Command| {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let path = Path::new("/tones/My tone.ogg");
    for (sound, named) in [
        (Sound::File(path.into()), "/tones/My tone.ogg"),
        (Sound::Denial("Spark".into()), "Spark"),
    ] {
        let expected = ["play", "notification", named];
        assert_eq!(arguments(player_command(&sound)), expected);
    }
    let volume = |volume| arguments(file_player_command(path, volume))[2].clone();
    assert_eq!(
        arguments(file_player_command(path, 0.6)),
        [
            "/tones/My tone.ogg",
            "--media-role=Notification",
            "--volume=0.2160"
        ]
    );
    assert_eq!(volume(1.0), "--volume=1.0000");
    assert_eq!(volume(7.0), "--volume=1.0000");
}

#[test]
fn a_player_is_watched_to_its_end_and_no_further_than_the_limit() {
    let long = Duration::from_secs(20);
    let sh = |script: &str| {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    };
    assert!(run(&mut sh("exit 0"), long).is_ok());
    assert!(run(&mut sh("exit 3"), long).is_err());
    assert!(run(&mut Command::new("/nonexistent/player"), long).is_err());
    let started = Instant::now();
    assert!(run(&mut sh("exec sleep 30"), Duration::from_millis(100)).is_ok());
    assert!(started.elapsed() < long);
}

#[test]
fn only_regular_files_play() {
    assert!(is_regular(Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/Cargo.toml"
    ))));
    for path in ["/dev/zero", "/", "/nonexistent.wav"] {
        assert!(!is_regular(Path::new(path)), "{path}");
    }
}

#[test]
fn nothing_starts_while_a_sound_plays() {
    let sounds = NotificationSounds::default();
    let gone = || vec![Sound::File("/nonexistent.wav".into())];
    sounds.busy.store(true, Ordering::Release);
    // Neither files that are not there nor silence reach a thread or change
    // who is busy.
    sounds.play(gone(), 1.0);
    assert!(sounds.busy.load(Ordering::Acquire));
    sounds.busy.store(false, Ordering::Release);
    sounds.play(Vec::new(), 1.0);
    sounds.play(gone(), 0.0);
    assert!(!sounds.busy.load(Ordering::Acquire));
    // No file to play: the thread frees the next sound at once.
    sounds.play(gone(), 1.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while sounds.busy.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
}
