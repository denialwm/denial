import 'dart:async';
import 'dart:io';
import 'dart:isolate';

import 'package:flutter/gestures.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../widgets/sampled_ink.dart';

/// Renders one external grid widget tile on the Stagecraft fast path.
///
/// Live widgets render directly through [WindowPlane.texture] (or
/// [WindowPlane.child] when a provider attaches subsurfaces) with analytic
/// rounded corners and `backdrop: null`. When no live surface is attached, the
/// tile falls back to the compositor's retained texture, then the `0600`
/// on-disk snapshot PNG (unless `time_sensitive`), and finally a clean catalog
/// placeholder.
class HomeWidgetTile extends ConsumerStatefulWidget {
  const HomeWidgetTile({
    super.key,
    required this.item,
    this.isThumbnail = false,
  });

  final HomeGridItem item;
  final bool isThumbnail;

  @override
  ConsumerState<HomeWidgetTile> createState() => _HomeWidgetTileState();
}

Future<bool> _validateWidgetSnapshotPath(String path) => Isolate.run(
  () => isSafeWidgetPngFile(path),
  debugName: 'denial-widget-snapshot-stat',
);

class _HomeWidgetTileState extends ConsumerState<HomeWidgetTile> {
  Color? _sampledInk;
  bool? _reportedOnLight;
  bool _startingProvider = false;
  String? _validatedSnapshotPath;
  int _validatedSnapshotGen = -1;
  bool _validatedSnapshotOk = false;
  String? _validatingSnapshotPath;
  int _validatingSnapshotGen = -1;

  void _reportBackdropInk(Color? ink) {
    if (ink == null || widget.isThumbnail) return;
    final onLight = ink == SampledInk.dark;
    if (_reportedOnLight == onLight) return;
    _reportedOnLight = onLight;
    final instanceId = widget.item.widgetInstanceId;
    if (instanceId == null) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref
          .read(homeWidgetsControllerProvider)
          .reportAppearance(instanceId, onLightBackground: onLight);
    });
  }

  bool _snapshotFileReadable(DenialWidget live) {
    final path = live.snapshotPath;
    if (live.timeSensitive || path == null || path.isEmpty) {
      return false;
    }
    if (_validatedSnapshotPath == path &&
        _validatedSnapshotGen == live.snapshotGeneration) {
      return _validatedSnapshotOk;
    }
    if (_validatingSnapshotPath != path ||
        _validatingSnapshotGen != live.snapshotGeneration) {
      _validatingSnapshotPath = path;
      _validatingSnapshotGen = live.snapshotGeneration;
      final generation = live.snapshotGeneration;
      unawaited(_validateSnapshotOffMain(path, generation));
    }
    return false;
  }

  Future<void> _validateSnapshotOffMain(String path, int generation) async {
    final ok = await _validateWidgetSnapshotPath(path);
    if (!mounted ||
        _validatingSnapshotPath != path ||
        _validatingSnapshotGen != generation) {
      return;
    }
    setState(() {
      _validatedSnapshotPath = path;
      _validatedSnapshotGen = generation;
      _validatedSnapshotOk = ok;
    });
  }

  Future<void> _handlePlaceholderTap(
    DenialWidget? live,
    WidgetProviderDescriptor? provider,
  ) async {
    if (widget.isThumbnail) return;
    final instanceId = widget.item.widgetInstanceId;
    final providerId = widget.item.widgetProviderId;
    if (instanceId == null || providerId == null) return;
    final controller = ref.read(homeWidgetsControllerProvider);
    if (live != null &&
        live.sourceConnected &&
        live.status == DenialWidgetStatus.needsSetup) {
      controller.reconfigureWidget(instanceId);
      return;
    }
    if ((live == null || !live.sourceConnected) && provider?.launch != null) {
      if (_startingProvider) return;
      setState(() => _startingProvider = true);
      try {
        await controller.startProviderOnDemand(providerId);
      } finally {
        if (mounted) setState(() => _startingProvider = false);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final instanceId = widget.item.widgetInstanceId;
    final providerId = widget.item.widgetProviderId;
    final kind = widget.item.widgetKind;
    final live = instanceId == null
        ? null
        : ref.watch(
            denialWidgetsProvider.select(
              (async) => async.asData?.value[instanceId],
            ),
          );
    final catalog = ref.watch(
      widgetCatalogProvider.select((async) => async.asData?.value.snapshot),
    );
    final entry = providerId != null && kind != null
        ? catalog?.entryFor(providerId, kind)
        : null;
    final provider = providerId != null
        ? catalog?.providerFor(providerId)
        : null;
    final radius = context.shellTheme.scaledRadius(22);

    final placeholderActionable =
        !widget.isThumbnail &&
        !_startingProvider &&
        (live == null || !live.liveSurface) &&
        ((live != null &&
                live.sourceConnected &&
                live.status == DenialWidgetStatus.needsSetup) ||
            ((live == null || !live.sourceConnected) &&
                provider?.launch != null));

    Widget visual;
    if (live != null && live.hasVisualTexture) {
      visual = _LiveWidgetPlane(widgetData: live, radius: radius);
    } else if (live != null && _snapshotFileReadable(live)) {
      visual = ClipRRect(
        borderRadius: BorderRadius.circular(radius),
        child: Image.file(
          File(live.snapshotPath!),
          key: ValueKey('${live.snapshotPath}:${live.snapshotGeneration}'),
          fit: BoxFit.fill,
          gaplessPlayback: true,
          filterQuality: FilterQuality.medium,
          errorBuilder: (_, _, _) => _WidgetPlaceholder(
            entry: entry,
            provider: provider,
            live: live,
            radius: radius,
            starting: _startingProvider,
          ),
        ),
      );
    } else {
      visual = _WidgetPlaceholder(
        entry: entry,
        provider: provider,
        live: live,
        radius: radius,
        starting: _startingProvider,
      );
    }

    // When no live Wayland surface owns touches (stopped provider showing a
    // snapshot/retained frame/placeholder, or needs_setup), tapping the tile
    // explicitly starts the provider or opens setup. Live surfaces never bind
    // a primary tap recognizer here so observed taps pass straight through.
    if (placeholderActionable) {
      visual = GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: () => unawaited(_handlePlaceholderTap(live, provider)),
        child: visual,
      );
    }

    // Innermost drag absorbers for widget-declared scrollable gesture regions:
    // they win matching drag axes against HomeSurface's outer shade/drawer
    // detector without claiming the touch from the widget client.
    if (!widget.isThumbnail &&
        live != null &&
        live.liveSurface &&
        live.gestureRegions.isNotEmpty) {
      visual = Stack(
        fit: StackFit.expand,
        children: [
          visual,
          _WidgetGestureRegionAbsorbers(
            surfaceWidth: live.surfaceWidth,
            surfaceHeight: live.surfaceHeight,
            regions: live.gestureRegions,
          ),
        ],
      );
    }

    if (widget.isThumbnail) {
      return visual;
    }

    return BackdropSampler(
      columns: 1,
      rows: 1,
      child: visual,
      builder: (context, sample, child) {
        final ink = sample?.inkFor(
          fraction: const Rect.fromLTWH(0, 0, 1, 1),
          light: SampledInk.light,
          dark: SampledInk.dark,
          current: _sampledInk,
        );
        _sampledInk = ink;
        _reportBackdropInk(ink);
        return child!;
      },
    );
  }
}

