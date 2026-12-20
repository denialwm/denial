import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'shell_outside_press.dart';

enum ShellPointerPolicy { none, childBounds, fullScene }

enum ShellKeyboardPolicy { none, capture }

enum ShellCompositorPolicy { normal, exclusive }

@immutable
class ShellInteractionSurface {
  const ShellInteractionSurface({
    required this.id,
    required this.debugLabel,
    required this.pointerPolicy,
    required this.keyboardPolicy,
    required this.compositorPolicy,
    this.bounds,
    this.observeClientPointerPresses = false,
    this.belowWindows = false,
    this.keepEditorFocus = false,
  });

  final int id;
  final String debugLabel;
  final ShellPointerPolicy pointerPolicy;
  final ShellKeyboardPolicy keyboardPolicy;
  final ShellCompositorPolicy compositorPolicy;
  final Rect? bounds;
  final bool observeClientPointerPresses;

  /// Drawn in a plane below application windows ([ShellInputBelowWindows]):
  /// a window over these bounds takes the pointer there.
  final bool belowWindows;

  /// Keeps the focused client's text-input session alive when touched, as the
  /// software keyboard does.
  final bool keepEditorFocus;

  @override
  bool operator ==(Object other) {
    return other is ShellInteractionSurface &&
        other.id == id &&
        other.debugLabel == debugLabel &&
        other.pointerPolicy == pointerPolicy &&
        other.keyboardPolicy == keyboardPolicy &&
        other.compositorPolicy == compositorPolicy &&
        other.bounds == bounds &&
        other.observeClientPointerPresses == observeClientPointerPresses &&
        other.belowWindows == belowWindows &&
        other.keepEditorFocus == keepEditorFocus;
  }

  @override
  int get hashCode => Object.hash(
    id,
    debugLabel,
    pointerPolicy,
    keyboardPolicy,
    compositorPolicy,
    bounds,
    observeClientPointerPresses,
    belowWindows,
    keepEditorFocus,
  );
}

@immutable
class ShellInteractionSnapshot {
  ShellInteractionSnapshot(Map<int, ShellInteractionSurface> surfaces)
    : surfaces = Map<int, ShellInteractionSurface>.unmodifiable(surfaces);

  const ShellInteractionSnapshot.empty()
    : surfaces = const <int, ShellInteractionSurface>{};

  final Map<int, ShellInteractionSurface> surfaces;

  Iterable<ShellInteractionSurface> get orderedSurfaces {
    final ordered = surfaces.values.toList(growable: false)
      ..sort((left, right) => left.id.compareTo(right.id));
    return ordered;
  }

  bool get capturesFullScene => surfaces.values.any(
    (surface) => surface.pointerPolicy == ShellPointerPolicy.fullScene,
  );

  bool get capturesKeyboard => surfaces.values.any(
    (surface) => surface.keyboardPolicy == ShellKeyboardPolicy.capture,
  );

  bool get compositorExclusive => surfaces.values.any(
    (surface) => surface.compositorPolicy == ShellCompositorPolicy.exclusive,
  );

  bool get observesClientPointerPresses =>
      surfaces.values.any((surface) => surface.observeClientPointerPresses);

  /// Every child-bound region, wherever it is drawn.
  List<Rect> get childRegions => _childRegions((_) => true);

  /// Child-bound regions drawn above application windows.
  List<Rect> get childRegionsAboveWindows =>
      _childRegions((surface) => !surface.belowWindows);

  /// Child-bound regions drawn below application windows, which windows
  /// over them cover.
  List<Rect> get childRegionsBelowWindows =>
      _childRegions((surface) => surface.belowWindows);

  /// Child-bound regions whose touches should not dismiss the active client
  /// editor or steal its text-input session.
  List<Rect> get keepEditorFocusRegions =>
      _childRegions((surface) => surface.keepEditorFocus);

  List<Rect> _childRegions(bool Function(ShellInteractionSurface) test) =>
      orderedSurfaces
          .where(
            (surface) =>
                surface.pointerPolicy == ShellPointerPolicy.childBounds &&
                surface.bounds != null &&
                test(surface),
          )
          .map((surface) => surface.bounds!)
          .toList(growable: false);
}

final shellInteractionRegistryProvider =
    NotifierProvider<ShellInteractionRegistry, ShellInteractionSnapshot>(
      ShellInteractionRegistry.new,
    );

class ShellInteractionRegistry extends Notifier<ShellInteractionSnapshot> {
  @override
  ShellInteractionSnapshot build() => ShellInteractionSnapshot.empty();

