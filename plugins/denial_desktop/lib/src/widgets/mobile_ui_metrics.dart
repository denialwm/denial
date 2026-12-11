import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:flutter/widgets.dart';

import 'shade/shade_reference_geometry.dart';

/// Resolves painted mobile dimensions independently of reference-page scale.
///
/// The ColorOS shade lays out against a fixed reference viewport and scales
/// that viewport to the device. Text is already counter-scaled by its
/// [MediaQuery]. Mobile artwork, insets, and controls use
/// [visual] for the same reason or their apparent size changes between a
/// heads-up notification and the notification shade.
final class MobileUiMetrics {
  /// How dark a full-screen sheet of glass on a phone is, such as home's
  /// app drawer and the shade, so they read as one material.
  static const double sheetDarkness = 0.55;

  const MobileUiMetrics._(this._visualScale);

  factory MobileUiMetrics.of(BuildContext context) =>
      MobileUiMetrics._(ShadeReferenceGeometry.inverseScaleOf(context));

  final double _visualScale;

  double visual(double dimension) => dimension * _visualScale;

  /// Standalone notifications keep the panel shape. Inside the shade the
  /// card, its glass and the list's clipping path follow the quick tiles.
  static BorderRadius notificationCorners(BuildContext context) {
    final theme = ShellTheme.of(context);
    final shade = context
        .dependOnInheritedWidgetOfExactType<ShadeReferenceGeometry>();
    return shade == null
        ? BorderRadius.circular(theme.panelRadius)
        : theme.borderRadius(ShadeReferenceGeometry.cardRadius);
  }

  /// Which way a notification swipes away. A tablet keeps it toward the
  /// start edge: its landscape shade has the controls column at the end,
  /// where a card swiped that way would stay in view. A phone takes both.
  /// Measured in the shell's logical pixels: the shade lays out a scaled
  /// reference viewport, so its size is scaled back first. At the handheld
  /// density of 225 logical pixels an inch a large phone is about 610 wide;
  /// the smallest tablets are well past 800.
  static DismissDirection notificationDismissDirection(BuildContext context) {
    final screen =
        MediaQuery.sizeOf(context) * ShadeReferenceGeometry.scaleOf(context);
    return screen.shortestSide >= 800
        ? DismissDirection.endToStart
        : DismissDirection.horizontal;
  }

  EdgeInsets visualInsets({
    double left = 0,
    double top = 0,
    double right = 0,
    double bottom = 0,
  }) => EdgeInsets.fromLTRB(
    visual(left),
    visual(top),
    visual(right),
    visual(bottom),
  );
}

/// The canonical notification measurements for Denial mobile UI.
///
/// Text sizes are logical font sizes because the shade's [MediaQuery]
/// resolves them. Other content dimensions are passed through
/// [MobileUiMetrics.visual] at the point of use.
/// The playing media's card in the shade and on the lock screen.
abstract final class MobileMediaMetrics {
  static const double artwork = 76;
  static const double artworkRadius = 14;
  static const double appFontSize = 15;
  static const double seekExtent = 32;
  static const double trackHeight = 4;
  static const double thumb = 14;
  static const double timeFontSize = 14;
  static const double control = 52;
  static const double controlIcon = 30;
  static const double playControl = 64;
  static const double playIcon = 36;
  static const double controlSpacing = 28;
}

abstract final class MobileNotificationMetrics {
  static const double horizontalMargin = 16;
  static const double rowSpacing = 10;

  static const double horizontalContentInset = 20;
  static const double verticalContentInset = 20;
  static const double leadingArtwork = 56;
  static const double contentArtwork = 48;
  static const double leadingGap = 14;
  static const double contentGap = 12;

  static const double groupHeaderFontSize = 15;
  static const double titleFontSize = 20;
  static const double bodyFontSize = 18;
  static const double copySpacing = 4;
  static const double sectionSpacing = 11;
  static const double progressHeight = 3;

  static const double actionHeight = 48;
  static const double actionMinimumWidth = 48;
  static const double actionHorizontalInset = 12;
  static const double actionSpacing = 7;
  static const double actionRadius = 12;
  static const double actionFontSize = 17;

  static const double detailsExtent = 48;
  static const double detailsIcon = 22;

  static const double dismissExtent = 30;
  static const double dismissIcon = 17;
  static const double dismissRadius = 11;

  static const double clearActionHeight = 48;
  static const double clearActionHorizontalInset = 12;
  static const double clearActionSpacing = 8;
  static const double clearActionFontSize = 16;
  static const double clearActionIcon = 24;
}
