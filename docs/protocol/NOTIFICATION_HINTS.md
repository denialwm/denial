# Notification hints

deniald owns `org.freedesktop.Notifications` and advertises `actions`, `body`,
`icon-static` and `persistence`. A notification stays until the user dismisses
it, the app closes it, or it is evicted. Only `transient` notifications expire;
a positive `expire_timeout` sets how long the banner stays up.

## Standard hints Denial reads

`urgency`, `category`, `desktop-entry`, `image-data`, `image-path`,
`resident`, `transient`, `suppress-sound`, `sound-name`, `sound-file`,
`action-icons`, `value` (progress), `x`, `y`.

Set `desktop-entry`. A tap runs the `default` action when there is one, and
otherwise focuses or starts the app the entry names.

## Denial hints

Other servers ignore them, so apps can send them everywhere.

| Hint | Type | Meaning |
|---|---|---|
| `x-denial-alert` | `b` | Whether this post shows a banner and wakes the screen. Without it, a new notification alerts and a replacement alerts only when its summary, body or image changed. |
| `x-denial-sound` | `b` | Whether this post sounds, a new one or an update, banner or not. Without it, the rules under Sounds decide. |
| `x-denial-group` | `s` | Notifications of one app with the same value belong together. Without it, the app is the group. |
| `x-denial-group-summary` | `b` | This notification stands for its group instead of being one of its members. |
| `x-denial-time` | `x` | When it happened, in milliseconds since the epoch. Without it, arrival time. |
| `x-denial-messages` | `a(ss)` | The latest messages of a conversation as (sender, text), oldest first. Denial keeps the last 5. |
| `x-denial-clearable` | `b` | False: the user can't dismiss it and actions don't close it; it stays until the app closes it. Default true. |

Groups never cross apps: deniald scopes the group to `desktop-entry`, else
the app name, else the D-Bus sender.

## Sounds

deniald plays the sound of a notification, never the shell. It plays the first
of these that plays, as a `Notification` stream at `sound.notificationVolume`:

1. The notification's own: `sound-file`, an absolute path, or a `sound-name`
   that is `denial:` and the name of one of Denial's own tones, such as
   `denial:Message`. Other sound names are not used.
2. The tone in `sound.notificationTone`, unless that is `none`.
3. On a phone, `denial:Notification`, unless the tone is `none`.

Phonewave's `denial-sounds` plays them at that volume, whatever the media
volume is: when the output is lower it raises it for the sound, with whatever
else plays silent meanwhile, and puts it back. Denial's own tones are code in
it, not files. Without it files play with PipeWire's `pw-play`, under the media
volume, and Denial's own tones are silent.

A desktop has no default tone and plays nothing, a notification's own sound
included, until `sound.notificationTone` names one.

In silent mode (`sound.silent`) a notification that would sound vibrates
instead, through hapticd at `sound.notificationVibration`, whatever the
notification volume is.

What stays silent:

- a notification with `suppress-sound`;
- a new one with `x-denial-alert` false, unless `x-denial-sound` is true;
- an update of a notification that still stands, unless `x-denial-sound` is true
  or the update brings its own sound; with one it sounds even when its words did
  not change;
- any with `x-denial-sound` false;
- categories `call.incoming`, `call` and `alarm.ringing`, whose senders ring;
- everything during do not disturb, critical ones included, and while a call
  of the calls app rings or, on a phone, is under way.

One sound plays at a time and the next starts a second after it at the
soonest; a notification that arrives before that shows without a sound of its
own. A sound ends after 10 seconds. Without
either program notifications are silent.

A messaging app sets its sound on each new message, also when it replaces
the conversation's notification, and `suppress-sound` when messages are to be
silent. Droidloom sends `x-denial-sound` with every Android notification: Android
decides whether one sounds, by channel, and Denial plays its own tone, also for
those with a sound of their own. In silent mode Android vibrates for them itself
and Droidloom sends false.

## Calls

A call ringing here is category `call.incoming` with urgency critical: its
banner stays until the notification closes, and shows its actions without
being expanded. Post it with `x-denial-clearable` false, and replace it with
a quiet `resident` one of category `call` while the call goes on.

On a phone, while the session is locked and a `call.incoming` or `call`
notification stands whose `desktop-entry` is the calls app the settings name
(`lockScreen.callsApp`, by default `org.denialwm.Calls`), Denial shows that
app's window over the lock screen. The window keeps running, takes touch,
and the screen wakes when it first shows; the keyboard stays with the lock
screen, and a fingerprint reader under the display rests. The app has to be
running: whoever posts the call starts it. On Denial phones Phonewave's
`calls-manager` posts both notifications and starts the calls app when a call
rings while the phone is locked.

A swipe up from the bottom edge puts that window aside for the lock screen's
PIN page. The app is told nothing: its window keeps running, a call goes on
and what rings rings on. The window comes back when the page closes or
another call rings.

## Messaging apps

- One notification per conversation, `replaces_id` on every new message.
- `x-denial-group` = the conversation, `x-denial-messages` = its last messages.
- Read receipts and edits that need no attention: `x-denial-alert` false.
- Close it with `CloseNotification` once the conversation is read.

Droidloom maps Android notifications onto the same hints: the Android group
key, the group summary flag, `when`, MessagingStyle messages, and Android's own
heads-up decision as `x-denial-alert`, and `isClearable()` as
`x-denial-clearable`.