class _LiveWidgetPlane extends StatelessWidget {
  const _LiveWidgetPlane({required this.widgetData, required this.radius});

  final DenialWidget widgetData;
  final double radius;

  @override
  Widget build(BuildContext context) {
    final layers = widgetData.surfaceLayers;
    if (layers.length <= 1) {
      final layer = layers.isNotEmpty ? layers.first : null;
      final textureId = layer?.textureId ?? widgetData.textureId;
      final width = layer?.width ?? widgetData.width;
      final height = layer?.height ?? widgetData.height;
      final sourceX = layer?.textureSourceX ?? widgetData.textureSourceX;
      final sourceY = layer?.textureSourceY ?? widgetData.textureSourceY;
      final sourceW =
          layer?.textureSourceWidth ?? widgetData.textureSourceWidth;
      final sourceH =
          layer?.textureSourceHeight ?? widgetData.textureSourceHeight;
      final transform = layer?.transform ?? widgetData.transform;
      final dpr = MediaQuery.devicePixelRatioOf(context);
      return LayoutBuilder(
        builder: (context, constraints) {
          final target = constraints.biggest;
          final nativePixels =
              transform == 0 &&
              (target.width * dpr - sourceW).abs() <= 1.0 &&
              (target.height * dpr - sourceH).abs() <= 1.0;
          return WindowPlane.texture(
            texture: WindowPlaneTexture(
              id: textureId,
              bufferSize: Size(width.toDouble(), height.toDouble()),
              source: Rect.fromLTWH(sourceX, sourceY, sourceW, sourceH),
              transform: transform,
            ),
            radius: radius,
            filterQuality: nativePixels
                ? FilterQuality.none
                : FilterQuality.low,
          );
        },
      );
    }

    return WindowPlane.child(
      radius: radius,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final target = constraints.biggest;
          if (target.isEmpty) return const SizedBox.shrink();
          final rootW = widgetData.surfaceWidth > 0
              ? widgetData.surfaceWidth
              : target.width;
          final rootH = widgetData.surfaceHeight > 0
              ? widgetData.surfaceHeight
              : target.height;
          final scaleX = target.width / rootW;
          final scaleY = target.height / rootH;
          return Stack(
            clipBehavior: Clip.hardEdge,
            children: [
              for (final layer in layers)
                if (layer.textureId > 0)
                  Positioned(
                    key: ValueKey(layer.surfaceId),
                    left: layer.surfaceX * scaleX,
                    top: layer.surfaceY * scaleY,
                    width: layer.surfaceWidth * scaleX,
                    height: layer.surfaceHeight * scaleY,
                    child: SurfaceLayerTexture(
                      layer: layer,
                      filterQuality: FilterQuality.low,
                    ),
                  ),
            ],
          );
        },
      ),
    );
  }
}

