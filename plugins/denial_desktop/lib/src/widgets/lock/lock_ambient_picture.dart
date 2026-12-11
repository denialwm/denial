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
/// `{"fade": 0.08, "width": 0.6}`, the faded share of the radius and the
/// largest share of the screen's width. Edits apply at once too.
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
      }
    } on Object {
      // No file, or half written: the defaults, or the next event.
    }
    if (_disposed || (fade == _fade && width == _width)) {
      return;
    }
    _fade = fade;
    _width = width;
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

class _AmbientPicture extends StatelessWidget {
  const _AmbientPicture({
    required this.image,
    required this.fade,
    required this.widthShare,
  });

  final ui.Image image;
  final double fade;
  final double widthShare;

  @override
  Widget build(BuildContext context) {
    final ratio = MediaQuery.devicePixelRatioOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth * ratio * widthShare;
        final scale = math.max(1, (width / image.width).floor());
        return Center(
          child: BurnInShift(
            child: ShaderMask(
              blendMode: BlendMode.dstIn,
              shaderCallback: (bounds) => RadialGradient(
                colors: const [
                  Color(0xFFFFFFFF),
                  Color(0xFFFFFFFF),
                  Color(0x00FFFFFF),
                ],
                stops: [0.0, 1.0 - fade, 1.0],
              ).createShader(bounds),
              child: RawImage(
                image: image,
                width: image.width * scale / ratio,
                height: image.height * scale / ratio,
                fit: BoxFit.fill,
                filterQuality: FilterQuality.none,
              ),
            ),
          ),
        );
      },
    );
  }
}
