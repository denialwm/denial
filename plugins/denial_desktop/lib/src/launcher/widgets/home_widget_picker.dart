import 'dart:async';
import 'dart:io';
import 'dart:isolate';
import 'dart:math' as math;

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../home_grid_geometry.dart';
import 'home_sheet.dart';
import 'home_tiles.dart';

/// The widgets that can go on home, drawn as they will be there: the shell's
/// clocks, then those of each app. The apps' icons, above the list or beside
/// it on a wide screen, scroll to their widgets.
class HomeWidgetPicker extends ConsumerStatefulWidget {
  const HomeWidgetPicker({
    super.key,
    required this.geometry,
    required this.onSelect,
    required this.onSelectClock,
  });

  final HomeGridGeometry geometry;
  final ValueChanged<WidgetCatalogEntry> onSelect;
  final ValueChanged<HomeClockFace> onSelectClock;

  @override
  ConsumerState<HomeWidgetPicker> createState() => _HomeWidgetPickerState();
}

class _HomeWidgetPickerState extends ConsumerState<HomeWidgetPicker> {
  /// The sheet's share of the screen's height.
  static const double _heightFactor = 0.9;

  /// From this width on, the apps are beside the list.
  static const double _railFrom = 900;
  static const double _railWidth = 232;
  static const double _widest = 1160;
  static const double _side = 22;

  /// The section at the top of the list.
  final _section = ValueNotifier(0);

  /// The list goes to a tapped section, which stays the marked one until a
  /// finger scrolls the list.
  bool _going = false;
  ScrollController? _scroll;
  _PickerLayout? _layout;