class _WidgetGestureRegionAbsorbers extends StatelessWidget {
  const _WidgetGestureRegionAbsorbers({
    required this.surfaceWidth,
    required this.surfaceHeight,
    required this.regions,
  });

  final double surfaceWidth;
  final double surfaceHeight;
  final List<DenialWidgetGestureRegion> regions;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = constraints.biggest;
        if (size.isEmpty) return const SizedBox.shrink();
        final scaleX = surfaceWidth > 0 ? size.width / surfaceWidth : 1.0;
        final scaleY = surfaceHeight > 0 ? size.height / surfaceHeight : 1.0;
        return Stack(
          clipBehavior: Clip.hardEdge,
          children: [
            for (final region in regions)
              (() {
                final left = (region.rect.left * scaleX).clamp(0.0, size.width);
                final top = (region.rect.top * scaleY).clamp(0.0, size.height);
                final width = (region.rect.width * scaleX).clamp(
                  0.0,
                  size.width - left,
                );
                final height = (region.rect.height * scaleY).clamp(
                  0.0,
                  size.height - top,
                );
                return Positioned(
                  left: left,
                  top: top,
                  width: width,
                  height: height,
                  child: RawGestureDetector(
                    behavior: HitTestBehavior.translucent,
                    gestures: switch (region.axis) {
                      DenialWidgetAxis.vertical => {
                        VerticalDragGestureRecognizer:
                            GestureRecognizerFactoryWithHandlers<
                              VerticalDragGestureRecognizer
                            >(VerticalDragGestureRecognizer.new, (recognizer) {
                              recognizer.dragStartBehavior =
                                  DragStartBehavior.down;
                              recognizer.onStart = (_) {};
                              recognizer.onUpdate = (_) {};
                              recognizer.onEnd = (_) {};
                            }),
                      },
                      DenialWidgetAxis.horizontal => {
                        HorizontalDragGestureRecognizer:
                            GestureRecognizerFactoryWithHandlers<
                              HorizontalDragGestureRecognizer
                            >(HorizontalDragGestureRecognizer.new, (
                              recognizer,
                            ) {
                              recognizer.dragStartBehavior =
                                  DragStartBehavior.down;
                              recognizer.onStart = (_) {};
                              recognizer.onUpdate = (_) {};
                              recognizer.onEnd = (_) {};
                            }),
                      },
                    },
                    child: const SizedBox.expand(),
                  ),
                );
              })(),
          ],
        );
      },
    );
  }
}

class _WidgetPlaceholder extends StatelessWidget {
  const _WidgetPlaceholder({
    required this.entry,
    required this.provider,
    required this.live,
    required this.radius,
    required this.starting,
  });

  final WidgetCatalogEntry? entry;
  final WidgetProviderDescriptor? provider;
  final DenialWidget? live;
  final double radius;
  final bool starting;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final colors = context.shellColors;
    final theme = ShellTheme.of(context);
    final label = entry?.label ?? entry?.appName ?? live?.kind ?? '';
    final String subtitle;
    if (starting) {
      subtitle = l10n.commonLoading;
    } else if (live != null && live!.sourceConnected) {
      switch (live!.status) {
        case DenialWidgetStatus.needsSetup:
          subtitle = l10n.homeWidgetNeedsSetup;
        case DenialWidgetStatus.unavailable || DenialWidgetStatus.gone:
          subtitle = l10n.homeWidgetUnavailable;
        case DenialWidgetStatus.loading || DenialWidgetStatus.ready:
          subtitle = l10n.commonLoading;
      }
    } else if (provider?.launch != null) {
      subtitle = l10n.homeWidgetTapToStart;
    } else {
      subtitle = l10n.homeWidgetUnavailable;
    }

    final iconPath = entry?.iconPath;
    final Widget iconWidget = iconPath != null
        ? ClipRRect(
            borderRadius: BorderRadius.circular(10),
            child: Image.file(
              File(iconPath),
              width: 34,
              height: 34,
              fit: BoxFit.cover,
              errorBuilder: (_, _, _) => Icon(
                Icons.widgets_rounded,
                size: 28,
                color: colors.panelText.withValues(alpha: 0.78),
              ),
            ),
          )
        : Icon(
            Icons.widgets_rounded,
            size: 28,
            color: colors.panelText.withValues(alpha: 0.78),
          );

    final card = DecoratedBox(
      decoration: BoxDecoration(
        color: theme.panelColor(colors.panelBackground).withValues(alpha: 0.72),
        borderRadius: BorderRadius.circular(radius),
        border: Border.all(color: colors.hairline),
      ),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Center(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              iconWidget,
              if (label.isNotEmpty) ...[
                const SizedBox(height: 8),
                Text(
                  label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  textAlign: TextAlign.center,
                  style: ShellText.cardTitle.copyWith(
                    color: colors.panelText,
                    fontSize: 13,
                  ),
                ),
              ],
              const SizedBox(height: 2),
              Text(
                subtitle,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                textAlign: TextAlign.center,
                style: ShellText.base.copyWith(
                  color: colors.textSecondary,
                  fontSize: 11,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ],
          ),
        ),
      ),
    );

    return card;
  }
}
