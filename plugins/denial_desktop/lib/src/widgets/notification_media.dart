import 'dart:async';
import 'dart:io';
import 'dart:isolate';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';

import '../launcher/widgets/app_icon_slot.dart';

@immutable
class NotificationIconRequest {
  const NotificationIconRequest({
    required this.appIcon,
    required this.desktopEntry,
    required this.appName,
  });

  NotificationIconRequest.of(DesktopNotification notification)
    : this(
        appIcon: notification.appIcon,
        desktopEntry: notification.desktopEntry,
        appName: notification.appName,
      );

  final String appIcon;
  final String desktopEntry;
  final String appName;

  @override
  bool operator ==(Object other) {
    return other is NotificationIconRequest &&
        other.appIcon == appIcon &&
        other.desktopEntry == desktopEntry &&
        other.appName == appName;
  }

  @override
  int get hashCode => Object.hash(appIcon, desktopEntry, appName);
}

final notificationIconPathProvider =
    FutureProvider.family<String?, NotificationIconRequest>((ref, request) {
      final repository = ref.watch(desktopAppsRepositoryProvider);
      return Isolate.run(
        () => repository.resolveNotificationIcon(
          appIcon: request.appIcon,
          desktopEntry: request.desktopEntry,
          appName: request.appName,
        ),
      );
    }, isAutoDispose: true);

const int maxNotificationStaticImageBytes = 4 * 1024 * 1024;

final notificationStaticImageProvider =
    FutureProvider.family<Uint8List?, String>(
      (ref, path) => Isolate.run(() => loadBoundedNotificationImage(path)),
      isAutoDispose: true,
    );

@visibleForTesting
Uint8List? loadBoundedNotificationImage(String path) {
  RandomAccessFile? handle;
  try {
    final file = File(path);
    final stat = file.statSync();
    if (stat.type != FileSystemEntityType.file ||
        stat.size <= 0 ||
        stat.size > maxNotificationStaticImageBytes) {
      return null;
    }
    handle = file.openSync();
    final bytes = handle.readSync(maxNotificationStaticImageBytes + 1);
    return bytes.isEmpty || bytes.length > maxNotificationStaticImageBytes
        ? null
        : bytes;
  } on FileSystemException {
    return null;
  } finally {
    try {
      handle?.closeSync();
    } on FileSystemException {
      // The bounded read has already completed or failed; close errors do not
      // make the notification surface actionable.
    }
  }
}

class NotificationAppIcon extends ConsumerWidget {
  const NotificationAppIcon({required this.notification, super.key});

  final DesktopNotification notification;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (notification.appIcon.isEmpty &&
        notification.desktopEntry.isEmpty &&
        notification.appName.isEmpty) {
      return const AppIconImage(iconPath: null);
    }
    final resolved = ref.watch(
      notificationIconPathProvider(NotificationIconRequest.of(notification)),
    );
    return NotificationIconImage(path: resolved.value);
  }
}

/// The icon a notification's application has in [path], as the theme draws it;
/// a stand-in without one.
class NotificationIconImage extends ConsumerWidget {
  const NotificationIconImage({required this.path, super.key});

  final String? path;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final path = this.path;
    final image = AppIconImage(iconPath: path);
    // A notification may show a symbol of its own in place of its app's icon.
    final app = path != null && ShellPieceSlot.drawn(ref, ShellPieces.appIcon)
        ? ref.watch(appsByIconProvider.select((apps) => apps[path]))
        : null;
    return app == null
        ? image
        : AppIconSlot(app: app, path: path, original: image);
  }
}

/// Renders the freedesktop raw-image tuple or static image path, falling back
/// to the resolved application icon. All decoded textures are capped even
/// though the wire payload is already byte-bounded.
class NotificationArtwork extends ConsumerWidget {
  const NotificationArtwork({
    required this.notification,
    required this.size,
    super.key,
    this.preferContentImage = true,
  });

