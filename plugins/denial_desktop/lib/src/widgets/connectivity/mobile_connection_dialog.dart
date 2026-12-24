import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoButton, CupertinoSwitch;
import 'package:material_ui/material_ui.dart'
    show CircularProgressIndicator, Icons;
import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../state/mobile_quick_tile_layout.dart';
import '../shade/quick_settings_tiles.dart';
import '../shade/shade_dialog_motion.dart';
import '../shade/shade_reference_geometry.dart';

/// The title and Settings shortcut stay put while discovery updates the list.
class MobileConnectionDialog extends StatelessWidget {
  const MobileConnectionDialog({
    required this.title,
    required this.powered,
    required this.powerChanging,
    required this.onToggle,
    required this.onMoreSettings,
    required this.results,
    this.notices = const [],
    this.prompt,
    super.key,
  });

  final String title;
  final bool powered;
  final bool powerChanging;
  final VoidCallback? onToggle;
  final VoidCallback onMoreSettings;
  final Widget results;
  final List<Widget> notices;
  final Widget? prompt;

  @override
  Widget build(BuildContext context) => ShadeDialogFrame(
    height: prompt == null ? 518 : null,
    builder: _buildContent,
  );

  Widget _buildContent(BuildContext context, BoxConstraints constraints) {
    final view = MediaQuery.sizeOf(context);
    final grid = QuickSettingsGridMetrics.forWidth(
      constraints.maxWidth,
      view.width > view.height ? ShadeReferenceGeometry.landscapeGrowth : 1,
    );
    return QuickTileDialogGrid(
      geometry: grid,
      child: prompt != null
          ? SingleChildScrollView(child: prompt)
          : _controls(context, grid, constraints.maxHeight),
    );
  }

  Widget _controls(
    BuildContext context,
    QuickTileGridGeometry grid,
    double height,
  ) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final header = Padding(
      padding: const EdgeInsetsDirectional.fromSTEB(8, 2, 5, 0),
      child: Row(
        children: [
          Expanded(child: ShadeDialogTitle(title)),
          if (powerChanging)
            Padding(
              padding: const EdgeInsetsDirectional.only(end: 8),
              child: SizedBox.square(
                dimension: 16,
                child: CircularProgressIndicator(
                  strokeWidth: 2,
                  color: theme.accent,
                ),
              ),
            ),
          Semantics(
            label: title,
            child: CupertinoSwitch(
              value: powered,
              activeTrackColor: theme.accentPalette.primary,
              inactiveTrackColor: colors.panelText.withValues(alpha: 0.24),
              onChanged: onToggle == null ? null : (_) => onToggle!(),
            ),
          ),
        ],
      ),
    );
    final footer = ShadeDialogMoreSettings(onPressed: onMoreSettings);
    // While the keyboard recedes there may be too little room to pin both.
    final pin = height >= 140 + grid.row;
    final list = CustomScrollView(
      primary: false,
      slivers: [
        if (!pin) SliverToBoxAdapter(child: header),
        for (final notice in notices)
          SliverToBoxAdapter(
            child: Padding(
              padding: EdgeInsets.only(top: grid.gutter),
              child: notice,
            ),
          ),
        results,
        if (!pin) SliverToBoxAdapter(child: footer),
      ],
    );
    if (!pin) return list;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        header,
        Expanded(child: list),
        footer,
      ],
    );
  }
}

/// A shade dialog's panel: the shade blurred once behind it, centered at the
/// quick tiles' width. The popup host handles taps outside it. With no
/// [height], the panel is as tall as its content.
class ShadeDialogFrame extends StatelessWidget {
  const ShadeDialogFrame({
    required this.height,
    required this.builder,
    super.key,
  });

  final double? height;
  final LayoutWidgetBuilder builder;

  @override
  Widget build(BuildContext context) => Stack(
    fit: StackFit.expand,
    children: [
      // Blur the shade once, leaving the popup host to handle outside taps.
      if (context.shellTheme.effectivePanelOpacity < 1)
        IgnorePointer(child: _blur(ShadeDialogMotion.maybeOf(context)?.shape)),
      ShadeReferenceViewport(child: Builder(builder: _buildDialog)),
    ],
  );

  static Widget _blur(Animation<double>? shown) => shown == null
      ? const ShellBackdropBlur(child: SizedBox.expand())
      : AnimatedBuilder(
          animation: shown,
          child: const SizedBox.expand(),
          builder: (_, child) => ShellBackdropBlur(
            strength: shown.value.clamp(0.0, 1.0),
            child: child!,
          ),
        );

