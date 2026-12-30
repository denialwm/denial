import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'phone_desk.dart';

/// How tall a phone's status bar is. Where the front camera reaches below the
/// [usual] bar, the system's builder says how far down it goes, in a file;
/// docs/hardware/STATUS_BAR.md. deniald keeps applications below the bar by
/// the same file and the same rule (`status_bar.rs`): keep the two alike.
@immutable
final class StatusBarHeight {
  const StatusBarHeight([this.reach = 0]);

  /// How far down an upright screen the bar goes at least, as a fraction of the
  /// screen's width.
  final double reach;

  /// The logical pixels the clock and the marks need.
  static const double usual = 48;

  static const path = '/etc/denial/status-bar.json';

  /// What [text], the file's content, says; the usual height when it says none
  /// that fits the panel. deniald logs that.
  static StatusBarHeight parse(String text) {
    final Object? bar;
    try {
      bar = jsonDecode(text);
    } on FormatException {
      return const StatusBarHeight();
    }
    if (bar case {'panel_width': final int width, 'height': final int height}
        when height > 0 && height <= width ~/ 4) {
      return StatusBarHeight(height / width);
    }
    return const StatusBarHeight();
  }

  /// The bar's height on a [screen], in whole logical pixels: the usual one on
  /// a phone on its side, where the camera is not at the top.
  double on(Size screen) => screen.width > screen.height
      ? usual
      // Less what the fraction may be off by.
      : math.max(usual, (reach * screen.width - 1e-9).ceilToDouble());

  @override
  bool operator ==(Object other) =>
      other is StatusBarHeight && other.reach == reach;

  @override
  int get hashCode => reach.hashCode;
}

/// What the file says. It is read once.
final _panelStatusBarProvider = Provider<StatusBarHeight>((ref) {
  try {
    return StatusBarHeight.parse(File(StatusBarHeight.path).readAsStringSync());
  } on FileSystemException {
    return const StatusBarHeight();
  }
});

/// The status bar of the mobile shell. The file is about the phone's own panel:
/// a monitor that shows the mobile shell alone has the usual bar.
final statusBarHeightProvider = Provider<StatusBarHeight>((ref) {
  final onMonitor = ref.watch(
    sceneDisplayLayoutProvider(ShellPart.phone).select((layout) {
      final output = layout?.mainOutput;
      return output != null && !isInternalPanel(output.name);
    }),
  );
  return onMonitor
      ? const StatusBarHeight()
      : ref.watch(_panelStatusBarProvider);
});

/// How tall the status bar is on the screen of [context].
double statusBarHeightOf(BuildContext context, WidgetRef ref) =>
    ref.watch(statusBarHeightProvider).on(MediaQuery.sizeOf(context));
