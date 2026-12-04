/// Where new windows open.
library;

import 'package:denial_sdk/composition.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart' show WidgetRef;

/// Rules for windows that open on a desktop. The compositor holds them, so
/// they cost a window no time.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellWindowRules {
  /// The rules now, from the providers they watch through [ref]. The first
  /// that matches a window counts.
  List<WindowRule> watch(WidgetRef ref);
}

/// What happens to a window of [appId] as it opens. Windows that belong to
/// another one, such as dialogs, stay with it. A Wayland window that opens
/// maximized or full screen keeps its screen.
@immutable
final class WindowRule {
  const WindowRule({
    required this.appId,
    this.title,
    this.output,
    this.workspace,
    this.follow = true,
    this.floating = false,
    this.size,
    this.position,
  });

  /// The application id; for an X11 window, its class.
  final String appId;

  /// Part of the window's title.
  final String? title;

  /// The screen's connector, e.g. `DP-1`. Ignored while it is not plugged in.
  final String? output;

  /// From 1. Ignored while workspaces are off.
  final int? workspace;

  /// Whether the screen switches to [workspace] with the window.
  final bool follow;

  /// Keeps the window out of the tiling layouts.
  final bool floating;

  /// The size in logical pixels of a window that is not tiled. Without it the
  /// application picks one.
  final Size? size;

  /// Where a window that is not tiled goes on its screen. With an [output] or
  /// a [size] alone, its center.
  final Alignment? position;

  Map<String, Object?> toJson() => {
    'appId': appId,
    'title': title,
    'output': output,
    'workspace': workspace,
    'follow': follow,
    'floating': floating,
    'size': switch (size) {
      final size? => [size.width.round(), size.height.round()],
      null => null,
    },
    'position': switch (position) {
      final position? => [position.x, position.y],
      null => null,
    },
  };
}
