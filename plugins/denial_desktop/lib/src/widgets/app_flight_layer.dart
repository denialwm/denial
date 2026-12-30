import 'dart:async' show scheduleMicrotask;
import 'dart:math' as math;
import 'dart:ui' show lerpDouble;

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:motor/motor.dart' as motor;

import 'package:denial_flutter_sdk/applications.dart'
    show HomeGridItem, homeGridControllerProvider;
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart'
    show Motion, RectCenterSizeConverter, SelectedListenable, ShellSprings;
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/theme_engine.dart'
    show AppCard, AppFlight, AppMotion, appMotionProvider;

import '../features/mobile/mobile_split_window_stage.dart';
import '../launcher/home_grid_geometry.dart';
import '../launcher/home_icon_locator.dart';
import '../launcher/widgets/home_app_tile.dart';
import '../launcher/widgets/home_item_icon.dart';
import '../launcher/widgets/launcher_icon.dart';
import '../launcher/widgets/rect_follower.dart';
import '../state/app_presence.dart';
import '../state/app_presence_motion.dart';
import '../state/mobile_split_state.dart';
import '../state/phone_desk.dart';
import '../state/reference_shell_controller.dart';
import '../state/reference_shell_metrics.dart';
import 'overview/overview_geometry.dart';
import 'shade/shade_progress.dart' show homeDrawerProgressProvider;

enum _Heading { open, home }

/// What a drawn card has over a planned one.
typedef _CardLead = ({
  double left,
  double top,
  double right,
  double bottom,
  double radius,
  double opacity,
});

/// How far an app opening from home has grown over it, 0 at its icon to 1
/// at the full screen. Home's clock and icons fade out as it grows.
final appLaunchGrowthProvider = Provider<ValueNotifier<double>>((ref) {
  final growth = ValueNotifier(0.0);
  ref.onDispose(growth.dispose);
  return growth;
});

/// Apps flying between their home icon and the screen, both ways, as the
/// [AppMotion] has them.
///
/// Each app is one flight: one rectangle on a spring, which a launch sends
/// to the screen and home sends back to the icon. Interrupting a flight only
/// retargets that spring, so it reverses from where it is with the speed it
/// has: going home mid-launch shrinks the opening card back into its icon,
/// and tapping the icon of an app still flying home grows it out again.
///
/// Denial's own card is a function of its size alone, the same in both
/// directions: near the icon's size the icon covers it, and the window, or
/// the glass a new app opens on, shows as it grows. A new app's first frame
/// fades in where the glass was, wherever the card is.
///
/// A launch hands the app over as soon as its window is on screen and the
/// card has arrived; the glass finishes fading over the live app, which
/// already takes input. While a launch flies, the bottom gesture holds the
/// card, and its release sends the card home or back to the screen with the
/// finger's speed.
///
/// Home takes touches while an app flies back to it. The app moves along with
/// its icon's page as the pages turn, and the app drawer rises over it.
class AppFlightLayer extends ConsumerStatefulWidget {
  const AppFlightLayer({super.key});

  @override
  ConsumerState<AppFlightLayer> createState() => _AppFlightLayerState();
}

