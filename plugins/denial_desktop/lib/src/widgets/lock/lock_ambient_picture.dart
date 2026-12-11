part of 'lock_screen_layer.dart';

/// A picture shown in the middle of the always-on display, for trying out
/// what an app could draw there: `$XDG_CONFIG_HOME/denial/ambient-picture.png`
/// (`~/.config` when unset).
///
/// While the file exists the always-on look is the clock on black, with the
/// picture above it, scaled by the largest whole number that keeps it within
/// [_widthShare] of the screen, nearest neighbour, its edge faded into the
/// black, moving with the burn-in shift. Writing a new file (to a temporary
/// name, then renaming it over this one) shows it at once on a dark screen:
/// deniald lights the output for that one frame instead of waiting for the
/// next minute.
class _AmbientPictureFile extends ChangeNotifier {
  _AmbientPictureFile() {
    _start();
  }

  static const String _name = 'ambient-picture.png';

  ui.Image? get image => _image;
  ui.Image? _image;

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
        if (event.path.endsWith('/$_name') ||
            (destination?.endsWith('/$_name') ?? false)) {
          unawaited(_load());
        }
      });
    }
    unawaited(_load());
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

/// At most this share of the screen's width.
const double _widthShare = 0.6;

/// The outer share of the radius that fades into black.
const double _edgeFade = 0.2;

class _AmbientPicture extends StatelessWidget {
  const _AmbientPicture({required this.image});

  final ui.Image image;

  @override
  Widget build(BuildContext context) {
    final ratio = MediaQuery.devicePixelRatioOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth * ratio * _widthShare;
        final scale = math.max(1, (width / image.width).floor());
        return Center(
          child: BurnInShift(
            child: ShaderMask(
              blendMode: BlendMode.dstIn,
              shaderCallback: (bounds) => const RadialGradient(
                colors: [
                  Color(0xFFFFFFFF),
                  Color(0xFFFFFFFF),
                  Color(0x00FFFFFF),
                ],
                stops: [0.0, 1.0 - _edgeFade, 1.0],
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
