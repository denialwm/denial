import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/widgets.dart';
import 'package:flutter_svg/flutter_svg.dart';
import 'package:vector_graphics/vector_graphics_compat.dart'
    show RenderingStrategy;

import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

/// Loads a desktop SVG with a cache identity based on its stable file path.
///
/// [SvgFileLoader] compares [File] instances by object identity. App icons
/// create a fresh [File] for precache and paint, so the default loader starts
/// duplicate isolate work for the same path. This loader lets both phases, and
/// later launcher openings, share one decoded cache entry.
@immutable
class DesktopAppSvgLoader extends SvgLoader<void> {
  DesktopAppSvgLoader(
    this.path, [
    Color currentColor = ShellBrandColors.fallbackAppIcon,
  ]) : super(theme: SvgTheme(currentColor: currentColor));

  final String path;

  @override
  String provideSvg(void message) {
    return utf8.decode(File(path).readAsBytesSync(), allowMalformed: true);
  }

  @override
  int get hashCode => Object.hash(path, theme, colorMapper);

  @override
  bool operator ==(Object other) {
    return other is DesktopAppSvgLoader &&
        other.path == path &&
        other.theme == theme &&
        other.colorMapper == colorMapper;
  }
}

/// Renders a resolved desktop-app icon with the shell's bundled fallback.
class AppIconImage extends StatelessWidget {
  const AppIconImage({super.key, required this.iconPath});

  static const String fallbackAsset =
      'packages/denial_flutter_sdk/assets/icons/application-default-icon.svg';

  final String? iconPath;

  @override
  Widget build(BuildContext context) {
    final path = iconPath;
    if (path == null) {
      return const _FallbackAppIcon();
    }
    return LayoutBuilder(
      builder: (context, constraints) {
        final logicalWidth = constraints.hasBoundedWidth
            ? constraints.maxWidth
            : 85.0;
        if (path.toLowerCase().endsWith('.svg')) {
          return SvgPicture(
            DesktopAppSvgLoader(path, context.shellColors.fallbackAppIcon),
            // Impeller replays retained vector layers. Rasterize icons once
            // instead; equal live assets share pixels and release them after
            // their last consumer goes away. Explicit dimensions are required:
            // the raster strategy does not infer resolution from constraints.
            renderingStrategy: RenderingStrategy.raster,
            width: logicalWidth,
            height: constraints.hasBoundedHeight ? constraints.maxHeight : null,
            fit: BoxFit.contain,
            placeholderBuilder: (_) => const _FallbackAppIcon(),
            errorBuilder: (_, _, _) => const _FallbackAppIcon(),
          );
        }
        return Image(
          image: _appIconPicture(context, path, logicalWidth),
          fit: BoxFit.contain,
          filterQuality: FilterQuality.medium,
          gaplessPlayback: true,
          errorBuilder: (_, _, _) => const _FallbackAppIcon(),
        );
      },
    );
  }
}

/// Keeps icon file work out of the launcher's first layout and paint.
///
/// Only an icon whose lazily-built tile exists starts loading. The fixed-size
/// placeholder is rendered first, then this widget alone rebuilds once its
/// bytes are ready.
class DeferredAppIcon extends StatefulWidget {
  const DeferredAppIcon({super.key, required this.iconPath});

  final String? iconPath;

  @override
  State<DeferredAppIcon> createState() => _DeferredAppIconState();
}

class _DeferredAppIconState extends State<DeferredAppIcon> {
  var _ready = false;
  var _failed = false;
  var _loadGeneration = 0;

  @override
  void initState() {
    super.initState();
    _deferLoad();
  }

  @override
  void didUpdateWidget(covariant DeferredAppIcon oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.iconPath == oldWidget.iconPath) {
      return;
    }
    _ready = false;
    _failed = false;
    _deferLoad();
  }

  void _deferLoad() {
    final generation = ++_loadGeneration;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || generation != _loadGeneration) {
        return;
      }
      _DeferredIconLoadScheduler.instance.schedule(() async {
        if (!mounted || generation != _loadGeneration) {
          return;
        }
        await _load(generation);
      });
    });
  }

  Future<void> _load(int generation) async {
    var failed = false;
    var fallbackReady = false;
    try {
      await precacheAppIcon(context, widget.iconPath);
    } on Object {
      failed = true;
      if (!mounted || generation != _loadGeneration) {
        return;
      }
      try {
        await precacheAppIcon(context, null);
        fallbackReady = true;
      } on Object {
        // The transparent placeholder remains if even the bundled fallback
        // cannot be decoded.
      }
    }
    if (!mounted || generation != _loadGeneration) {
      return;
    }
    setState(() {
      _ready = !failed || fallbackReady;
      _failed = failed;
    });
  }

  @override
  Widget build(BuildContext context) {
    if (!_ready) {
      return const SizedBox.expand();
    }
    return _failed
        ? const _FallbackAppIcon()
        : AppIconImage(iconPath: widget.iconPath);
  }
}

/// Prevents a newly visible grid from starting every icon decode at once.
///
/// The image/vector caches still deduplicate actual resources. This gate only
/// smooths the cold path so low-end CPUs are not flooded by a full viewport of
/// isolate and codec work immediately after the launcher's first frame.
class _DeferredIconLoadScheduler {
  _DeferredIconLoadScheduler._();

  static final _DeferredIconLoadScheduler instance =
      _DeferredIconLoadScheduler._();
  static const int _maxConcurrentLoads = 2;

  final Queue<Future<void> Function()> _pending =
      Queue<Future<void> Function()>();
  int _activeLoads = 0;

  void schedule(Future<void> Function() load) {
    _pending.addLast(load);
    _drain();
  }

  void _drain() {
    while (_activeLoads < _maxConcurrentLoads && _pending.isNotEmpty) {
      final load = _pending.removeFirst();
      _activeLoads += 1;
      Future<void>.sync(load).whenComplete(() {
        _activeLoads -= 1;
        _drain();
      });
    }
  }
}

/// The picture in [path], which is not an SVG, as an icon [width] wide shows it.
ImageProvider _appIconPicture(
  BuildContext context,
  String path,
  double width,
) => ResizeImage(
  FileImage(File(path)),
  width: (width * MediaQuery.devicePixelRatioOf(context)).ceil().clamp(85, 512),
);

/// Loads what an [AppIconImage] of [size] shows, ahead of it.
Future<void> precacheAppIcon(
  BuildContext context,
  String? iconPath, {
  double size = 54,
}) async {
  final path = iconPath;
  if (path == null) {
    await const SvgAssetLoader(AppIconImage.fallbackAsset).loadBytes(context);
    return;
  }
  if (path.toLowerCase().endsWith('.svg')) {
    await DesktopAppSvgLoader(
      path,
      context.shellColors.fallbackAppIcon,
    ).loadBytes(context);
    return;
  }

  await precacheImage(
    _appIconPicture(context, path, size),
    context,
    size: Size.square(size),
    onError: (_, _) {},
  );
}

class _FallbackAppIcon extends StatelessWidget {
  const _FallbackAppIcon();

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) => SvgPicture.asset(
        AppIconImage.fallbackAsset,
        renderingStrategy: RenderingStrategy.raster,
        width: constraints.hasBoundedWidth ? constraints.maxWidth : 85,
        height: constraints.hasBoundedHeight ? constraints.maxHeight : null,
        fit: BoxFit.contain,
        theme: SvgTheme(currentColor: context.shellColors.fallbackAppIcon),
      ),
    );
  }
}