  @override
  void initState() {
    super.initState();
    // Cheap mtime check on picker open so newly installed widgets appear
    // without re-parsing unchanged manifests.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      unawaited(ref.read(widgetCatalogProvider.notifier).reload(force: false));
    });
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final scroll = HomeSheetScope.of(context).scroll;
    if (identical(scroll, _scroll)) return;
    _scroll?.removeListener(_scrolled);
    _scroll = scroll..addListener(_scrolled);
  }

  @override
  void dispose() {
    _scroll?.removeListener(_scrolled);
    _section.dispose();
    super.dispose();
  }

  void _scrolled() {
    final layout = _layout;
    final scroll = _scroll;
    if (_going || layout == null || scroll == null || !scroll.hasClients) {
      return;
    }
    final position = scroll.position;
    _section.value =
        position.maxScrollExtent > 0 &&
            position.pixels >= position.maxScrollExtent - 1
        ? layout.sections.length - 1
        : layout.sectionAt(position.pixels);
  }

  void _goTo(int section) {
    final layout = _layout;
    final scroll = _scroll;
    if (layout == null || scroll == null || !scroll.hasClients) return;
    _going = true;
    _section.value = section;
    final target = math.min(
      layout.offsetOf(section),
      scroll.position.maxScrollExtent,
    );
    if (MediaQuery.disableAnimationsOf(context)) {
      scroll.jumpTo(target);
    } else {
      unawaited(
        scroll.animateTo(
          target,
          duration: Motion.scaled(const Duration(milliseconds: 360)),
          curve: Curves.easeOutCubic,
        ),
      );
    }
  }

  List<_Section> _sections(AppLocalizations l10n) {
    final catalog = ref.watch(widgetCatalogProvider).asData?.value;
    final apps = <String, List<WidgetCatalogEntry>>{};
    final stopped = <WidgetProviderDescriptor>[];
    for (final provider
        in catalog?.snapshot.providers ?? const <WidgetProviderDescriptor>[]) {
      final offered = [
        for (final entry in provider.widgets)
          if (entry.inPicker) entry,
      ];
      if (offered.isEmpty && provider.launch != null) stopped.add(provider);
      for (final entry in offered) {
        (apps[entry.appName] ??= []).add(entry);
      }
    }
    final names = apps.keys.toList()
      ..sort((a, b) => a.toLowerCase().compareTo(b.toLowerCase()));
    return [
      _Section(
        name: l10n.homeClocks,
        choices: [
          for (final face in HomeClockFace.values)
            _clock(l10n, face, () => widget.onSelectClock(face)),
        ],
      ),
      for (final name in names)
        _Section(
          name: name,
          iconPath: apps[name]!
              .map((entry) => entry.iconPath)
              .whereType<String>()
              .firstOrNull,
          choices: [
            for (final entry in apps[name]!)
              _app(
                entry,
                revision: catalog?.previewRevisions[entry.catalogKey] ?? 0,
                failed:
                    catalog?.failedPreviews.contains(entry.catalogKey) ?? false,
              ),
          ],
        ),
      for (final provider in stopped)
        _Section(name: provider.providerId, stopped: provider),
    ];
  }

  _Choice _clock(
    AppLocalizations l10n,
    HomeClockFace face,
    VoidCallback onTap,
  ) {
    final geometry = widget.geometry;
    final (label, detail) = switch (face) {
      HomeClockFace.classic => (
        l10n.homeClockClassic,
        l10n.homeClockClassicDetail,
      ),
      HomeClockFace.glance => (
        l10n.homeClockGlance,
        l10n.homeClockGlanceDetail,
      ),
      HomeClockFace.today => (l10n.homeClockToday, l10n.homeClockTodayDetail),
      HomeClockFace.dial => (l10n.homeClockDial, l10n.homeClockDialDetail),
      HomeClockFace.stack => (l10n.homeClockStack, l10n.homeClockStackDetail),
      HomeClockFace.sky => (l10n.homeClockSky, l10n.homeClockSkyDetail),
    };
    // Placed as home would place it.
    final item = HomeGridLayout.fitItem(
      HomeGridItem.clock(
        face: face,
        colSpan: face.colSpanIn(geometry.tileSize.width, geometry.gap),
        rowSpan: face.rowSpan,
      ),
      pageSize: geometry.pageSize,
    );
    return _Choice(
      key: ValueKey(face),
      label: label,
      detail: detail,
      colSpan: item.colSpan,
      rowSpan: item.rowSpan,
      size: _sizeOf(item.colSpan, item.rowSpan),
      preview: HomeClock(face: face),
      onTap: onTap,
    );
  }

  _Choice _app(
    WidgetCatalogEntry entry, {
    required int revision,
    required bool failed,
  }) {
    final geometry = widget.geometry;
    final spans = computeWidgetSpanMetrics(
      entry,
      tileSize: geometry.tileSize,
      gap: geometry.gap,
      columns: geometry.columns,
      upperRows: geometry.upperRows,
    );
    final size = _sizeOf(spans.defaultColSpan, spans.defaultRowSpan);
    return _Choice(
      key: ValueKey(entry.catalogKey),
      label: entry.label,
      detail: entry.description,
      colSpan: spans.defaultColSpan,
      rowSpan: spans.defaultRowSpan,
      size: size,
      preview: _AppWidgetPreview(
        entry: entry,
        size: size,
        revision: revision,
        failed: failed,
      ),
      onTap: () => widget.onSelect(entry),
    );
  }

  Size _sizeOf(int colSpan, int rowSpan) =>
      widget.geometry.rectAt(0, colSpan: colSpan, rowSpan: rowSpan).size;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final sheet = HomeSheetScope.of(context);
    final text = MediaQuery.textScalerOf(context);
    final screen = MediaQuery.sizeOf(context);
    final sections = _sections(l10n);
    final rail = screen.width >= _railFrom;
    // One section needs no way to the others.
    final several = sections.length > 1;
    final width =
        math.min(_widest, screen.width) -
        _side * 2 -
        (rail && several ? _railWidth + _side : 0);
    final layout = _layout = _PickerLayout(
      sections: sections,
      width: width,
      scale: math.min(
        1,
        width / (widget.geometry.width - widget.geometry.inset * 2),
      ),
      text: text,
    );
    if (_section.value >= sections.length) _section.value = 0;
    final list = Listener(
      onPointerDown: (_) => _going = false,
      child: ListView.builder(
        controller: sheet.scroll,
        physics: sheet.physics,
        padding: const EdgeInsets.fromLTRB(
          _side,
          0,
          _side,
          HomeSheetScope.endClearance,
        ),
        itemCount: layout.lines.length,
        itemExtentBuilder: (index, _) =>
            index < layout.lines.length ? layout.lines[index].extent : null,
        itemBuilder: (context, index) => layout.lines[index].build(layout),
      ),
    );
    final picker = _SectionPicker(
      sections: sections,
      current: _section,
      onSelected: _goTo,
      axis: rail ? Axis.vertical : Axis.horizontal,
      inset: _side,
    );
    return LayoutBuilder(
      builder: (context, constraints) => SizedBox(
        height: math.min(constraints.maxHeight, screen.height * _heightFactor),
        child: Center(
          child: SizedBox(
            width: math.min(_widest, screen.width),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                _Header(
                  title: l10n.homeWidgetPickerTitle,
                  inset: _side,
                  onRefresh: () =>
                      ref.read(homeWidgetsControllerProvider).refreshCatalog(),
                ),
                if (several && !rail) picker,
                _ScrolledLine(scroll: sheet.scroll, inset: _side),
                Expanded(
                  child: rail && several
                      ? Row(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            const SizedBox(width: _side),
                            SizedBox(width: _railWidth, child: picker),
                            Expanded(child: list),
                          ],
                        )
                      : list,
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

// What is offered -------------------------------------------------------------

/// The widgets of one app; the shell's clocks without an [iconPath] and with
/// no [stopped] provider.
class _Section {
  const _Section({
    required this.name,
    this.iconPath,
    this.choices = const [],
    this.stopped,
  });

  final String name;
  final String? iconPath;
  final List<_Choice> choices;

  /// The provider to start before it offers anything.
  final WidgetProviderDescriptor? stopped;
}

/// A widget to pick.
class _Choice {
  const _Choice({
    required this.key,
    required this.label,
    required this.detail,
    required this.colSpan,
    required this.rowSpan,
    required this.size,
    required this.preview,
    required this.onTap,
  });

  final Key key;
  final String label;
  final String detail;
  final int colSpan;
  final int rowSpan;

  /// The size it has on home, and its [preview].
  final Size size;
  final Widget preview;
  final VoidCallback onTap;
}

// Laying it out ---------------------------------------------------------------

/// Where everything is in the list. Its lines know their height, so a section
/// is found without building those above it.
class _PickerLayout {
  _PickerLayout({
    required this.sections,
    required double width,
    required double scale,
    required TextScaler text,
  }) : captionHeight =
           _captionGap +
           (text.scale(_nameSize) * _lineHeight).ceilToDouble() +
           (text.scale(_spanSize) * _lineHeight).ceilToDouble() +
           2 {
    final headerHeight = math.max(
      72.0,
      (text.scale(_Heading.fontSize) * _lineHeight).ceilToDouble() + 40,
    );
    var offset = 0.0;
    void add(_Line line) {
      lines.add(line);
      offset += line.extent;
    }

    for (final section in sections) {
      _offsets.add(offset);
      if (section.stopped case final provider?) {
        add(_StoppedLine(provider, 96));
        continue;
      }
      add(_HeadingLine(section, headerHeight));
      for (final row in _pack(section.choices, width, scale)) {
        final tallest = row.map((cell) => cell.preview.height).reduce(math.max);
        add(_ChoiceLine(row, tallest, tallest + captionHeight + _rowGap));
      }
    }
  }

  static const double _nameSize = 17;
  static const double _spanSize = 14;
  static const double _lineHeight = 1.25;
  static const double _captionGap = 12;
  static const double _rowGap = 26;
  static const double _cellGap = 18;

  /// A widget taller than this shows smaller than it is on home.
  static const double _tallest = 300;

  /// Room for a name under the narrowest widget.
  static const double _narrowest = 148;

  final List<_Section> sections;
  final List<_Line> lines = [];
  final List<double> _offsets = [];

  /// Of a widget's name and size, with the gap above them.
  final double captionHeight;

  double offsetOf(int section) => _offsets[section];

  int sectionAt(double offset) {
    // A heading counts once it is close to the top.
    final index = _offsets.lastIndexWhere((start) => start <= offset + 48);
    return math.max(0, index);
  }

  /// Puts [choices] in rows [width] wide, each in the first row that has room
  /// and widgets about as tall.
  static List<List<_Cell>> _pack(
    List<_Choice> choices,
    double width,
    double scale,
  ) {
    final rows = <({List<_Cell> cells, double left})>[];
    for (final choice in choices) {
      final shown = math.min(scale, _tallest / choice.size.height);
      final preview = choice.size * shown;
      final cell = _Cell(
        choice,
        preview,
        math.min(width, math.max(_narrowest, preview.width)),
      );
      final row = rows.indexWhere((row) {
        final height = row.cells.first.preview.height;
        return row.left >= cell.width + _cellGap &&
            math.max(height, preview.height) <=
                1.5 * math.min(height, preview.height);
      });
      if (row < 0) {
        rows.add((cells: [cell], left: width - cell.width));
      } else {
        final found = rows[row];
        rows[row] = (
          cells: found.cells..add(cell),
          left: found.left - cell.width - _cellGap,
        );
      }
    }
    return [for (final row in rows) row.cells];
  }
}

class _Cell {
  const _Cell(this.choice, this.preview, this.width);

  final _Choice choice;

  /// How large the widget shows here.
  final Size preview;
  final double width;
}

sealed class _Line {
  const _Line(this.extent);

  final double extent;

  Widget build(_PickerLayout layout);
}

class _HeadingLine extends _Line {
  const _HeadingLine(this.section, super.extent);

  final _Section section;

  @override
  Widget build(_PickerLayout layout) => _Heading(section.name);
}

class _ChoiceLine extends _Line {
  const _ChoiceLine(this.cells, this.height, super.extent);

  final List<_Cell> cells;

  /// Of the tallest widget in the row.
  final double height;

  @override
  Widget build(_PickerLayout layout) => Align(
    alignment: Alignment.topCenter,
    child: Row(
      mainAxisAlignment: MainAxisAlignment.spaceEvenly,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        for (final cell in cells)
          _ChoiceCell(
            key: cell.choice.key,
            cell: cell,
            height: height,
            captionHeight: layout.captionHeight,
          ),
      ],
    ),
  );
}

class _StoppedLine extends _Line {
  const _StoppedLine(this.provider, super.extent);

  final WidgetProviderDescriptor provider;

  @override
  Widget build(_PickerLayout layout) => _StoppedProvider(provider: provider);
}

// Drawing it ------------------------------------------------------------------

class _Header extends StatelessWidget {
  const _Header({
    required this.title,
    required this.inset,
    required this.onRefresh,
  });

  final String title;
  final double inset;
  final VoidCallback onRefresh;

  @override
  Widget build(BuildContext context) => Padding(
    padding: EdgeInsets.fromLTRB(inset + 4, 0, inset - 4, 10),
    child: Row(
      children: [
        Expanded(
          child: Semantics(
            header: true,
            child: Text(
              title,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: ShellText.base.copyWith(
                color: context.shellColors.panelText,
                fontSize: 30,
                height: 1.2,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ),
        Semantics(
          button: true,
          label: context.l10n.homeWidgetPickerRefresh,
          excludeSemantics: true,
          child: _Pressable(
            onTap: onRefresh,
            radius: 24,
            child: SizedBox.square(
              dimension: 48,
              child: Icon(
                Icons.refresh_rounded,
                size: 26,
                color: context.shellColors.panelText,
              ),
            ),
          ),
        ),
      ],
    ),
  );
}

/// The line the list goes under, once it is scrolled.
class _ScrolledLine extends StatelessWidget {
  const _ScrolledLine({required this.scroll, required this.inset});

  final ScrollController scroll;
  final double inset;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: scroll,
    builder: (context, _) => AnimatedOpacity(
      opacity: scroll.hasClients && scroll.offset > 0 ? 1 : 0,
      duration: Motion.scaled(const Duration(milliseconds: 160)),
      child: Container(
        height: 1,
        margin: EdgeInsets.symmetric(horizontal: inset),
        color: context.shellColors.panelText.withValues(alpha: 0.16),
      ),
    ),
  );
}

class _Heading extends StatelessWidget {
  const _Heading(this.text);

  static const double fontSize = 20;

  final String text;

  @override
  Widget build(BuildContext context) => Align(
    alignment: Alignment.bottomLeft,
    child: Padding(
      padding: const EdgeInsets.fromLTRB(4, 0, 4, 18),
      child: Semantics(
        header: true,
        child: Text(
          text,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: ShellText.base.copyWith(
            color: context.shellColors.panelText,
            fontSize: fontSize,
            height: _PickerLayout._lineHeight,
            fontWeight: FontWeight.w600,
          ),
        ),
      ),
    ),
  );
}

/// The apps' icons, above the list or beside it.
class _SectionPicker extends StatefulWidget {
  const _SectionPicker({
    required this.sections,
    required this.current,
    required this.onSelected,
    required this.axis,
    required this.inset,
  });

  final List<_Section> sections;
  final ValueNotifier<int> current;
  final ValueChanged<int> onSelected;
  final Axis axis;

  /// Beside the first and last icon above the list.
  final double inset;

  @override
  State<_SectionPicker> createState() => _SectionPickerState();
}

class _SectionPickerState extends State<_SectionPicker> {
  static const double _across = 92;
  static const double _down = 68;

  final _scroll = ScrollController();

  bool get _above => widget.axis == Axis.horizontal;

  double get _extent => _above ? _across : _down;

  @override
  void initState() {
    super.initState();
    widget.current.addListener(_reveal);
  }

  @override
  void dispose() {
    widget.current.removeListener(_reveal);
    _scroll.dispose();
    super.dispose();
  }

  /// Keeps the marked icon in sight, in the middle where there is room.
  void _reveal() {
    if (!_scroll.hasClients) return;
    final position = _scroll.position;
    final target =
        ((_above ? widget.inset - 8 : 0) +
                (widget.current.value + 0.5) * _extent -
                position.viewportDimension / 2)
            .clamp(position.minScrollExtent, position.maxScrollExtent)
            .toDouble();
    unawaited(
      _scroll.animateTo(
        target,
        duration: Motion.scaled(const Duration(milliseconds: 260)),
        curve: Curves.easeOutCubic,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final text = MediaQuery.textScalerOf(context);
    final list = ListView.builder(
      controller: _scroll,
      scrollDirection: widget.axis,
      physics: const ClampingScrollPhysics(),
      padding: _above
          ? EdgeInsets.symmetric(horizontal: widget.inset - 8)
          : const EdgeInsets.only(bottom: HomeSheetScope.endClearance),
      itemExtent: _extent,
      itemCount: widget.sections.length,
      itemBuilder: (context, index) => ValueListenableBuilder(
        valueListenable: widget.current,
        builder: (context, current, _) => _SectionKey(
          section: widget.sections[index],
          current: index == current,
          above: _above,
          onTap: () => widget.onSelected(index),
        ),
      ),
    );
    if (!_above) return list;
    return SizedBox(
      height: 84 + (text.scale(_SectionKey.fontSize) * 1.25).ceilToDouble(),
      child: list,
    );
  }
}

class _SectionKey extends StatelessWidget {
  const _SectionKey({
    required this.section,
    required this.current,
    required this.above,
    required this.onTap,
  });

  static const double fontSize = 13;

  final _Section section;
  final bool current;
  final bool above;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final name = Text(
      section.name,
      maxLines: 1,
      overflow: TextOverflow.ellipsis,
      textAlign: above ? TextAlign.center : TextAlign.start,
      style: ShellText.base.copyWith(
        color: current ? colors.panelText : colors.textSecondary,
        fontSize: above ? fontSize : 16,
        height: 1.25,
        fontWeight: current ? FontWeight.w600 : FontWeight.w500,
      ),
    );
    final icon = _SectionIcon(section, size: above ? 52 : 40);
    return Semantics(
      button: true,
      selected: current,
      label: section.name,
      excludeSemantics: true,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 3, vertical: 3),
        child: _Pressable(
          onTap: onTap,
          radius: 20,
          lit: current,
          child: above
              ? Padding(
                  padding: const EdgeInsets.fromLTRB(5, 10, 5, 8),
                  child: Column(
                    mainAxisAlignment: MainAxisAlignment.spaceBetween,
                    children: [icon, name],
                  ),
                )
              : Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 12),
                  child: Row(
                    children: [
                      icon,
                      const SizedBox(width: 14),
                      Expanded(child: name),
                    ],
                  ),
                ),
        ),
      ),
    );
  }
}

class _SectionIcon extends StatelessWidget {
  const _SectionIcon(this.section, {required this.size});

  final _Section section;
  final double size;

  @override
  Widget build(BuildContext context) {
    final radius = BorderRadius.circular(
      size * HomeTileMetrics.iconRadiusFraction,
    );
    if (section.iconPath case final path?) {
      return ClipRRect(
        borderRadius: radius,
        child: Image.file(
          File(path),
          width: size,
          height: size,
          fit: BoxFit.cover,
          filterQuality: FilterQuality.medium,
          errorBuilder: (context, _, _) => _glyph(context, radius),
        ),
      );
    }
    return _glyph(context, radius);
  }

  Widget _glyph(BuildContext context, BorderRadius radius) {
    final accent = context.shellTheme.accentPalette;
    final clocks = section.choices.isNotEmpty && section.iconPath == null;
    return DecoratedBox(
      decoration: BoxDecoration(color: accent.primary, borderRadius: radius),
      child: SizedBox.square(
        dimension: size,
        child: Icon(
          clocks ? Icons.schedule_rounded : Icons.widgets_rounded,
          size: size * 0.6,
          color: accent.onPrimary,
        ),
      ),
    );
  }
}

/// A widget as it is on home, over its name and the cells it takes.
class _ChoiceCell extends StatelessWidget {
  const _ChoiceCell({
    super.key,
    required this.cell,
    required this.height,
    required this.captionHeight,
  });

  /// The press shows this far around a widget.
  static const double _halo = 9;

  final _Cell cell;
  final double height;
  final double captionHeight;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final choice = cell.choice;
    final spans = '${choice.colSpan} × ${choice.rowSpan}';
    return Semantics(
      button: true,
      label: context.l10n.commonTitleAndSubtitle(choice.label, spans),
      hint: choice.detail,
      excludeSemantics: true,
      child: _Pressable(
        onTap: choice.onTap,
        radius: 28,
        halo: _halo,
        child: SizedBox(
          width: cell.width,
          height: height + captionHeight,
          child: Column(
            children: [
              SizedBox(
                height: height,
                child: Center(
                  child: SizedBox.fromSize(
                    size: cell.preview,
                    child: FittedBox(
                      child: SizedBox.fromSize(
                        size: choice.size,
                        child: choice.preview,
                      ),
                    ),
                  ),
                ),
              ),
              const SizedBox(height: _PickerLayout._captionGap),
              Text(
                choice.label,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: ShellText.base.copyWith(
                  color: colors.panelText,
                  fontSize: _PickerLayout._nameSize,
                  height: _PickerLayout._lineHeight,
                  fontWeight: FontWeight.w600,
                ),
              ),
              Text(
                spans,
                maxLines: 1,
                style: ShellText.base.copyWith(
                  color: colors.textSecondary,
                  fontSize: _PickerLayout._spanSize,
                  height: _PickerLayout._lineHeight,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Takes a tap, and lights up while the finger is on it.
class _Pressable extends StatefulWidget {
  const _Pressable({
    required this.onTap,
    required this.radius,
    required this.child,
    this.halo = 0,
    this.lit = false,
  });

  final VoidCallback onTap;
  final double radius;

  /// How far the light reaches around [child].
  final double halo;

  /// Lit without a finger.
  final bool lit;
  final Widget child;

  @override
  State<_Pressable> createState() => _PressableState();
}

class _PressableState extends State<_Pressable> {
  bool _pressed = false;

  void _press(bool pressed) {
    if (_pressed != pressed) setState(() => _pressed = pressed);
  }

  @override
  Widget build(BuildContext context) {
    final light = context.shellColors.panelText;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTapDown: (_) => _press(true),
      onTapUp: (_) => _press(false),
      onTapCancel: () => _press(false),
      onTap: widget.onTap,
      child: Stack(
        fit: StackFit.passthrough,
        clipBehavior: Clip.none,
        children: [
          Positioned.fill(
            left: -widget.halo,
            top: -widget.halo,
            right: -widget.halo,
            bottom: -widget.halo,
            child: AnimatedContainer(
              duration: Motion.scaled(const Duration(milliseconds: 140)),
              decoration: BoxDecoration(
                color: light.withValues(
                  alpha: widget.lit
                      ? 0.14
                      : _pressed
                      ? 0.1
                      : 0,
                ),
                borderRadius: context.shellTheme.borderRadius(widget.radius),
              ),
            ),
          ),
          widget.child,
        ],
      ),
    );
  }
}

Future<String?> _lookupExistingPreviewPath(
  WidgetCatalogRepository repo,
  WidgetCatalogEntry entry,
  int width,
  int height,
) => Isolate.run(
  () => repo.existingPreviewPathFor(entry, width, height),
  debugName: 'denial-widget-preview-lookup',
);

/// An app's widget as the app draws it at the size it takes on home, or the
/// app's icon until then.
class _AppWidgetPreview extends ConsumerStatefulWidget {
  const _AppWidgetPreview({
    required this.entry,
    required this.size,
    required this.revision,
    required this.failed,
  });

  final WidgetCatalogEntry entry;
  final Size size;
  final int revision;
  final bool failed;

  @override
  ConsumerState<_AppWidgetPreview> createState() => _AppWidgetPreviewState();
}

class _AppWidgetPreviewState extends ConsumerState<_AppWidgetPreview> {
  /// Droidloom draws no preview wider or taller, in physical pixels: a larger
  /// widget is drawn whole at a lower density.
  static const double _largest = 1024;

  String? _path;
  int _lookup = 0;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => unawaited(_resolve()));
  }

  @override
  void didUpdateWidget(covariant _AppWidgetPreview oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.entry.catalogKey != widget.entry.catalogKey ||
        oldWidget.entry.previewKey != widget.entry.previewKey ||
        oldWidget.size != widget.size ||
        oldWidget.revision != widget.revision) {
      WidgetsBinding.instance.addPostFrameCallback(
        (_) => unawaited(_resolve()),
      );
    }
  }

  Future<void> _resolve() async {
    if (!mounted) return;
    final lookup = ++_lookup;
    final entry = widget.entry;
    final width = widget.size.width.round();
    final height = widget.size.height.round();
    final density = math.min(
      math.max(1.0, MediaQuery.devicePixelRatioOf(context)),
      _largest / math.max(width, height),
    );
    final existing = await _lookupExistingPreviewPath(
      ref.read(widgetCatalogRepositoryProvider),
      entry,
      width,
      height,
    );
    if (!mounted || _lookup != lookup) return;
    if (existing != _path) setState(() => _path = existing);
    if (existing == null && !widget.failed) {
      unawaited(
        ref
            .read(homeWidgetsControllerProvider)
            .requestPreviewIfNeeded(
              entry,
              width: width,
              height: height,
              scale120: (density * 120).floor(),
              alreadyVerifiedMissing: true,
            ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final path = _path;
    if (path == null) return _Awaited(iconPath: widget.entry.iconPath);
    return Image.file(
      File(path),
      key: ValueKey('$path:${widget.revision}'),
      fit: BoxFit.contain,
      filterQuality: FilterQuality.medium,
      gaplessPlayback: true,
      errorBuilder: (_, _, _) => _Awaited(iconPath: widget.entry.iconPath),
    );
  }
}

/// In the place of a widget that has no picture yet.
class _Awaited extends StatelessWidget {
  const _Awaited({this.iconPath});

  final String? iconPath;

  @override
  Widget build(BuildContext context) {
    const size = 56.0;
    final glyph = Icon(
      Icons.widgets_rounded,
      size: 40,
      color: context.shellColors.textSecondary,
    );
    return DecoratedBox(
      decoration: BoxDecoration(
        color: context.shellColors.panelText.withValues(alpha: 0.08),
        borderRadius: context.shellTheme.borderRadius(28),
      ),
      child: Center(
        child: switch (iconPath) {
          final path? => ClipRRect(
            borderRadius: BorderRadius.circular(
              size * HomeTileMetrics.iconRadiusFraction,
            ),
            child: Image.file(
              File(path),
              width: size,
              height: size,
              fit: BoxFit.cover,
              filterQuality: FilterQuality.medium,
              errorBuilder: (_, _, _) => glyph,
            ),
          ),
          null => glyph,
        },
      ),
    );
  }
}

/// A provider that offers its widgets once it runs; a tap starts it.
class _StoppedProvider extends ConsumerStatefulWidget {
  const _StoppedProvider({required this.provider});

  final WidgetProviderDescriptor provider;

  @override
  ConsumerState<_StoppedProvider> createState() => _StoppedProviderState();
}

class _StoppedProviderState extends ConsumerState<_StoppedProvider> {
  bool _starting = false;

  Future<void> _start() async {
    if (_starting) return;
    setState(() => _starting = true);
    try {
      await ref
          .read(homeWidgetsControllerProvider)
          .startProviderOnDemand(widget.provider.providerId);
    } finally {
      if (mounted) setState(() => _starting = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final l10n = context.l10n;
    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        height: 72,
        child: _Pressable(
          onTap: () => unawaited(_start()),
          radius: 20,
          lit: true,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 18),
            child: Row(
              children: [
                Icon(Icons.widgets_rounded, size: 28, color: colors.panelText),
                const SizedBox(width: 14),
                Expanded(
                  child: Column(
                    mainAxisAlignment: MainAxisAlignment.center,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        widget.provider.providerId,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: ShellText.base.copyWith(
                          color: colors.panelText,
                          fontSize: 17,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      const SizedBox(height: 2),
                      Text(
                        _starting
                            ? l10n.commonLoading
                            : l10n.homeWidgetTapToStart,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: ShellText.base.copyWith(
                          color: colors.textSecondary,
                        ),
                      ),
                    ],
                  ),
                ),
                Icon(
                  Icons.play_arrow_rounded,
                  size: 28,
                  color: colors.panelText,
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
