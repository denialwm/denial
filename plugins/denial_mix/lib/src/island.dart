import 'dart:async';
import 'dart:math' as math;

import 'package:denial_flutter_sdk/environment.dart'
    show FrontCamera, frontCameraProvider;
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart' show Motion;
import 'package:denial_flutter_sdk/plugin_settings.dart';
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/shell_color_scheme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart' show Icons;

import 'island_faces.dart';
import 'island_shape.dart';

/// A black shape around the camera that shows what goes on: the music, a call,
/// a recording, the flashlight, a charger, a notification. A tap makes it a card,
/// a swipe up sends it away. With nothing to show it is not there.
///
/// Mix has it on from the start. Another plugin's version of the top of the
/// screen comes before it.
abstract final class Island {
  static const on = SwitchOption('denial_mix.island.on', initial: true);
  static const music = SwitchOption('denial_mix.island.music', initial: true);
  static const ongoing = SwitchOption(
    'denial_mix.island.ongoing',
    initial: true,
  );
  static const power = SwitchOption('denial_mix.island.power', initial: true);
  static const notifications = SwitchOption(
    'denial_mix.island.notifications',
    initial: true,
  );

  /// Pixels of the screen, from the camera where the phone says where it is, and
  /// from the line of the clock where it does not.
  static const down = SliderOption(
    'denial_mix.island.down',
    initial: 0,
    min: -60,
    max: 120,
    step: 1,
    unit: ' px',
  );
  static const size = SliderOption(
    'denial_mix.island.size',
    initial: 100,
    min: 70,
    max: 140,
    step: 5,
    unit: '%',
  );

  /// Black hides a camera. One under the screen leaves nothing to hide.
  static SwitchOption glass(FrontCamera? camera) => SwitchOption(
    'denial_mix.island.glass',
    initial: camera?.underDisplay ?? false,
  );

  static ShellChange get change => ShellPieces.topOverlay.draw(_build);

  static Widget _build(
    BuildContext context,
    ShellPieceContext<TopOverlayFacts> piece,
  ) => _Island(facts: piece.facts, banner: piece.original);

  static SettingsSubpage page(BuildContext context) {
    final l10n = context.l10n;
    final camera = ProviderScope.containerOf(
      context,
      listen: false,
    ).read(frontCameraProvider);
    return SettingsSubpage(
      'denial_mix.island',
      label: l10n.themeIsland,
      description: l10n.themeOnHandhelds,
      on: on,
      rows: [
        SettingsRow(music, label: l10n.themeIslandMusic),
        SettingsRow(ongoing, label: l10n.themeIslandOngoing),
        SettingsRow(power, label: l10n.themeIslandPower),
        SettingsRow(notifications, label: l10n.themeIslandNotifications),
        SettingsRow(
          down,
          label: l10n.themeIslandDown,
          description: l10n.themeIslandDownDescription,
        ),
        SettingsRow(size, label: l10n.themeIslandSize),
        SettingsRow(
          glass(camera),
          label: l10n.themeIslandGlass,
          description: l10n.themeIslandGlassDescription,
        ),
      ],
    );
  }
}

/// What the island can show besides notifications. The first four go on until
/// they end, and the first of them has the island; the others show for a moment.
enum _Kind { call, recording, music, flashlight, charging, unlocked, aligning }

class _Island extends ConsumerStatefulWidget {
  const _Island({required this.facts, required this.banner});

  final TopOverlayFacts facts;

  /// Denial's own banner, for a user who wants notifications outside.
  final Widget banner;

  @override
  ConsumerState<_Island> createState() => _IslandState();
}

class _IslandState extends ConsumerState<_Island> {
  static const double _height = 40;
  static const double _gap = 6;
  static const double _margin = 12;
  static const double _widest = 600;
  static const double _corner = 38;
  static const Duration _openFor = Duration(seconds: 8);
  static const Duration _pausedFor = Duration(seconds: 30);

  /// The one the user opened into a card.
  _Kind? _opened;
  Timer? _closes;

  _Kind? _moment;
  Timer? _momentEnds;