  final DesktopNotification notification;
  final double size;
  final bool preferContentImage;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final image = notification.imageData;
    final imagePath = notificationImageFile(notification.imagePath);
    Widget content;
    if (preferContentImage && image != null) {
      // The app icon stands in only until the image decodes, or when it
      // cannot: under a transparent image it would show through as a plate.
      content = _RawNotificationImage(
        image: image,
        placeholder: NotificationAppIcon(notification: notification),
      );
    } else if (preferContentImage && imagePath != null) {
      final bytes = ref.watch(notificationStaticImageProvider(imagePath));
      final data = bytes.value;
      content = data == null
          ? NotificationAppIcon(notification: notification)
          : Image(
              image: notificationStaticImage(context, data, size),
              fit: BoxFit.cover,
              filterQuality: FilterQuality.medium,
              gaplessPlayback: true,
              errorBuilder: (_, _, _) =>
                  NotificationAppIcon(notification: notification),
            );
    } else {
      content = NotificationAppIcon(notification: notification);
    }

    return ExcludeSemantics(
      child: RepaintBoundary(
        child: SizedBox.square(
          dimension: size,
          child: ClipRRect(
            borderRadius: context.shellTheme.borderRadius(size * 0.24),
            child: content,
          ),
        ),
      ),
    );
  }
}

/// The picture in a file's [bytes] as a [NotificationArtwork] of [size] shows it.
ImageProvider notificationStaticImage(
  BuildContext context,
  Uint8List bytes,
  double size,
) {
  final pixels = (size * MediaQuery.devicePixelRatioOf(context)).ceil().clamp(
    32,
    512,
  );
  return ResizeImage(MemoryImage(bytes), width: pixels, height: pixels);
}

/// The file a notification's image path names, if it is on this computer.
String? notificationImageFile(String value) {
  final trimmed = value.trim();
  if (trimmed.isEmpty) {
    return null;
  }
  final uri = Uri.tryParse(trimmed);
  if (uri != null && uri.scheme == 'file') {
    try {
      return uri.toFilePath();
    } on UnsupportedError {
      return null;
    }
  }
  if (uri != null && uri.hasScheme) {
    return null;
  }
  return trimmed.startsWith('/') ? trimmed : null;
}

class _RawNotificationImage extends StatefulWidget {
  const _RawNotificationImage({required this.image, required this.placeholder});

  final DesktopNotificationImageData image;
  final Widget placeholder;

  @override
  State<_RawNotificationImage> createState() => _RawNotificationImageState();
}

class _RawNotificationImageState extends State<_RawNotificationImage> {
  /// From then on the last picture stays until the next one is decoded.
  bool _drawn = false;

  @override
  Widget build(BuildContext context) => Image(
    image: NotificationPixels(widget.image),
    fit: BoxFit.cover,
    filterQuality: FilterQuality.medium,
    gaplessPlayback: true,
    frameBuilder: (_, picture, frame, _) =>
        (_drawn |= frame != null) ? picture : widget.placeholder,
    errorBuilder: (_, _, _) => widget.placeholder,
  );
}

/// The raw picture a notification carries. The image cache has it once, however
/// often a notification comes again with the same one.
@immutable
class NotificationPixels extends ImageProvider<NotificationPixels> {
  const NotificationPixels(this.image);

  final DesktopNotificationImageData image;

  @override
  Future<NotificationPixels> obtainKey(ImageConfiguration configuration) =>
      SynchronousFuture(this);

  @override
  ImageStreamCompleter loadImage(
    NotificationPixels key,
    ImageDecoderCallback decode,
  ) => OneFrameImageStreamCompleter(key._decode());

