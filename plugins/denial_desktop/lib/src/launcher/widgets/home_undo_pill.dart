import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../home_interactions.dart';

/// "Undo", above the page dots for a few seconds after an app left home: a
/// tap puts the app back where it was. Only the pill itself takes presses,
/// and as long as it is seen: none falls through to the app beneath.
class HomeUndoPill extends StatefulWidget {
  const HomeUndoPill({super.key});

  @override
  State<HomeUndoPill> createState() => _HomeUndoPillState();
}

class _HomeUndoPillState extends State<HomeUndoPill>
    with SingleTickerProviderStateMixin {
  static const double _height = 44;

  final _pillKey = GlobalKey();
  late final _shown = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 180)),
  )..addStatusListener(_faded);

  HomeInteractions? _interactions;

  /// Shown, or on its way to be.
  bool _offered = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final interactions = HomeInteractionScope.of(context);
    if (!identical(interactions, _interactions)) {
      _detach();
      _interactions = interactions;
      interactions.undo
        ..pill = _pill
        ..offer.addListener(_offerChanged);
      _offerChanged();
    }
    // Home hidden under an app: a pill on its way out is gone now, not
    // when home shows again.
    if (!_offered && !TickerMode.valuesOf(context).enabled) _shown.value = 0;
  }

  @override
  void dispose() {
    _detach();
    _shown.dispose();
    super.dispose();
  }

  void _detach() {
    _interactions?.undo
      ?..pill = null
      ..offer.removeListener(_offerChanged);
  }

  Rect? _pill() {
    final box = _pillKey.currentContext?.findRenderObject();
    return box is RenderBox && box.hasSize
        ? box.localToGlobal(Offset.zero) & box.size
        : null;
  }

  void _offerChanged() {
    final offered = _interactions!.undo.offer.value != null;
    if (offered == _offered) return;
    setState(() => _offered = offered);
    offered ? _shown.forward() : _shown.reverse();
  }

  void _faded(AnimationStatus status) {
    if (status == AnimationStatus.dismissed) setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    if (!_offered && _shown.isDismissed) return const SizedBox.shrink();
    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final label = context.l10n.homeUndoRemove;
    return Center(
      heightFactor: 1,
      child: Semantics(
        button: true,
        label: label,
        excludeSemantics: true,
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: _interactions!.undoRemoval,
          child: FadeTransition(
            key: _pillKey,
            opacity: _shown,
            child: Container(
              height: _height,
              padding: const EdgeInsets.symmetric(horizontal: 18),
              decoration: BoxDecoration(
                color: colors.surfaceContainerHighest.withValues(alpha: 0.94),
                borderRadius: theme.borderRadius(_height / 2),
                border: Border.all(color: colors.hairline),
                boxShadow: const [
                  BoxShadow(color: ShellMediaColors.shadow, blurRadius: 12),
                ],
              ),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(Icons.undo_rounded, size: 20, color: colors.panelText),
                  const SizedBox(width: 8),
                  Text(
                    label,
                    style: ShellText.base.copyWith(
                      color: colors.panelText,
                      fontSize: 15,
                      height: 1.2,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
