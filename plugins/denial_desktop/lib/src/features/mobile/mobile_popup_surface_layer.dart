import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/rendering.dart';

import '../../state/phone_desk.dart';
import '../../state/reference_shell_controller.dart';

/// Surfaces the compositor places over the app in front on its own: an input
/// method's candidates while a physical keyboard types, and the menus of an
/// X11 app. The app's own popups are drawn with its window.
class MobilePopupSurfaceLayer extends ConsumerWidget {
  const MobilePopupSurfaceLayer({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final popups = ref
        .watch(
          referenceShellProvider.select(
            (state) => _Popups(state.mobilePopupSurfaces),
          ),
        )
        .windows;
    if (popups.isEmpty) return const SizedBox.shrink();
    final origin =
        ref.watch(phoneDeskProvider)?.phoneRect.topLeft ?? Offset.zero;
    final scale = MediaQuery.devicePixelRatioOf(context);
    return ValueListenableBuilder<bool>(
      valueListenable: ref
          .read(referenceShellProvider.notifier)
          .deck
          .presenting,
      // Popups stay behind while the apps move, as their touches do.
      builder: (context, presenting, child) =>
          Offstage(offstage: presenting, child: child),
      child: IgnorePointer(
        child: Stack(
          fit: StackFit.expand,
          children: [
            for (final popup in popups)
              Positioned.fromRect(
                key: ValueKey<int>(popup.objectId),
                rect: popup.geometry!.shift(-origin),
                child: WindowSurfaceTree(
                  window: popup,
                  includePopups: true,
                  presentationScale: scale,
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _Popups {
  const _Popups(this.windows);

  final List<DenialWindow> windows;

  @override
  bool operator ==(Object other) =>
      other is _Popups && listEquals(windows, other.windows);

  @override
  int get hashCode => Object.hashAll(windows);
}