  int _nextSurfaceId = 1;

  int reserveSurfaceId() => _nextSurfaceId++;

  void upsert(ShellInteractionSurface surface) {
    if (state.surfaces[surface.id] == surface) {
      return;
    }
    final next = Map<int, ShellInteractionSurface>.of(state.surfaces)
      ..[surface.id] = surface;
    state = ShellInteractionSnapshot(next);
  }

  void remove(int surfaceId) {
    if (!state.surfaces.containsKey(surfaceId)) {
      return;
    }
    final next = Map<int, ShellInteractionSurface>.of(state.surfaces)
      ..remove(surfaceId);
    state = ShellInteractionSnapshot(next);
  }

  void removeIfMounted(int surfaceId) {
    if (!ref.mounted) {
      return;
    }
    remove(surfaceId);
  }
}

/// Suppresses descendant native input registrations while retaining their
/// widgets, for example while a desktop panel fades out or remains offstage.
class ShellInputScope extends InheritedWidget {
  const ShellInputScope({
    required this.enabled,
    required super.child,
    super.key,
  });
  final bool enabled;

  static bool enabledOf(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<ShellInputScope>()?.enabled ??
      true;

  @override
  bool updateShouldNotify(ShellInputScope oldWidget) =>
      enabled != oldWidget.enabled;
}

/// Clips descendant native input to a scene-coordinate output rectangle.
/// Use alongside a paint clip; nested scopes must intersect their parent bounds.
/// Null bounds leave input unclipped, so a clip that comes and goes keeps its
/// subtree.
class ShellInputClip extends InheritedWidget {
  const ShellInputClip({required this.bounds, required super.child, super.key});
  final Rect? bounds;
  static Rect? boundsOf(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<ShellInputClip>()?.bounds;
  @override
  bool updateShouldNotify(ShellInputClip oldWidget) =>
      bounds != oldWidget.bounds;
}

/// Marks a subtree drawn below application windows, such as a bar or the
/// desktop. A window over a [ShellInputRegion] in it takes the pointer there.
///
/// The mark follows the render tree, not the widget tree: a menu or flyout
/// the subtree opens in an [Overlay] above the windows is not below them.
class ShellInputBelowWindows extends SingleChildRenderObjectWidget {
  const ShellInputBelowWindows({super.child, super.key});

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderShellInputBelowWindows();
}

class _RenderShellInputBelowWindows extends RenderProxyBox {}

/// Declares a shell-owned input surface without requiring callers to calculate
/// or publish its global rectangle. Child-bound surfaces are measured from the
/// render tree after paint, including their current transform.
class ShellInputRegion extends ConsumerStatefulWidget {
  const ShellInputRegion({
    required this.debugLabel,
    required this.child,
    super.key,
    this.active = true,
    this.pointerPolicy = ShellPointerPolicy.childBounds,
    this.keyboardPolicy = ShellKeyboardPolicy.none,
    this.compositorPolicy = ShellCompositorPolicy.normal,
    this.observeClientPointerPresses = false,
    this.keepEditorFocus = false,
  });

  final String debugLabel;
  final Widget child;
  final bool active;
  final ShellPointerPolicy pointerPolicy;
  final ShellKeyboardPolicy keyboardPolicy;
  final ShellCompositorPolicy compositorPolicy;
  final bool observeClientPointerPresses;
  final bool keepEditorFocus;

  @override
  ConsumerState<ShellInputRegion> createState() => _ShellInputRegionState();
}

class _ShellInputRegionState extends ConsumerState<ShellInputRegion> {
  late final ShellInteractionRegistry _registry;
  late final int _surfaceId;
  Rect? _paintBounds;
  Rect? _pendingBounds;
  bool _belowWindows = false;
  bool? _pendingBelowWindows;
  bool _publishScheduled = false;
  bool _scopeEnabled = true;
  Rect? _scopeClip;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final enabled = ShellInputScope.enabledOf(context);
    final clip = ShellInputClip.boundsOf(context);
    if (enabled != _scopeEnabled || clip != _scopeClip) {
      _scopeEnabled = enabled;
      _scopeClip = clip;
      _schedulePublish();
    }
  }

  @override
  void initState() {
    super.initState();
    _registry = ref.read(shellInteractionRegistryProvider.notifier);
    _surfaceId = _registry.reserveSurfaceId();
    _schedulePublish();
  }

