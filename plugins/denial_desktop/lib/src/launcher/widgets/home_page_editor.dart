import 'dart:async';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../home_grid_geometry.dart';
import 'home_grid_page.dart';

/// Home's pages as cards, above its menu: a tap goes to a page, the round
/// button over a card removes it, the last card adds one.
class HomePageEditor extends StatefulWidget {
  const HomePageEditor({
    super.key,
    required this.slots,
    required this.geometry,
    required this.pageCount,
    required this.page,
    required this.onOpenPage,
    required this.onAddPage,
    required this.onRemovePage,
    required this.onDone,
  });

  final List<HomeGridItem?> slots;
  final HomeGridGeometry geometry;
  final int pageCount;
  final int page;
  final ValueChanged<int> onOpenPage;
  final VoidCallback onAddPage;
  final ValueChanged<int> onRemovePage;

  /// A tap beside the cards.
  final VoidCallback onDone;

  @override
  State<HomePageEditor> createState() => _HomePageEditorState();
}

class _HomePageEditorState extends State<HomePageEditor> {
  static const double _side = 32;
  static const double _gap = 20;
  static const double _tallest = 620;
  static const double _addWidth = 136;

  ScrollController? _scroll;
  double _viewport = 0;
  double _cardWidth = 0;

  /// Where the cards scroll to have that of [page] in the middle.
  double _offsetOf(int page) {
    final content =
        _side * 2 +
        widget.pageCount * (_cardWidth + _gap) +
        math.min(_addWidth, _cardWidth);
    return (_side + page * (_cardWidth + _gap) + _cardWidth / 2 - _viewport / 2)
        .clamp(0.0, math.max(0.0, content - _viewport))
        .toDouble();
  }

  @override
  void didUpdateWidget(covariant HomePageEditor oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.pageCount > oldWidget.pageCount) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        final scroll = _scroll;
        if (!mounted || scroll == null || !scroll.hasClients) return;
        unawaited(
          scroll.animateTo(
            _offsetOf(widget.pageCount - 1),
            duration: Motion.scaled(const Duration(milliseconds: 320)),
            curve: Curves.easeOutCubic,
          ),
        );
      });
    }
  }

  @override
  void dispose() {
    _scroll?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final geometry = widget.geometry;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      excludeFromSemantics: true,
      onTap: widget.onDone,
      child: LayoutBuilder(
        builder: (context, constraints) {
          // Cards keep the grid's shape.
          final height = (constraints.maxHeight - _HomePageCard.overhang - 32)
              .clamp(0.0, _tallest)
              .toDouble();
          _cardWidth = height * geometry.width / geometry.pageHeight;
          _viewport = constraints.maxWidth;
          _scroll ??= ScrollController(
            initialScrollOffset: _offsetOf(widget.page),
          );
          return Center(
            child: SizedBox(
              height: height + _HomePageCard.overhang,
              child: ListView(
                controller: _scroll,
                scrollDirection: Axis.horizontal,
                shrinkWrap: true,
                padding: const EdgeInsets.symmetric(horizontal: _side),
                children: [
                  for (var index = 0; index < widget.pageCount; index++) ...[
                    _HomePageCard(
                      key: ValueKey('home-page-$index'),
                      size: Size(_cardWidth, height),
                      current: index == widget.page,
                      onTap: () => widget.onOpenPage(index),
                      onRemove: widget.pageCount > 1
                          ? () => widget.onRemovePage(index)
                          : null,
                      child: _PageThumbnail(
                        slots: widget.slots,
                        geometry: geometry,
                        page: index,
                      ),
                    ),
                    const SizedBox(width: _gap),
                  ],
                  _HomePageCard(
                    size: Size(math.min(_addWidth, _cardWidth), height),
                    onTap: widget.onAddPage,
                    child: const _AddPage(),
                  ),
                ],
              ),
            ),
          );
        },
      ),
    );
  }
}

class _AddPage extends StatelessWidget {
  const _AddPage();

  @override
  Widget build(BuildContext context) => Center(
    child: Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        const Icon(
          Icons.add_rounded,
          size: 40,
          color: ShellMediaColors.lightForeground,
        ),
        const SizedBox(height: 8),
        Text(
          context.l10n.homeEditorAddPage,
          textAlign: TextAlign.center,
          style: ShellText.base.copyWith(
            color: ShellMediaColors.lightForeground,
            fontSize: 16,
            fontWeight: FontWeight.w600,
          ),
        ),
      ],
    ),
  );
}

/// A page's own items as home shows them.
class _PageThumbnail extends StatelessWidget {
  const _PageThumbnail({
    required this.slots,
    required this.geometry,
    required this.page,
  });

  final List<HomeGridItem?> slots;
  final HomeGridGeometry geometry;
  final int page;

  @override
  Widget build(BuildContext context) {
    return IgnorePointer(
      child: FittedBox(
        child: SizedBox(
          width: geometry.width,
          height: geometry.pageHeight,
          child: HomeGridPage(
            slots: slots,
            page: page,
            geometry: geometry,
            isThumbnail: true,
          ),
        ),
      ),
    );
  }
}

class _HomePageCard extends StatelessWidget {
  const _HomePageCard({
    super.key,
    required this.size,
    required this.onTap,
    required this.child,
    this.current = false,
    this.onRemove,
  });

  /// Room above a card for its remove button.
  static const double overhang = _removeSize / 2;
  static const double _removeSize = 44;

  final Size size;
  final bool current;
  final VoidCallback onTap;
  final VoidCallback? onRemove;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final onRemove = this.onRemove;
    return SizedBox(
      width: size.width,
      height: size.height + overhang,
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          Positioned(
            left: 0,
            right: 0,
            top: overhang,
            height: size.height,
            child: Semantics(
              button: true,
              selected: current,
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: onTap,
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    color: ShellMediaColors.lightForeground.withValues(
                      alpha: 0.12,
                    ),
                    borderRadius: theme.borderRadius(28),
                    border: current
                        ? Border.all(
                            color: theme.accentPalette.primary,
                            width: 3,
                          )
                        : null,
                  ),
                  child: Padding(
                    padding: const EdgeInsets.all(12),
                    child: child,
                  ),
                ),
              ),
            ),
          ),
          if (onRemove != null)
            Positioned(
              top: 0,
              left: (size.width - _removeSize) / 2,
              child: Semantics(
                button: true,
                label: context.l10n.homeEditorRemovePage,
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: onRemove,
                  child: const DecoratedBox(
                    decoration: BoxDecoration(
                      color: ShellMediaColors.lightForeground,
                      shape: BoxShape.circle,
                    ),
                    child: SizedBox.square(
                      dimension: _removeSize,
                      child: Icon(
                        Icons.remove_rounded,
                        size: 26,
                        color: ShellMediaColors.darkSurface,
                      ),
                    ),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}