class _AppFlightLayerState extends ConsumerState<AppFlightLayer>
    with TickerProviderStateMixin {
  /// The icon riding a new app's card, once the card fills the screen.
  static const double _placeholderIcon = 112;

  /// How far past its icon's size a card has grown, in icons, once the icon's
  /// name is gone.
  static const double _nameFade = 1.5;

  static const _converter = RectCenterSizeConverter();

  final _flights = <_Flight>[];

  /// Flights home that ended before their icon, drawn no more. Their springs
  /// run on for [AppPresence] alone.
  final _recalledFlights = <_Flight>[];
  late final ReferenceShellController _shell = ref.read(
    referenceShellProvider.notifier,
  );
  late final HomeIconLocator _locator = ref.read(homeIconLocatorProvider);
  late final _launchGrowth = ref.read(appLaunchGrowthProvider);
  late final _presence = ref.read(appPresenceProvider);
  late final Animation<double> _drawer;
  late final SelectedListenable<bool> _drawerShows;
  late AppMotion _motion = ref.read(appMotionProvider);
  late final ValueListenable<Offset> _drag = _shell.gestureDrag;

  AppLaunchRequest? _request;
  bool _started = false;
  Size _size = Size.zero;
  EdgeInsets _padding = EdgeInsets.zero;
  double _windowRadius = 0;

  Rect get _full => Offset.zero & _size;

  /// The foreground app's recents card, where a held launch shrinks to.
  Rect get _card => centerPreviewRectFor(
    _size,
    cardSizeFor(
      constraints: BoxConstraints.tight(_size),
      padding: _padding,
      aspect: viewAspectFor(_size),
    ),
  );

  @override
  void initState() {
    super.initState();
    _drawer = ref.read(homeDrawerProgressProvider);
    _drawerShows = SelectedListenable(_drawer, () => _drawer.value > 0);
    _drag.addListener(_dragged);
    _shell.deck.recall.addListener(_recalled);
    _shell.deck.presenting.addListener(_deckMoved);
    _locator.pagesPassed.addListener(_pagesTurned);
    ref.listenManual(appMotionProvider, (_, motion) => _motion = motion);
    ref.listenManual(
      referenceShellProvider.select(
        (state) => (
          request: state.launchRequest,
          window: state.launchingWindow,
          inFront: state.primaryWindow != null,
        ),
      ),
      (was, next) => _launchChanged(
        next.request,
        next.window,
        overApp: was?.inFront ?? false,
      ),
    );
    ref.listenManual(
      referenceShellProvider.select((state) => state.homeTransitionActive),
      (was, active) {
        if (active && was != true) _homeStarted();
      },
    );
    ref.listenManual(
      referenceShellProvider.select((state) => state.windows),
      (_, windows) => _windowsChanged(windows),
    );
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _padding = MediaQuery.paddingOf(context);
    _windowRadius = context.shellTheme.windowRadius;
    final size = MediaQuery.sizeOf(context);
    if (size != _size) {
      _size = size;
      for (final flight in _flights) {
        if (flight.handedOver) {
          flight.rect.value = _full;
        } else if (flight.heading == _Heading.open && !flight.grabbed) {
          flight.rect.animateTo(_full);
        }
      }
    }
    if (!_started) {
      _started = true;
      // A launch already under way when the scene mounts.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        final state = ref.read(referenceShellProvider);
        _launchChanged(state.launchRequest, state.launchingWindow);
      });
    }
  }

  @override
  void dispose() {
    _drag.removeListener(_dragged);
    _shell.deck.recall.removeListener(_recalled);
    _shell.deck.presenting.removeListener(_deckMoved);
    _locator.pagesPassed.removeListener(_pagesTurned);
    _drawerShows.dispose();
    for (final flight in _flights) {
      if (flight.hiddenItem case final id?) _locator.reveal(id);
      flight.dispose();
    }
    for (final flight in _recalledFlights) {
      flight.dispose();
    }
    _flights.clear();
    _recalledFlights.clear();
    super.dispose();
  }

  // Launches ------------------------------------------------------------------

  void _launchChanged(
    AppLaunchRequest? request,
    DenialWindow? window, {
    bool overApp = false,
  }) {
    final previous = _request;
    _request = request;
    if (previous != null && previous.requestId != request?.requestId) {
      final withdrawn = _flightFor(previous.requestId);
      if (withdrawn != null && !withdrawn.handedOver) {
        withdrawn.requestId = null;
        _head(
          withdrawn,
          _Heading.home,
          velocity: withdrawn.grabbed ? _releaseVelocity() : null,
        );
      }
    }
    if (request == null || _size.isEmpty) return;
    final flight =
        _flightFor(request.requestId) ??
        _rejoin(request) ??
        _launch(request, overApp: overApp);
    if (window != null && flight.window?.objectId != window.objectId) {
      flight.window = window;
      if (flight.placeholder) flight.ready.animateTo(1);
      _updateSoon(flight);
      _rebuild();
    }
  }

  _Flight? _flightFor(int? requestId) {
    if (requestId == null) return null;
    for (final flight in _flights) {
      if (flight.requestId == requestId) return flight;
    }
    return null;
  }

  /// The flight a new launch continues: the same app (or split group) still
  /// flying home.
  _Flight? _rejoin(AppLaunchRequest request) {
    final targetWindow = request.targetObjectId == null
        ? null
        : ref
              .read(referenceShellProvider)
              .windowByObjectId(request.targetObjectId);
    for (final flight in _flights) {
      if (flight.requestId != null || flight.handedOver) continue;
      final sameWindow =
          request.targetObjectId != null &&
          (flight.window?.objectId == request.targetObjectId ||
              (targetWindow != null &&
                  targetWindow.inSplitGroup &&
                  flight.homeOf ==
                      splitCardIdForGroup(targetWindow.splitGroupId)));
      final sameIcon =
          request.sourceItemId != null && flight.itemId == request.sourceItemId;
      if (!sameWindow && !sameIcon) continue;
      flight
        ..requestId = request.requestId
        ..label = request.appName;
      // Flying out again, the app is the launch's: the deck no longer
      // waits for it.
      if (flight.homeOf case final id?) _shell.deck.flightLanded(id);
      flight.homeOf = null;
      _head(flight, _Heading.open);
      return flight;
    }
    return null;
  }

  /// [overApp]: it opens from the app in front, not from home, so an app is
  /// as present as before while its card grows.
  _Flight _launch(AppLaunchRequest request, {required bool overApp}) {
    final source = request.sourceRect;
    final icon = source == null ? null : _toLocal(source);
    final origin = _motion.origin(icon, _size);
    final hasIcon = origin == null && icon != null;
    final anchor = origin ?? icon ?? _launchCardRect();
    final item = hasIcon ? _homeItem(request.sourceItemId) : null;
    final place = item == null ? null : _locator.iconOf(item.id);
    final flight = _Flight(
      vsync: this,
      requestId: request.requestId,
      label: request.appName,
      itemId: request.sourceItemId,
      anchor: anchor,
      hasIcon: hasIcon,
      elsewhere: origin != null,
      place: place,
      nameArea: _nameAreaOf(place, anchor),
      pagesPassed: _locator.pagesPassed.value,
      placeholder: request.targetObjectId == null,
      icon: item != null
          ? HomeItemIcon(item: item, rasterize: true)
          : LauncherIcon(iconPath: request.iconPath, rasterize: true),
      from: anchor,
    )..presentAt = (grown: 0, presence: overApp ? _presence.arrival : 0);
    _add(flight);
    _head(flight, _Heading.open);
    return flight;
  }

  /// Where the name in [place]'s tile is, from the corner of its icon at
  /// [anchor].
  Rect _nameAreaOf(HomeIconTarget? place, Rect anchor) => place == null
      ? Rect.zero
      : HomeTileMetrics.labelRectIn(_toLocal(place.tile))
            .shift(-anchor.topLeft);

  HomeGridItem? _homeItem(String? id) {
    if (id == null) return null;
    final grid = ref.read(homeGridControllerProvider).asData?.value;
    return grid?.apps.where((app) => app.id == id).firstOrNull;
  }

  /// Arrival: the window is on screen and the card has reached the screen's
  /// edges. What is left of the spring is under two pixels.
  void _handOver(_Flight flight) {
    final requestId = flight.requestId;
    final window = flight.window;
    if (requestId == null || window == null) return;
    flight.handedOver = true;
    _shell.completeLaunchTransition(requestId, window.objectId);
    if (ref.read(referenceShellProvider).launchRequest?.requestId ==
        requestId) {
      flight.handedOver = false;
      return;
    }
    // Lands it, or leaves the glass fading over the live app.
    flight.rect.value = _full;
    _rebuild();
  }

  // Going home ----------------------------------------------------------------

  void _homeStarted() {
    final presence = _presence.ofDeck;
    final hero = _shell.deck.takeFlight();
    final state = ref.read(referenceShellProvider);
    DenialWindow? window;
    if (hero != null) {
      if (hero.objectId < 0) {
        final card = state.deckCardsById[hero.objectId];
        if (card != null && card.windows.isNotEmpty) {
          final remembered = _shell.lastFocusedWindowInSplit(card.splitGroupId);
          final preferred = state.windowByObjectId(remembered);
          window =
              (preferred != null && card.containsWindow(preferred.objectId))
              ? preferred
              : card.primaryWindow;
        }
      } else {
        window = state.windowByObjectId(hero.objectId);
      }
    }
    if (hero != null && window != null) {
      _flyHome(
        window,
        hero.rect,
        hero.velocity,
        homeOf: hero.objectId,
        presence: presence,
      );
    } else if (hero != null) {
      _shell.deck.flightLanded(hero.objectId);
    }
    // The flag only hands the app over; home owns the screen from here.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _shell.completeHomeTransition();
    });
  }

  /// The deck hands over [window] where it draws it, at [rect], moving at
  /// [velocity] (centre x and y, width and height per second), as present
  /// over home as [presence].
  void _flyHome(
    DenialWindow window,
    Rect rect,
    List<double> velocity, {
    required int homeOf,
    required double presence,
  }) {
    for (final flight in [..._flights]) {
      if (flight.window?.objectId == window.objectId ||
          flight.homeOf == homeOf) {
        _land(flight, notify: false);
      }
    }
    final target = _locator.iconFor(window);
    final icon = target == null ? null : _toLocal(target.rect);
    final origin = _motion.origin(icon, _size);
    final hasIcon = origin == null && icon != null;
    final flight = _Flight(
      vsync: this,
      requestId: null,
      label: null,
      itemId: target?.item.id,
      anchor: origin ?? icon ?? _homeCardRect(rect),
      hasIcon: hasIcon,
      elsewhere: origin != null,
      place: hasIcon ? target : null,
      nameArea: _nameAreaOf(target, icon ?? Rect.zero),
      pagesPassed: _locator.pagesPassed.value,
      placeholder: false,
      icon: hasIcon ? HomeItemIcon(item: target!.item, rasterize: true) : null,
      from: rect,
      window: window,
    )..homeOf = homeOf;
    flight.presentAt = (grown: _grownTo(flight, rect), presence: presence);
    _add(flight);
    _head(flight, _Heading.home, velocity: velocity);
  }

  /// A gesture took the deck back from home: the app's flight ends where
  /// it is, and its icon shows.
  void _recalled() {
    final id = _shell.deck.recalled;
    for (final flight in [..._flights]) {
      if (flight.homeOf == id) _land(flight);
    }
  }

  /// The apps start moving: a launch's last fade over its live app would
  /// stay behind on screen as the app moves away, so it ends now.
  void _deckMoved() {
    if (!_shell.deck.presenting.value) return;
    for (final flight in [..._flights]) {
      if (flight.handedOver) _land(flight);
    }
  }

  // Holding a launch -----------------------------------------------------------

  /// The bottom gesture holds the opening card: it shrinks toward its
  /// recents card with its bottom edge under the finger, as a running app
  /// does, set straight from the finger. The release decides, and the card
  /// leaves with the finger's speed; a withdrawn launch heads home on its own.
  void _dragged() {
    final flight = _flightFor(_request?.requestId);
    if (flight == null ||
        flight.handedOver ||
        flight.heading != _Heading.open ||
        _size.isEmpty) {
      return;
    }
    final dy = _drag.value.dy;
    if (dy < 0) {
      final card = _card;
      final t = (-dy / _grabTravel(card)).clamp(0.0, 1.0);
      final held = Rect.lerp(_full, card, t)!;
      if (!flight.grabbed) {
        // The card comes to the finger at once; the wallpaper follows the
        // finger from where it is.
        flight
          ..grabbed = true
          ..presentAt = (
            grown: _grownTo(flight, held),
            presence: flight.presence,
          );
      }
      flight.rect.value = held;
    } else if (flight.grabbed) {
      _head(flight, _Heading.open, velocity: _releaseVelocity());
    }
  }

  double _grabTravel(Rect card) => math.max(1.0, _size.height - card.bottom);

  /// The held card's velocity at the release, from the finger's.
  List<double> _releaseVelocity() {
    final full = _full;
    final card = _card;
    // Progress toward the card per second.
    final rate = (-_shell.gestureReleaseVelocity / _grabTravel(card)).clamp(
      -5.0,
      5.0,
    );
    return [
      (card.center.dx - full.center.dx) * rate,
      (card.center.dy - full.center.dy) * rate,
      (card.width - full.width) * rate,
      (card.height - full.height) * rate,
    ];
  }

  // Flights --------------------------------------------------------------------

  void _add(_Flight flight) {
    if (flight.hiddenItem case final id?) _locator.hide(id);
    flight.rect.addListener(() => _update(flight));
    flight.ready.addListener(() => _update(flight));
    _flights.add(flight);
    _update(flight);
    _rebuild();
  }

  /// Points [flight]'s spring at the screen or at its origin. The spring keeps
  /// its velocity unless [velocity] replaces it.
  void _head(_Flight flight, _Heading heading, {List<double>? velocity}) {
    if (flight.heading != heading || flight.grabbed) {
      flight.presentAt = (grown: flight.grown, presence: flight.presence);
    }
    final drift = _followIcon(flight);
    flight
      ..heading = heading
      ..underDrawer = _drawer.value == 0
      ..grabbed = false
      ..rect.motion = _springFor(heading)
      ..setOffAt = flight.grown
      ..lead = _leadOf(flight);
    if (drift != Offset.zero) {
      velocity ??= flight.rect.velocities;
      flight.rect.value = flight.rect.value.shift(drift);
    }
    flight.rect.animateTo(
      heading == _Heading.open ? _full : flight.anchor,
      withVelocity: velocity == null ? null : _velocityRect(velocity),
    );
  }

  /// How far the pages have carried [flight] from where its spring has it. On
  /// its way home it belongs to its icon's page; on its way to the screen it
  /// does not, and only the icon it may yet return to moves.
  Offset _driftOf(_Flight flight) =>
      flight.paged && flight.heading == _Heading.home
      ? _pagedSince(flight)
      : Offset.zero;

  Offset _pagedSince(_Flight flight) => Offset(
    (flight.pagesPassed - _locator.pagesPassed.value) * _size.width,
    0,
  );

  /// Has [flight], about to set off, start from where it shows and its anchor
  /// from where the icon is now. Returns how far its spring is behind.
  Offset _followIcon(_Flight flight) {
    if (!flight.paged) return Offset.zero;
    final drift = _driftOf(flight);
    flight
      ..anchor = flight.anchor.shift(_pagedSince(flight))
      ..pagesPassed = _locator.pagesPassed.value;
    if (drift != Offset.zero) {
      flight
        ..own = flight.own.copyWith(rect: flight.own.rect.shift(drift))
        ..card = flight.card.copyWith(rect: flight.card.rect.shift(drift));
    }
    return drift;
  }

  /// Carries the apps flying home along with their pages.
  void _pagesTurned() {
    for (final flight in _flights) {
      if (!flight.paged || flight.heading != _Heading.home) continue;
      _place(
        flight,
        opacity: flight.pose.value.opacity,
        iconSide: flight.iconRect.value.width,
      );
    }
  }

  /// Whatever the motion says, an app gets where it is going: the user waits
  /// for it.
  motor.Motion _springFor(_Heading heading) {
    final opening = heading == _Heading.open;
    final spring = opening ? _motion.opening : _motion.closing;
    final duration = Duration(
      microseconds: spring.duration.inMicroseconds.clamp(
        Duration.microsecondsPerMillisecond * 50,
        Duration.microsecondsPerSecond * 2,
      ),
    );
    return motor.CupertinoMotion(
      duration: opening ? Motion.scaled(duration) : duration,
      bounce: spring.bounce.clamp(0.0, 0.5),
    );
  }

  /// The motion's card for [flight], which is [way] through its leg.
  AppCard _planned(_Flight flight, AppCard own, double way) => _motion.card(
    own,
    AppFlight(
      opening: flight.heading == _Heading.open,
      grown: flight.grown,
      way: way,
      origin: flight.anchor,
      screen: _size,
      cardRadius: _windowRadius,
    ),
  );

  /// How far off the motion's card the drawn one is as [flight] sets off: it
  /// may have turned round halfway along another path. Null when it is on it.
  _CardLead? _leadOf(_Flight flight) {
    final own = flight.own;
    final shown = flight.card;
    final planned = _planned(flight, own, 0);
    if (identical(planned, own) && identical(shown, own)) return null;
    return (
      left: shown.rect.left - planned.rect.left,
      top: shown.rect.top - planned.rect.top,
      right: shown.rect.right - planned.rect.right,
      bottom: shown.rect.bottom - planned.rect.bottom,
      radius: shown.radius - planned.radius,
      // Nothing has shown yet of an app that comes from elsewhere than its
      // icon.
      opacity: flight.hasIcon || flight.shown
          ? shown.opacity - planned.opacity
          : 0,
    );
  }

  /// The card to draw for [flight], whose card is [own] by Denial's motion: the
  /// motion's, led from where the card was as it set off and to where the
  /// spring arrives. A finger holds the card itself.
  AppCard _cardOf(_Flight flight, AppCard own) {
    final setOffAt = flight.setOffAt;
    if (setOffAt == null || flight.grabbed || flight.handedOver) return own;
    final opening = flight.heading == _Heading.open;
    final leg = opening ? 1 - setOffAt : setOffAt;
    final gone = opening ? flight.grown - setOffAt : setOffAt - flight.grown;
    final way = leg <= 0.001 ? 1.0 : (gone / leg).clamp(0.0, 1.0);
    final planned = _planned(flight, own, way);
    final lead = flight.lead;
    if (lead == null && identical(planned, own)) return own;
    final from = lead == null ? 0.0 : 1 - _ease(way);
    final to = _ease((way - 0.75) / 0.25);
    double led(double planned, double own, double? lead) =>
        planned + (own - planned) * to + (lead ?? 0) * from;
    final rect = Rect.fromLTRB(
      led(planned.rect.left, own.rect.left, lead?.left),
      led(planned.rect.top, own.rect.top, lead?.top),
      led(planned.rect.right, own.rect.right, lead?.right),
      led(planned.rect.bottom, own.rect.bottom, lead?.bottom),
    );
    // An app that goes elsewhere than to its icon may still show as it gets
    // there.
    final fades = opening || flight.hasIcon;
    return AppCard(
      rect.isEmpty ? own.rect : rect,
      radius: math.max(0, led(planned.radius, own.radius, lead?.radius)),
      opacity: led(
        planned.opacity,
        fades ? own.opacity : planned.opacity,
        lead?.opacity,
      ).clamp(0.0, 1.0),
    );
  }

  /// Ends [flight]. A flight home tells the deck its app has arrived,
  /// unless [notify] is false because a new flight home takes over. One that
  /// has not reached its icon shows no more, and the wallpaper settles as it
  /// would have flown.
  void _land(_Flight flight, {bool notify = true}) {
    if (flight.landed) return;
    flight.landed = true;
    if (flight.homeOf case final id? when notify) {
      _shell.deck.flightLanded(id);
    }
    if (flight.hiddenItem case final id?) _locator.reveal(id);
    flight.ready.stop(canceled: true);
    _flights.remove(flight);
    if (flight.heading == _Heading.home && !_atAnchor(flight)) {
      _recalledFlights.add(flight);
      _syncGrowth();
      _rebuild();
      return;
    }
    flight.rect.stop(canceled: true);
    _syncGrowth();
    _rebuild();
    WidgetsBinding.instance.addPostFrameCallback((_) => flight.dispose());
  }

  /// The most any launch has grown; apps flying home leave home shown. And
  /// how present the apps in flight are over home, both ways. An app handed
  /// over counts as the one in front.
  void _syncGrowth() {
    var growth = 0.0;
    var presence = 0.0;
    for (final flight in _flights) {
      if (flight.homeOf == null && !flight.landed) {
        growth = math.max(growth, flight.grown);
      }
      if (!flight.handedOver) presence = math.max(presence, flight.presence);
    }
    for (final flight in _recalledFlights) {
      presence = math.max(presence, flight.presence);
    }
    _launchGrowth.value = growth;
    _presence.flights = presence;
  }

  /// How far [flight]'s card has grown from its origin with [rect], 0 to 1.
  double _grownTo(_Flight flight, Rect rect) {
    final anchor = flight.anchor;
    if (!flight.elsewhere) {
      return cardGrowth(rect.width, from: anchor.width, full: _size.width);
    }
    // It may be as wide as the screen from the start, so what counts is how far
    // it has come.
    final from = _converter.normalize(anchor);
    final to = _converter.normalize(_full);
    final at = _converter.normalize(rect);
    var come = 0.0;
    var whole = 0.0;
    for (var i = 0; i < from.length; i++) {
      final way = to[i] - from[i];
      come += (at[i] - from[i]) * way;
      whole += way * way;
    }
    return whole <= 1 ? 1 : (come / whole).clamp(0.0, 1.0);
  }

  bool _atAnchor(_Flight flight) =>
      _near(flight, flight.anchor, distance: 0.6, speed: 30);

  /// Moves a flight that shows no more, and drops it at its icon.
  void _updateRecalled(_Flight flight) {
    if (!_recalledFlights.contains(flight)) return;
    flight.grown = _grownTo(flight, flight.rect.value);
    if (_atAnchor(flight)) {
      flight.rect.stop(canceled: true);
      _recalledFlights.remove(flight);
      WidgetsBinding.instance.addPostFrameCallback((_) => flight.dispose());
    }
    _syncGrowth();
  }

  void _windowsChanged(List<DenialWindow> windows) {
    var changed = false;
    for (final flight in _flights) {
      final id = flight.window?.objectId;
      if (id == null) continue;
      final window = windows.where((w) => w.objectId == id).firstOrNull;
      if (identical(window, flight.window)) continue;
      flight.window = window;
      changed = true;
      _updateSoon(flight);
    }
    if (changed) _rebuild();
  }

  /// Poses [flight] for its rectangle, and lands it once it has arrived.
  void _update(_Flight flight) {
    if (_size.isEmpty) return;
    if (flight.landed) {
      _updateRecalled(flight);
      return;
    }
    final rect = _bounded(flight.rect.value, flight.anchor.size);
    final full = _full;
    final anchor = flight.anchor.width;
    final grown = _grownTo(flight, rect);
    flight.grown = grown;
    _syncGrowth();
    // Corners round from the screen's to a card's, as in recents, then to
    // an icon's. A card from elsewhere stays one.
    final cardWidth = _card.width;
    final carded = full.width - cardWidth <= 1
        ? 0.0
        : ((full.width - rect.width) / (full.width - cardWidth)).clamp(
            0.0,
            1.0,
          );
    final radius = flight.elsewhere
        ? _windowRadius * _ease((1 - grown) / 0.3)
        : lerpDouble(
            rect.shortestSide * HomeTileMetrics.iconRadiusFraction,
            _windowRadius * carded,
            _ease(grown / 0.3),
          )!;
    final ready = flight.ready.value.clamp(0.0, 1.0);
    // Out of an icon, the card shows under it by the time it is 1.3 times
    // the icon's size and the icon gives way between 1.1 and 1.7 times,
    // measured on the icon so it looks the same on any screen. From a plain
    // card it fades in as it grows.
    final iconGrowth =
        rect.shortestSide / math.max(1.0, flight.anchor.shortestSide) - 1;
    final shown = flight.hasIcon ? _ease(iconGrowth / 0.3) : _ease(grown / 0.3);
    final iconCovers = flight.hasIcon
        ? 1 - _ease((iconGrowth - 0.1) / 0.6)
        : 0.0;
    // The name goes with the icon, and is there again as the card lands.
    flight.nameOpacity.value = 1 - _ease(iconGrowth / _nameFade);
    final own = AppCard(rect, radius: radius, opacity: shown);
    final card = _cardOf(flight, own);
    flight
      ..own = own
      ..card = card;
    final waiting = flight.placeholder ? 1 - ready : 0.0;
    final windowShown =
        flight.window != null &&
        !flight.handedOver &&
        (!flight.placeholder || ready > 0);
    flight.glassOpacity.value = card.opacity * waiting;
    flight.iconOpacity.value = math.max(
      iconCovers,
      waiting * (flight.hasIcon ? 1 : card.opacity),
    );
    // A new app's icon rides the card's centre to its placeholder size; an
    // icon turning into its window fills the card.
    final ride = flight.hasIcon
        ? lerpDouble(anchor, _placeholderIcon, grown)!
        : _placeholderIcon;
    _place(
      flight,
      opacity: windowShown ? card.opacity : 0,
      iconSide: lerpDouble(card.rect.shortestSide, ride, waiting)!,
    );

    if (flight.handedOver) {
      if (ready >= 0.995) _land(flight);
    } else if (flight.heading == _Heading.open) {
      if (!flight.grabbed &&
          flight.requestId != null &&
          flight.window != null &&
          _near(flight, full, distance: 1.5, speed: 120)) {
        _handOver(flight);
      }
    } else if (_atAnchor(flight)) {
      _land(flight);
    }
  }

  /// Draws [flight]'s card, and its icon at the card's centre, where the pages
  /// have carried them.
  void _place(
    _Flight flight, {
    required double opacity,
    required double iconSide,
  }) {
    final rect = flight.card.rect.shift(_driftOf(flight));
    flight.pose.value = WindowPose(rect, flight.card.radius, opacity: opacity);
    flight.iconRect.value = Rect.fromCenter(
      center: rect.center,
      width: iconSide,
      height: iconSide,
    );
    flight.nameRect.value = flight.nameArea.shift(
      flight.anchor.topLeft +
          (flight.paged ? _pagedSince(flight) : Offset.zero),
    );
  }

  /// Updates [flight] once the shell has finished notifying the change that
  /// led here: arriving may complete the launch, which changes the shell
  /// again. Microtasks run before this frame builds.
  void _updateSoon(_Flight flight) => scheduleMicrotask(() {
    if (mounted) _update(flight);
  });

  bool _near(
    _Flight flight,
    Rect target, {
    required double distance,
    required double speed,
  }) {
    final value = _converter.normalize(flight.rect.value);
    final goal = _converter.normalize(target);
    final velocity = flight.rect.velocities;
    for (var i = 0; i < value.length; i++) {
      if ((value[i] - goal[i]).abs() > distance || velocity[i].abs() > speed) {
        return false;
      }
    }
    return true;
  }

  void _rebuild() {
    if (mounted) setState(() {});
  }

  Rect _toLocal(Rect global) {
    final box = context.findRenderObject();
    if (box is! RenderBox || !box.attached || !box.hasSize) return global;
    return Rect.fromPoints(
      box.globalToLocal(global.topLeft),
      box.globalToLocal(global.bottomRight),
    );
  }

  /// A launch from outside home grows from a centred card.
  Rect _launchCardRect() {
    final width = math.min(
      (_size.width - _padding.horizontal - 48) * 0.68,
      390.0,
    );
    final aspect = _size.height <= 0
        ? 1.0
        : (_size.width / _size.height).clamp(0.56, 2.40);
    final height = math.min(width / aspect, _size.height * 0.58);
    return Rect.fromCenter(
      center: _size.center(Offset.zero),
      width: height * aspect,
      height: height,
    );
  }

  /// With no icon on screen an app shrinks toward the middle of home.
  Rect _homeCardRect(Rect from) {
    const width = 120.0;
    return Rect.fromCenter(
      center: Offset(_size.width / 2, _size.height * 0.42),
      width: width,
      height: from.width <= 0 ? width : width * from.height / from.width,
    );
  }

  @override
  Widget build(BuildContext context) {
    final riding = ref.watch(
      referenceShellProvider.select((state) => state.deckWindowsByApp),
    );
    final deckCardsById = ref.watch(
      referenceShellProvider.select((state) => state.deckCardsById),
    );
    final sceneOrigin =
        ref.watch(phoneDeskProvider)?.phoneRect.topLeft ?? Offset.zero;
    final homeIconSize = ref.watch(homeIconSizeProvider);
    final homeLabelSize = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.appearance.homeLabelSize,
      ),
    );
    if (_flights.isEmpty) return const SizedBox.expand();
    final glass = WindowBackdropCache.maybeOf(context);
    final shading = ShellTheme.of(context).windowGlassShading;
    final launchSurface = context.shellColors.launchSurface;
    final l10n = context.l10n;
    return Positioned.fill(
      child: IgnorePointer(
        child: Stack(
          fit: StackFit.expand,
          children: [
            for (final flight in _flights)
              Semantics(
                key: ObjectKey(flight),
                container: true,
                liveRegion: flight.label != null,
                label: switch (flight.label) {
                  final name? => l10n.launchOpeningApplication(name),
                  null => null,
                },
                child: _UnderDrawer(
                  flight: flight,
                  drawer: _drawer,
                  drawerShows: _drawerShows,
                  child: _FlightView(
                    flight: flight,
                    splitCard: _splitCardForFlight(flight, deckCardsById),
                    windowsOver: riding,
                    sceneOrigin: sceneOrigin,
                    viewSize: _size,
                    homeIconSize: homeIconSize,
                    homeLabelSize: homeLabelSize,
                    over:
                        riding[flight.window?.objectId] ??
                        const <DenialWindow>[],
                    glass: glass == null
                        ? FadeTransition(
                            opacity: flight.glassFade,
                            child: ColoredBox(color: launchSurface),
                          )
                        : WindowBackdropSlice(
                            cache: glass,
                            glass: shading,
                            opacity: flight.glassOpacity,
                            fadeOverlay: true,
                          ),
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }

  MobileDeckCard? _splitCardForFlight(
    _Flight flight,
    Map<int, MobileDeckCard> deckCardsById,
  ) {
    if (flight.homeOf case final id? when id < 0) {
      final card = deckCardsById[id];
      if (card != null && card.isSplit) return card;
    }
    final window = flight.window;
    if (window != null && window.inSplitGroup) {
      final card = deckCardsById[splitCardIdForGroup(window.splitGroupId)];
      if (card != null && card.isSplit) return card;
    }
    return null;
  }
}

/// Cuts [flight] off where the app drawer's sheet begins.
///
/// The drawer is part of home, which apps fly over. A clip is a layer the
/// flying window would draw through on every frame, so it is there only while
/// the drawer shows.
class _UnderDrawer extends StatelessWidget {
  const _UnderDrawer({
    required this.flight,
    required this.drawer,
    required this.drawerShows,
    required this.child,
  });

  final _Flight flight;
  final Animation<double> drawer;
  final ValueListenable<bool> drawerShows;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final dpr = MediaQuery.devicePixelRatioOf(context);
    return ValueListenableBuilder<bool>(
      valueListenable: drawerShows,
      builder: (context, shows, child) => ClipRect(
        clipper: _DrawerEdge(flight, drawer, dpr),
        clipBehavior: shows ? Clip.hardEdge : Clip.none,
        child: child,
      ),
      child: child,
    );
  }
}

/// All of the screen above the drawer's top edge, on the pixel where the
/// drawer draws it.
class _DrawerEdge extends CustomClipper<Rect> {
  _DrawerEdge(this.flight, this.drawer, this.devicePixelRatio)
    : super(reclip: drawer);

  final _Flight flight;
  final Animation<double> drawer;
  final double devicePixelRatio;

  @override
  Rect getClip(Size size) {
    final top = (1 - drawer.value) * size.height * devicePixelRatio;
    return Rect.fromLTRB(
      -size.width,
      -size.height,
      size.width * 2,
      flight.underDrawer
          ? top.roundToDouble() / devicePixelRatio
          : size.height * 2,
    );
  }

  @override
  bool shouldReclip(_DrawerEdge oldClipper) =>
      !identical(oldClipper.flight, flight) ||
      !identical(oldClipper.drawer, drawer) ||
      oldClipper.devicePixelRatio != devicePixelRatio;
}

/// One flight: the window (or composite split group), then the glass a new app
/// opens on, then the icon. The window draws under the glass so its first frame
/// can fade in where the glass was without fading the window itself, which
/// would allocate a layer for a rectangle that changes every frame.
class _FlightView extends StatelessWidget {
  const _FlightView({
    required this.flight,
    required this.splitCard,
    required this.windowsOver,
    required this.sceneOrigin,
    required this.viewSize,
    required this.homeIconSize,
    required this.homeLabelSize,
    required this.over,
    required this.glass,
  });

  final _Flight flight;
  final MobileDeckCard? splitCard;
  final Map<int, List<DenialWindow>> windowsOver;
  final Offset sceneOrigin;
  final Size viewSize;
  final double homeIconSize;
  final double homeLabelSize;

  /// Windows riding on the flying app's card, such as its dialog.
  final List<DenialWindow> over;

  /// The new app's glass, drawn in place under the card's clip.
  final Widget glass;

  @override
  Widget build(BuildContext context) {
    final window = flight.window;
    final split = splitCard;
    final icon = flight.icon;
    return Stack(
      fit: StackFit.expand,
      children: [
        // Home's, which stays under the card.
        if (flight.place case final place?)
          RectFollower(
            rect: flight.nameRect,
            size: flight.nameArea.size,
            child: ExcludeSemantics(
              child: FadeTransition(
                opacity: flight.nameFade,
                child: HomeTileName(
                  HomeAppTile.nameOf(context, place.item),
                  size: homeLabelSize,
                ),
              ),
            ),
          ),
        if (window != null && !flight.handedOver)
          WindowBackdropMotion(
            motion: flight.pose,
            child: PosedWindow(
              pose: flight.pose,
              child: split != null
                  ? MobileSplitCompositeSurface(
                      windows: split.windows,
                      dividers: split.dividers,
                      windowsOver: windowsOver,
                      sceneOrigin: sceneOrigin,
                      viewSize: viewSize,
                    )
                  : over.isEmpty
                  ? WindowSurface(
                      window: window,
                      contentPadding: const EdgeInsets.only(
                        top: ReferenceShellMetrics.statusBarHeight,
                      ),
                    )
                  : Stack(
                      fit: StackFit.expand,
                      children: [
                        for (final shown in [window, ...over])
                          WindowSurface(
                            key: ValueKey<int>(shown.objectId),
                            window: shown,
                            // Glass would hide the app beneath.
                            applyBackdrop: shown == window,
                            contentPadding: const EdgeInsets.only(
                              top: ReferenceShellMetrics.statusBarHeight,
                            ),
                          ),
                      ],
                    ),
            ),
          ),
        if (flight.placeholder)
          ClipRRect(clipper: _PoseClipper(flight.pose), child: glass),
        if (icon != null)
          RectFollower(
            rect: flight.iconRect,
            // Drawn at the home icon's own size, the icon shares home's
            // decoded image and shows on the flight's first frame.
            size: Size.square(
              flight.hasIcon
                  ? homeIconSize
                  : _AppFlightLayerState._placeholderIcon,
            ),
            child: FadeTransition(opacity: flight.iconFade, child: icon),
          ),
      ],
    );
  }
}

class _Flight {
  _Flight({
    required TickerProvider vsync,
    required this.requestId,
    required this.label,
    required this.itemId,
    required this.anchor,
    required this.hasIcon,
    required this.elsewhere,
    required this.place,
    required this.nameArea,
    required this.pagesPassed,
    required this.placeholder,
    required this.icon,
    required Rect from,
    this.window,
  }) : rect = motor.MotionController<Rect>(
         // Each heading brings its own.
         motion: ShellSprings.recentsOpen,
         vsync: vsync,
         converter: const RectCenterSizeConverter(),
         initialValue: from,
       ),
       ready = motor.SingleMotionController(
         motion: ShellSprings.contentFade,
         vsync: vsync,
         initialValue: placeholder ? 0 : 1,
       ),
       own = AppCard(from, radius: 0, opacity: 0),
       card = AppCard(from, radius: 0, opacity: 0),
       pose = ValueNotifier(WindowPose(from, 0, opacity: 0));

  /// The launch flying this app to the screen; null while it flies home.
  int? requestId;

  /// The app the deck handed over to fly home, until it lands.
  int? homeOf;

  /// The app's name while it opens, for assistive technology.
  String? label;

  /// The app's item on home.
  final String? itemId;

  /// The home item hidden while this flight draws it.
  String? get hiddenItem => hasIcon ? itemId : null;

  /// The icon, or card, this flight grows from and returns to, where it was
  /// as the flight last set off.
  Rect anchor;

  /// Whether it is the icon, which turns into the app.
  final bool hasIcon;

  /// Whether the motion chose the place.
  final bool elsewhere;

  /// The icon on home, unless it is one in the drawer.
  final HomeIconTarget? place;

  /// Whether the icon moves as home's pages turn.
  bool get paged => place?.paged ?? false;

  /// Where the icon's name is, from the corner of [anchor].
  final Rect nameArea;

  /// How many had gone by as the flight last set off.
  double pagesPassed;

  /// The app drawer rises over it. One that set off while the drawer was up
  /// flies over the drawer.
  bool underDrawer = true;

  /// A new app opens on glass until its first frame arrives.
  final bool placeholder;
  final Widget? icon;
  DenialWindow? window;

  _Heading heading = _Heading.open;
  bool grabbed = false;

  /// How far the card has grown from its anchor, 0 to 1.
  double grown = 0;

  /// How far it had grown when it last set off, to the screen or home.
  double? setOffAt;

  /// How far off the motion's card it was then.
  _CardLead? lead;

  /// The card as Denial's own motion has it, and as it was last drawn.
  AppCard own;
  AppCard card;

  /// Whether anything of the card has shown.
  bool get shown => homeOf != null || card.opacity > 0;

  /// Where the card was, and how present over home, when it last took over
  /// or turned round.
  ({double grown, double presence}) presentAt = (grown: 0, presence: 0);

  /// How present the app is over home, 0 to 1.
  double get presence =>
      flightPresence(grown, at: presentAt.grown, value: presentAt.presence);

  /// The launch is complete and the shell shows the app; only the glass,
  /// if any, is still fading.
  bool handedOver = false;
  bool landed = false;

  final motor.MotionController<Rect> rect;

  /// The new app's first frame replacing its glass, 0 to 1.
  final motor.SingleMotionController ready;

  final ValueNotifier<WindowPose> pose;
  final iconRect = ValueNotifier(Rect.zero);
  final iconOpacity = ValueNotifier(0.0);
  final nameRect = ValueNotifier(Rect.zero);
  final nameOpacity = ValueNotifier(0.0);
  final glassOpacity = ValueNotifier(0.0);
  late final Animation<double> iconFade = Animation.fromValueListenable(
    iconOpacity,
  );
  late final Animation<double> nameFade = Animation.fromValueListenable(
    nameOpacity,
  );
  late final Animation<double> glassFade = Animation.fromValueListenable(
    glassOpacity,
  );

  void dispose() {
    rect.dispose();
    ready.dispose();
    pose.dispose();
    iconRect.dispose();
    iconOpacity.dispose();
    nameRect.dispose();
    nameOpacity.dispose();
    glassOpacity.dispose();
  }
}

class _PoseClipper extends CustomClipper<RRect> {
  _PoseClipper(this.pose) : super(reclip: pose);

  final ValueListenable<WindowPose> pose;

  @override
  RRect getClip(Size size) => RRect.fromRectAndRadius(
    pose.value.rect,
    Radius.circular(pose.value.radius),
  );

  @override
  bool shouldReclip(_PoseClipper oldClipper) =>
      !identical(oldClipper.pose, pose);
}

/// A centre-and-size velocity as the [Rect] the converter normalizes to it.
Rect _velocityRect(List<double> v) => Rect.fromLTRB(
  v[0] - v[2] / 2,
  v[1] - v[3] / 2,
  v[0] + v[2] / 2,
  v[1] + v[3] / 2,
);

/// [rect], hardly smaller than [least]. The way from the screen to an icon is
/// long: a lively spring runs past the icon by more than its whole size.
Rect _bounded(Rect rect, Size least) {
  final width = _boundedSide(rect.width, least.width);
  final height = _boundedSide(rect.height, least.height);
  if (width == rect.width && height == rect.height) return rect;
  return Rect.fromCenter(center: rect.center, width: width, height: height);
}

double _boundedSide(double side, double least) {
  final free = least * 0.1;
  final under = least - side - free;
  return under <= 0 ? side : least - free * (2 - math.exp(-under / free));
}

double _ease(double t) {
  final x = t.clamp(0.0, 1.0);
  return x * x * (3 - 2 * x);
}
