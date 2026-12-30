import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart' show SelectedListenable;

import 'home_grid_geometry.dart';
import 'home_interactions.dart';
import 'widgets/home_empty_state.dart';
import 'widgets/home_grid_page.dart';
import 'widgets/home_undo_pill.dart';
import 'widgets/page_dots.dart';

/// The paged home grid and its page dots.
class HomePager extends StatefulWidget {
  const HomePager({
    super.key,
    required this.slots,
    required this.hasError,
    required this.pages,
    required this.sharedBottomRow,
    required this.iconsPerRow,
    required this.controller,
    required this.viewportKey,
    required this.onLayout,
    required this.onPageChanged,
    this.onScrollStateChanged,
  });

  /// Null while the grid loads.
  final List<HomeGridItem?>? slots;
  final bool hasError;

  /// Pages the user made: [HomeGridLayout.pageCount].
  final int pages;

  /// The first page's bottom row stays put while the pages move.
  final bool sharedBottomRow;
  final HomeIconsPerRow iconsPerRow;
  final PageController controller;

  /// Marks the grid viewport, whose coordinates [HomeGridGeometry] uses.
  final GlobalKey viewportKey;
  final ValueChanged<HomeGridGeometry> onLayout;
  final ValueChanged<int> onPageChanged;

  /// Reports `(scrolling, userDrag)` whenever the pager starts or settles.
  final void Function(bool scrolling, bool userDrag)? onScrollStateChanged;

  static const double inset = 22;
  static const double dotsReservedHeight = 7;

  /// Icon and label of a phone tile; rows below a taller cell show no more.
  static const double _rowVisualHeight = 126;

  /// Between the Undo pill and the page dots below it.
  static const double _undoGap = 8;

  @override
  State<HomePager> createState() => _HomePagerState();
}

typedef _PagerMode = ({bool locked, bool extraPage});

class _HomePagerState extends State<HomePager> {
  HomeInteractions? _interactions;
  SelectedListenable<_PagerMode>? _mode;

  /// Built pages, reused while slots and geometry hold: locking the pager
  /// for a drag must not rebuild every tile on its pages.
  final _pages = <int, Widget>{};
  List<HomeGridItem?>? _pagesSlots;
  HomeGridGeometry? _pagesGeometry;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final interactions = HomeInteractionScope.of(context);
    if (identical(interactions, _interactions)) return;
    _interactions = interactions;
    _mode?.dispose();
    // A held tile or widget frame owns the finger: the pager stays put, and
    // a drag gets an empty page past the last to drop onto.
    _mode = SelectedListenable<_PagerMode>(
      Listenable.merge([interactions.drag.drag, interactions.resize.target]),
      () => (
        locked: interactions.drag.active || interactions.resize.active,
        extraPage: interactions.drag.engaged,
      ),
    );
  }

  @override
  void dispose() {
    _mode?.dispose();
    super.dispose();
  }

  Widget _page(int page, List<HomeGridItem?> slots, HomeGridGeometry geometry) {
    if (!identical(slots, _pagesSlots) || geometry != _pagesGeometry) {
      _pages.clear();
      _pagesSlots = slots;
      _pagesGeometry = geometry;
    }
    return _pages[page] ??= _KeptAlivePage(
      child: RepaintBoundary(
        child: HomeGridPage(slots: slots, page: page, geometry: geometry),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final geometry = HomeGridGeometry.forViewport(
          constraints.biggest,
          inset: HomePager.inset,
          rowGap: HomePager.dotsReservedHeight,
          sharedBottomRow: widget.sharedBottomRow,
          iconsPerRow: widget.iconsPerRow,
        );
        HomeGridLayout.columns = geometry.columns;
        HomeGridLayout.rows = geometry.rows;
        HomeGridLayout.sharedBottomRow = geometry.sharedBottomRow;
        widget.onLayout(geometry);

        final slots = widget.slots;
        final rowVisualHeight = geometry.tileSize.height.clamp(
          0.0,
          HomePager._rowVisualHeight,
        );
        // Between the rows above and the bottom row, which sits at the
        // bottom of the screen.
        final upperBottom =
            (geometry.upperRows - 1) * geometry.stepY + rowVisualHeight;
        final dotsTop = geometry.rows < 2
            ? upperBottom
            : (upperBottom +
                      geometry.bottomRowTop -
                      HomePager.dotsReservedHeight) /
                  2;

        final pageCount = slots == null
            ? 0
            : HomeGridLayout.pageCount(slots, geometry.pageSize, widget.pages);
        final Widget content;
        if (slots == null) {
          content = HomeEmptyState(
            label: widget.hasError
                ? context.l10n.commonError
                : context.l10n.commonLoading,
          );
        } else {
          final pager = NotificationListener<ScrollNotification>(
            onNotification: (notification) {
              if (notification is ScrollStartNotification) {
                widget.onScrollStateChanged?.call(
                  true,
                  notification.dragDetails != null,
                );
              } else if (notification is ScrollEndNotification) {
                widget.onScrollStateChanged?.call(false, false);
              }
              return false;
            },
            child: ValueListenableBuilder<_PagerMode>(
              valueListenable: _mode!,
              builder: (context, mode, _) => PageView.builder(
                controller: widget.controller,
                // As wide as the screen; what comes in from above or below
                // it is not cut off.
                clipBehavior: Clip.none,
                physics: mode.locked
                    ? const NeverScrollableScrollPhysics()
                    : null,
                // Keep the neighbors built, and every visited page alive: a
                // swipe would otherwise build its incoming page's tiles, and
                // re-decode their vector icons, on its first frame.
                allowImplicitScrolling: true,
                itemCount: pageCount + (mode.extraPage ? 1 : 0),
                onPageChanged: widget.onPageChanged,
                itemBuilder: (context, page) => _page(page, slots, geometry),
              ),
            ),
          );
          content = geometry.sharedBottomRow
              ? Stack(
                  fit: StackFit.expand,
                  children: [
                    pager,
                    RepaintBoundary(
                      child: HomeGridPage(
                        slots: slots,
                        page: 0,
                        geometry: geometry,
                        bottomRow: true,
                      ),
                    ),
                  ],
                )
              : pager;
        }

        return Stack(
          children: [
            Align(
              alignment: Alignment.topCenter,
              child: SizedBox(
                key: widget.viewportKey,
                width: double.infinity,
                height: geometry.height,
                child: content,
              ),
            ),
            if (slots != null)
              Positioned(
                top: dotsTop,
                left: 0,
                right: 0,
                child: _HomePageDots(count: pageCount),
              ),
            if (slots != null)
              Positioned(
                left: 0,
                right: 0,
                bottom: constraints.maxHeight - dotsTop + HomePager._undoGap,
                child: const HomeUndoPill(),
              ),
          ],
        );
      },
    );
  }
}

class _HomePageDots extends ConsumerWidget {
  const _HomePageDots({required this.count});

  final int count;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final page = ref.watch(
      homeGridControllerProvider.select(
        (value) => value.asData?.value.page ?? 0,
      ),
    );
    return PageDots(count: count, active: page.clamp(0, count - 1));
  }
}

class _KeptAlivePage extends StatefulWidget {
  const _KeptAlivePage({required this.child});

  final Widget child;

  @override
  State<_KeptAlivePage> createState() => _KeptAlivePageState();
}

class _KeptAlivePageState extends State<_KeptAlivePage>
    with AutomaticKeepAliveClientMixin {
  @override
  bool get wantKeepAlive => true;

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return widget.child;
  }
}
