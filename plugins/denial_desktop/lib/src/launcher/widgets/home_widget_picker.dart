import 'dart:async';
import 'dart:io';
import 'dart:isolate';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../home_grid_geometry.dart';
import 'home_tiles.dart';

/// Modal picker sheet showing the shell's clocks, then installed widgets from
/// all widget providers, grouped by app, with lazy on-demand PNG previews.
class HomeWidgetPicker extends ConsumerStatefulWidget {
  const HomeWidgetPicker({
    super.key,
    required this.geometry,
    required this.onSelect,
    required this.onSelectClock,
    required this.onClose,
  });

  final HomeGridGeometry geometry;
  final ValueChanged<WidgetCatalogEntry> onSelect;
  final ValueChanged<HomeClockFace> onSelectClock;
  final VoidCallback onClose;

  @override
  ConsumerState<HomeWidgetPicker> createState() => _HomeWidgetPickerState();
}

class _HomeWidgetPickerState extends ConsumerState<HomeWidgetPicker> {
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
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final media = MediaQuery.of(context);
    final catalogState = ref.watch(widgetCatalogProvider).asData?.value;
    final providers =
        catalogState?.snapshot.providers ?? const <WidgetProviderDescriptor>[];

    // Group picker-visible widgets by app name.
    final groups = <String, List<WidgetCatalogEntry>>{};
    final launchableEmptyProviders = <WidgetProviderDescriptor>[];
    for (final provider in providers) {
      final pickerEntries = provider.widgets
          .where((entry) => entry.inPicker)
          .toList(growable: false);
      if (pickerEntries.isEmpty && provider.launch != null) {
        launchableEmptyProviders.add(provider);
        continue;
      }
      for (final entry in pickerEntries) {
        groups
            .putIfAbsent(entry.appName, () => <WidgetCatalogEntry>[])
            .add(entry);
      }
    }
    final sortedGroupNames = groups.keys.toList()..sort();

