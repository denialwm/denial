import 'dart:async' show Timer;

import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/motion.dart';

import 'quick_settings_panel.dart';
import 'shade_progress.dart';
import 'status_bar.dart';

/// Top-level coordinator for the status bar and the quick-settings shade.
///
/// It owns a single controller whose value mirrors the shade's open fraction:
/// it tracks the drag 1:1 while the user is pulling, and settles with a spring
/// once released. All control state lives in providers, so this widget stays a
/// thin animation host.
class SystemShadeLayer extends ConsumerStatefulWidget {
  const SystemShadeLayer({super.key, this.ignoring = false});

  final bool ignoring;

  @override
  ConsumerState<SystemShadeLayer> createState() => _SystemShadeLayerState();
}

class _SystemShadeLayerState extends ConsumerState<SystemShadeLayer>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;
  late final ProxyAnimation _sharedProgress;
  late final ValueNotifier<String> _sharedPage;
  late final ValueListenable<double> _drag;

  /// What a sheet shade's contents see: whole whenever the shade shows.
  late final Animation<double> _shown = _ShownFraction(_controller);
  bool _mountedPanel = false;
  bool _warming = false;
  bool _offstage = true;
  Timer? _warmTimer;
  ShadePage _page = ShadePage.quickSettings;

  @override
  void initState() {
    super.initState();
    final state = ref.read(referenceShellProvider);
    _drag = ref.read(referenceShellProvider.notifier).quickSettingsDrag
      ..addListener(_followDrag);
    _controller = MotionController(
      vsync: this,
      value: state.quickSettingsVisible ? 1.0 : _drag.value,
    )..addListener(_updateVisibility);
    _mountedPanel = _controller.value > 0;
    _offstage = !_mountedPanel;
    _sharedProgress = ref.read(shadeProgressProvider)..parent = _controller;
    _sharedPage = ref.read(shadeActivePageProvider)..value = _page.name;
    if (!_mountedPanel) {
      // Pre-inflate both shade pages once offstage after startup settles so
      // the very first status-bar pull does not pay a cold 40-60 ms build
      // stall; the warm pass immediately drops back to live: false on the
      // next frame with zero paint or idle subscription cost.
      _warmTimer = Timer(const Duration(milliseconds: 500), _warmOffstage);
    }
  }

  void _warmOffstage() {
    _warmTimer = null;
    if (!mounted || _mountedPanel) return;
    setState(() {
      _mountedPanel = true;
      _warming = true;
    });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_warming) return;
      setState(() => _warming = false);
    });
  }

  void _setPage(ShadePage page) {
    if (_page == page) return;
    _sharedPage.value = page.name;
    setState(() => _page = page);
  }

  void _updateVisibility() {
    final offstage = _controller.value <= 0;
    if (offstage == _offstage) return;
    _warmTimer?.cancel();
    _warmTimer = null;
    setState(() {
      _offstage = offstage;
      _mountedPanel = true;
      _warming = false;
    });
  }

  // The drag moves the shade on every frame without touching the shell state.
  void _followDrag() {
    if (!ref.read(referenceShellProvider).quickSettingsDragActive) return;
    _controller.stop();
    _controller.value = _drag.value;
  }

  @override
  void dispose() {
    _warmTimer?.cancel();
    _warmTimer = null;
    _drag.removeListener(_followDrag);
    if (identical(_sharedProgress.parent, _controller)) {
      _sharedProgress.parent = const AlwaysStoppedAnimation(0.0);
    }
    _controller.dispose();
    super.dispose();
  }

  void _onShadeChanged((bool, bool) signal) {
    final (visible, dragActive) = signal;
    final requested = ref
        .read(referenceShellProvider.notifier)
        .takeShadePageRequest();
    if (requested != null) {
      final page = requested
          ? ShadePage.notifications
          : ShadePage.quickSettings;
      _setPage(page);
    }
    if (visible &&
        ref
            .read(referenceShellProvider.notifier)
            .takeNotificationPageRequest() &&
        _page != ShadePage.notifications) {
      _setPage(ShadePage.notifications);
    }
    if (dragActive) {
      // Live drag: follow the finger exactly.
      _controller.stop();
      _controller.value = _drag.value;
    } else {
      // Released: settle open or closed, continuing the finger's velocity.
      // A drag moves the shade by one panel extent per extent of travel.
      final extent = ReferenceShellMetrics.quickSettingsPanelExtent(
        MediaQuery.sizeOf(context),
      );
      springTo(
        _controller,
        visible ? 1.0 : 0.0,
        velocity:
            ref
                .read(referenceShellProvider.notifier)
                .quickSettingsReleaseVelocity /
            extent,
        // Opening settles a little quicker than closing.
        spring: visible ? Motion.snappy : Motion.gentle,
        telemetryLabel: 'shade_settle',
      );
    }
  }

  void _selectPageFromStatusBar(Offset position) {
    final width = MediaQuery.sizeOf(context).width;
    final downOnRight = position.dx >= width / 2;
    final quickSettingsOnRight =
        Directionality.of(context) == TextDirection.ltr;
    final page = downOnRight == quickSettingsOnRight
        ? ShadePage.quickSettings
        : ShadePage.notifications;
    _setPage(page);
  }

  @override
  Widget build(BuildContext context) {
    final closed = ref.watch(
      referenceShellProvider.select(
        (state) =>
            !state.quickSettingsVisible && !state.quickSettingsDragActive,
      ),
    );
    ref.listen<(bool, bool)>(
      referenceShellProvider.select(
        (state) => (state.quickSettingsVisible, state.quickSettingsDragActive),
      ),
      (_, next) => _onShadeChanged(next),
    );

    final sheet = ref.watch(shadeSheetProvider);

    final statusBar = ShadeStatusBar(
      shadeProgress: _controller,
      onDragStart: _selectPageFromStatusBar,
      underSheet: sheet,
    );
    return Positioned.fill(
      child: IgnorePointer(
        ignoring: widget.ignoring,
        child: Stack(
          fit: StackFit.expand,
          children: [
            // A sheet slides over the bar; the plain shade draws beneath it.
            if (sheet) statusBar,
            if (_mountedPanel)
              Offstage(
                offstage: _offstage,
                child: TickerMode(
                  enabled: !_offstage,
                  child: RepaintBoundary(
                    child: QuickSettingsShade(
                      progress: _controller,
                      active: !_offstage,
                      live: !_offstage || _warming,
                      warmAllPages: _warming,
                      closed: closed,
                      page: _page,
                      sheet: sheet ? _shown : null,
                      onPageChanged: _setPage,
                    ),
                  ),
                ),
              ),
            if (!sheet) statusBar,
          ],
        ),
      ),
    );
  }
}

/// 1 while [parent] is above 0, else 0. It notifies only when that changes,
/// so what watches it does not repaint on every frame of the shade's motion.
class _ShownFraction extends Animation<double>
    with
        AnimationLazyListenerMixin,
        AnimationLocalListenersMixin,
        AnimationLocalStatusListenersMixin {
  _ShownFraction(this.parent);

  final Animation<double> parent;
  late double _value = _of(parent.value);

  static double _of(double progress) => progress > 0 ? 1.0 : 0.0;

  @override
  double get value => _of(parent.value);

  @override
  AnimationStatus get status =>
      value > 0 ? AnimationStatus.completed : AnimationStatus.dismissed;

  void _changed() {
    final next = _of(parent.value);
    if (next == _value) return;
    _value = next;
    notifyListeners();
    notifyStatusListeners(status);
  }

  @override
  void didStartListening() {
    _value = _of(parent.value);
    parent.addListener(_changed);
  }

  @override
  void didStopListening() => parent.removeListener(_changed);
}
