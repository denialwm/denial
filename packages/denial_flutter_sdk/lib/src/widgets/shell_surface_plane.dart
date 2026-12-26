import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

import '../../surfaces.dart';
import '../../input.dart';
import '../core/shell_overlay_host.dart';
import 'shell_surface_transition.dart';
import '../surfaces/surface_events.dart';

/// A resolved plugin declaration. Resolution is shared by painting and layout.
@immutable
final class ShellSurfaceEntry {
  const ShellSurfaceEntry({
    required this.surface,
    required this.environment,
    required this.placement,
  });
  final ShellSurface surface;
  final ShellSurfaceEnvironment environment;
  final ShellSurfacePlacement placement;
}

List<ShellSurfaceEntry> resolveShellSurfaces(
  List<ShellSurface> surfaces,
  Iterable<ShellSurfaceEnvironment> environments,
) {
  final outputEnvironments = List<ShellSurfaceEnvironment>.of(environments);
  final ids = <String>{};
  final result = <ShellSurfaceEntry>[];
  for (final surface in surfaces) {
    if (surface.id.isEmpty || !ids.add(surface.id)) {
      throw StateError(
        'Surface IDs must be nonempty and unique: ${surface.id}',
      );
    }
    for (final environment in outputEnvironments) {
      final placement = surface.place(environment);
      if (placement == null) continue;
      if (!placement.bounds.isFinite || placement.bounds.isEmpty) {
        throw StateError('Invalid surface bounds: ${surface.id}');
      }
      result.add(
        ShellSurfaceEntry(
          surface: surface,
          environment: environment,
          placement: placement,
        ),
      );
    }
  }
  return List.unmodifiable(result);
}

/// Mounts arbitrary plugin bounds; contains no bar/clock/fullscreen policy.
class ShellSurfacePlane extends StatelessWidget {
  const ShellSurfacePlane({
    required this.entries,
    required this.layer,
    required this.services,
    super.key,
  });
  final List<ShellSurfaceEntry> entries;
  final ShellSurfaceLayer layer;
  final ShellServices services;

  /// Each surface sits in its output's box. Where the shell has a scale of
  /// its own, the box is laid out in the shell's units and drawn that many
  /// times as large.
  @override
  Widget build(BuildContext context) => Stack(
    fit: StackFit.expand,
    children: [
      for (final entry in entries)
        if (entry.surface.layer == layer)
          Positioned.fromRect(
            key: ValueKey((
              entry.surface.id,
              entry.environment.output.monitorId,
            )),
            rect: entry.environment.screenRect,
            child: ClipRect(
              child: entry.environment.shellScale == 1.0
                  ? _box(context, entry)
                  : _ScaledSurface(
                      rect: entry.environment.screenRect,
                      scale: entry.environment.shellScale,
                      child: _box(context, entry),
                    ),
            ),
          ),
    ],
  );

  Widget _box(BuildContext context, ShellSurfaceEntry entry) {
    final screenRect = entry.environment.screenRect;
    final box = Stack(
      clipBehavior: Clip.none,
      children: [
        Positioned.fromRect(
          rect: entry.placement.bounds.shift(
            -entry.environment.output.logicalRect.topLeft,
          ),
          child: ShellInputClip(
            bounds:
                ShellInputClip.boundsOf(context)?.intersect(screenRect) ??
                screenRect,
            child: _SurfaceInstance(entry: entry, services: services),
          ),
        ),
      ],
    );
    // Planes below the windows: a window over a bar takes the pointer there.
    return layer == ShellSurfaceLayer.aboveWindows
        ? box
        : ShellInputBelowWindows(child: box);
  }
}

/// A surface where the shell is drawn at a scale of its own.
///
/// The menus it opens belong in an overlay of the same units, and above the
/// windows, where the shell's own overlay is. A menu's overlay has to hold the
/// widget that opens it, so the surface is laid out up there too, but it is
/// painted and hit here, at its place in the plane.
class _ScaledSurface extends StatefulWidget {
  const _ScaledSurface({
    required this.rect,
    required this.scale,
    required this.child,
  });

  final Rect rect;
  final double scale;
  final Widget child;

  @override
  State<_ScaledSurface> createState() => _ScaledSurfaceState();
}

