/// Changing how the shell looks without replacing it.
///
/// The shell is made of named pieces ([ShellPiece]), each with a drawing of
/// Denial's own. One theme engine ([ShellThemeEngine]) may draw some of them
/// instead: it gets the facts to show and Denial's drawing, and answers with a
/// widget. The shell keeps the data, the input and the timing, and draws every
/// piece the engine leaves out.
///
/// An engine decides everything else: what it can be told, where its settings
/// live and which plugins it works with. It may take the standard components
/// ([ShellComponent]) or define a contract of its own.
library;

import 'package:denial_sdk/composition.dart';
import 'package:denial_sdk/system.dart' show BatteryStatus;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart' show Ref;

import 'applications.dart' show DesktopApp, HomeClockInfo, HomeClockPart;
import 'localization.dart';
import 'settings.dart' show LockClockStyle;

export 'package:denial_sdk/system.dart' show BatteryStatus;

export 'applications.dart' show DesktopApp, HomeClockInfo, HomeClockPart;
export 'settings.dart' show LockClockStyle;
export 'src/widgets/shell_piece_slot.dart'
    show ShellPieceSlot, shellLookProvider, shellThemeEngineProvider;

/// Decides how the shell looks. A composition has one or none; without one the
/// shell looks as Denial made it.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrOne)
abstract class ShellThemeEngine {
  const ShellThemeEngine();

  /// What the shell looks like now. It is asked again whenever something it
  /// watches through [ref] changes, so read the engine's settings here.
  ShellLook look(Ref ref);
}

/// What a theme engine changes. Everything it leaves out stays Denial's.
@immutable
final class ShellLook {
  const ShellLook({this.pieces = const []});

  /// The look without a theme engine.
  static const denial = ShellLook();

  /// The pieces the engine draws. The last of several for one piece counts.
  final List<ShellPieceDrawing> pieces;

  /// The engine's drawing of [piece], or null for Denial's own.
  ShellPieceBuilder<F>? drawingOf<F extends Object>(ShellPiece<F> piece) {
    for (final drawing in pieces.reversed) {
      if (identical(drawing.piece, piece)) {
        return (drawing as ShellPieceDrawing<F>).builder;
      }
    }
    return null;
  }
}

/// A named part of the shell a theme engine can draw, shown wherever a
/// [ShellPieceSlot] holds it. [F] is what the shell tells the drawing.
///
/// Denial's pieces are in [ShellPieces]. A plugin with parts of its own to
/// offer declares a constant for each and shows them in slots.
final class ShellPiece<F extends Object> {
  const ShellPiece(this.id, {required this.title});

  /// Unique, package-qualified identity.
  final String id;

  /// What Settings calls the piece, in the user's language.
  final String Function(BuildContext context) title;

  /// Draws the piece with [builder] in a [ShellLook].
  ShellPieceDrawing<F> draw(ShellPieceBuilder<F> builder) =>
      ShellPieceDrawing._(this, builder);
}

/// Builds a piece in place of Denial's drawing. It runs again whenever the
/// facts change. When it throws, or a widget in it does, the shell goes back to
/// Denial's drawing of the piece until it starts again.
typedef ShellPieceBuilder<F extends Object> = Widget Function(
  BuildContext context,
  ShellPieceContext<F> piece,
);

/// An engine's or a component's drawing of one piece, from [ShellPiece.draw].
@immutable
final class ShellPieceDrawing<F extends Object> {
  const ShellPieceDrawing._(this.piece, this.builder);

  final ShellPiece<F> piece;
  final ShellPieceBuilder<F> builder;
}

/// What a [ShellPieceBuilder] has to work with.
@immutable
final class ShellPieceContext<F extends Object> {
  const ShellPieceContext({required this.facts, required this.original});

  /// What the piece shows now.
  final F facts;

  /// Denial's own drawing of the piece: return it to keep it, put it inside
  /// something to add to it, or leave it out to replace it.
  final Widget original;
}

/// A standard component: one drawing of one piece, under a name the user can
/// pick. Any theme engine can take them; Denial's own, Mix, lists them for each
/// piece in Settings.
///
/// Without an engine that takes them, components do nothing.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellComponent {
  /// Unique, package-qualified identity, e.g. `my_plugin.wave`. Engines keep
  /// the user's choice under it.
  String get id;

  /// What the user picks, in the user's language.
  String name(BuildContext context);

  /// Return the same drawing every time.
  ShellPieceDrawing get drawing;
}

/// The pieces of Denial's own shell.
abstract final class ShellPieces {
  /// An application's icon, wherever the shell shows one: on home and in the
  /// app drawer, in folders, over the overview's cards, on the lock screen, in
  /// notifications, in the desktop's launcher and title bars, and on its way
  /// between them. The drawing fills the square it gets, from 10 to 100 pixels,
  /// and gets no input.
  ///
  /// Many show at once and they move and fade: draw one image that is made
  /// once, as Mix does, not layers, clips or filters.
  static const appIcon = ShellPiece<AppIconFacts>(
    'denial.appIcon',
    title: _appIconTitle,
  );

  /// The position of the playing track, on the media card in the shade and on
  /// the lock screen. The shell takes the touches and seeks: the drawing has
  /// the bar's width and height and gets none.
  static const mediaSeekBar = ShellPiece<MediaSeekBarFacts>(
    'denial.mediaSeekBar',
    title: _mediaSeekBarTitle,
  );

