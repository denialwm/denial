part of 'lock_screen_layer.dart';

/// A picture shown in the middle of the always-on display, for trying out
/// what an app could draw there: `$XDG_CONFIG_HOME/denial/ambient-picture.png`
/// (`~/.config` when unset).
///
/// While the file exists the always-on look is the clock on black, with the
/// picture above it, scaled by the largest whole number that keeps it within
/// a share of the screen's width, nearest neighbour, its edge faded into the
/// black, moving with the burn-in shift. Writing a new file (to a temporary
/// name, then renaming it over this one) shows it at once on a dark screen:
/// deniald lights the output for that one frame instead of waiting for the
/// next minute.
///
/// `ambient-picture.json` beside it, if there, tunes the look:
/// `{"fade": 0.08, "width": 0.6, "brightness": 0.8}`: the faded share of
/// the radius, the largest share of the screen's width, and how much of the
/// picture's light reaches the screen. Edits apply at once too.
class _AmbientPictureFile extends ChangeNotifier {
  _AmbientPictureFile() {
    _start();
  }

  static const String _name = 'ambient-picture.png';
  static const String _tuning = 'ambient-picture.json';

  ui.Image? get image => _image;
  ui.Image? _image;

  /// The outer share of the radius that fades into black.
  double get fade => _fade;
  double _fade = 0.08;

  /// At most this share of the screen's width.
  double get width => _width;
  double _width = 0.6;

  /// The picture's light is multiplied by this, over black.
  double get brightness => _brightness;
  double _brightness = 0.8;

  StreamSubscription<FileSystemEvent>? _watch;
  bool _disposed = false;
  int _generation = 0;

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
        bool named(String name) =>
            event.path.endsWith('/$name') ||
            (destination?.endsWith('/$name') ?? false);
        if (named(_name)) {
          unawaited(_load());
        }
        if (named(_tuning)) {
          unawaited(_loadTuning());
        }
      });
    }
    unawaited(_load());
    unawaited(_loadTuning());
  }

  Future<void> _loadTuning() async {
    double fade = 0.08;
    double width = 0.6;
    double brightness = 0.8;
    try {
      final values = jsonDecode(
        await File('$_directory/$_tuning').readAsString(),
      );
      if (values is Map<String, Object?>) {
        fade = ((values['fade'] as num?)?.toDouble() ?? fade).clamp(0.0, 1.0);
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
        (fade == _fade && width == _width && brightness == _brightness)) {
      return;
    }
    _fade = fade;
    _width = width;
    _brightness = brightness;
    notifyListeners();
  }

  Future<void> _load() async {
    final generation = ++_generation;
    final file = File('$_directory/$_name');
    ui.Image? image;
    try {
      final bytes = await file.readAsBytes();
      final codec = await ui.instantiateImageCodec(bytes);
      image = (await codec.getNextFrame()).image;
      codec.dispose();
    } on Object {
      // Half written: the next event brings the rest. Gone: no picture.
      if (await file.exists()) {
        return;
      }
      image = null;
    }
    if (_disposed || generation != _generation) {
      image?.dispose();
      return;
    }
    if (image == null && _image == null) {
      return;
    }
    _image?.dispose();
    _image = image;
    notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    _watch?.cancel();
    _image?.dispose();
    _image = null;
    super.dispose();
  }
}

/// The always-on picture: an app's surface (denial-ambient-v1) or the file
/// being tried out, drawn the same way.
class _AmbientPicture extends StatelessWidget {
  const _AmbientPicture({
    required this.size,
    required this.picture,
    required this.fade,
    required this.widthShare,
    required this.brightness,
  });

  /// The picture's size in its own pixels.
  final Size size;

  /// Paints the picture over the box it is given, nearest neighbour.
  final Widget picture;
  final double fade;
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
            // One mask does both the edge and the dimming: over black,
            // less alpha is less light.
            child: ShaderMask(
              blendMode: BlendMode.dstIn,
              shaderCallback: (bounds) => RadialGradient(
                colors: [
                  Color.from(alpha: brightness, red: 1, green: 1, blue: 1),
                  Color.from(alpha: brightness, red: 1, green: 1, blue: 1),
                  const Color(0x00FFFFFF),
                ],
                stops: [0.0, 1.0 - fade, 1.0],
              ).createShader(bounds),
              child: SizedBox(
                width: size.width * scale / ratio,
                height: size.height * scale / ratio,
                child: picture,
              ),
            ),
          ),
        );
      },
    );
  }
}