  /// Swiped away until they end.
  final Set<_Kind> _hidden = {};

  bool _music = false;
  Timer? _musicEnds;

  /// Null for a recording that was running before the island came.
  DateTime? _recordingSince;

  ShellThemeData? _theme;
  ShellThemeData? _dark;

  /// The pill is glass too, and drawn in the shell's own theme.
  bool _clear = false;

  @override
  void initState() {
    super.initState();
    _followMusic();
    if (ref.read(islandOnProvider.notifier).takeTurnedOn()) {
      _show(_Kind.aligning, const Duration(seconds: 4));
    }
  }

  @override
  void didUpdateWidget(_Island oldWidget) {
    super.didUpdateWidget(oldWidget);
    _followMusic();
    if (widget.facts.banner != null || !widget.facts.statusBarShown) {
      _forget();
    }
  }

  @override
  void dispose() {
    widget.facts.takeRoom(null);
    _closes?.cancel();
    _momentEnds?.cancel();
    _musicEnds?.cancel();
    super.dispose();
  }

  /// Paused music stays a while, so it can go on from here.
  void _followMusic() {
    final player = widget.facts.player;
    if (player == null || player.playback.playing) {
      _musicEnds?.cancel();
      _musicEnds = null;
      _music = player != null;
    } else if (_music) {
      _musicEnds ??= Timer(_pausedFor, () {
        _musicEnds = null;
        setState(() => _music = false);
      });
    }
  }

  void _show(_Kind moment, Duration time) {
    _moment = moment;
    _momentEnds?.cancel();
    _momentEnds = Timer(time, () => setState(() => _moment = null));
  }

  void _align() =>
      setState(() => _show(_Kind.aligning, const Duration(seconds: 3)));

  void _open(_Kind kind) {
    ref.read(hapticsServiceProvider).tick();
    setState(() => _opened = kind);
    _closeLater();
  }

  void _closeLater() {
    _closes?.cancel();
    _closes = Timer(_openFor, _close);
  }

  void _forget() {
    _closes?.cancel();
    _opened = null;
  }

  void _close() {
    if (_opened != null) setState(_forget);
  }