  Widget _buildDialog(BuildContext context) {
    final theme = context.shellTheme;
    final view = MediaQuery.sizeOf(context);
    final landscape = view.width > view.height;
    const inset = QuickSettingsGridMetrics.gutter;
    final width = landscape
        ? (view.width / 2).clamp(
            colorOsReferenceShortSide,
            colorOsReferenceShortSide * ShadeReferenceGeometry.landscapeGrowth,
          )
        : colorOsReferenceShortSide - 68;
    final radius =
        theme.scaledRadius(ShadeReferenceGeometry.cardRadius) + inset;
    final panel = theme.panelColor(context.shellColors.panelBackground);
    return Padding(
      padding: MediaQuery.viewInsetsOf(context),
      child: SafeArea(
        minimum: const EdgeInsets.all(inset),
        child: Center(
          child: SizedBox(
            width: width,
            height: height,
            child: ShadeDialogPanel(
              color: panel.withValues(alpha: panel.a.clamp(0.65, 1.0)),
              border: context.shellColors.hairlineSoft,
              radius: radius,
              child: Padding(
                // The border's width too, which nothing covers.
                padding: const EdgeInsets.all(inset + 1),
                child: FocusTraversalGroup(
                  child: LayoutBuilder(builder: builder),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// A shade dialog's title.
class ShadeDialogTitle extends StatelessWidget {
  const ShadeDialogTitle(this.title, {super.key});

  final String title;

  @override
  Widget build(BuildContext context) => Semantics(
    header: true,
    child: Text(
      title,
      maxLines: 1,
      overflow: TextOverflow.ellipsis,
      style: ShellText.base.copyWith(
        fontSize: 24 * ShadeReferenceGeometry.scaleOf(context).clamp(1.0, 1.35),
        fontWeight: FontWeight.w500,
        color: context.shellColors.panelText,
      ),
    ),
  );
}

/// The button at the foot of a shade dialog that opens its Settings page.
class ShadeDialogMoreSettings extends StatelessWidget {
  const ShadeDialogMoreSettings({required this.onPressed, super.key});

  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    return Padding(
      padding: const EdgeInsets.fromLTRB(8, 12, 8, 8),
      child: CupertinoButton(
        padding: const EdgeInsets.symmetric(horizontal: 8),
        minimumSize: const Size(0, 52),
        borderRadius: context.shellTheme.borderRadius(16),
        color: colors.panelText.withValues(alpha: 0.12),
        onPressed: onPressed,
        child: Text(
          context.l10n.quickSettingsMoreSettings,
          style: ShellText.base.copyWith(
            fontSize: 18,
            fontWeight: FontWeight.w600,
            color: colors.panelText,
          ),
        ),
      ),
    );
  }
}

class ConnectionScan extends StatelessWidget {
  const ConnectionScan({
    required this.label,
    required this.onScan,
    this.busy = false,
    this.stop = false,
    super.key,
  });

  final String label;
  final VoidCallback? onScan;
  final bool busy;
  final bool stop;

  @override
  Widget build(BuildContext context) => Semantics(
    label: label,
    child: CupertinoButton(
      padding: EdgeInsets.zero,
      onPressed: onScan,
      child: busy
          ? SizedBox.square(
              dimension: 16,
              child: CircularProgressIndicator(
                strokeWidth: 2,
                color: context.shellTheme.accent,
              ),
            )
          : Icon(
              stop ? Icons.stop_rounded : Icons.refresh_rounded,
              size: 20,
              color: stop
                  ? context.shellTheme.accent
                  : context.shellColors.textSecondary,
            ),
    ),
  );
}

class ConnectionSection extends StatelessWidget {
  const ConnectionSection({
    required this.title,
    required this.child,
    this.scan,
    super.key,
  });

  final String title;
  final Widget? scan;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    if (QuickTileDialogGrid.maybeOf(context) == null) return child;
    return SliverMainAxisGroup(
      slivers: [
        SliverToBoxAdapter(
          child: Padding(
            padding: const EdgeInsetsDirectional.only(start: 12),
            child: ConstrainedBox(
              constraints: const BoxConstraints(minHeight: 44),
              child: Row(
                children: [
                  Expanded(
                    child: Semantics(
                      header: true,
                      child: Text(
                        title,
                        style: ShellText.base.copyWith(
                          color: context.shellColors.textSecondary,
                          fontSize: 15,
                          fontWeight: FontWeight.w500,
                        ),
                      ),
                    ),
                  ),
                  ?scan,
                ],
              ),
            ),
          ),
        ),
        child,
      ],
    );
  }
}

/// Keep each group's existing signal/connection order. The desktop continues
/// to use the service's single ungrouped list.
Widget connectionList(
  BuildContext context, {
  required String name,
  required int count,
  required bool Function(int index) saved,
  required String savedTitle,
  required String nearbyTitle,
  required Widget? scan,
  required IndexedWidgetBuilder itemBuilder,
  Widget? footer,
}) {
  final grid = QuickTileDialogGrid.maybeOf(context);
  if (grid != null) {
    final known = <int>[];
    final nearby = <int>[];
    for (var index = 0; index < count; index++) {
      (saved(index) ? known : nearby).add(index);
    }
    Widget section(String title, List<int> indices, Widget? action) =>
        ConnectionSection(
          title: title,
          scan: action,
          child: SliverList.separated(
            itemCount: indices.length,
            separatorBuilder: (_, _) => SizedBox(height: grid.gutter),
            itemBuilder: (context, index) =>
                itemBuilder(context, indices[index]),
          ),
        );
    return SliverMainAxisGroup(
      slivers: [
        if (known.isNotEmpty) section(savedTitle, known, scan),
        if (nearby.isNotEmpty)
          section(nearbyTitle, nearby, known.isEmpty ? scan : null),
        if (footer != null) SliverToBoxAdapter(child: footer),
      ],
    );
  }
  return ListView.separated(
    key: PageStorageKey<String>(name),
    itemCount: count + (footer == null ? 0 : 1),
    separatorBuilder: (_, _) => const SizedBox(height: 7),
    itemBuilder: (context, index) =>
        index < count ? itemBuilder(context, index) : footer!,
  );
}

class ConnectionEmpty extends StatelessWidget {
  const ConnectionEmpty({
    required this.icon,
    required this.title,
    required this.body,
    super.key,
  });

  final IconData icon;
  final String title;
  final String body;

  @override
  Widget build(BuildContext context) {
    final mobile = QuickTileDialogGrid.maybeOf(context) != null;
    final content = Center(
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 330),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(icon, size: 36, color: context.shellColors.textTertiary),
            const SizedBox(height: 10),
            Text(
              title,
              textAlign: TextAlign.center,
              style: mobile
                  ? ShellText.cardTitle.copyWith(fontSize: 18)
                  : ShellText.cardTitle,
            ),
            const SizedBox(height: 5),
            Text(
              body,
              textAlign: TextAlign.center,
              style: ShellText.base.copyWith(
                color: context.shellColors.textTertiary,
                fontSize: mobile ? 14 : 11.5,
                height: 1.35,
              ),
            ),
          ],
        ),
      ),
    );
    return mobile
        ? SliverToBoxAdapter(
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 22),
              child: content,
            ),
          )
        : content;
  }
}

Widget connectionLoading(BuildContext context) {
  final spinner = Center(
    child: SizedBox.square(
      dimension: 25,
      child: CircularProgressIndicator(
        strokeWidth: 2,
        color: context.shellTheme.accent,
      ),
    ),
  );
  return QuickTileDialogGrid.maybeOf(context) == null
      ? spinner
      : SliverToBoxAdapter(
          child: Padding(padding: const EdgeInsets.all(32), child: spinner),
        );
}

typedef ConnectionAction = ({IconData icon, String label, VoidCallback onTap});

/// Keep destructive and trust actions separate from the connection target.
class MobileConnectionTile extends StatefulWidget {
  const MobileConnectionTile({
    required this.icon,
    required this.title,
    required this.status,
    required this.semanticLabel,
    required this.connected,
    required this.enabled,
    required this.busy,
    required this.onTap,
    required this.actions,
    super.key,
  });

