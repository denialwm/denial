import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../theme_engine.dart';

/// The theme engine of the composition, supplied by the shell's assembly.
final shellThemeEngineProvider = Provider<ShellThemeEngine?>(
  (ref) => null,
  dependencies: const [],
);

/// What the theme engine changes now.
final shellLookProvider = Provider<ShellLook>((ref) {
  final engine = ref.watch(shellThemeEngineProvider);
  if (engine == null) return ShellLook.denial;
  try {
    return engine.look(ref);
  } catch (error, stack) {
    _report(error, stack, 'while the theme engine made its look');
    return ShellLook.denial;
  }
}, dependencies: [shellThemeEngineProvider]);

/// The builders that failed. Each stays out until the shell starts again.
final _failedDrawingsProvider = NotifierProvider<_FailedDrawings, Set<Object>>(
  _FailedDrawings.new,
);

class _FailedDrawings extends Notifier<Set<Object>> {
  @override
  Set<Object> build() => const {};

  void add(Object builder) {
    if (!state.contains(builder)) state = {...state, builder};
  }
}

/// Holds [piece] in the shell: draws [original] unless the theme engine draws
/// the piece.
class ShellPieceSlot<F extends Object> extends ConsumerWidget {
  const ShellPieceSlot({
    super.key,
    required this.piece,
    required this.facts,
    required this.original,
  });

  final ShellPiece<F> piece;

  /// What the piece shows now.
  final F facts;

  /// Denial's own drawing.
  final Widget original;

  /// Whether the theme engine draws [piece], for a shell that prepares facts
  /// only an engine needs.
  static bool drawn<F extends Object>(WidgetRef ref, ShellPiece<F> piece) =>
      _drawingOf(ref, piece) != null;

  static ShellPieceBuilder<F>? _drawingOf<F extends Object>(
    WidgetRef ref,
    ShellPiece<F> piece,
  ) {
    final builder = ref.watch(
      shellLookProvider.select((look) => look.of(piece)?.builder),
    );
    if (builder == null) return null;
    final failed = ref.watch(
      _failedDrawingsProvider.select((failed) => failed.contains(builder)),
    );
    return failed ? null : builder;
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final builder = _drawingOf(ref, piece);
    if (builder == null) return original;
    final failed = ref.read(_failedDrawingsProvider.notifier);
    return _Drawing(
      onFailed: () {
        debugPrint("Theme engine: ${piece.id} failed, Denial's own shows.");
        failed.add(builder);
      },
      child: Builder(
        builder: (context) {
          try {
            return builder(
              context,
              ShellPieceContext(
                facts: facts,
                // A failure in Denial's drawing is not the engine's.
                original: _Drawing(onFailed: null, child: original),
              ),
            );
          } catch (error, stack) {
            _report(error, stack, 'while the theme engine drew ${piece.id}');
            return const _FailedDrawing(child: SizedBox.shrink());
          }
        },
      ),
    );
  }
}

/// Marks what a theme engine draws, and inside it Denial's own drawing.
class _Drawing extends InheritedWidget {
  const _Drawing({required this.onFailed, required super.child});

  /// Null inside Denial's own drawing.
  final VoidCallback? onFailed;

  @override
  bool updateShouldNotify(_Drawing oldWidget) => false;
}

/// Stands where a widget failed to build. Inside a theme engine's drawing it
/// puts Denial's back on the next frame; anywhere else it is [child].
class _FailedDrawing extends StatefulWidget {
  const _FailedDrawing({required this.child});

  final Widget child;

  @override
  State<_FailedDrawing> createState() => _FailedDrawingState();
}

class _FailedDrawingState extends State<_FailedDrawing> {
  VoidCallback? _onFailed;

  @override
  void initState() {
    super.initState();
    final onFailed = context
        .getInheritedWidgetOfExactType<_Drawing>()
        ?.onFailed;
    _onFailed = onFailed;
    if (onFailed != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) => onFailed());
    }
  }

  @override
  Widget build(BuildContext context) =>
      _onFailed == null ? widget.child : const SizedBox.shrink();
}

/// Lets a widget that fails inside a theme engine's drawing bring Denial's
/// back. Flutter puts what this makes in place of any widget that fails.
void installShellPieceFallback() {
  final previous = ErrorWidget.builder;
  ErrorWidget.builder = (details) => _FailedDrawing(child: previous(details));
}

void _report(Object error, StackTrace stack, String context) =>
    FlutterError.reportError(
      FlutterErrorDetails(
        exception: error,
        stack: stack,
        library: 'denial theme engine',
        context: ErrorDescription(context),
      ),
    );
