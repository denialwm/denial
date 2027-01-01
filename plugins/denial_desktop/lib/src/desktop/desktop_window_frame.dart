import 'dart:async';
import 'dart:math' as math;

import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/diagnostics.dart';
import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/shell_color_scheme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/window_frames.dart' show ShellWindowFrame;
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../features/default_shell/panel_composition.dart';
import '../state/clipboard_tray.dart';
import '../widgets/desktop_visibility_transition.dart';
import '../widgets/desktop_window_close_animation.dart';
import '../widgets/desktop_window_emphasis_transition.dart';
import '../widgets/desktop_window_reveal.dart';
import 'desktop_held_pets.dart';
import 'desktop_overview_preview_interaction.dart';
import 'desktop_pixel_alignment.dart';
import 'desktop_scene_selection.dart';
import 'desktop_texture_resize.dart';
import 'desktop_widget_transition.dart';
import 'desktop_window_coordinator.dart';
import 'desktop_plugin_window_frame.dart';
import 'desktop_window_frame_painter.dart';
import 'desktop_workspace.dart';
import 'retained_animated_positioned.dart';
import 'window_frames/built_in_window_frame.dart';
import 'window_frames/frame_colors.dart';
import 'window_backdrop_blur_policy.dart';
import '../state/phone_desk.dart';

/// Keeps native glass in one compositing mode across minimized presentations.
///
/// Blur and transparency-off retain their existing fade. Glass windows are
/// already moved offscreen or arranged on the desktop, so changing the whole
/// subtree opacity only forces the backdrop filter through a different render
/// plan while the window transitions back into overview.
double desktopWindowPresentationOpacity({
  required ShellTransparencyMode transparencyMode,
  required bool minimized,
  required bool absorbed,
  required bool desktopWidget,
  required double windowOpacity,
}) {
  if (absorbed) {
    return 0.0;
  }
  if (transparencyMode == ShellTransparencyMode.glass) {
    return windowOpacity;
  }
  if (minimized) {
    return 0.0;
  }
  return desktopWidget ? 0.86 * windowOpacity : windowOpacity;
}

/// Existing windows mounted for desktop navigation are never application
/// entrances. Their overview, switcher, minimize, or workspace motion owns
/// the transition instead.
bool desktopWindowSuppressesInitialReveal({
  required bool overview,
  required bool switching,
  required bool minimized,
  required bool hasWorkspaceTransition,
}) => overview || switching || minimized || hasWorkspaceTransition;

class ClosingDesktopWindow {
  const ClosingDesktopWindow({
    required this.id,
    required this.window,
    required this.frame,
    required this.framed,
    required this.frameMargins,
    required this.maximized,
    required this.effect,
    required this.outputClip,
  });

  final int id;
  final DenialWindow window;
  final Rect frame;

  /// Whether the window closes in a frame.
  final bool framed;

  /// What the frame the window closes in takes around its content.
  final EdgeInsets frameMargins;
  final bool maximized;
  final DesktopWindowCloseEffect effect;
  final Rect? outputClip;
}

/// The corners of a window on the screen: its outline, which its shadow and
/// frame follow, and its content's.
///
/// The desktop's own frame and Denial's built-in frame take the window
/// rounding setting, the same radius on the screen whatever the shell's
/// scale; the border outside the window is rounded about the same centres.
/// With the built-in frame the content's corners are the frame's, and the
/// frame fills behind the upper ones with its title bar's colour. A
/// maximized window with the built-in frame, and another plugin's frame, are
/// square.
({double outline, BorderRadius content}) desktopWindowCorners({
  required bool drawsServerFrame,
  required ShellWindowFrame? frame,
  required bool maximized,
  required double windowRadius,
  required EdgeInsets margins,
}) {
  if (!drawsServerFrame) {
    return (outline: 0.0, content: BorderRadius.zero);
  }
  if (frame == null) {
    return (
      outline: windowRadius,
      content: BorderRadius.circular(windowRadius),
    );
  }
  if (frame is! BuiltInWindowFrame || maximized) {
    return (outline: 0.0, content: BorderRadius.zero);
  }
  final outline = windowRadius;
  // The window surface takes one radius for all four corners.
  final inner = math.max(0.0, outline - math.max(margins.left, margins.bottom));
  return (outline: outline, content: BorderRadius.circular(inner));
}

/// The border the desktop draws outside a window: how wide, in what colour,
/// and whether the window's plane draws it ([plane]) or a painter around the
/// frame does.
///
/// The desktop's own frame has its plane draw the border outside the
/// content, which is the whole window. Denial's built-in frame gets it
/// painted around the title bar and the content, except maximized, where it
/// is square against the screen's edges. Another plugin's frame draws its
/// own.
({double width, Color color, bool plane}) desktopWindowFrameBorder({
  required bool drawsServerFrame,
  required ShellWindowFrame? frame,
  required bool maximized,
  required bool pinned,
  required bool active,
  required ShellThemeData theme,
  required ShellColorScheme colors,
  required double devicePixelRatio,
}) {
  const none = (width: 0.0, color: Color(0x00000000), plane: false);
  if (!drawsServerFrame) {
    return none;
  }
  final plane = frame == null;
  if (!plane && (frame is! BuiltInWindowFrame || maximized)) {
    return none;
  }
  final color = desktopWindowBorderColor(
    pinned: pinned,
    active: active,
    theme: theme,
    inactiveColor: plane
        ? colors.hairlineWindow
        : WindowFrameColors.of(theme.brightness, active: active).border,
  );
  return (
    width: desktopWindowBorderWidth(
      active: active,
      theme: theme,
      devicePixelRatio: devicePixelRatio,
    ),
    // Laid over the frame's surface so a translucent colour still draws a
    // solid border.
    color: Color.alphaBlend(color, colors.windowFrameSurface),
    plane: plane,
  );
}

class DesktopClosingWindowFrame extends ConsumerWidget {
  const DesktopClosingWindowFrame({
    super.key,
    required this.closing,
    required this.onCompleted,
  });