  void _sendAway(_Kind? shown) {
    if (widget.facts.banner case final banner? when shown == null) {
      banner.hide();
    } else if (_opened != null) {
      _close();
    } else if (shown == _moment) {
      _momentEnds?.cancel();
      setState(() => _moment = null);
    } else if (shown != null) {
      setState(() => _hidden.add(shown));
    }
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(batteryProvider, (was, now) {
      if (now.charging &&
          was?.capacity != null &&
          !was!.charging &&
          Island.power.read(ref.read(shellSettingsProvider))) {
        setState(() => _show(_Kind.charging, const Duration(seconds: 3)));
      }
    });
    ref.listen(shellControllerProvider.select((state) => state.locked), (
      _,
      locked,
    ) {
      if (!locked && Island.power.read(ref.read(shellSettingsProvider))) {
        setState(
          () => _show(_Kind.unlocked, const Duration(milliseconds: 1600)),
        );
      }
    });
    ref.listen(shellSettingsProvider.select(Island.down.read), (_, _) {
      _align();
    });
    ref.listen(shellSettingsProvider.select(Island.size.read), (_, _) {
      _align();
    });
    // What was opened from the island is there now.
    ref.listen(
      shellControllerProvider.select(
        (state) => state.foregroundWindow?.objectId,
      ),
      (_, _) => _close(),
    );

    final theme = ShellTheme.of(context);
    if (!identical(theme, _theme)) {
      _theme = theme;
      _dark = theme.copyWith(colors: ShellColorScheme.dark);
    }
    // The pill is black whatever the theme is: it is around the camera. A card
    // is glass in a glass theme.
    final glass = islandIsGlass(theme);
    final cardTheme = glass ? theme : _dark!;
    final camera = ref.watch(frontCameraProvider);
    _clear = glass && Island.glass(camera).watch(ref);
    Widget? pane(double corner) => glass
        ? ShellTheme(
            data: theme,
            child: IslandGlass(corner: corner),
          )
        : null;
    final facts = widget.facts;
    final inside = Island.notifications.watch(ref);
    final banner = inside ? facts.banner : null;
    final screen = MediaQuery.sizeOf(context);
    final upright = screen.height >= screen.width;
    final down = upright
        ? Island.down.watch(ref) / MediaQuery.devicePixelRatioOf(context)
        : 0.0;
    final metrics = IslandMetrics(_height * Island.size.watch(ref) / 100);
    final bar = facts.statusBar.center;
    // A camera in a corner is not in the island, which stays with the clock.
    final around = upright && camera != null && camera.centered;
    final center = Offset(
      bar.dx,
      (around ? camera.center.dy * screen.height : bar.dy) + down,
    );
    final top = math.max(2.0, center.dy - metrics.height / 2);
    final still = liquidMotionReducedOf(context);

    final going = _going();
    _hidden.retainAll(going);
    if (!going.contains(_opened)) _forget();
    final shown = facts.statusBarShown
        ? [...going.where((kind) => !_hidden.contains(kind))]
        : const <_Kind>[];
    final opened = shown.contains(_opened) ? _opened : null;
    final moment = facts.statusBarShown ? _moment : null;
    final pill = moment ?? shown.firstOrNull;

    // Half of what is free around the camera, for one side of the pill.
    final free =
        math.min(center.dx - facts.room.left, facts.room.right - center.dx) -
        _gap;
    double sideOf(_Kind kind) {
      final wanted = switch (kind) {
        _Kind.music || _Kind.unlocked || _Kind.aligning => metrics.narrow,
        _ => metrics.wide,
      };
      return math.min(
        wanted,
        math.max(metrics.height * 0.8, free - metrics.camera / 2),
      );
    }

    final Widget? face;
    if (banner != null) {
      face = _card(
        ValueKey(('banner', banner.notification.id)),
        cardTheme,
        screen,
        // The card has room of its own above its text.
        upright ? metrics.height - 8 : 0,
        banner.card,
      );
    } else if (opened != null) {
      face = _card(
        ValueKey(('card', opened)),
        cardTheme,
        screen,
        upright ? metrics.height - 4 : 8,
        _cardOf(opened),
      );
    } else if (pill != null) {
      face = KeyedSubtree(
        key: ValueKey(('pill', pill)),
        child: _pillOf(pill, metrics, sideOf(pill)),
      );
    } else {
      face = null;
    }

    // A second thing that goes on has a small circle beside the pill.
    final open = banner != null || opened != null;
    final beside = open || moment != null ? null : shown.elementAtOrNull(1);
    final reach = pill == null ? 0.0 : metrics.width(sideOf(pill)) / 2;
    final fits = reach + _gap + metrics.height <= free;
    final circle = beside == null || !fits ? null : beside;
    facts.takeRoom(
      pill == null
          ? null
          : Rect.fromLTRB(
              center.dx - reach,
              top,
              center.dx +
                  reach +
                  (circle == null ? 0.0 : _gap + metrics.height),
              top + metrics.height,
            ),
    );

    final island = Stack(
      children: [
        AnimatedPositioned(
          duration: still
              ? Duration.zero
              : Motion.scaled(const Duration(milliseconds: 300)),
          curve: Curves.easeOutCubic,
          top: top,
          left: center.dx + reach + _gap,
          width: metrics.height,
          height: metrics.height,
          child: Align(
            alignment: Alignment.topCenter,
            child: _region(
              label: 'Island, second',
              kind: circle,
              open: false,
              child: IslandShape(
                rest: metrics.height,
                corner: metrics.height / 2,
                still: still,
                lean: -metrics.height - _gap,
                glass: _clear ? pane(metrics.height / 2) : null,
                glazed: _clear,
                face: circle == null
                    ? null
                    : SizedBox.square(
                        key: ValueKey(circle),
                        dimension: metrics.height,
                        child: Center(child: _symbol(circle, metrics)),
                      ),
              ),
            ),
          ),
        ),
        Positioned(
          left: 0,
          right: 0,
          top: top,
          bottom: 0,
          child: Align(
            alignment: Alignment.topCenter,
            child: ShellOutsidePressScope(
              debugLabel: 'Island',
              active: opened != null,
              onOutsidePress: _close,
              child: _region(
                label: 'Island',
                kind: open ? opened : pill,
                open: open,
                shown: face != null,
                child: IslandShape(
                  rest: metrics.height,
                  corner: _corner,
                  still: still,
                  glass: pane(_corner),
                  glazed: _clear || glass && open,
                  face: face,
                ),
              ),
            ),
          ),
        ),
      ],
    );
    return Stack(
      fit: StackFit.expand,
      children: [
        if (!inside) widget.banner,
        ShellTheme(
          data: _clear ? theme : _dark!,
          child: ShellDefaultTextStyle(child: island),
        ),
      ],
    );
  }