  final IconData icon;
  final String title;
  final String? status;
  final String semanticLabel;
  final bool connected;
  final bool enabled;
  final bool busy;
  final VoidCallback onTap;
  final List<ConnectionAction> actions;

  @override
  State<MobileConnectionTile> createState() => _MobileConnectionTileState();
}

class _MobileConnectionTileState extends State<MobileConnectionTile> {
  bool _expanded = false;

  void _toggle() {
    setState(() => _expanded = !_expanded);
    if (!_expanded) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      Scrollable.ensureVisible(
        context,
        alignmentPolicy: ScrollPositionAlignmentPolicy.keepVisibleAtEnd,
        duration: MediaQuery.disableAnimationsOf(context)
            ? Duration.zero
            : Motion.tile,
      );
    });
  }

  @override
  Widget build(BuildContext context) {
    final grid = QuickTileDialogGrid.maybeOf(context)!;
    final canManage = widget.actions.isNotEmpty && !widget.busy;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SizedBox(
          height: grid.capsule,
          child: QuickTile(
            wide: true,
            icon: widget.icon,
            title: widget.title,
            subtitle: widget.status,
            semanticLabel: widget.semanticLabel,
            active: widget.connected,
            busy: widget.busy,
            enabled: widget.enabled && !widget.busy,
            onTap: widget.onTap,
            onDetails: canManage ? _toggle : null,
            detailsExpanded: _expanded,
          ),
        ),
        if (_expanded && canManage)
          for (final action in widget.actions)
            Padding(
              padding: EdgeInsetsDirectional.only(
                start: grid.gutter,
                top: grid.gutter / 2,
              ),
              child: SizedBox(
                height: grid.capsule,
                child: QuickTile(
                  wide: true,
                  isAction: true,
                  icon: action.icon,
                  title: action.label,
                  active: false,
                  onTap: () {
                    setState(() => _expanded = false);
                    action.onTap();
                  },
                ),
              ),
            ),
      ],
    );
  }
}
