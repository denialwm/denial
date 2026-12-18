# Denial mobile app materials

Status: accepted (Islands, 2026-10-21; smoke islands and the light appearance
the same day; content under the groups and the keyboard without a fade, the
tab bar and the tab slide the same day).
Implemented in `denial-apps/libraries/denial-look` and `denial-look-gpui`,
which every native app takes its values from: Messages, Calls, Settings,
Camera, Packages and later ones. This governs those apps on a phone and in a
wide window on a desk alike (see Wide windows). When this document and
denial-look disagree, denial-look is right and this document is fixed.
[APPLICATION_MATERIALS.md](APPLICATION_MATERIALS.md) is the Flutter SDK's
separate application API, which no Denial app uses. The phone shell's insets
protocol is in [MOBILE_APP_INSETS.md](MOBILE_APP_INSETS.md).

The Messages thread is the reference screen: bubbles float on the frosted
window, day labels and times sit on glass chips, one glass group at the top
holds back, avatar, name and call, and the composer field and Send are separate
islands above the gesture zone. Every other screen is built to the same rules.

## Composition contract

The window background is the user's glass tint at `glass.windowOpacity`, never
below 3/255. Denial's phone shell draws one frost of the wallpaper under the
whole window rectangle, transparent pixels included; there is no per-pixel
cutoff on mobile. Nothing readable sits directly on that backing.

Everything else on screen is one of four materials. Decide in this order and
stop at the first match:

1. **Bare on frost.** Avatars, photos, media, a progress spinner. Never text.
2. **Island.** Anything read at length or acted on in place: message bubbles,
   conversation rows, contact and setting rows, forms, the composer field,
   dial keys, dialogs, blocking states.
3. **Glass group.** Navigation and commands that stay in place: the top bar,
   the search bar, the call bar, action menus, in-call controls. The one
   exception is a tab bar, which is anchored (see Layout zones).
4. **Chip.** A short label about what is around it: day, time, section name,
   count, status, hint, notice. One line, at most about 24 characters.

Anything that fits none of these goes inside an island.

