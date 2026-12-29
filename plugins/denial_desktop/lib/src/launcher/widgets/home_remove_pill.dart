import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;
import 'package:denial_flutter_sdk/tokens.dart';

import '../../state/reference_shell_metrics.dart';
import '../home_drag_controller.dart' show HomeDropKind;
import '../home_interactions.dart';

/// "Remove from home", under the status bar while an app from a page moves:
/// dropped on it, the app leaves home and the drawer keeps it. Without a
/// drawer there is no pill.
///
/// The drag controller aims the drop at the rectangle this widget gives it.
class HomeRemovePill extends ConsumerStatefulWidget {
  const HomeRemovePill({super.key});

  @override
  ConsumerState<HomeRemovePill> createState() => _HomeRemovePillState();
}

class _HomeRemovePillState extends ConsumerState<HomeRemovePill>
    with SingleTickerProviderStateMixin {
  static const double _height = 44;

  /// Between the status bar and the pill, which so ends above the middle of
  /// the first row's icons.
  static const double _gap = 4;

  /// Clear of the edges, where a held tile turns the page.
  static const double _sideMargin = 56;

  final _pillKey = GlobalKey();
  late final _shown = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 180)),
  )..addStatusListener(_faded);

  HomeInteractions? _interactions;

  /// Laid out: from the hold on, so the first move already finds it.
  bool _present = false;

  /// Shown, or on its way to be.
  bool _offered = false;

  /// The app is on the pill.
  bool _aimed = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final interactions = HomeInteractionScope.of(context);
    if (!identical(interactions, _interactions)) {
      _detach();
      _interactions = interactions;
      interactions.drag
        ..removePill = _pill
        ..drag.addListener(_dragChanged);
      _dragChanged();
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
    _interactions?.drag
      ?..removePill = null
      ..drag.removeListener(_dragChanged);
  }

  Rect? _pill() {
    final box = _pillKey.currentContext?.findRenderObject();
    return box is RenderBox && box.hasSize
        ? box.localToGlobal(Offset.zero) & box.size
        : null;
  }

  void _dragChanged() {
    final interactions = _interactions!;
    final drag = interactions.drag;
    final current = drag.drag.value;
    final offered = drag.removable;
    final aimed = current?.target?.kind == HomeDropKind.remove;
    final present =
        offered ||
        !_shown.isDismissed ||
        (drag.held && current!.fromPage && interactions.drawerEnabled);
    if (aimed && !_aimed) {
      ref.read(hapticsServiceProvider).tick();
    } else if (aimed && current!.landing != null) {
      ref.read(hapticsServiceProvider).pulse();
    }
    if (offered != _offered) {
      _offered = offered;
      offered ? _shown.forward() : _shown.reverse();
    }
    if (present != _present || aimed != _aimed) {
      setState(() {
        _present = present;
        _aimed = aimed;
      });
    }
  }

  void _faded(AnimationStatus status) {
    if (status == AnimationStatus.dismissed) _dragChanged();
  }

  @override
  Widget build(BuildContext context) {
    if (!_present) return const SizedBox.shrink();
    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final accent = theme.accentPalette;
    final foreground = _aimed ? accent.onPrimary : colors.panelText;
    return IgnorePointer(
      child: Align(
        alignment: Alignment.topCenter,
        child: Padding(
          padding: EdgeInsets.fromLTRB(
            _sideMargin,
            MediaQuery.paddingOf(context).top +
                ReferenceShellMetrics.statusBarHeight +
                _gap,
            _sideMargin,
            0,
          ),
          child: FadeTransition(
            key: _pillKey,
            opacity: _shown,
            child: AnimatedContainer(
              duration: Motion.scaled(const Duration(milliseconds: 120)),
              height: _height,
              padding: const EdgeInsets.symmetric(horizontal: 18),
              decoration: BoxDecoration(
                color: _aimed
                    ? accent.primary
                    : colors.surfaceContainerHighest.withValues(alpha: 0.94),
                borderRadius: theme.borderRadius(_height / 2),
                border: Border.all(
                  color: _aimed ? accent.primary : colors.hairline,
                ),
                boxShadow: const [
                  BoxShadow(color: ShellMediaColors.shadow, blurRadius: 12),
                ],
              ),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(
                    Icons.remove_circle_outline_rounded,
                    size: 20,
                    color: foreground,
                  ),
                  const SizedBox(width: 8),
                  Flexible(
                    child: Text(
                      context.l10n.homeAppMenuRemoveFromHome,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: ShellText.base.copyWith(
                        color: foreground,
                        fontSize: 15,
                        height: 1.2,
                        fontWeight: FontWeight.w600,
                      ),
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
