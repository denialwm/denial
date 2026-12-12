part of 'lock_screen_layer.dart';

/// How an app's always-on picture (denial-ambient-v1) is presented, for
/// trying out until Settings has it: in the middle of the always-on display,
/// scaled by the largest whole number that keeps it within a share of the
/// screen's width, nearest neighbour, cut to a squircle whose edge fades
/// into the black, moving with the burn-in shift.
///
/// `$XDG_CONFIG_HOME/denial/ambient-picture.json` (`~/.config` when unset),
/// if there, tunes it: `{"fade": 0.1, "corner": 0.5, "width": 0.6,
/// "brightness": 0.8}`: the faded share of half the side, the squircle's
/// corner as a share of half the side (1 is nearly a circle), the largest
/// share of the screen's width, and how much of the picture's light reaches
/// the screen. Edits apply at once.
class _AmbientPictureTuning extends ChangeNotifier {
  _AmbientPictureTuning() {
    _start();
  }

  static const String _name = 'ambient-picture.json';

  /// The outer share of half the side that fades into black.
  double get fade => _fade;
  double _fade = 0.1;

  /// The squircle's corner radius, as a share of half the side.
  double get corner => _corner;
  double _corner = 0.5;

  /// At most this share of the screen's width.
  double get width => _width;
  double _width = 0.6;

  /// The picture's light is multiplied by this, over black.
  double get brightness => _brightness;
  double _brightness = 0.8;

  StreamSubscription<FileSystemEvent>? _watch;
  bool _disposed = false;

  String get _directory {
    final paths = RuntimePaths(environment: Platform.environment);
    return '${paths.configHome}/denial';
  }

  void _start() {
    final directory = Directory(_directory);
    if (directory.existsSync()) {
      _watch = directory.watch().listen((event) {
        // A file renamed into place reports its old name as the path.
        final destination = event is FileSystemMoveEvent
            ? event.destination
            : null;
        if (event.path.endsWith('/$_name') ||
            (destination?.endsWith('/$_name') ?? false)) {
          unawaited(_load());
        }
      });
    }
    unawaited(_load());
  }

  Future<void> _load() async {
    double fade = 0.1;
    double corner = 0.5;
    double width = 0.6;
    double brightness = 0.8;
    try {
      final values = jsonDecode(
        await File('$_directory/$_name').readAsString(),
      );
      if (values is Map<String, Object?>) {
        fade = ((values['fade'] as num?)?.toDouble() ?? fade).clamp(0.0, 1.0);
        corner = ((values['corner'] as num?)?.toDouble() ?? corner).clamp(
          0.0,
          1.0,
        );
        width = ((values['width'] as num?)?.toDouble() ?? width).clamp(
          0.1,
          1.0,
        );
        brightness = ((values['brightness'] as num?)?.toDouble() ?? brightness)
            .clamp(0.0, 1.0);
      }
    } on Object {
      // No file, or half written: the defaults, or the next event.
    }
    if (_disposed ||
        (fade == _fade &&
            corner == _corner &&
            width == _width &&
            brightness == _brightness)) {
      return;
    }
    _fade = fade;
    _corner = corner;
    _width = width;
    _brightness = brightness;
    notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    _watch?.cancel();
    super.dispose();
  }
}

/// The always-on picture: an app's surface (denial-ambient-v1).
class _AmbientPicture extends StatelessWidget {
  const _AmbientPicture({
    required this.size,
    required this.picture,
    required this.fade,
    required this.corner,
    required this.widthShare,
    required this.brightness,
  });

  /// The picture's size in its own pixels.
  final Size size;

  /// Paints the picture over the box it is given, nearest neighbour.
  final Widget picture;
  final double fade;
  final double corner;
  final double widthShare;
  final double brightness;

  @override
  Widget build(BuildContext context) {
    final ratio = MediaQuery.devicePixelRatioOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        if (size.isEmpty) {
          return const SizedBox.shrink();
        }
        final width = constraints.maxWidth * ratio * widthShare;
        final scale = math.max(1, (width / size.width).floor());
        return Center(
          child: BurnInShift(
            child: SizedBox(
              width: size.width * scale / ratio,
              height: size.height * scale / ratio,
              // The edge and the dimming are black painted over the
              // picture, not a mask: an app's surface is drawn apart from
              // the shell's layers, and no mask reaches it. Over black the
              // two look the same.
              child: Stack(
                fit: StackFit.expand,
                children: [
                  picture,
                  CustomPaint(
                    painter: _AmbientEdgePainter(
                      fade: fade,
                      corner: corner,
                      brightness: brightness,
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Black over the picture: all of it outside a squircle, whose edge fades
/// in over `fade` of half the side, and `1 - brightness` of it inside.
class _AmbientEdgePainter extends CustomPainter {
  const _AmbientEdgePainter({
    required this.fade,
    required this.corner,
    required this.brightness,
  });

  final double fade;
  final double corner;
  final double brightness;

  @override
  void paint(Canvas canvas, Size size) {
    final bounds = Offset.zero & size;
    final band = size.shortestSide / 2 * fade;
    canvas.saveLayer(bounds, Paint());
    canvas.drawRect(bounds, Paint()..color = const Color(0xFF000000));
    // A blurred edge spans three sigmas either side of the shape's: set in
    // by half the band, it is clear a band in and fully black at the box.
    final shape = bounds.deflate(band / 2);
    final radius = shape.shortestSide / 2 * corner;
    final hole = Paint()
      ..blendMode = BlendMode.dstOut
      ..color = Color.from(alpha: brightness, red: 0, green: 0, blue: 0);
    if (band > 0) {
      hole.maskFilter = MaskFilter.blur(BlurStyle.normal, band / 6);
    }
    canvas.drawRSuperellipse(
      RSuperellipse.fromRectXY(shape, radius, radius),
      hole,
    );
    canvas.restore();
  }

  @override
  bool shouldRepaint(_AmbientEdgePainter old) =>
      old.fade != fade || old.corner != corner || old.brightness != brightness;
}
