import 'package:flutter/material.dart' show CircularProgressIndicator, Icons;
import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../state/mobile_quick_tile_layout.dart';
import '../shade/quick_settings_tiles.dart';
import '../shade/shade_reference_geometry.dart';

/// The header is one row of the shade's four-column grid. Only the results
/// scroll, so power, scan and close stay in reach during discovery.
class MobileConnectionDialog extends StatelessWidget {
  const MobileConnectionDialog({
    required this.power,
    required this.scan,
    required this.closeLabel,
    required this.onClose,
    required this.results,
    this.notices = const [],
    this.prompt,
    super.key,
  });

  final QuickTile power;
  final QuickTile scan;
  final String closeLabel;
  final VoidCallback onClose;
  final Widget results;
  final List<Widget> notices;
  final Widget? prompt;

  @override
  Widget build(BuildContext context) =>
      ShadeReferenceViewport(child: Builder(builder: _buildDialog));

  Widget _buildDialog(BuildContext context) {
    final theme = context.shellTheme;
    final view = MediaQuery.sizeOf(context);
    final landscape = view.width > view.height;
    const growth = ShadeReferenceGeometry.landscapeGrowth;
    const inset = QuickSettingsGridMetrics.gutter;
    final width = landscape
        ? (view.width / 2).clamp(
            colorOsReferenceShortSide,
            colorOsReferenceShortSide * growth,
          )
        : view.width;
    final radius = BorderRadius.circular(
      theme.scaledRadius(ShadeReferenceGeometry.cardRadius) + inset,
    );
    return Padding(
      padding: MediaQuery.viewInsetsOf(context),
      child: SafeArea(
        child: Center(
          child: SizedBox(
            width: width,
            child: Padding(
              padding: const EdgeInsets.all(inset),
              child: ShellBackdropBlur(
                separateChild: true,
                blur: theme.effectivePanelOpacity < 1,
                borderRadius: radius,
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    color: theme.panelColor(
                      context.shellColors.panelBackground,
                    ),
                    borderRadius: radius,
                    border: Border.all(color: context.shellColors.hairline),
                  ),
                  child: Padding(
                    padding: const EdgeInsets.all(inset),
                    child: FocusTraversalGroup(
                      child: LayoutBuilder(builder: _buildContent),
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
          : _controls(grid, constraints.maxHeight),
    );
  }

  Widget _controls(QuickTileGridGeometry grid, double height) {
    final header = SizedBox(
      height: grid.capsule,
      child: Row(
        children: [
          Expanded(child: power),
          SizedBox(width: grid.gutter),
          SizedBox(
            width: grid.column,
            child: Opacity(
              opacity: scan.enabled || scan.busy ? 1 : 0.45,
              child: scan,
            ),
          ),
          SizedBox(width: grid.gutter),
          SizedBox(
            width: grid.column,
            child: QuickTile(
              icon: Icons.close_rounded,
              title: closeLabel,
              active: false,
              isAction: true,
              onTap: onClose,
            ),
          ),
        ],
      ),
    );
    // While the keyboard recedes there may be too little room to pin a row.
    final pin = height >= grid.row * 2;
    Widget aboveResults(Widget child) => SliverToBoxAdapter(
      child: Padding(
        padding: EdgeInsets.only(bottom: grid.gutter),
        child: child,
      ),
    );
    final list = CustomScrollView(
      primary: false,
      shrinkWrap: true,
      slivers: [
        if (!pin) aboveResults(header),
        for (final notice in notices) aboveResults(notice),
        results,
      ],
    );
    if (!pin) return list;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        header,
        SizedBox(height: grid.gutter),
        Flexible(
          child: ConstrainedBox(
            // A partial last row hints at more results below.
            constraints: BoxConstraints(maxHeight: grid.row * 5.5),
            child: list,
          ),
        ),
      ],
    );
  }
}

/// Keep the desktop's list and the dialog's sliver on the same row builders.
Widget connectionList(
  BuildContext context, {
  required String name,
  required int count,
  required IndexedWidgetBuilder itemBuilder,
}) {
  final grid = QuickTileDialogGrid.maybeOf(context);
  if (grid != null) {
    return SliverList.separated(
      itemCount: count,
      separatorBuilder: (_, _) => SizedBox(height: grid.gutter),
      itemBuilder: itemBuilder,
    );
  }
  return ListView.separated(
    key: PageStorageKey<String>(name),
    itemCount: count,
    separatorBuilder: (_, _) => const SizedBox(height: 7),
    itemBuilder: itemBuilder,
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
  final String status;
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
