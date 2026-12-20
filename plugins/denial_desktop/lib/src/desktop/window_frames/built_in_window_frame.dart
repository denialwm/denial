import 'package:denial_flutter_sdk/window_frames.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../state/reference_shell_controller.dart';
import 'frame_reach.dart';
import 'window_frame.dart';

/// Denial's own window frames, which the stacking layout draws when
/// `layout.windowFrames` is on: a title bar with the application's icon and
/// title, and minimize, maximize or restore, and close buttons.
///
/// The frame takes only its title bar. The desktop paints the border
/// outside the window, around the title bar and the content, as it does
/// around a window without a title bar.
final class BuiltInWindowFrame implements ShellWindowFrame {
  const BuiltInWindowFrame();

  /// The title bar.
  static const titleBarHeight = 40.0;

  /// How far outside the window a press still resizes it.
  static const resizeReach = 12.0;

  @override
  DenialWindowFrameMargins get margins =>
      const DenialWindowFrameMargins(top: titleBarHeight);

  /// A maximized window keeps its title bar; the desktop paints no border
  /// around it.
  @override
  DenialWindowFrameMargins get maximizedMargins =>
      const DenialWindowFrameMargins(top: titleBarHeight);

  /// An invisible band around the window to resize it by, wide enough for a
  /// finger.
  @override
  DenialWindowFrameMargins get reach => const DenialWindowFrameMargins(
    left: resizeReach,
    top: resizeReach,
    right: resizeReach,
    bottom: resizeReach,
  );

  @override
  Widget build(BuildContext context, {required ShellWindowFrameContext frame}) {
    return _LiveTitleWindowFrame(frame: frame);
  }

  @override
  Widget buildReach(
    BuildContext context, {
    required ShellWindowFrameContext frame,
  }) {
    return WindowsFrameReach(frame: frame);
  }
}

/// Rebuilds only [WindowsWindowFrame] when a window's title changes, so
/// title-only updates do not rebuild `DesktopWindowFrame` or its content.
class _LiveTitleWindowFrame extends ConsumerWidget {
  const _LiveTitleWindowFrame({required this.frame});

  final ShellWindowFrameContext frame;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final liveTitle = ref.watch(
      referenceShellProvider.select(
        (state) => state.desk.windowByObjectId(frame.window.objectId)?.title,
      ),
    );
    final window = liveTitle == null || liveTitle == frame.window.title
        ? frame.window
        : ref
                  .read(referenceShellProvider)
                  .desk
                  .windowByObjectId(frame.window.objectId) ??
              frame.window;
    final resolved = identical(window, frame.window)
        ? frame
        : ShellWindowFrameContext(
            window: window,
            active: frame.active,
            maximized: frame.maximized,
            interactive: frame.interactive,
            margins: frame.margins,
            reach: frame.reach,
            services: frame.services,
          );
    return WindowsWindowFrame(frame: resolved);
  }
}