  /// What goes on now, the most important first. Only while building.
  List<_Kind> _going() {
    final recording = ref.watch(
      screenRecordingProvider.select((state) => state.recording),
    );
    ref.listen(screenRecordingProvider.select((state) => state.recording), (
      _,
      recording,
    ) {
      _recordingSince = recording ? DateTime.now() : null;
    });
    final light = ref.watch(flashlightProvider.select((state) => state.on));
    final ongoing = Island.ongoing.watch(ref);
    return [
      if (ongoing && _call(watch: true) != null) _Kind.call,
      if (ongoing && recording) _Kind.recording,
      if (_music && Island.music.watch(ref)) _Kind.music,
      if (ongoing && light) _Kind.flashlight,
    ];
  }

  static DesktopNotification? _callIn(DesktopNotificationsState state) => state
      .active
      .values
      .where((notification) => notification.call && !notification.incomingCall)
      .firstOrNull;

  DesktopNotification? _call({bool watch = false}) {
    final call = desktopNotificationsProvider.select(_callIn);
    return watch ? ref.watch(call) : ref.read(call);
  }

  /// Takes the touches on [child] and tells what it shows.
  Widget _region({
    required String label,
    required _Kind? kind,
    required bool open,
    required Widget child,
    bool? shown,
  }) => ShellInputRegion(
    debugLabel: label,
    active: shown ?? kind != null,
    child: Listener(
      onPointerDown: open ? (_) => _closes?.cancel() : null,
      onPointerUp: open && _opened != null ? (_) => _closeLater() : null,
      onPointerCancel: open && _opened != null ? (_) => _closeLater() : null,
      child: Semantics(
        container: true,
        button: !open && _opens(kind),
        label: open || kind == null ? null : _label(kind),
        child: RawGestureDetector(
          // A pull down on the pill still opens the shade below it.
          behavior: open ? HitTestBehavior.opaque : HitTestBehavior.translucent,
          gestures: {
            if (!open && _opens(kind))
              TapGestureRecognizer:
                  GestureRecognizerFactoryWithHandlers<TapGestureRecognizer>(
                    TapGestureRecognizer.new,
                    (tap) => tap.onTap = () => _open(kind!),
                  ),
            _SwipeUpRecognizer:
                GestureRecognizerFactoryWithHandlers<_SwipeUpRecognizer>(
                  _SwipeUpRecognizer.new,
                  (swipe) => swipe.onSwipe = () => _sendAway(kind),
                ),
          },
          child: IgnorePointer(ignoring: !open, child: child),
        ),
      ),
    ),
  );

  static bool _opens(_Kind? kind) => switch (kind) {
    _Kind.call || _Kind.recording || _Kind.music || _Kind.flashlight => true,
    _ => false,
  };

  String _label(_Kind kind) {
    final l10n = context.l10n;
    return switch (kind) {
      _Kind.call => _call()?.summary ?? '',
      _Kind.recording => l10n.quickSettingsRecording,
      _Kind.music => l10n.mediaNowPlaying,
      _Kind.flashlight => l10n.lockShortcutFlashlight,
      _Kind.charging => l10n.batteryCharging,
      _Kind.unlocked => l10n.themeIslandUnlocked,
      _Kind.aligning => l10n.themeIsland,
    };
  }