  Future<ImageInfo> _decode() async {
    ui.ImmutableBuffer? buffer;
    ui.ImageDescriptor? descriptor;
    ui.Codec? codec;
    try {
      final pixels = _rgbaPixels(image);
      if (pixels == null) {
        throw const FormatException('not a picture a notification may carry');
      }
      buffer = await ui.ImmutableBuffer.fromUint8List(pixels);
      descriptor = ui.ImageDescriptor.raw(
        buffer,
        width: image.width,
        height: image.height,
        rowBytes: image.width * 4,
        pixelFormat: ui.PixelFormat.rgba8888,
      );
      final longest = image.width > image.height ? image.width : image.height;
      final scale = longest > 512 ? 512 / longest : 1.0;
      codec = await descriptor.instantiateCodec(
        targetWidth: (image.width * scale).round().clamp(1, 512),
        targetHeight: (image.height * scale).round().clamp(1, 512),
      );
      return ImageInfo(image: (await codec.getNextFrame()).image);
    } on Object {
      // As with a file that cannot be read, the cache does not wait for it.
      scheduleMicrotask(() => PaintingBinding.instance.imageCache.evict(this));
      rethrow;
    } finally {
      codec?.dispose();
      descriptor?.dispose();
      buffer?.dispose();
    }
  }

  @override
  bool operator ==(Object other) =>
      other is NotificationPixels &&
      (identical(other.image, image) ||
          other.image.width == image.width &&
              other.image.height == image.height &&
              other.image.rowStride == image.rowStride &&
              other.image.channels == image.channels &&
              other.image.bitsPerSample == image.bitsPerSample &&
              listEquals(other.image.data, image.data));

  @override
  int get hashCode =>
      Object.hash(image.width, image.height, image.rowStride, image.channels);
}

Uint8List? _rgbaPixels(DesktopNotificationImageData image) {
  if (image.width <= 0 ||
      image.height <= 0 ||
      image.width > 4096 ||
      image.height > 4096 ||
      image.bitsPerSample != 8 ||
      (image.channels != 3 && image.channels != 4) ||
      image.rowStride < image.width * image.channels) {
    return null;
  }
  final requiredBytes = image.rowStride * image.height;
  if (requiredBytes != image.data.length || requiredBytes > 512 * 1024) {
    return null;
  }

  final output = Uint8List(image.width * image.height * 4);
  for (var y = 0; y < image.height; y += 1) {
    final sourceRow = y * image.rowStride;
    final outputRow = y * image.width * 4;
    for (var x = 0; x < image.width; x += 1) {
      final source = sourceRow + x * image.channels;
      final target = outputRow + x * 4;
      output[target] = image.data[source];
      output[target + 1] = image.data[source + 1];
      output[target + 2] = image.data[source + 2];
      output[target + 3] = image.channels == 4 ? image.data[source + 3] : 0xff;
    }
  }
  return output;
}

/// Keep the same [Image] mounted while a replacement file is being read.
/// [Image.gaplessPlayback] covers decoding, which starts only after that read.
class MediaCoverBuilder extends ConsumerStatefulWidget {
  const MediaCoverBuilder({
    super.key,
    required this.url,
    required this.size,
    required this.builder,
  });

  final String url;
  final double size;
  final Widget Function(ResizeImage? image) builder;

  @override
  ConsumerState<MediaCoverBuilder> createState() => _MediaCoverBuilderState();
}

class _MediaCoverBuilderState extends ConsumerState<MediaCoverBuilder> {
  ResizeImage? _cover;

  ResizeImage? _resolve(int pixels) {
    final uri = Uri.tryParse(widget.url);
    if (uri?.scheme == 'http' || uri?.scheme == 'https') {
      return ResizeImage(NetworkImage(widget.url), width: pixels);
    }
    if (uri == null || uri.scheme != 'file') return null;
    final String path;
    try {
      path = uri.toFilePath();
    } on UnsupportedError {
      return null;
    }
    final file = ref.watch(notificationStaticImageProvider(path));
    if (file.isLoading) return _cover;
    final bytes = file.value;
    if (bytes == null) return null;

    // Droidloom can publish the same JPEG under several filenames per skip.
    final previous = _cover?.imageProvider;
    if (_cover?.width == pixels &&
        previous is MemoryImage &&
        listEquals(previous.bytes, bytes)) {
      return _cover;
    }
    return ResizeImage(MemoryImage(bytes), width: pixels);
  }

  @override
  Widget build(BuildContext context) {
    final pixels = (widget.size * MediaQuery.devicePixelRatioOf(context))
        .ceil();
    _cover = _resolve(pixels);
    return widget.builder(_cover);
  }
}