    final radius = BorderRadius.circular(32);
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: widget.onClose,
      child: ColoredBox(
        color: ShellMediaColors.darkness.withValues(alpha: 0.45),
        child: SafeArea(
          child: Center(
            child: GestureDetector(
              onTap: () {},
              child: ConstrainedBox(
                constraints: BoxConstraints(
                  maxWidth: 640,
                  maxHeight: media.size.height * 0.78,
                ),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 18,
                    vertical: 24,
                  ),
                  child: ShellBackdropBlur(
                    separateChild: true,
                    blur: theme.effectivePanelOpacity < 1.0,
                    borderRadius: radius,
                    child: DecoratedBox(
                      decoration: BoxDecoration(
                        color: theme.panelColor(colors.panelBackground),
                        borderRadius: radius,
                        border: Border.all(color: colors.hairline),
                      ),
                      child: Column(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Padding(
                            padding: const EdgeInsets.fromLTRB(22, 18, 14, 12),
                            child: Row(
                              children: [
                                Expanded(
                                  child: Text(
                                    l10n.homeWidgetPickerTitle,
                                    style: ShellText.cardTitle.copyWith(
                                      color: colors.panelText,
                                      fontSize: 18,
                                    ),
                                  ),
                                ),
                                _HeaderIconButton(
                                  icon: Icons.refresh_rounded,
                                  label: l10n.homeWidgetPickerRefresh,
                                  onTap: () => ref
                                      .read(homeWidgetsControllerProvider)
                                      .refreshCatalog(),
                                ),
                                const SizedBox(width: 6),
                                _HeaderIconButton(
                                  icon: Icons.close_rounded,
                                  label: l10n.homeEditorDone,
                                  onTap: widget.onClose,
                                ),
                              ],
                            ),
                          ),
                          Divider(height: 1, color: colors.hairline),
                          Flexible(
                            child: ListView(
                              padding: const EdgeInsets.fromLTRB(
                                20,
                                14,
                                20,
                                22,
                              ),
                              shrinkWrap: true,
                              children: [
                                _ClockGroup(
                                  geometry: widget.geometry,
                                  onSelect: widget.onSelectClock,
                                ),
                                const SizedBox(height: 18),
                                for (final group in sortedGroupNames) ...[
                                  _AppWidgetGroup(
                                    appName: group,
                                    entries: groups[group]!,
                                    geometry: widget.geometry,
                                    previewRevisions:
                                        catalogState?.previewRevisions ??
                                        const <String, int>{},
                                    failedPreviews:
                                        catalogState?.failedPreviews ??
                                        const <String>{},
                                    onSelect: widget.onSelect,
                                  ),
                                  const SizedBox(height: 18),
                                ],
                                for (final provider in launchableEmptyProviders)
                                  _StoppedProviderCard(provider: provider),
                              ],
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _HeaderIconButton extends StatelessWidget {
  const _HeaderIconButton({
    required this.icon,
    required this.label,
    required this.onTap,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    return Semantics(
      button: true,
      label: label,
      excludeSemantics: true,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: onTap,
        child: Container(
          width: 38,
          height: 38,
          decoration: BoxDecoration(color: colors.chip, shape: BoxShape.circle),
          child: Icon(icon, size: 20, color: colors.panelText),
        ),
      ),
    );
  }
}

/// The shell's own clocks, two in a row, each drawn as it is on home now.
class _ClockGroup extends StatelessWidget {
  const _ClockGroup({required this.geometry, required this.onSelect});

  static const double _gap = 12;

  final HomeGridGeometry geometry;
  final ValueChanged<HomeClockFace> onSelect;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        _GroupTitle(l10n.homeClocks),
        const SizedBox(height: 10),
        LayoutBuilder(
          builder: (context, constraints) => Wrap(
            spacing: _gap,
            runSpacing: _gap,
            children: [
              for (final face in HomeClockFace.values)
                _clock(l10n, face, (constraints.maxWidth - _gap) / 2),
            ],
          ),
        ),
      ],
    );
  }

  Widget _clock(AppLocalizations l10n, HomeClockFace face, double width) {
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
    return _PickerCard(
      width: width,
      preview: Container(
        height: 156,
        width: double.infinity,
        padding: const EdgeInsets.all(10),
        // A wallpaper of any theme: what sits on one is white.
        decoration: const BoxDecoration(
          gradient: LinearGradient(
            begin: Alignment.topLeft,
            end: Alignment.bottomRight,
            colors: [Color(0xff66788f), Color(0xff344154)],
          ),
        ),
        child: ExcludeSemantics(
          child: FittedBox(
            fit: BoxFit.scaleDown,
            child: SizedBox.fromSize(
              size: geometry
                  .rectAt(0, colSpan: item.colSpan, rowSpan: item.rowSpan)
                  .size,
              child: HomeClock(face: face),
            ),
          ),
        ),
      ),
      label: label,
      colSpan: item.colSpan,
      rowSpan: item.rowSpan,
      description: detail,
      onTap: () => onSelect(face),
    );
  }
}

class _GroupTitle extends StatelessWidget {
  const _GroupTitle(this.text);

  final String text;

  @override
  Widget build(BuildContext context) => Text(
    text,
    maxLines: 1,
    overflow: TextOverflow.ellipsis,
    style: ShellText.cardTitle.copyWith(
      color: context.shellColors.panelText,
      fontSize: 15,
    ),
  );
}

class _AppWidgetGroup extends StatelessWidget {
  const _AppWidgetGroup({
    required this.appName,
    required this.entries,
    required this.geometry,
    required this.previewRevisions,
    required this.failedPreviews,
    required this.onSelect,
  });

  final String appName;
  final List<WidgetCatalogEntry> entries;
  final HomeGridGeometry geometry;
  final Map<String, int> previewRevisions;
  final Set<String> failedPreviews;
  final ValueChanged<WidgetCatalogEntry> onSelect;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final iconPath = entries
        .map((e) => e.iconPath)
        .whereType<String>()
        .firstOrNull;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            if (iconPath != null) ...[
              ClipRRect(
                borderRadius: BorderRadius.circular(8),
                child: Image.file(
                  File(iconPath),
                  width: 24,
                  height: 24,
                  fit: BoxFit.cover,
                  errorBuilder: (_, _, _) => Icon(
                    Icons.widgets_rounded,
                    size: 20,
                    color: colors.textSecondary,
                  ),
                ),
              ),
              const SizedBox(width: 10),
            ],
            Expanded(child: _GroupTitle(appName)),
          ],
        ),
        const SizedBox(height: 10),
        Wrap(
          spacing: 12,
          runSpacing: 12,
          children: [
            for (final entry in entries)
              _WidgetPickerCard(
                entry: entry,
                geometry: geometry,
                previewRevision: previewRevisions[entry.catalogKey] ?? 0,
                previewFailed: failedPreviews.contains(entry.catalogKey),
                onTap: () => onSelect(entry),
              ),
          ],
        ),
      ],
    );
  }
}

class _WidgetPickerCard extends ConsumerStatefulWidget {
  const _WidgetPickerCard({
    required this.entry,
    required this.geometry,
    required this.previewRevision,
    required this.previewFailed,
    required this.onTap,
  });

  final WidgetCatalogEntry entry;
  final HomeGridGeometry geometry;
  final int previewRevision;
  final bool previewFailed;
  final VoidCallback onTap;

  @override
  ConsumerState<_WidgetPickerCard> createState() => _WidgetPickerCardState();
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

class _WidgetPickerCardState extends ConsumerState<_WidgetPickerCard> {
  static const int _previewWidth = 220;
  static const int _previewHeight = 128;

  String? _previewPath;
  int _lookupGeneration = 0;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback(
      (_) => unawaited(_resolvePreviewOffMain()),
    );
  }

  @override
  void didUpdateWidget(covariant _WidgetPickerCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.entry.catalogKey != widget.entry.catalogKey ||
        oldWidget.entry.previewKey != widget.entry.previewKey ||
        oldWidget.previewRevision != widget.previewRevision) {
      WidgetsBinding.instance.addPostFrameCallback(
        (_) => unawaited(_resolvePreviewOffMain()),
      );
    }
  }

  Future<void> _resolvePreviewOffMain() async {
    if (!mounted) return;
    final generation = ++_lookupGeneration;
    final entry = widget.entry;
    final repo = ref.read(widgetCatalogRepositoryProvider);
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final scale120 = math.max(120, (dpr * 120).round());
    final existing = await _lookupExistingPreviewPath(
      repo,
      entry,
      _previewWidth,
      _previewHeight,
    );
    if (!mounted || _lookupGeneration != generation) return;
    if (existing != _previewPath) {
      setState(() => _previewPath = existing);
    }
    if (existing == null && !widget.previewFailed) {
      unawaited(
        ref
            .read(homeWidgetsControllerProvider)
            .requestPreviewIfNeeded(
              entry,
              width: _previewWidth,
              height: _previewHeight,
              scale120: scale120,
              alreadyVerifiedMissing: true,
            ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final spans = computeWidgetSpanMetrics(
      widget.entry,
      tileSize: widget.geometry.tileSize,
      gap: widget.geometry.gap,
      columns: widget.geometry.columns,
      upperRows: widget.geometry.upperRows,
    );
    final previewPath = _previewPath;
    return _PickerCard(
      width: 176,
      preview: Container(
        height: 96,
        width: double.infinity,
        color: colors.surfaceContainerHighest.withValues(alpha: 0.6),
        alignment: Alignment.center,
        child: previewPath != null
            ? Image.file(
                File(previewPath),
                key: ValueKey('$previewPath:${widget.previewRevision}'),
                fit: BoxFit.contain,
                gaplessPlayback: true,
                errorBuilder: (_, _, _) =>
                    _PreviewFallbackIcon(iconPath: widget.entry.iconPath),
              )
            : _PreviewFallbackIcon(iconPath: widget.entry.iconPath),
      ),
      label: widget.entry.label,
      colSpan: spans.defaultColSpan,
      rowSpan: spans.defaultRowSpan,
      description: widget.entry.description,
      onTap: widget.onTap,
    );
  }
}

/// What the picker offers: a [preview] over its name, size and description.
class _PickerCard extends StatelessWidget {
  const _PickerCard({
    required this.width,
    required this.preview,
    required this.label,
    required this.colSpan,
    required this.rowSpan,
    required this.description,
    required this.onTap,
  });

  final double width;
  final Widget preview;
  final String label;
  final int colSpan;
  final int rowSpan;
  final String description;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: onTap,
      child: Container(
        width: width,
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          color: colors.chip.withValues(alpha: 0.72),
          borderRadius: BorderRadius.circular(20),
          border: Border.all(color: colors.hairline),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            ClipRRect(borderRadius: BorderRadius.circular(14), child: preview),
            const SizedBox(height: 10),
            Row(
              children: [
                Expanded(
                  child: Text(
                    label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: ShellText.cardTitle.copyWith(
                      color: colors.panelText,
                      fontSize: 13,
                    ),
                  ),
                ),
                const SizedBox(width: 6),
                Text(
                  '${colSpan}x$rowSpan',
                  style: ShellText.base.copyWith(
                    color: colors.textSecondary,
                    fontSize: 11,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ],
            ),
            if (description.isNotEmpty) ...[
              const SizedBox(height: 3),
              Text(
                description,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: ShellText.base.copyWith(
                  color: colors.textSecondary,
                  fontSize: 11,
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _PreviewFallbackIcon extends StatelessWidget {
  const _PreviewFallbackIcon({this.iconPath});

  final String? iconPath;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    if (iconPath case final path?) {
      return ClipRRect(
        borderRadius: BorderRadius.circular(10),
        child: Image.file(
          File(path),
          width: 40,
          height: 40,
          fit: BoxFit.cover,
          errorBuilder: (_, _, _) => Icon(
            Icons.widgets_rounded,
            size: 32,
            color: colors.textSecondary,
          ),
        ),
      );
    }
    return Icon(Icons.widgets_rounded, size: 32, color: colors.textSecondary);
  }
}

class _StoppedProviderCard extends ConsumerStatefulWidget {
  const _StoppedProviderCard({required this.provider});

  final WidgetProviderDescriptor provider;

  @override
  ConsumerState<_StoppedProviderCard> createState() =>
      _StoppedProviderCardState();
}

class _StoppedProviderCardState extends ConsumerState<_StoppedProviderCard> {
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
    return Padding(
      padding: const EdgeInsets.only(bottom: 12),
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: () => unawaited(_start()),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 14),
          decoration: BoxDecoration(
            color: colors.chip.withValues(alpha: 0.72),
            borderRadius: BorderRadius.circular(20),
            border: Border.all(color: colors.hairline),
          ),
          child: Row(
            children: [
              Icon(Icons.widgets_rounded, size: 24, color: colors.panelText),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      widget.provider.providerId,
                      style: ShellText.cardTitle.copyWith(
                        color: colors.panelText,
                        fontSize: 14,
                      ),
                    ),
                    Text(
                      _starting
                          ? l10n.commonLoading
                          : l10n.homeWidgetTapToStart,
                      style: ShellText.base.copyWith(
                        color: colors.textSecondary,
                        fontSize: 12,
                      ),
                    ),
                  ],
                ),
              ),
              Icon(
                Icons.play_arrow_rounded,
                size: 22,
                color: colors.textSecondary,
              ),
            ],
          ),
        ),
      ),
    );
  }
}