  @override
  void didUpdateWidget(covariant ShellInputRegion oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.active != widget.active ||
        oldWidget.debugLabel != widget.debugLabel ||
        oldWidget.pointerPolicy != widget.pointerPolicy ||
        oldWidget.keyboardPolicy != widget.keyboardPolicy ||
        oldWidget.compositorPolicy != widget.compositorPolicy ||
        oldWidget.observeClientPointerPresses !=
            widget.observeClientPointerPresses ||
        oldWidget.keepEditorFocus != widget.keepEditorFocus) {
      _schedulePublish();
    }
  }

  void _handlePaintBounds(Rect bounds, bool belowWindows) {
    if ((_pendingBounds ?? _paintBounds) == bounds &&
        (_pendingBelowWindows ?? _belowWindows) == belowWindows) {
      return;
    }
    _pendingBounds = bounds;
    _pendingBelowWindows = belowWindows;
    _schedulePublish();
  }

  void _schedulePublish() {
    if (_publishScheduled) {
      return;
    }
    _publishScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _publishScheduled = false;
      if (!mounted) {
        return;
      }
      if (!widget.active || !_scopeEnabled) {
        _registry.remove(_surfaceId);
        return;
      }

      if (_pendingBounds case final bounds?) {
        _paintBounds = bounds;
        _pendingBounds = null;
      }
      if (_pendingBelowWindows case final belowWindows?) {
        _belowWindows = belowWindows;
        _pendingBelowWindows = null;
      }
      if (widget.pointerPolicy == ShellPointerPolicy.childBounds &&
          _paintBounds == null) {
        return;
      }
      final boundedPolicy =
          _scopeClip != null &&
              widget.pointerPolicy == ShellPointerPolicy.fullScene
          ? ShellPointerPolicy.childBounds
          : widget.pointerPolicy;
      final bounds = boundedPolicy == ShellPointerPolicy.childBounds
          ? (widget.pointerPolicy == ShellPointerPolicy.fullScene
                ? _scopeClip
                : _scopeClip == null
                ? _paintBounds
                : _paintBounds?.intersect(_scopeClip!))
          : null;
      if (boundedPolicy == ShellPointerPolicy.childBounds &&
          (bounds == null || bounds.isEmpty)) {
        _registry.remove(_surfaceId);
        return;
      }
      _registry.upsert(
        ShellInteractionSurface(
          id: _surfaceId,
          debugLabel: widget.debugLabel,
          pointerPolicy: boundedPolicy,
          keyboardPolicy: widget.keyboardPolicy,
          compositorPolicy: widget.compositorPolicy,
          observeClientPointerPresses: widget.observeClientPointerPresses,
          bounds: bounds,
          belowWindows: _belowWindows,
          keepEditorFocus: widget.keepEditorFocus,
        ),
      );
    });
  }

  @override
  void dispose() {
    final surfaceId = _surfaceId;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _registry.removeIfMounted(surfaceId);
    });
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (widget.pointerPolicy != ShellPointerPolicy.childBounds) {
      return widget.child;
    }
    return _PaintBoundsReporter(
      onPaintBounds: _handlePaintBounds,
      child: ShellOutsidePressScope.markInside(context, widget.child),
    );
  }
}

class _PaintBoundsReporter extends SingleChildRenderObjectWidget {
  const _PaintBoundsReporter({
    required this.onPaintBounds,
    required super.child,
  });

  final void Function(Rect bounds, bool belowWindows) onPaintBounds;

  @override
  RenderObject createRenderObject(BuildContext context) {
    return _RenderPaintBoundsReporter(onPaintBounds);
  }

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderPaintBoundsReporter renderObject,
  ) {
    renderObject.onPaintBounds = onPaintBounds;
  }
}

class _RenderPaintBoundsReporter extends RenderProxyBox {
  _RenderPaintBoundsReporter(this.onPaintBounds);

  void Function(Rect bounds, bool belowWindows) onPaintBounds;
  Rect? _lastBounds;
  bool? _belowWindows;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    // Found again on the next paint: the render tree may have moved it.
    _belowWindows = null;
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    super.paint(context, offset);
    if (!hasSize || size.isEmpty) {
      return;
    }
    final bounds = MatrixUtils.transformRect(
      getTransformTo(null),
      Offset.zero & size,
    );
    final known = _belowWindows;
    if (bounds == _lastBounds && known != null) {
      return;
    }
    final belowWindows = known ?? _findBelowWindows();
    _lastBounds = bounds;
    _belowWindows = belowWindows;
    onPaintBounds(bounds, belowWindows);
  }

  bool _findBelowWindows() {
    for (RenderObject? node = parent; node != null; node = node.parent) {
      if (node is _RenderShellInputBelowWindows) {
        return true;
      }
    }
    return false;
  }
}