| Material | Fill | Radius | Edge | Shadow |
| --- | --- | --- | --- | --- |
| Window | Glass tint at window opacity, minimum 3/255 | Window radius R | None | None |
| Island | Dark: a lit pane, the foreground at the pane lift. Light: smoke, the glass tint at max(app-panel opacity, the island floor's alpha). Accent, opaque, for own messages and primary actions; opaque raised in an opaque window | max(3, I - 6, 0.7 I) | Light appearance only: the island edge, 0.5 lp, foreground at 0.10 | Floating shadow, except in runs |
| Glass group | Glass tint at max(app-panel opacity, group floor) | max(3, I - 6, 0.7 I) | Floating edge, 0.5 lp | Floating shadow |
| Chip | Glass tint at max(app-panel opacity, chip floor) | Fully round | Floating edge, 0.5 lp | None |
| Bare | None | Own shape | None | Optional floating shadow on a large avatar |

Rules that follow from the table:

- In the light appearance islands are smoke (accepted 2026-10-21): the same
  glass tint as groups and chips, deep enough that the window backing and the
  island together tint the frost by at least the island floor. Its alpha is
  1 - (1 - floor) / (1 - window opacity), or the app-panel opacity if higher.
  The frost's colour shows through, so islands, groups and chips read as one
  material at different depths. An island is never lighter than its floor,
  whatever the sliders say.
- In the dark appearance islands are lit panes: the foreground at the pane
  lift over a window backing that never tints the frost less than the ground
  floor, so islands read lighter than the gutters, as they do in the light
  appearance. Both are `Look::island_fill` and `Look::backing`.
- Islands in a run of three or more (bubbles, conversation rows, dial keys)
  drop the shadow. Twenty overlapping shadows read as dirt on the frost.
- Controls inside an island or group (toggle track, icon tile, a segmented
  choice, a plain button) get the foreground at 0.08 or nothing, so they take
  the island's tint. They never get their own glass or an opaque grey.
- A chip sits on the frost, never on an island. A label that names a set of
  islands (section, day, letter) is a chip; a label that belongs to one island
  goes inside it.
- Errors in chips use the error text color with an icon, not a red fill. The
  destructive action fill is #D2453B and appears only on a confirm button and
  the end-call button. The call fill #3E9B5B appears only on Call and Answer.
- Glass groups, text fields with their Send, and the tab bar blur what the
  app drew under them (`backdrop_blur` in Denial's GPUI fork, as Flutter's
  `BackdropFilter`), then tint it. The frost behind the window is the compositor's: deniald has no
  client blur protocol, so do not draw the wallpaper into the app. Chips are
  tint only.
- A screen never sets an opaque region. At window opacity 1.0 the backing is
  canvas, and islands still read as islands.

## Tokens

All values are the app's logical pixels (lp). `zoom_app` lays an app out at
0.9 of the screen's scale (`APP_ZOOM`), times Settings' App size, and it still
draws at the screen's full resolution. What the shell draws over the window,
the status bar, the gesture zone and the keyboard, keeps the shell's size, so
denial-look divides those lengths by 0.9. Handhelds run at scale 2 for 225 ppi.

| Token | Value | Notes |
| --- | --- | --- |
| Gutter | **6** | `INSET`. A group or island from the window edge, from what it is nested in, and between items packed together. |
| Island gap | **10** | `mobile::ISLAND_GAP`. Between islands and cards on a screen, and under the top group. A chip keeps the gutter to the island it names. |
| Content edge | **12** | `mobile::CONTENT_EDGE`. A screen's content from the window's left and right edges. The top group and the tab bar keep their own places. |
| Window radius R | 20 × the window roundness | `Look::window_radius`: `windowCornerRadiusScale`, 0.5 unless set, so 10. Denial draws the window's corners; the app rounds nothing with R. The same under the mobile and the desktop shell. |
| Interface radius I | 20 × the interface roundness | `Look::interface_radius`: `interfaceCornerRadiusScale`, 1.2 unless set, so 24. Everything inside the window is rounded from it. |
| Island and group radius | max(3, I - 6, 0.7 I) | `Look::group_radius`. 18 at I 24. At low roundness the gutter would take the whole radius, so the island keeps 0.7 of it. |
| Control radius inside an island | max(3, island radius - 6, 0.55 × island radius) | `control_radius`, through `nested_radius`. 12 at I 24. |
| Bubble and conversation radius | max(3, I) | `Look::bubble_radius`, with a 3 lp tail corner (`MIN_RADIUS`) toward the sender on the last bubble of a run. |
| Group floor | **0.30** dark, **0.50** light | Glass groups never go below it. On a phone, the App panels slider starts at this floor for the current appearance. |
| Island floor | **0.72** dark, **0.86** light | Light: window backing plus island glass together never tint the frost less. Keeps secondary text at 4.5:1 over white frost (dark) or black frost (light). |
| Pane lift, ground floor | **0.06** and **0.77** dark, none light | Dark islands: the foreground at 0.06 over a backing never below 0.77. |
| Chip floor | **0.50** dark, **0.70** light | Chips never go below it. |
| Floating shadow | black, y 4, blur 17, alpha **0.18** dark, **0.08** light | `floating::SHADOW_*`, `shadow_alpha`. A long-pressed island lifts to y 7, blur 21, alpha 0.35 (`floating::LIFT_SHADOW_*`). |
| Floating edge | 0.5, foreground at **0.12** dark, **0.10** light | `floating::EDGE_WIDTH`, `edge_alpha`. |
| Backdrop blur | radius **28** (two standard deviations) | `floating::BACKDROP_BLUR`. Under glass groups, text fields, bars and sheets. |
| Touch target | 48 | `mobile::TOUCH`. Every tappable control. |
| Top group height | 56 | `mobile::GROUP_HEIGHT`. Starts under the status bar. |
| Composer height | 48 | `mobile::COMPOSER_HEIGHT`. Field and Send are separate islands, same height. |
| Keyboard gap | **6** | `mobile::KEYBOARD_GAP`, the gutter. Between the keys and what rides on them. |
| Avatar | 42 in list rows, 46 on its own (a search hit), 36 in the top group | `mobile::ROW_AVATAR`, `AVATAR`, `AVATAR_SMALL`. |
| Chip text | 12, foreground color | `mobile::CHIP_TEXT`. Secondary color is not allowed in chips. |

Text floors: body text sits only on islands. The island floor keeps secondary
text at 4.5:1 and foreground above 8:1 over the worst frost (white in dark,
black in light), at any window opacity. Chip and group text is the foreground color, never secondary, and
the floors above keep it readable on bright and busy wallpapers when the user
sets app panels to 0. Accent text on canvas is shifted toward the foreground
until it reaches 4.5:1.

The palettes are the desktop ones. Dark: canvas #22211F, raised #2C2B29,
control #383734, glass tint #000000, foreground #F2F1EF, secondary #BBB9B5.
Light: canvas #F7F6F3, raised #FFFFFF, control #EEECE7, glass tint #FFFFFF,
foreground #292825, secondary #625F59. Error text is #FF8A80 dark and #B3261E
light. Apps select roles; they never copy hex values.

## Layout zones

| Zone | Size | Rule |
| --- | --- | --- |
| Status bar | the shell's **48** at the top, from the system insets | An app that calls `under_status_bar` reaches the screen's top; the shell's `denial_system_insets_v1` says how tall the bar is, App size included, and the top group sits under it. Without it the window is configured below the strip, and Denial paints the strip with the app buffer's pixel at (5, 5), alpha included: keep that pixel on the window backing, which the gutter does. |
| Top group | under the status bar, 56 tall | Back, title or avatar and name, one or two actions. A screen's text field (search, the To field) takes the group's place while it is in use. On the tabs of a tabbed app (Calls) the top holds the tab's search bar, a glass group, and a round glass menu button; a tab without search shows only the button. |
| Content | from the top group's upper edge to the window's lower edge | Scrolls under the groups, the bars, the gesture zone and the keyboard. See Scrolling. |
| Tab bar | the bottom edge up: the gesture zone, then **52** of tabs | A tabbed app's tabs. Anchored, not floating: the window's full width, the glass groups' tint over the backdrop blur (`bar_fill`; opaque raised in an opaque window), the floating edge along its top only, no radius, no shadow. The gesture zone lies under its tabs, inside the bar. Stays put while the keyboard is up, under its glass. |
| Call bar | on the tab bar, else on the gesture zone, 56 tall | A call going on behind. A glass group. Stays put for the keyboard too. |
| Bottom zone | on the bars, else on the gesture zone | The thread's composer, the dialer's number, keys and call, the in-call controls. Of these only the composer rides on the keyboard. |
| Gesture zone | **37** shell lp at the bottom, 41.1 in the app's units | `mobile::GESTURE_INSET`. The shell's pill and home gesture, with room around the 24 lp the shell reports as the pill's strip. No controls; content passes under it. It is a fixed length in the app's units, so it grows with App size. |
| Side edges | | The shell's Back swipe. No edge rails (no A to Z index). |

Keyboard: a phone app lays itself out around the keyboard. It takes the
keyboard inset (`denial_keyboard_inset_v1`, `Window::handle_keyboard_inset` in
`denialwm/gpui`, see [MOBILE_APP_INSETS.md](MOBILE_APP_INSETS.md#keyboard-inset))
and the shell stops lifting its window. The window keeps its size; the app is
told the keyboard height and the shell's motion time once per show, change and
hide. An app without the inset is lifted by min(30% of view height, **262**
shell lp) (`mobile::keyboard_lift`), and its top leaves the screen by as much.
Therefore:

- Only text fields at the bottom ride on the keys: the composer. Everything
  else stays where it is, at full opacity, under the keyboard. The keyboard is
  glass, and the shell refracts what is under it; nothing hides, fades or
  moves out of its way.
- Content keeps scrolling under the keys. Its last island can scroll a gutter
  clear of them (`mobile::content_bottom`).
- The top group stays on screen while typing. Search and the New
  conversation To field are at the top; the composer is the only bottom field.
- Results and candidates for a top field list downward from it, best match
  first.
- What rides on the keys keeps the gutter above them, so it sits
  max(keyboard height + **6**, the gesture zone) from the bottom
  (`mobile::bottom_inset` in denial-look; never computed in an app).
- When the keyboard goes away while a field has focus (dragged down, Back),
  the field lets go of the focus, so tapping it brings the keyboard back.

Back: the shell's edge swipe reaches the focused app as evdev `KEY_BACK`
(XF86Back; GPUI names the key `back`). The shell closes the keyboard, shade
and recents itself before an app sees Back. Every app binds `back` and
`escape` to one Back action, which undoes the innermost state first:

1. A dialog, action group or long-press selection closes.
2. A field mode (search) ends and the field clears.
3. The screen pops to the one it came from, with the reverse of its open
   motion.
4. On the root screen, the window closes.

The top group's back button runs the same action. Back never asks for
confirmation; a draft is kept, never discarded.

## Screens

These are the decided shapes. The reference page shows each one.

- **Conversation list.** Rows inside section islands: Pinned, Unread · N,
  Earlier (one "Conversations" island when there is only one section). The
  section name is inside its island, in accent text, uppercase, 12 lp. A row
  has the avatar, name and time on the first line, preview on the second, and
  an accent dot when unread; rows are divided by a hairline that starts after
  the avatar. Unread: bold name, preview in foreground. Top group: the title
  "Messages", Search, More and a round accent New.
- **New conversation.** A screen of its own: Back and the To field in the top
  group. Candidates list under it in one island labelled "Contacts and
  recent"; a typed number is an accent island of its own above it. "Not a
  phone number" is a chip. Picking opens the thread with the composer focused.
- **Search.** Search turns the list's top group into the search field and a
  Close button. Results list under it: message hits under a "Messages · N"
  chip, drawn as their bubble with the match in accent text and a chip with
  sender and time; then the matching conversations in an island labelled
  "Conversations · N". Tapping a hit opens the thread at that message.
- **Message actions.** Long-press lifts the bubble (its shadow deepens),
  dims the rest of the thread to 28%, shows a chip with the full time and
  state, and anchors an action group under the bubble: Copy, Delete, and Retry
  for a failed message. Conversations use the same pattern: Pin, Mark unread,
  Delete. The top-bar selection mode is retired.
- **Send states.** Sending: the time chip reads "Sending…". Failed: the chip
  reads "Not sent. Tap to try again" in error text with an alert icon; the
  bubble keeps its accent fill. A reason the app cannot send ("No SIM card",
  "No mobile network", ...) is a chip above the composer and Send becomes an
  inactive control island. Short notices are chips above the composer for
  1.8 s.
- **Confirmations.** A sheet from the window's bottom edge (`modal_sheet` on a
  `modal_layer`), the rest dimmed to 28%: the whole width, its top corners
  rounded, its edge along the top only, over the backdrop blur. Title, one
  line of consequence, Cancel (plain) and the action (destructive fill). What
  it shows keeps the gesture zone clear. No centered modal. A dialog that is
  not a confirmation is a `modal_island` on the same layer.
- **Blocking and empty states.** A state that blocks the whole screen ("The
  modem service is not running", "No messages yet") is one island under the top
  group with one action. A state that only blocks sending is a chip above the
  composer, and the draft stays. A sender that takes no replies replaces the
  composer with a chip.
- **Tabs.** Calls switches Recents, Contacts and Keypad with the anchored tab
  bar: each tab its icon over its name, the shown tab's icon on an accent
  pill, the others in secondary. Recents and Contacts have the search bar at
  the top, with the round menu button beside it; the keypad has only the
  button.
- **Scrolling top.** On a list screen whose top is a search bar or the
  list's own top group (Calls' Recents and Contacts, the conversation list
  and the archive), the top leaves with the content as it scrolls on, one to
  one, and comes back the same way as soon as it scrolls back, wherever the
  list is (`mobile::ScrollAway`). It stays while the search is in use.
- **Contacts list.** A favourites island first, then one island per initial
  letter with the letter inside it, as the list's section names are. The
  search bar at the top. No letter rail.
- **Contact detail.** Avatar bare, overlapping the top edge of the name island.
  Call, Message, Share in one glass group. Numbers, recent activity and birthday
  in islands; each number row has its own call and message buttons.
- **Dialer.** On the tab bar, from the bottom: the round green call island
  centered, with backspace as a round glass group beside it; the keys, each
  its own island in a run, the digit large and its letters under it; the
  number, large, on an island of its own, with the contact it belongs to
  under it in accent text. Above, an island of up to three suggestions: the
  contacts whose number holds the digits or whose name they spell on the
  keys' letters, and recent numbers no one has, the matching part marked. A
  tap puts a suggestion's number on the keypad; its button calls it.
- **In call.** Caller island at the top with the avatar overlapping its edge.
  Six controls in one glass group. End is a round island in the destructive
  fill. The backing stays the neutral tint; it never takes the caller's color.
- **Settings.** Section names are chips; each section is an island of rows with
  an icon tile, label, value and chevron. A detail page that changes appearance
  (Glass) is its own preview and applies values live.

## Wide windows

A native app in a window wide enough for two panes, as Settings on a desk,
keeps every material, radius, shadow and motion of a phone screen. Settings
does this at 800 lp and wider (its 320 lp list and a page of at least 480):

- The list is a pane 320 wide at the left, with its own top group (the
  search field). There is no sidebar card and no reveal gap: both panes sit
  on the window's frost.
- The page is beside it, at most 960 wide and centred in its pane, padded by
  the gutter. Its islands have the floating shadow, as on a phone.
- The page has no heading of its own: the list's selected row names it.
- A section's name is a caption over its island, accent text, uppercase,
  12 lp semibold, where a phone screen shows a chip.
- Changing page: what leaves fades out over 160 ms, then the page's islands
  rise 17 lp and fade in over 240 ms, 18 ms apart, nearest first
  (`motion::OUT`, `IN`, `IN_RISE`, `IN_STEP`). The window's launch is the
  phone's.

## Scrolling

Content scrolls as it is, never faded:

- The scroll viewport runs from the top group's upper edge to the window's
  lower edge. Content passes under the top group, the bars, the composer, the
  gesture zone and the keyboard at full opacity. Only the gutter above the
  top group clips it, so the pixel Denial paints the status strip with stays
  on the backing.
- Content shows blurred through a group's or a field's tint (2026-10-21),
  and the keyboard, drawn by the shell, refracts it.
- Content padding: the first island sits the island gap under the top group
  (`mobile::content_top`), the last a gutter clear of the bars, the composer
  and the keyboard (`mobile::content_bottom`).
- Islands never overlap content.
- Chips scroll with the islands they label. Threads open at the bottom and
  anchor short histories to the bottom.

## Motion

Islands move as objects: they rise and drop away. Chips only fade.
Glass groups stay in place and fade their contents. All durations go through
`Look::tween`, so Denial's duration scale applies and 0 means reduced motion.

| Moment | Motion | Timing |
| --- | --- | --- |
| Launch | Islands rise 18 lp and fade in, in order; chips fade with their island; groups fade in over 160 ms | Delay 120 ms + 45 ms per item, 380 ms, ease-out cubic |
| Between screens (list to thread and back) | What leaves fades out; then what arrives rises 17 lp and fades in, nearest first. A bottom group drops away 28 lp; the composer islands rise 28 lp, 120 ms into the switch. The top group stays and cross-fades its contents (100 ms out, 140 ms in from 140 ms) | 160 ms out, 240 ms in, 18 ms stagger, decelerate cubic-bezier(0.2, 0.8, 0.2, 1) |
| New message | Bubble rises 16 lp and fades in; its chip reads "Sending…", then the time | 300 ms, ease-out cubic |
| Long-press | The bubble's shadow deepens to the lift shadow; the rest dims to 28%; the action group fades in | 120 ms lift, 160 ms dim |
| Between tabs | The screens slide side by side in tab order, nothing fading; the tab bar's accent pill slides along; a search bar both tabs have stays | 300 ms, decelerate |
| Tabs to another screen | The tab bar slides down past the window's edge and back up on return; the call bar moves down onto the gesture zone | As between screens |
| Keyboard | The composer rides on the keys; everything else stays, under them | The shell's motion time from the inset event |
| Read | Unread count fades out after the thread opens | 420 ms |

Reduced motion: every tween completes on its first frame, no stagger. The end states are the same.

## Appearance and wallpapers

- Dark and Light follow Denial's application appearance. Both use the same
  four materials; only the palette, floors, shadow alpha and island edge change.
- Islands read on any wallpaper: the island floor is measured against white
  frost.
- Chips and groups rely on the floors. They are fixed, not wallpaper-aware.
  The shell does not publish frost brightness (open question 1).
- Do not claim arbitrary-wallpaper contrast validation; the floors were chosen
  on four reference wallpapers (warm gradient, bright sky, high-detail pattern,
  near-black night).

## What denial-look provides

Apps take every value from denial-look. No hardcoded colors, radii, alphas or
durations in apps.

- `palette` for dark and light, selected from the saved appearance, plus error
  text, the destructive fill and the call fill.
- `INSET` (gutter), `MIN_RADIUS`, `nested_radius`, `Look::group_radius` and
  `Look::bubble_radius`.
- `Look::backing`, `Look::island_fill`, and group and chip alphas that apply
  the floors for the current appearance.
- `floating`: the edge, shadow, lift shadow and backdrop blur.
- `mobile`: the status strip, gesture zone and keyboard lift in the app's
  units, the touch target, group, tab bar and composer heights, the gaps and
  avatars, and `bottom_inset`, `content_top`, `content_bottom` and
  `ScrollAway`.
- `zoom_app` and `app_zoom` for the app's size, and `under_status_bar` for a
  window that reaches the screen's top.
- Motion: `Look::tween`, `motion` (the durations and distances of the table
  above), `ease_out_cubic`, a decelerate curve, a stagger helper and springs.
- Live settings: `SettingsWatch` follows `denial/settings.json` and the
  wallpaper's accent and updates the `Look` without a restart.
- GPUI builders `island()`, `island_run()`, `glass_group()`, `glass_island()`,
  `chip()`, `modal_island()`, `modal_sheet()`, `modal_layer()`,
  `control_fill()` and `control_radius()`, so apps do not repeat fills, edges
  and shadows.

## Validation

Run `cargo check` and the app's tests. Verify foreground contrast against the
opaque palette surfaces, against the chip and group floors over black and
white, and against smoke islands at their floor over the worst frost. Rendered validation belongs to the user on the phones: do not capture
screenshots, launch apps for inspection or synthesize input without an explicit
request. A successful build is not visual acceptance.

## Open questions

1. Fixed floors or floors derived from frost brightness published by the shell.
2. Pins are app-local (like drafts) until dmail stores them, if it should.
3. `org.dmail.Voice1` returns NotSupported for everything. Until it is
   implemented, Calls mocks calls on screen and its call screen's top group
   says "Mock call".