  /// The level shown when a volume or brightness key changes it. The drawing
  /// covers the whole screen and gets no input. It is rebuilt on every frame
  /// in which the level or [LevelOverlayFacts.shown] moves.
  static const levelOverlay = ShellPiece<LevelOverlayFacts>(
    'denial.levelOverlay',
    title: _levelOverlayTitle,
  );

  /// The battery in the phone's status bar, in the open shade's header and on
  /// the lock screen. The drawing takes the width it needs.
  static const battery = ShellPiece<BatteryFacts>(
    'denial.battery',
    title: _batteryTitle,
  );

  /// The clock of the lock screen. The always-on picture shows it too: use
  /// light colors, light few pixels and do not animate.
  static const lockClock = ShellPiece<LockClockFacts>(
    'denial.lockClock',
    title: _lockClockTitle,
  );

  static String _appIconTitle(BuildContext context) =>
      context.l10n.shellPieceAppIcons;
  static String _mediaSeekBarTitle(BuildContext context) =>
      context.l10n.shellPieceMediaSeekBar;
  static String _levelOverlayTitle(BuildContext context) =>
      context.l10n.shellPieceLevelOverlay;
  static String _batteryTitle(BuildContext context) =>
      context.l10n.batteryTitle;
  static String _lockClockTitle(BuildContext context) =>
      context.l10n.shellPieceLockClock;
}

/// What [ShellPieces.appIcon] shows.
@immutable
final class AppIconFacts {
  const AppIconFacts({this.app, this.path, this.symbol});

  /// The application: use it to give one a different picture. Null when it is
  /// part of the shell or its desktop entry is not known.
  final DesktopApp? app;

  /// The icon's file, an SVG or a bitmap. Null when there is none: Denial then
  /// draws [symbol], or a stand-in.
  final String? path;

  /// The symbol of an application that is part of the shell.
  final IconData? symbol;
}

/// What [ShellPieces.mediaSeekBar] shows.
@immutable
final class MediaSeekBarFacts {
  const MediaSeekBarFacts({
    required this.position,
    required this.length,
    required this.playing,
    required this.seekable,
    required this.held,
  });

  /// Where the track is, or where the finger holds it. While the track plays
  /// the shell updates it once a second.
  final Duration position;
  final Duration length;

  /// Animate only while the track plays.
  final bool playing;

  /// Whether the player lets the user move the position.
  final bool seekable;

  /// A finger holds the position, or the player has not yet answered it.
  final bool held;

  /// [position] from 0 to 1.
  double get fraction => length > Duration.zero
      ? (position.inMicroseconds / length.inMicroseconds)
            .clamp(0.0, 1.0)
            .toDouble()
      : 0.0;
}

/// What a [LevelOverlayFacts] level is the level of.
enum LevelOverlayKind { brightness, media, call, ring, alarm }

/// What [ShellPieces.levelOverlay] shows.
@immutable
final class LevelOverlayFacts {
  const LevelOverlayFacts({
    required this.kind,
    required this.level,
    required this.muted,
    required this.limitReached,
    required this.shown,
    required this.place,
    required this.touch,
    required this.label,
    required this.icon,
    this.detail,
  });

  final LevelOverlayKind kind;

  /// From 0 to 1.
  final double level;
  final bool muted;

  /// The key asked for more or less than there is.
  final bool limitReached;

  /// How far the overlay has come in, from 0 to 1. The shell moves it as the
  /// overlay comes and goes.
  final double shown;

  /// Where Denial draws it on this screen: a wide card where the user put it
  /// on a desktop, a tall capsule at the right edge of a phone.
  final Rect place;

  /// On a phone a finger on [place] sets the level, so keep the level there,
  /// lowest at the bottom.
  final bool touch;

  /// What the level is called, in the user's language.
  final String label;

  /// The screen whose brightness it is.
  final String? detail;
  final IconData icon;
}

/// What [ShellPieces.battery] shows.
@immutable
final class BatteryFacts {
  const BatteryFacts({
    required this.status,
    required this.low,
    required this.showPercent,
    required this.height,
    required this.color,
  });

  final BatteryStatus status;

  /// Low and not charging.
  final bool low;

  /// Whether the place shows the percentage: the lock screen does not.
  final bool showPercent;

  /// The height of the marks beside it.
  final double height;

  /// The color of the marks beside it.
  final Color color;
}

/// Which lock screen a clock is on.
enum LockClockPlace { phone, tablet, desktop }

/// What [ShellPieces.lockClock] shows.
@immutable
final class LockClockFacts {
  const LockClockFacts({
    required this.clock,
    required this.parts,
    required this.showStatus,
    required this.place,
    required this.style,
    this.caption,
  });

  /// The time, the power status and the weather, updated every minute.
  final HomeClockInfo clock;

  /// The parts to draw now. A phone draws the time behind the wallpaper's
  /// subject and the rest in front of it, as separate clocks in the same box:
  /// lay out every part each time and paint only these.
  final Set<HomeClockPart> parts;

  /// Whether the user wants the power status with the clock.
  final bool showStatus;

  final LockClockPlace place;

  /// The user's pick among Denial's own clocks, which sets the size of the
  /// box.
  final LockClockStyle style;

  /// A line that goes with the date.
  final String? caption;
}