class _ScaledSurfaceState extends State<_ScaledSurface> {
  final _overlay = OverlayPortalController()..show();
  final _link = _SurfaceLink();

  @override
  void dispose() {
    _link.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => OverlayPortal(
    controller: _overlay,
    overlayChildBuilder: (_) => Positioned.fromRect(
      rect: widget.rect,
      child: ClipRect(
        child: ShellScaleViewport(
          scale: widget.scale,
          child: ShellOverlayHost(
            child: _SurfaceMount(
              link: _link,
              child: RepaintBoundary(child: widget.child),
            ),
          ),
        ),
      ),
    ),
    child: ShellScaleViewport(
      scale: widget.scale,
      child: _SurfaceView(link: _link),
    ),
  );
}

/// The surface a [_SurfaceMount] lays out and a [_SurfaceView] shows.
class _SurfaceLink extends ChangeNotifier {
  _RenderSurfaceMount? _mount;

  RenderBox? get surface => _mount?.child;

  void mounted(_RenderSurfaceMount mount) {
    _mount = mount;
    notifyListeners();
  }

  void unmounted(_RenderSurfaceMount mount) {
    if (_mount == mount) {
      _mount = null;
      notifyListeners();
    }
  }
}

/// Lays out its child, which must be a repaint boundary, and leaves painting
/// and hitting it to the [_SurfaceView] of the same [link].
class _SurfaceMount extends SingleChildRenderObjectWidget {
  const _SurfaceMount({required this.link, required super.child});

  final _SurfaceLink link;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderSurfaceMount(link);
}

class _RenderSurfaceMount extends RenderProxyBox {
  _RenderSurfaceMount(this._link);

  final _SurfaceLink _link;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _link.mounted(this);
  }

  @override
  void detach() {
    _link.unmounted(this);
    super.detach();
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) =>
      false;

  @override
  void paint(PaintingContext context, Offset offset) {}
}

/// Paints and hits the child of the [_SurfaceMount] of the same [link], which
/// has the same size and lies at the same place on the screen.
class _SurfaceView extends LeafRenderObjectWidget {
  const _SurfaceView({required this.link});

  final _SurfaceLink link;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderSurfaceView(link);
}

class _RenderSurfaceView extends RenderBox {
  _RenderSurfaceView(this._link);

  final _SurfaceLink _link;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _link.addListener(markNeedsPaint);
  }

  @override
  void detach() {
    _link.removeListener(markNeedsPaint);
    super.detach();
  }

  @override
  bool get sizedByParent => true;

  @override
  Size computeDryLayout(BoxConstraints constraints) => constraints.biggest;

  // The surface brings a layer of its own.
  @override
  bool get alwaysNeedsCompositing => true;

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) =>
      _link.surface?.hitTest(result, position: position) ?? false;

  @override
  void paint(PaintingContext context, Offset offset) {
    if (_link.surface case final surface?) {
      context.paintChild(surface, offset);
    }
  }
}

class _SurfaceInstance extends StatefulWidget {
  const _SurfaceInstance({required this.entry, required this.services});
  final ShellSurfaceEntry entry;
  final ShellServices services;
  @override
  State<_SurfaceInstance> createState() => _SurfaceInstanceState();
}

class _SurfaceInstanceState extends State<_SurfaceInstance> {
  late final SurfaceEvents<ShellSurfaceEnvironment> _events;

  @override
  void initState() {
    super.initState();
    _events = SurfaceEvents(widget.entry.environment);
  }

  @override
  void didUpdateWidget(_SurfaceInstance oldWidget) {
    super.didUpdateWidget(oldWidget);
    // Async delivery lets listeners update their own widget state safely.
    _events.update(widget.entry.environment);
  }

  @override
  void dispose() {
    _events.close();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final entry = widget.entry;
    return ShellSurfaceTransition(
      visible: entry.placement.visible,
      child: Builder(
        builder: (context) {
          final child = entry.surface.build(
            context,
            surface: ShellSurfaceContext(
              environment: entry.environment,
              events: _events.stream,
              services: widget.services,
            ),
          );
          return entry.placement.fade == ShellSurfaceFade.custom
              ? child
              : FadeTransition(
                  opacity: ShellSurfacePresentation.opacityOf(context),
                  child: child,
                );
        },
      ),
    );
  }
}
