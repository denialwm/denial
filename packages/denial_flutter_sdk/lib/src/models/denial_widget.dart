import 'dart:ui';

import 'package:flutter/foundation.dart';

import 'denial_window.dart';

export 'widget_catalog.dart';

enum DenialWidgetAxis { vertical, horizontal }

enum DenialWidgetStatus { loading, ready, needsSetup, unavailable, gone }

enum DenialWidgetState { frozen, live }

@immutable
class DenialWidgetGestureRegion {
  const DenialWidgetGestureRegion({required this.axis, required this.rect});

  final DenialWidgetAxis axis;
  final Rect rect;

  @override
  bool operator ==(Object other) =>
      other is DenialWidgetGestureRegion &&
      other.axis == axis &&
      other.rect == rect;

  @override
  int get hashCode => Object.hash(axis, rect);
}

@immutable
class DenialWidgetSize {
  const DenialWidgetSize({required this.width, required this.height});

  final int width;
  final int height;

  @override
  bool operator ==(Object other) =>
      other is DenialWidgetSize &&
      other.width == width &&
      other.height == height;

  @override
  int get hashCode => Object.hash(width, height);
}

@immutable
class DenialWidgetInstanceSpec {
  const DenialWidgetInstanceSpec({
    required this.instanceId,
    required this.providerId,
    required this.kind,
    required this.width,
    required this.height,
    this.sizes = const <DenialWidgetSize>[],
    this.state = DenialWidgetState.frozen,
    this.onLightBackground = false,
    this.monitorId,
  });

  final String instanceId;
  final String providerId;
  final String kind;
  final int width;
  final int height;
  final List<DenialWidgetSize> sizes;
  final DenialWidgetState state;
  final bool onLightBackground;
  final int? monitorId;

  @override
  bool operator ==(Object other) =>
      other is DenialWidgetInstanceSpec &&
      other.instanceId == instanceId &&
      other.providerId == providerId &&
      other.kind == kind &&
      other.width == width &&
      other.height == height &&
      listEquals(other.sizes, sizes) &&
      other.state == state &&
      other.onLightBackground == onLightBackground &&
      other.monitorId == monitorId;

  @override
  int get hashCode => Object.hash(
    instanceId,
    providerId,
    kind,
    width,
    height,
    Object.hashAll(sizes),
    state,
    onLightBackground,
    monitorId,
  );
}

@immutable
class DenialWidget {
  const DenialWidget({
    required this.widgetId,
    required this.instanceId,
    required this.providerId,
    required this.kind,
    required this.surfaceId,
    required this.textureId,
    required this.width,
    required this.height,
    required this.surfaceWidth,
    required this.surfaceHeight,
    required this.textureSourceX,
    required this.textureSourceY,
    required this.textureSourceWidth,
    required this.textureSourceHeight,
    required this.transform,
    required this.scale120,
    required this.surfaceLayers,
    required this.status,
    required this.statusFlags,
    required this.liveSurface,
    required this.sourceConnected,
    required this.gestureRegions,
    required this.snapshotPath,
    required this.snapshotGeneration,
  });

  static const int statusTimeSensitive = 1 << 0;
  static const int statusReconfigurable = 1 << 1;

  final int widgetId;
  final String instanceId;
  final String providerId;
  final String kind;
  final int surfaceId;
  final int textureId;
  final int width;
  final int height;
  final double surfaceWidth;
  final double surfaceHeight;
  final double textureSourceX;
  final double textureSourceY;
  final double textureSourceWidth;
  final double textureSourceHeight;
  final int transform;
  final int scale120;
  final List<DenialSurfaceLayer> surfaceLayers;
  final DenialWidgetStatus status;
  final int statusFlags;
  final bool liveSurface;
  final bool sourceConnected;
  final List<DenialWidgetGestureRegion> gestureRegions;
  final String? snapshotPath;
  final int snapshotGeneration;

  bool get timeSensitive => (statusFlags & statusTimeSensitive) != 0;
  bool get reconfigurable => (statusFlags & statusReconfigurable) != 0;
  bool get hasVisualTexture =>
      textureId > 0 &&
      width > 0 &&
      height > 0 &&
      textureSourceWidth > 0 &&
      textureSourceHeight > 0;

  @override
  bool operator ==(Object other) =>
      other is DenialWidget &&
      other.widgetId == widgetId &&
      other.instanceId == instanceId &&
      other.providerId == providerId &&
      other.kind == kind &&
      other.surfaceId == surfaceId &&
      other.textureId == textureId &&
      other.width == width &&
      other.height == height &&
      other.surfaceWidth == surfaceWidth &&
      other.surfaceHeight == surfaceHeight &&
      other.textureSourceX == textureSourceX &&
      other.textureSourceY == textureSourceY &&
      other.textureSourceWidth == textureSourceWidth &&
      other.textureSourceHeight == textureSourceHeight &&
      other.transform == transform &&
      other.scale120 == scale120 &&
      listEquals(other.surfaceLayers, surfaceLayers) &&
      other.status == status &&
      other.statusFlags == statusFlags &&
      other.liveSurface == liveSurface &&
      other.sourceConnected == sourceConnected &&
      listEquals(other.gestureRegions, gestureRegions) &&
      other.snapshotPath == snapshotPath &&
      other.snapshotGeneration == snapshotGeneration;

  @override
  int get hashCode => Object.hashAll(<Object?>[
    widgetId,
    instanceId,
    providerId,
    kind,
    surfaceId,
    textureId,
    width,
    height,
    surfaceWidth,
    surfaceHeight,
    textureSourceX,
    textureSourceY,
    textureSourceWidth,
    textureSourceHeight,
    transform,
    scale120,
    Object.hashAll(surfaceLayers),
    status,
    statusFlags,
    liveSurface,
    sourceConnected,
    Object.hashAll(gestureRegions),
    snapshotPath,
    snapshotGeneration,
  ]);
}

@immutable
sealed class DenialWidgetEvent {
  const DenialWidgetEvent({required this.providerId});

  final String providerId;
}

final class DenialWidgetCatalogChangedEvent extends DenialWidgetEvent {
  const DenialWidgetCatalogChangedEvent({
    required super.providerId,
    required this.generation,
  });

  final int generation;
}

final class DenialWidgetPreviewReadyEvent extends DenialWidgetEvent {
  const DenialWidgetPreviewReadyEvent({
    required super.providerId,
    required this.serial,
    required this.widgetKind,
  });

  final int serial;
  final String widgetKind;
}

final class DenialWidgetPreviewFailedEvent extends DenialWidgetEvent {
  const DenialWidgetPreviewFailedEvent({
    required super.providerId,
    required this.serial,
    required this.widgetKind,
  });

  final int serial;
  final String widgetKind;
}

final class DenialWidgetSourceConnectedEvent extends DenialWidgetEvent {
  const DenialWidgetSourceConnectedEvent({required super.providerId});
}

final class DenialWidgetSourceDisconnectedEvent extends DenialWidgetEvent {
  const DenialWidgetSourceDisconnectedEvent({required super.providerId});
}