  /// A color for what is in the pill. The signal colors are made for black, and
  /// light glass needs them darker.
  Color _ink(Color color) {
    if (!_clear || _theme!.brightness == Brightness.dark) return color;
    final hsl = HSLColor.fromColor(color);
    return hsl.withLightness(math.min(hsl.lightness, 0.3)).toColor();
  }

  Color get _green => _ink(ShellTelemetryColors.chargingVooc);
  Color get _red => _ink(ShellTelemetryColors.danger);
  Color get _yellow => _ink(ShellTelemetryColors.warning);
  Color get _plain =>
      _clear ? _theme!.colors.textPrimary : const Color(0xffffffff);
  Color get _accent => (_clear ? _theme! : _dark!).accent;

  Widget _symbol(_Kind kind, IslandMetrics metrics) {
    Widget icon(IconData icon, Color color) =>
        Icon(icon, size: metrics.symbol, color: color);
    return switch (kind) {
      _Kind.call => icon(Icons.call_rounded, _green),
      _Kind.recording => Container(
        width: metrics.height * 0.36,
        height: metrics.height * 0.36,
        decoration: BoxDecoration(color: _red, shape: BoxShape.circle),
      ),
      _Kind.music => ClipRRect(
        borderRadius: BorderRadius.circular(metrics.cover * 0.28),
        child: widget.facts.player?.cover(metrics.cover),
      ),
      _Kind.flashlight => icon(Icons.flashlight_on_rounded, _yellow),
      _Kind.charging => icon(Icons.bolt_rounded, _green),
      _Kind.unlocked => icon(Icons.lock_open_rounded, _plain),
      _Kind.aligning => const SizedBox.shrink(),
    };
  }