  final ClosingDesktopWindow closing;
  final VoidCallback onCompleted;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final drawsServerFrame = closing.framed;
    final pluginFrame = drawsServerFrame
        ? ref.watch(desktopWindowFrameProvider)
        : null;
    final theme = ShellTheme.of(context);
    final corners = desktopWindowCorners(
      drawsServerFrame: drawsServerFrame,
      frame: pluginFrame,
      maximized: closing.maximized,
      windowRadius: theme.windowRadius,
      margins: closing.frameMargins,
    );
    final radius = corners.outline;
    final devicePixelRatio =
        ref
            .watch(
              deskDisplayLayoutProvider.select(
                (layout) => desktopOutputPixelGridForMonitor(
                  layout,
                  closing.window.monitorId,
                ),
              ),
            )
            ?.scale ??
        MediaQuery.devicePixelRatioOf(context);
    // A closing window is never the focused one: it keeps a hairline.
    final border = desktopWindowFrameBorder(
      drawsServerFrame: drawsServerFrame,
      frame: pluginFrame,
      maximized: closing.maximized,
      pinned: closing.window.pinned,
      active: false,
      theme: theme,
      colors: context.shellColors,
      devicePixelRatio: devicePixelRatio,
    );
    final Widget content = _DesktopWindowContent(
      window: closing.window,
      smooth: false,
      active: false,
      borderRadius: corners.content,
      borderWidth: border.plane ? border.width : 0,
      borderColor: border.color,
    );
    final shadowAfterContent =
        pluginFrame == null && closing.frameMargins == EdgeInsets.zero;
    final Widget? closingShadow = drawsServerFrame
        ? Builder(
            builder: (context) => IgnorePointer(
              child: CustomPaint(
                painter: DesktopWindowShadowPainter(
                  windowId: closing.window.objectId,
                  radius: radius,
                  shadowColor: context.shellColors.shadow,
                  opacity: DesktopPresentationOpacity.of(context),
                  frameMargins: closing.frameMargins,
                  devicePixelRatio: devicePixelRatio,
                  holeOutset: shadowAfterContent && border.plane
                      ? border.width
                      : 0.0,
                ),
              ),
            ),
          )
        : null;
    Widget result = DesktopWindowCloseAnimation(
      effect: closing.effect,
      seed: Object.hash(closing.window.objectId, closing.id),
      onCompleted: onCompleted,
      child: Stack(
        fit: StackFit.expand,
        clipBehavior: Clip.none,
        children: [
          if (closingShadow != null && !shadowAfterContent) closingShadow,
          if (pluginFrame == null)
            content
          else
            DesktopPluginWindowFrame(
              frame: pluginFrame,
              window: closing.window,
              active: false,
              maximized: closing.maximized,
              interactive: false,
              watchLiveTitle: false,
              margins: closing.frameMargins,
              scale: DesktopMetrics.shellScaleOf(closing.window.monitorId),
              child: content,
            ),
          if (closingShadow != null && shadowAfterContent) closingShadow,
          if (!border.plane && border.width > 0.0)
            Builder(
              builder: (context) => IgnorePointer(
                child: CustomPaint(
                  painter: DesktopWindowBorderPainter(
                    windowId: closing.window.objectId,
                    devicePixelRatio: devicePixelRatio,
                    radius: radius,
                    width: border.width,
                    frameColor: context.shellColors.windowFrameSurface,
                    borderColor: border.color,
                    opacity: DesktopPresentationOpacity.of(context),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
    if (closing.outputClip case final outputClip?) {
      result = ClipRect(
        clipper: _WorkspaceOutputClipper(
          outputClip.shift(-closing.frame.topLeft),
        ),
        clipBehavior: Clip.hardEdge,
        child: result,
      );
    }
    return result;
  }
}

class DesktopWindowFrame extends ConsumerWidget {
  const DesktopWindowFrame({
    super.key,
    required this.window,
    required this.placement,
    required this.frame,
    this.unalignedFrameOrigin,
    required this.minimized,
    required this.desktopWidget,
    required this.offscreenMinimized,
    this.absorbed = false,
    this.origin,
    required this.desktopWidgetEntering,
    required this.desktopWidgetExiting,
    required this.desktopWidgetTransitionDuration,
    required this.suppressPositionAnimation,
    required this.overviewActive,
    required this.overview,
    this.overviewDeparting = false,
    required this.switching,
    required this.motionDuration,
    required this.active,
    required this.selected,
    required this.windowRevealRegistry,
    required this.onOverviewTap,
    required this.onOverviewClose,
    required this.onOverviewDragStart,
    required this.onOverviewDragUpdate,
    required this.onOverviewDragEnd,
    required this.onOverviewDragCancel,
    this.heldPets = const <DenialWindow>[],
  });

  final DenialWindow window;
  final DesktopWindowPlacement placement;
  final Rect frame;

  /// Where [frame] began before it was aligned to the pixel grid. A native
  /// move rounds from there, as the frame it ends on will be.
  final Offset? unalignedFrameOrigin;
  final bool minimized;
  final bool desktopWidget;
  final bool offscreenMinimized;

  /// Minimized into its target, or on its way: it fades out there.
  final bool absorbed;

  /// Where a restored window grows from, instead of where it rested.
  final Rect? origin;
  final bool desktopWidgetEntering;
  final bool desktopWidgetExiting;
  final Duration desktopWidgetTransitionDuration;
  final bool suppressPositionAnimation;
  final bool overviewActive;
  final bool overview;

  /// Leaving a workspace overview for a workspace that is not shown. The
  /// window keeps its scaled overview presentation while it moves off screen.
  final bool overviewDeparting;
  final bool switching;
  final Duration motionDuration;
  final bool active;
  final bool selected;
  final DesktopWindowRevealMountRegistry windowRevealRegistry;
  final VoidCallback onOverviewTap;
  final VoidCallback onOverviewClose;
  final VoidCallback onOverviewDragStart;
  final ValueChanged<Offset> onOverviewDragUpdate;
  final VoidCallback onOverviewDragEnd;
  final VoidCallback onOverviewDragCancel;

  /// The pets the window holds (denial-pet-v1), back to front. They are drawn
  /// with the window, inside every transform that moves it.
  final List<DenialWindow> heldPets;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final window =
        ref
            .watch(
              referenceShellProvider.select(
                (state) => DesktopSceneWindow(
                  state.desk.windowByObjectId(this.window.objectId),
                ),
              ),
            )
            .window ??
        this.window;
    final liveGeometry = ref.watch(
      desktopWorkspaceProvider.select((state) {
        final placement = state.placements[this.placement.objectId];
        return placement == null
            ? null
            : (
                frame: placement.frame,
                dragging: placement.dragging,
                resizing: placement.resizing,
              );
      }),
    );
    final selectedPlacement = ref.read(
      desktopWorkspaceProvider.select(
        (state) => state.placements[this.placement.objectId],
      ),
    );
    final workspaceTransition = ref.watch(
      desktopWorkspaceProvider.select(
        (state) => state.workspaceTransitions[this.placement.monitorId],
      ),
    );
    final workspaceSwitchingOrientation = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.layout.workspaceSwitchingOrientation,
      ),
    );
    final followsLivePlacement =
        selectedPlacement != null &&
        ((this.placement.dragging && liveGeometry?.dragging == true) ||
            (this.placement.resizing && liveGeometry?.resizing == true));
    final placement = followsLivePlacement ? selectedPlacement : this.placement;
    final outputPixelGrid = ref.watch(
      deskDisplayLayoutProvider.select(
        (layout) =>
            desktopOutputPixelGridForMonitor(layout, placement.monitorId),
      ),
    );
    final liveFrame = followsLivePlacement
        ? desktopLivePlacementVisualFrame(
            visualFrame: this.frame,
            placementFrame: this.placement.frame,
            livePlacementFrame: placement.frame,
          )
        : this.frame;
    final devicePixelRatio =
        outputPixelGrid?.scale ?? MediaQuery.devicePixelRatioOf(context);
    final pixelGridOrigin = outputPixelGrid?.logicalRect.topLeft ?? Offset.zero;
    final outputRect = outputPixelGrid?.logicalRect;
    final transformed =
        overview ||
        overviewDeparting ||
        switching ||
        desktopWidget ||
        offscreenMinimized;
    final windowLayout = ref.watch(
      shellSettingsProvider.select((settings) => settings.layout.windowLayout),
    );
    final columns = ref.watch(
      deskDisplayLayoutProvider.select(
        (layout) => desktopColumnArea(
          layout: layout,
          window: window,
          placement: placement,
          transformed: transformed || minimized,
        ),
      ),
    );
    final outputClip = desktopOutputClip(
      activelyDragging: placement.dragging,
      outputRect: outputRect,
      restsFree: desktopWindowRestsFree(
        windowLayout: windowLayout,
        placement: placement,
        transformed: transformed || minimized,
        workspaceChanging: workspaceTransition != null,
      ),
      columns: columns,
    );
    final frame = desktopPixelAlignedWindowFrame(
      frame: liveFrame,
      contentInsets: placement.frameMargins,
      devicePixelRatio: devicePixelRatio,
      pixelGridOrigin: pixelGridOrigin,
      enabled: !transformed,
      alignSize: true,
    );
    DesktopWindowRenderTelemetry.recordWindowBuild(
      windowId: window.objectId,
      textureId: window.textureId,
      label: window.appId.isEmpty
          ? localizedWindowTitle(context, window)
          : window.appId,
    );
    final duration = motionDuration;
    final minimizeEffectDuration = desktopWidgetEntering
        ? Duration.zero
        : duration;
    final drawnMargins = placement.frameMargins;
    final drawsServerFrame = placement.drawsServerFrame(
      transformed: transformed,
    );
    // A plugin's frame replaces the desktop's border and rounded corners; the
    // shadow stays the desktop's.
    final pluginFrame = drawsServerFrame
        ? ref.watch(desktopWindowFrameProvider)
        : null;
    final theme = ShellTheme.of(context);
    final corners = desktopWindowCorners(
      drawsServerFrame: drawsServerFrame,
      frame: pluginFrame,
      maximized: placement.maximized,
      windowRadius: theme.windowRadius,
      margins: drawnMargins,
    );
    final windowRadius = corners.outline;
    final border = desktopWindowFrameBorder(
      drawsServerFrame: drawsServerFrame,
      frame: pluginFrame,
      maximized: placement.maximized,
      pinned: window.pinned,
      active: active,
      theme: theme,
      colors: context.shellColors,
      devicePixelRatio: devicePixelRatio,
    );
    final windowOpacity = active
        ? theme.focusedWindowOpacity
        : theme.unfocusedWindowOpacity;
    final targetContentSize = drawnMargins.deflateRect(frame).size;
    final resizing = desktopTextureNeedsResizeSmoothing(
      targetSize: targetContentSize,
      sourceSize: window.contentCoordinateRect.size,
    );
    final minimizeDelta = frame.center - placement.frame.center;
    final minimizedOffset = absorbed
        ? Offset.zero
        : offscreenMinimized
        ? minimizeDelta.dx.abs() > minimizeDelta.dy.abs()
              ? Offset(0.12 * minimizeDelta.dx.sign, 0)
              : Offset(0, 0.12 * minimizeDelta.dy.sign)
        : const Offset(0, 0.16);
    final minimizeCurve = minimized || absorbed
        ? Motion.md3EmphasizedAccelerate
        : Motion.md3EmphasizedDecelerate;
    return DesktopAnimatedWindowPosition(
      separateSurfaceOpacity: true,
      duration:
          placement.dragging || placement.resizing || suppressPositionAnimation
          ? Duration.zero
          : duration,
      rect: frame,
      layoutRect: transformed ? placement.frame : null,
      placementObjectId: placement.objectId,
      overview: overview,
      overviewDeparting: overviewDeparting,
      switching: switching,
      desktopWidget: desktopWidget,
      offscreenMinimized: offscreenMinimized,
      origin: origin,
      dragging: placement.dragging,
      resizing: placement.resizing,
      layoutPreviewing: placement.layoutPreviewing,
      pixelAlignmentInsets: placement.frameMargins,
      pixelGridScale: devicePixelRatio,
      pixelGridOrigin: pixelGridOrigin,
      liveTranslationAnchor: desktopLiveTranslationAnchor(
        unalignedFrameOrigin: unalignedFrameOrigin,
        frameMargins: placement.frameMargins,
        pixelGridOrigin: pixelGridOrigin,
      ),
      alignSizeToDevicePixels: true,
      globalClipRect: outputClip,
      child: DesktopWorkspaceWindowTransition(
        placement: placement,
        transition: workspaceTransition,
        orientation: workspaceSwitchingOrientation,
        outputRect: outputRect,
        devicePixelRatio: devicePixelRatio,
        clipToOutput: false,
        duration: MediaQuery.disableAnimationsOf(context)
            ? Duration.zero
            : Motion.workspaceSwitch,
        child: DesktopWidgetVerticalTransition(
          entering: desktopWidgetEntering,
          exiting: desktopWidgetExiting,
          duration: desktopWidgetTransitionDuration,
          child: TrackedDesktopWindowReveal(
            key: ValueKey<String>('desktop-window-content-${window.objectId}'),
            registry: windowRevealRegistry,
            objectId: window.objectId,
            enabled: window.shouldAnimateEntrance,
            suppressInitialAnimation: desktopWindowSuppressesInitialReveal(
              overview: overview || overviewDeparting,
              switching: switching,
              minimized: placement.minimized,
              hasWorkspaceTransition:
                  workspaceTransition != null && !placement.minimized,
            ),
            child: IgnorePointer(
              ignoring:
                  minimized ||
                  absorbed ||
                  overviewDeparting ||
                  desktopWidgetEntering ||
                  desktopWidgetExiting ||
                  (desktopWidget && overviewActive),
              child: AnimatedSlide(
                duration: minimizeEffectDuration,
                curve: minimizeCurve,
                offset: minimized ? minimizedOffset : Offset.zero,
                child: AnimatedScale(
                  duration: minimizeEffectDuration,
                  curve: minimizeCurve,
                  scale: minimized && !absorbed ? 0.84 : 1.0,
                  child: DesktopHeldPets(
                    window: window,
                    pets: heldPets,
                    frameMargins: placement.frameMargins,
                    frameRadius: windowRadius,
                    contentMargins: drawnMargins,
                    opacity: desktopWindowPresentationOpacity(
                      transparencyMode: theme.transparencyMode,
                      minimized: minimized,
                      absorbed: absorbed,
                      desktopWidget: desktopWidget,
                      windowOpacity: 1.0,
                    ),
                    duration: minimizeEffectDuration,
                    curve: minimizeCurve,
                    filterQuality: transformed || resizing
                        ? FilterQuality.medium
                        : FilterQuality.none,
                    presentationScale: devicePixelRatio,
                    pixelGridOrigin: pixelGridOrigin,
                    child: AnimatedDesktopPresentationOpacity(
                      duration: minimizeEffectDuration,
                      curve: minimizeCurve,
                      opacity: desktopWindowPresentationOpacity(
                        transparencyMode: theme.transparencyMode,
                        minimized: minimized,
                        absorbed: absorbed,
                        desktopWidget: desktopWidget,
                        windowOpacity: windowOpacity,
                      ),
                      child: DesktopWindowRepaintBoundary(
                        outset: drawsServerFrame
                            ? DesktopWindowShadowPainter.shadowOutset
                            : 0,
                        child: _DesktopOverviewPreviewFrame(
                          window: window,
                          compositorRoutesInput: !window.isLocalFlutter,
                          shellFrameMargins: pluginFrame == null || transformed
                              ? null
                              : drawnMargins,
                          overviewActive: overviewActive,
                          overview: overview,
                          desktopWidget: desktopWidget,
                          dragging: placement.dragging,
                          selected: selected,
                          previewScale: transformed
                              ? desktopPreviewScale(frame, placement.frame)
                              : 1.0,
                          onTap: onOverviewTap,
                          onClose: onOverviewClose,
                          onDragStart: onOverviewDragStart,
                          onDragUpdate: onOverviewDragUpdate,
                          onDragEnd: onOverviewDragEnd,
                          onDragCancel: onOverviewDragCancel,
                          child: Builder(
                            builder: (context) {
                              final client = _DesktopWindowContent(
                                window: window,
                                allowDirectLayers:
                                    !transformed && !resizing && !minimized,
                                smooth: transformed || resizing,
                                active: active && !minimized,
                                borderRadius: corners.content,
                                borderWidth: border.plane ? border.width : 0,
                                borderColor: border.color,
                                localLayoutSize: window.isLocalFlutter
                                    ? placement.contentRect.size
                                    : null,
                                presentationScale: devicePixelRatio,
                                pixelGridOrigin: pixelGridOrigin,
                              );
                              if (!drawsServerFrame) {
                                return client;
                              }
                              return DesktopWindowFrameLayers(
                                windowId: window.objectId,
                                devicePixelRatio: devicePixelRatio,
                                frameMargins: placement.frameMargins,
                                radius: windowRadius,
                                frameColor:
                                    context.shellColors.windowFrameSurface,
                                borderColor: border.color,
                                borderWidth: border.plane ? 0 : border.width,
                                shadowHoleOutset: border.plane
                                    ? border.width
                                    : 0.0,
                                child: pluginFrame == null
                                    ? client
                                    : DesktopPluginWindowFrame(
                                        frame: pluginFrame,
                                        window: window,
                                        active: active && !minimized,
                                        maximized: placement.maximized,
                                        interactive: !transformed && !minimized,
                                        margins: drawnMargins,
                                        reach: transformed || minimized
                                            ? EdgeInsets.zero
                                            : placement.frameReach,
                                        scale: placement.frameScale,
                                        child: client,
                                      ),
                              );
                            },
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Supplies the live localized semantics label to
/// [DesktopOverviewPreviewInteraction] so title-only updates do not rebuild
/// [DesktopWindowFrame] or its window content subtree.
class _DesktopOverviewPreviewFrame extends ConsumerWidget {
  const _DesktopOverviewPreviewFrame({
    required this.window,
    required this.compositorRoutesInput,
    required this.shellFrameMargins,
    required this.overviewActive,
    required this.overview,
    required this.desktopWidget,
    required this.dragging,
    required this.selected,
    required this.previewScale,
    required this.onTap,
    required this.onClose,
    required this.onDragStart,
    required this.onDragUpdate,
    required this.onDragEnd,
    required this.onDragCancel,
    required this.child,
  });

  final DenialWindow window;
  final bool compositorRoutesInput;
  final EdgeInsets? shellFrameMargins;
  final bool overviewActive;
  final bool overview;
  final bool desktopWidget;
  final bool dragging;
  final bool selected;
  final double previewScale;
  final VoidCallback onTap;
  final VoidCallback onClose;
  final VoidCallback onDragStart;
  final ValueChanged<Offset> onDragUpdate;
  final VoidCallback onDragEnd;
  final VoidCallback onDragCancel;
  final Widget child;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final interactive =
        (overviewActive && overview) || (!overviewActive && desktopWidget);
    final liveTitle = interactive
        ? ref.watch(
            referenceShellProvider.select(
              (state) => state.desk.windowByObjectId(window.objectId)?.title,
            ),
          )
        : null;
    final trimmed = (liveTitle ?? window.title).trim();
    final title = trimmed.isNotEmpty
        ? trimmed
        : window.appId.trim().isNotEmpty
        ? window.appId.trim()
        : context.l10n.windowUntitled(window.windowId);
    final label = desktopWidget
        ? context.l10n.desktopRestoreWindow(title)
        : context.l10n.desktopActivateWindow(title);
    return DesktopOverviewPreviewInteraction(
      compositorRoutesInput: compositorRoutesInput,
      shellFrameMargins: shellFrameMargins,
      overviewActive: overviewActive,
      overview: overview,
      desktopWidget: desktopWidget,
      dragging: dragging,
      selected: selected,
      previewScale: previewScale,
      label: label,
      onTap: onTap,
      onClose: onClose,
      onDragStart: onDragStart,
      onDragUpdate: onDragUpdate,
      onDragEnd: onDragEnd,
      onDragCancel: onDragCancel,
      child: child,
    );
  }
}

class DesktopWorkspaceWindowTransition extends StatefulWidget {
  const DesktopWorkspaceWindowTransition({
    super.key,
    required this.placement,
    required this.transition,
    required this.orientation,
    required this.outputRect,
    required this.duration,
    this.devicePixelRatio,
    this.clipToOutput = true,
    required this.child,
  });

  final DesktopWindowPlacement placement;
  final DesktopWorkspaceTransition? transition;
  final WorkspaceSwitchingOrientation orientation;
  final Rect? outputRect;
  final Duration duration;
  final double? devicePixelRatio;

  /// Clips the sliding window to [outputRect]. Callers whose ancestor already
  /// clips to the output viewport (such as [DesktopAnimatedWindowPosition]) can
  /// set this to false to avoid a redundant clip layer.
  final bool clipToOutput;
  final Widget child;

  @override
  State<DesktopWorkspaceWindowTransition> createState() =>
      _DesktopWorkspaceWindowTransitionState();
}

class _DesktopWorkspaceWindowTransitionState
    extends State<DesktopWorkspaceWindowTransition>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;
  final ValueNotifier<Offset> _translation = ValueNotifier<Offset>(Offset.zero);
  Offset _begin = Offset.zero;
  Offset _end = Offset.zero;
  Offset _distance = Offset.zero;
  bool _participates = false;

  Offset get _offset {
    if (!_participates) return Offset.zero;
    // Never leave interpolation residue in the settled window transform.
    if (_controller.isCompleted) return _end;
    return Offset.lerp(
      _begin,
      _end,
      Motion.workspaceSwitchCurve.transform(_controller.value),
    )!;
  }

  void _syncTranslation() {
    _translation.value = _offset;
  }

  @override
  void initState() {
    super.initState();
    _controller = MotionController(vsync: this, value: 1)
      ..addListener(_syncTranslation);
    _updateTransition();
  }

  @override
  void didUpdateWidget(covariant DesktopWorkspaceWindowTransition oldWidget) {
    super.didUpdateWidget(oldWidget);
    _updateTransition(oldWidget);
  }

  void _updateTransition([DesktopWorkspaceWindowTransition? oldWidget]) {
    final current = _offset;
    final wasParticipating = _participates;
    final placement = widget.placement;
    // Older departures retain their original serial and ticker timeline while
    // the latest incoming/outgoing pair can retarget from its current position.
    final transition = widget.transition?.forWorkspace(placement.workspaceId);
    final oldTransition = oldWidget?.transition?.forWorkspace(
      oldWidget.placement.workspaceId,
    );
    final resolvedOutput = widget.outputRect;
    final vertical =
        widget.orientation == WorkspaceSwitchingOrientation.vertical;
    final outputExtent = vertical
        ? resolvedOutput?.height
        : resolvedOutput?.width;
    final fallbackExtent = vertical
        ? placement.frame.height
        : placement.frame.width;
    final travel = outputExtent?.isFinite == true
        ? outputExtent!
        : fallbackExtent;
    _participates =
        !placement.minimized &&
        transition != null &&
        (placement.workspaceId == transition.fromWorkspace ||
            placement.workspaceId == transition.toWorkspace);
    if (!_participates) {
      _controller.stop();
      _begin = _end = _distance = Offset.zero;
      _controller.value = 1;
      _syncTranslation();
      return;
    }
    final entering = placement.workspaceId == transition!.toWorkspace;
    final direction = transition.direction.toDouble();
    final distance = vertical
        ? Offset(0, direction * travel)
        : Offset(direction * travel, 0);
    final end = entering ? Offset.zero : -distance;
    final changed =
        !wasParticipating ||
        oldTransition?.serial != transition.serial ||
        oldTransition?.monitorId != transition.monitorId ||
        _distance != distance ||
        _end != end;
    _distance = distance;
    _end = end;
    _controller.duration = widget.duration;
    if (widget.duration == Duration.zero) {
      _controller.stop();
      _begin = _end;
      _controller.value = 1;
    } else if (changed) {
      // Retarget from the currently presented position on rapid switches,
      // preserving the window subtree and its authoritative placement.
      _begin = wasParticipating
          ? current
          : entering
          ? distance
          : Offset.zero;
      _controller.forward(from: 0);
    }
    _syncTranslation();
  }

  @override
  void dispose() {
    _controller.removeListener(_syncTranslation);
    _controller.dispose();
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final translated = CompositedTranslation(
      translation: _translation,
      devicePixelRatio: widget.devicePixelRatio,
      child: widget.child,
    );
    if (!widget.clipToOutput) {
      return translated;
    }
    final resolvedOutput = widget.outputRect;
    return ClipRect(
      clipper: _participates && resolvedOutput != null
          ? _WorkspaceOutputClipper(
              resolvedOutput.shift(-widget.placement.frame.topLeft),
            )
          : null,
      clipBehavior: _participates && resolvedOutput != null
          ? Clip.hardEdge
          : Clip.none,
      child: translated,
    );
  }
}

class _WorkspaceOutputClipper extends CustomClipper<Rect> {
  const _WorkspaceOutputClipper(this.outputRect);

  final Rect outputRect;

  @override
  Rect getClip(Size size) => outputRect;

  @override
  bool shouldReclip(covariant _WorkspaceOutputClipper oldClipper) =>
      oldClipper.outputRect != outputRect;
}

/// What a native move of a pixel-aligned frame rounds its translation from:
/// the content's origin before alignment, measured from the pixel grid's
/// origin. Null without [unalignedFrameOrigin] rounds the translation itself.
Offset? desktopLiveTranslationAnchor({
  required Offset? unalignedFrameOrigin,
  required EdgeInsets frameMargins,
  required Offset pixelGridOrigin,
}) {
  if (unalignedFrameOrigin == null) {
    return null;
  }
  return unalignedFrameOrigin + frameMargins.topLeft - pixelGridOrigin;
}

/// Whether [origin] is [rect] up to one physical pixel on every edge. A
/// pixel-aligned frame can differ by one from where its move showed it: its
/// far edges are aligned again where it comes to rest.
bool _restsAt(Rect origin, Rect rect, {required double? devicePixelRatio}) {
  final scale = devicePixelRatio;
  final tolerance =
      (scale == null || !scale.isFinite || scale <= 0.0 ? 0.0 : 1.0 / scale) +
      1e-3;
  return (origin.left - rect.left).abs() < tolerance &&
      (origin.top - rect.top).abs() < tolerance &&
      (origin.right - rect.right).abs() < tolerance &&
      (origin.bottom - rect.bottom).abs() < tolerance;
}

class DesktopAnimatedWindowPosition extends ConsumerStatefulWidget {
  const DesktopAnimatedWindowPosition({
    super.key,
    required this.duration,
    required this.rect,
    this.layoutRect,
    required this.placementObjectId,
    required this.overview,
    this.overviewDeparting = false,
    required this.switching,
    this.desktopWidget = false,
    this.offscreenMinimized = false,
    this.origin,
    required this.dragging,
    required this.resizing,
    required this.layoutPreviewing,
    this.pixelAlignmentInsets,
    this.pixelGridScale,
    this.pixelGridOrigin = Offset.zero,
    this.liveTranslationAnchor,
    this.alignSizeToDevicePixels = false,
    this.globalClipRect,
    this.separateSurfaceOpacity = false,
    required this.child,
  });

  final Duration duration;
  final Rect rect;
  final Rect? layoutRect;
  final int placementObjectId;
  final bool overview;
  final bool overviewDeparting;
  final bool switching;
  final bool desktopWidget;
  final bool offscreenMinimized;

  /// Where a restored window grows from, instead of where it rested.
  final Rect? origin;
  final bool dragging;
  final bool resizing;
  final bool layoutPreviewing;
  final EdgeInsets? pixelAlignmentInsets;
  final double? pixelGridScale;
  final Offset pixelGridOrigin;

  /// What a native move rounds its translation from: see
  /// [desktopLiveTranslationAnchor]. Everything that follows one window
  /// passes the same value, so all of it lands on the same pixels.
  final Offset? liveTranslationAnchor;
  final bool alignSizeToDevicePixels;
  final Rect? globalClipRect;
  final bool separateSurfaceOpacity;
  final Widget child;

  @override
  ConsumerState<DesktopAnimatedWindowPosition> createState() =>
      _DesktopAnimatedWindowPositionState();
}

class _DesktopAnimatedWindowPositionState
    extends ConsumerState<DesktopAnimatedWindowPosition> {
  late Curve _curve;
  late final ValueNotifier<bool> _overviewTransitionCompleted;
  bool _overviewTransitionActive = false;
  bool _layoutPreviewExitActive = false;
  bool _resizeJustEnded = false;
  bool _moveJustEndedAtRest = false;
  Offset? _dragReleaseShift;

  /// How long the window takes to its new size when a drag begins with one,
  /// as it does out of a snap zone or a maximized place. Null when it is
  /// there.
  Duration? _dragResizeDuration;

  @override
  void initState() {
    super.initState();
    _curve = widget.overview ? Motion.overviewEnterCurve : Motion.md3Emphasized;
    _overviewTransitionCompleted = ValueNotifier<bool>(widget.overview);
  }

  @override
  void dispose() {
    _overviewTransitionCompleted.dispose();
    super.dispose();
  }

  @override
  void didUpdateWidget(covariant DesktopAnimatedWindowPosition oldWidget) {
    super.didUpdateWidget(oldWidget);
    _resizeJustEnded = oldWidget.resizing && !widget.resizing;
    final layoutPreviewGeometryChanged =
        widget.rect != oldWidget.rect &&
        (widget.layoutPreviewing || oldWidget.layoutPreviewing);
    _moveJustEndedAtRest = false;
    final wasResizingInDrag = _dragResizeDuration != null;
    if (widget.dragging) {
      _dragReleaseShift = null;
      if (!oldWidget.dragging) {
        final resizes =
            widget.rect.size != oldWidget.rect.size &&
            oldWidget.duration != Duration.zero &&
            !widget.resizing &&
            !widget.overview &&
            !oldWidget.overview;
        _dragResizeDuration = resizes ? oldWidget.duration : null;
      } else if (widget.resizing || widget.rect != oldWidget.rect) {
        // The move was anchored anew: its rectangle is where it is now.
        _dragResizeDuration = null;
      }
    } else {
      _dragResizeDuration = null;
    }
    if (oldWidget.dragging && !widget.dragging) {
      final translation = ref
          .read(desktopLiveWindowPlacementsProvider)
          .settleTranslation(widget.placementObjectId);
      final scale = oldWidget.overview || oldWidget.pixelAlignmentInsets == null
          ? null
          : oldWidget.pixelGridScale ?? MediaQuery.devicePixelRatioOf(context);
      // The window was shown at whole pixels, not at the translation itself.
      final shift = translation == null
          ? null
          : translationOnPixelGrid(
              translation,
              devicePixelRatio: scale,
              anchor: oldWidget.liveTranslationAnchor,
            );
      // Released where it rests, it has nothing left to settle: a tween over
      // a pixel would scale the window and take it off the grid on the way.
      // It takes its frame at once instead, as a resize does when it ends.
      _moveJustEndedAtRest =
          shift != null &&
          !wasResizingInDrag &&
          _restsAt(
            oldWidget.rect.shift(shift),
            widget.rect,
            devicePixelRatio: scale,
          );
      _dragReleaseShift = _moveJustEndedAtRest ? null : shift;
    }
    if (oldWidget.layoutPreviewing && !widget.layoutPreviewing) {
      _layoutPreviewExitActive = true;
    }
    final interruptedOverviewTransition = _overviewTransitionActive;
    final overviewGeometryWillAnimate =
        widget.duration != Duration.zero && widget.rect != oldWidget.rect;
    if (widget.overviewDeparting && !oldWidget.overviewDeparting) {
      _curve = Motion.overviewExitCurve;
      _overviewTransitionActive = false;
      _overviewTransitionCompleted.value = false;
    } else if (!oldWidget.overview && widget.overview) {
      _curve = interruptedOverviewTransition
          ? Motion.overviewReversalCurve
          : Motion.overviewEnterCurve;
      _overviewTransitionActive = overviewGeometryWillAnimate;
      _overviewTransitionCompleted.value = !_overviewTransitionActive;
    } else if (oldWidget.overview && !widget.overview) {
      _curve = interruptedOverviewTransition
          ? Motion.overviewReversalCurve
          : Motion.overviewExitCurve;
      _overviewTransitionActive = overviewGeometryWillAnimate;
      _overviewTransitionCompleted.value = false;
    } else if (widget.desktopWidget != oldWidget.desktopWidget ||
        widget.offscreenMinimized != oldWidget.offscreenMinimized ||
        widget.switching ||
        oldWidget.switching) {
      _curve = Motion.md3Emphasized;
      _overviewTransitionActive = false;
      _overviewTransitionCompleted.value = false;
    } else if (layoutPreviewGeometryChanged) {
      // Native layout previews include only siblings whose planned rectangle
      // changed, so the dragged tile and unaffected tiles never bounce.
      _curve = Motion.layoutTileReflowCurve;
    } else if (!_overviewTransitionActive &&
        !widget.overview &&
        widget.rect != oldWidget.rect) {
      _curve = Motion.standard;
    }
  }

  @override
  Widget build(BuildContext context) {
    var rect = widget.rect;
    var layoutRect = widget.layoutRect;
    final pixelAlignmentInsets = widget.pixelAlignmentInsets;
    final devicePixelRatio =
        widget.pixelGridScale ?? MediaQuery.devicePixelRatioOf(context);
    if (pixelAlignmentInsets != null) {
      rect = desktopPixelAlignedWindowFrame(
        frame: rect,
        contentInsets: pixelAlignmentInsets,
        devicePixelRatio: devicePixelRatio,
        pixelGridOrigin: widget.pixelGridOrigin,
        enabled:
            !widget.overview &&
            !widget.overviewDeparting &&
            !widget.switching &&
            !widget.desktopWidget &&
            !widget.offscreenMinimized,
        alignSize: widget.alignSizeToDevicePixels,
      );
      if (layoutRect != null) {
        layoutRect = desktopPixelAlignedWindowFrame(
          frame: layoutRect,
          contentInsets: pixelAlignmentInsets,
          devicePixelRatio: devicePixelRatio,
          pixelGridOrigin: widget.pixelGridOrigin,
          enabled: true,
        );
      }
    }
    final liveTranslation = ref
        .read(desktopLiveWindowPlacementsProvider)
        .translationFor(widget.placementObjectId);
    final previewMotionActive =
        widget.layoutPreviewing || _layoutPreviewExitActive;
    // Also commit the release rectangle immediately if the final pointer
    // sample and transaction end arrive in the same Flutter frame.
    final dragResizeDuration = _dragResizeDuration;
    final positionDuration =
        dragResizeDuration ??
        (widget.dragging ||
                widget.resizing ||
                _resizeJustEnded ||
                _moveJustEndedAtRest
            ? Duration.zero
            : previewMotionActive && widget.duration != Duration.zero
            ? Motion.layoutTileReflow
            : widget.duration);
    final useOuterLiveTranslation =
        dragResizeDuration != null || (widget.overview && widget.dragging);
    return RetainedAnimatedPositioned(
      duration: positionDuration,
      curve: _curve,
      rect: rect,
      origin: widget.origin,
      originShift: _dragReleaseShift,
      translation: useOuterLiveTranslation ? liveTranslation : null,
      // SUPER+A and SUPER+Tab retain the real window geometry. Their live
      // texture, frame, shadow, and hit-test region move as one composited
      // layer instead of resizing and repainting on every animation tick.
      layoutRect: layoutRect,
      onEnd: () {
        final completedOverviewEntrance =
            _overviewTransitionActive && widget.overview;
        _overviewTransitionActive = false;
        _layoutPreviewExitActive = false;
        _dragReleaseShift = null;
        if (_dragResizeDuration != null) {
          setState(() => _dragResizeDuration = null);
        }
        if (completedOverviewEntrance) {
          _overviewTransitionCompleted.value = true;
        }
      },
      globalClipRect: widget.globalClipRect,
      child: DesktopVisibilityTransition(
        separateSurfaceOpacity: widget.separateSurfaceOpacity,
        child: DesktopWindowEmphasisTransition(
          windowId: widget.placementObjectId,
          separateSurfaceOpacity: widget.separateSurfaceOpacity,
          child: DesktopOverviewTransitionStatus(
            completed: _overviewTransitionCompleted,
            child: RetainedTranslation(
              translation: liveTranslation,
              enabled: widget.dragging && !useOuterLiveTranslation,
              devicePixelRatio: pixelAlignmentInsets == null
                  ? null
                  : devicePixelRatio,
              pixelGridAnchor: widget.liveTranslationAnchor,
              child: widget.child,
            ),
          ),
        ),
      ),
    );
  }
}

class _DesktopSurfaceTexture extends StatefulWidget {
  const _DesktopSurfaceTexture({
    required this.window,
    required this.allowDirectLayers,
    required this.smooth,
    required this.presentationScale,
    required this.pixelGridOrigin,
    required this.radius,
    required this.frameWidth,
    required this.frameColor,
    required this.backdrop,
  });

  final DenialWindow window;
  final bool allowDirectLayers;
  final bool smooth;
  final double presentationScale;
  final Offset pixelGridOrigin;

  final double radius;
  final double frameWidth;
  final Color frameColor;
  final ImageFilterConfig? backdrop;

  @override
  State<_DesktopSurfaceTexture> createState() => _DesktopSurfaceTextureState();
}

class _DesktopWindowContent extends ConsumerWidget {
  const _DesktopWindowContent({
    required this.window,
    this.allowDirectLayers = false,
    required this.smooth,
    required this.active,
    required this.borderRadius,
    this.borderWidth = 0,
    this.borderColor = const Color(0x00000000),
    this.localLayoutSize,
    this.presentationScale,
    this.pixelGridOrigin = Offset.zero,
  });

  final DenialWindow window;
  final bool allowDirectLayers;
  final bool smooth;
  final bool active;

  /// The content's corners, which are the window's.
  final BorderRadius borderRadius;

  /// The desktop's own border, drawn by the window's plane in a band outside
  /// the content, from [desktopWindowBorderWidth]; none at zero.
  final double borderWidth;
  final Color borderColor;
  final Size? localLayoutSize;
  final double? presentationScale;
  final Offset pixelGridOrigin;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    // The plane is laid out the border's width larger on every side, so its
    // content is the whole window and the border only reaches outward: the
    // window keeps its size whatever the border's width, and a new width
    // lays out and paints this plane alone. Without a border the same tree
    // stays, so a window that gains or loses one keeps its surface.
    final outset = math.max(0.0, borderWidth);
    return Stack(
      fit: StackFit.expand,
      clipBehavior: Clip.none,
      children: [
        Positioned(
          left: -outset,
          top: -outset,
          right: -outset,
          bottom: -outset,
          child: DesktopVisibilityFade(child: _buildSurface(context, ref)),
        ),
      ],
    );
  }

  Widget _buildSurface(BuildContext context, WidgetRef ref) {
    final theme = ShellTheme.of(context);
    final windowOpacity = active
        ? theme.focusedWindowOpacity
        : theme.unfocusedWindowOpacity;
    final localApplication = window.isLocalFlutter
        ? ref.watch(localFlutterApplicationRegistryProvider)[window.appId]
        : null;
    final wantsBackdrop = desktopWindowNeedsBackdropTexture(
      window: window,
      shellOpacity: windowOpacity,
      localContentTranslucent: localApplication?.translucent ?? false,
    );
    final available =
        wantsBackdrop &&
        theme.backdropBlurEnabled &&
        (theme.transparencyMode == ShellTransparencyMode.glass ||
            theme.backdropBlurSigma > 0) &&
        theme.backdropBlurOpacityThreshold < 1;
    final backdrop = available
        ? theme.backdropFilterConfigAt(
            1,
            borderRadius: BorderRadius.circular(borderRadius.topLeft.x),
            useWindowAlphaThreshold: true,
            singleWindowSurface:
                false, // The primitive selects its input plan explicitly.
          )
        : null;
    final radius = borderWidth > 0
        ? desktopWindowBorderRadius(borderRadius.topLeft.x, borderWidth)
        : borderRadius.topLeft.x;
    if (window.isLocalFlutter) {
      return WindowPlane.child(
        radius: radius,
        frameWidth: borderWidth,
        frameColor: borderColor,
        backdrop: backdrop,
        child: _buildContent(context),
      );
    }
    return _DesktopSurfaceTexture(
      window: window,
      allowDirectLayers: allowDirectLayers,
      smooth: smooth,
      presentationScale:
          presentationScale ?? MediaQuery.devicePixelRatioOf(context),
      pixelGridOrigin: pixelGridOrigin,
      radius: radius,
      frameWidth: borderWidth,
      frameColor: borderColor,
      backdrop: backdrop,
    );
  }

  Widget _buildContent(BuildContext context) {
    if (window.isLocalFlutter) {
      final host = LocalFlutterWindowHost(
        key: LocalFlutterWindowHostKey(window.objectId),
        window: window,
        active: active,
      );
      final layoutSize = localLayoutSize;
      if (layoutSize == null || layoutSize.isEmpty) {
        return host;
      }
      // Native clients keep their configured buffer size while overview,
      // switching, and minimize animate the compositor texture. Give local
      // Flutter apps the same contract: retain the real window layout and
      // scale the complete app as one surface for shell-only transitions.
      return ClipRect(
        child: FittedBox(
          fit: BoxFit.fill,
          clipBehavior: Clip.hardEdge,
          child: SizedBox.fromSize(size: layoutSize, child: host),
        ),
      );
    }
    throw StateError('Only local Flutter content uses the child window input');
  }
}

class _DesktopSurfaceTextureState extends State<_DesktopSurfaceTexture> {
  Timer? _disableSmoothingTimer;
  late bool _smooth;

  @override
  void initState() {
    super.initState();
    _smooth = widget.smooth;
  }

  @override
  void didUpdateWidget(covariant _DesktopSurfaceTexture oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.smooth) {
      _disableSmoothingTimer?.cancel();
      _disableSmoothingTimer = null;
      _smooth = true;
    } else if (oldWidget.smooth && _smooth) {
      _disableSmoothingTimer?.cancel();
      _disableSmoothingTimer = Timer(Motion.overviewClose, () {
        if (mounted) {
          setState(() => _smooth = false);
        }
      });
    }
  }

  @override
  void dispose() {
    _disableSmoothingTimer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final filterQuality = _smooth ? FilterQuality.medium : FilterQuality.none;
    final texture = singleWindowPlaneTexture(widget.window);
    if (texture != null) {
      return WindowPlane.texture(
        texture: texture,
        radius: widget.radius,
        frameWidth: widget.frameWidth,
        frameColor: widget.frameColor,
        backdrop: widget.backdrop,
        filterQuality: filterQuality,
        presentationScale: widget.presentationScale,
        pixelGridOrigin: widget.pixelGridOrigin,
      );
    }
    final layers = widget.window.paintedMainSurfaceLayers;
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = constraints.biggest;
        final content = (Offset.zero & size).deflate(
          widget.frameWidth.clamp(0.0, size.shortestSide / 2),
        );
        if (widget.allowDirectLayers &&
            !_smooth &&
            canDrawWindowLayersDirectly(
              window: widget.window,
              layers: layers,
              content: content,
              radius: widget.radius,
              frameWidth: widget.frameWidth,
              presentationScale: widget.presentationScale,
              hasBackdrop: widget.backdrop != null,
            )) {
          return Stack(
            fit: StackFit.expand,
            clipBehavior: Clip.none,
            children: [
              WindowPlane.texture(
                texture: windowPlaneTextureForLayer(
                  widget.window,
                  layers.first,
                ),
                radius: widget.radius,
                frameWidth: widget.frameWidth,
                frameColor: widget.frameColor,
                filterQuality: filterQuality,
                presentationScale: widget.presentationScale,
                pixelGridOrigin: widget.pixelGridOrigin,
              ),
              for (final layer in layers.skip(1))
                Positioned.fromRect(
                  key: ValueKey(layer.surfaceId),
                  rect: widget.window.mapSurfaceRect(layer, content),
                  child: SurfaceLayerTexture(
                    layer: layer,
                    filterQuality: filterQuality,
                    presentationScale: widget.presentationScale,
                    pixelGridOrigin: widget.pixelGridOrigin,
                  ),
                ),
            ],
          );
        }
        final tree = WindowSurfaceTree(
          window: widget.window,
          filterQuality: filterQuality,
          presentationScale: widget.presentationScale,
          pixelGridOrigin: widget.pixelGridOrigin,
        );
        if (widget.backdrop == null) {
          final innerRadius = (widget.radius - widget.frameWidth)
              .clamp(0.0, size.shortestSide / 2)
              .toDouble();
          final clipped = innerRadius > 0
              ? ClipRRect(
                  borderRadius: BorderRadius.circular(innerRadius),
                  child: tree,
                )
              : tree;
          if (widget.frameWidth > 0 && widget.frameColor.a > 0) {
            return DecoratedBox(
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(widget.radius),
                border: Border.all(
                  color: widget.frameColor,
                  width: widget.frameWidth,
                ),
              ),
              child: Padding(
                padding: EdgeInsets.all(widget.frameWidth),
                child: clipped,
              ),
            );
          }
          return clipped;
        }
        return WindowPlane.child(
          radius: widget.radius,
          frameWidth: widget.frameWidth,
          frameColor: widget.frameColor,
          backdrop: widget.backdrop,
          child: tree,
        );
      },
    );
  }
}