  Widget _pillOf(_Kind kind, IslandMetrics metrics, double side) {
    if (kind == _Kind.aligning) {
      return SizedBox(
        width: metrics.width(side),
        height: metrics.height,
        child: Center(
          child: Container(
            width: metrics.camera,
            height: metrics.camera,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              border: Border.all(color: _accent, width: 2),
            ),
          ),
        ),
      );
    }
    final trailing = switch (kind) {
      _Kind.call => IslandElapsed(
        since: DateTime.fromMillisecondsSinceEpoch(_call()?.timeMs ?? 0),
        style: metrics.text(_green),
      ),
      _Kind.recording => switch (_recordingSince) {
        final since? => IslandElapsed(since: since, style: metrics.text(_red)),
        null => Icon(Icons.videocam_rounded, size: metrics.symbol, color: _red),
      },
      _Kind.music => IslandBars(
        moving: widget.facts.player?.playback.playing ?? false,
        size: metrics.height * 0.46,
        color: _accent,
      ),
      _Kind.flashlight => Consumer(
        builder: (context, ref, _) {
          final level = ref.watch(
            flashlightProvider.select((state) => state.level),
          );
          return Text(
            context.l10n.percentCompact((level * 100).round()),
            style: metrics.text(_plain),
          );
        },
      ),
      _Kind.charging => Consumer(
        builder: (context, ref, _) {
          final capacity = ref.watch(
            batteryProvider.select((status) => status.capacity),
          );
          return Text(
            capacity == null ? '' : context.l10n.percentCompact(capacity),
            style: metrics.text(_green),
          );
        },
      ),
      _Kind.unlocked => Icon(
        Icons.check_rounded,
        size: metrics.symbol,
        color: _green,
      ),
      _Kind.aligning => const SizedBox.shrink(),
    };
    return IslandPill(
      metrics: metrics,
      side: side,
      leading: _symbol(kind, metrics),
      trailing: trailing,
      words: switch (kind) {
        _Kind.call || _Kind.flashlight || _Kind.charging => true,
        _Kind.recording => _recordingSince != null,
        _ => false,
      },
    );
  }

  static Widget _card(
    Key key,
    ShellThemeData theme,
    Size screen,
    double top,
    Widget child,
  ) => SizedBox(
    key: key,
    width: math.min(screen.width - 2 * _margin, _widest),
    child: Padding(
      padding: EdgeInsets.only(top: top),
      child: ShellTheme(
        data: theme,
        child: ShellDefaultTextStyle(child: child),
      ),
    ),
  );

  Widget _cardOf(_Kind kind) {
    final l10n = context.l10n;
    final metrics = IslandMetrics(_height * 1.2);
    switch (kind) {
      case _Kind.call:
        final call = _call();
        if (call == null) return const SizedBox.shrink();
        return GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: () {
            widget.facts.openNotification(call.id);
            _close();
          },
          child: IslandCard(
            symbol: _symbol(kind, metrics),
            onGlass: _clear,
            title: call.summary,
            detail: Text(call.body),
            buttons: [
              for (final action in call.actions)
                if (action.key != 'default')
                  IslandButton(
                    label: action.label,
                    ends: action.key == 'hangup',
                    onTap: () => ref
                        .read(desktopNotificationsProvider.notifier)
                        .invokeAction(call.id, action.key),
                  ),
            ],
          ),
        );
      case _Kind.recording:
        return Consumer(
          builder: (context, ref, _) => IslandCard(
            symbol: _symbol(kind, metrics),
            onGlass: _clear,
            title: l10n.quickSettingsRecording,
            detail: switch (_recordingSince) {
              final since? => IslandElapsed(since: since),
              null => null,
            },
            buttons: [
              IslandButton(
                label: l10n.themeIslandStopRecording,
                ends: true,
                onTap: ref.watch(screenRecordingProvider).busy
                    ? null
                    : () => ref.read(screenRecordingProvider.notifier).toggle(),
              ),
            ],
          ),
        );
      case _Kind.flashlight:
        final light = ref.read(flashlightProvider.notifier);
        return IslandCard(
          symbol: _symbol(kind, metrics),
          onGlass: _clear,
          title: l10n.lockShortcutFlashlight,
          buttons: [
            IslandButton(
              label: l10n.themeIslandTurnOff,
              onTap: () => light.setOn(false),
            ),
          ],
          below: Consumer(
            builder: (context, ref, _) => IslandLevel(
              value: ref.watch(
                flashlightProvider.select((state) => state.level),
              ),
              onChanged: light.setLevel,
              onChangeEnd: light.commitLevel,
            ),
          ),
        );
      case _Kind.music:
        return widget.facts.player?.card ?? const SizedBox.shrink();
      case _Kind.charging || _Kind.unlocked || _Kind.aligning:
        return const SizedBox.shrink();
    }
  }
}

/// Whether the island is on.
final islandOnProvider = NotifierProvider<IslandSwitch, bool>(IslandSwitch.new);

class IslandSwitch extends Notifier<bool> {
  bool _turnedOn = false;

  @override
  bool build() {
    ref.listen(shellSettingsProvider.select(Island.on.read), (_, on) {
      _turnedOn = on;
      state = on;
    });
    return Island.on.read(ref.read(shellSettingsProvider));
  }

  /// Whether the user has just turned it on, once: with nothing to show, it
  /// would seem that nothing happened.
  bool takeTurnedOn() {
    final turnedOn = _turnedOn;
    _turnedOn = false;
    return turnedOn;
  }
}

/// Calls [onSwipe] once a finger has moved up. It leaves a finger that goes
/// another way to what is below.
class _SwipeUpRecognizer extends VerticalDragGestureRecognizer {
  _SwipeUpRecognizer() {
    dragStartBehavior = DragStartBehavior.down;
    // A press nothing else wants is accepted before it moves.
    onStart = (_) => _way = 0;
    onUpdate = (details) {
      _way += details.primaryDelta ?? 0;
      if (_way > -_enough) return;
      _way = double.infinity;
      onSwipe?.call();
    };
  }

  static const double _enough = 14;

  VoidCallback? onSwipe;
  double _way = 0;

  @override
  bool hasSufficientGlobalDistanceToAccept(
    PointerDeviceKind pointerDeviceKind,
    double? deviceTouchSlop,
  ) =>
      globalDistanceMoved < -computeHitSlop(pointerDeviceKind, gestureSettings);
}
