import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

/// The panel of the desktop's menus, on a screen [viewHeight] high.
MenuStyle desktopMenuStyle(BuildContext context, {required double viewHeight}) {
  final accent = ShellTheme.of(context).accentPalette;
  return MenuStyle(
    backgroundColor: WidgetStatePropertyAll<Color>(
      context.shellColors.panelBackgroundBottom,
    ),
    shadowColor: WidgetStatePropertyAll<Color>(context.shellColors.shadow),
    surfaceTintColor: WidgetStatePropertyAll<Color>(
      ShellMediaColors.transparentDark,
    ),
    elevation: WidgetStatePropertyAll<double>(14),
    padding: WidgetStatePropertyAll<EdgeInsetsGeometry>(
      EdgeInsets.symmetric(vertical: 4),
    ),
    minimumSize: WidgetStatePropertyAll<Size>(Size(164, 0)),
    maximumSize: WidgetStatePropertyAll<Size>(
      Size(320, (viewHeight - 16).clamp(120, 560).toDouble()),
    ),
    side: WidgetStatePropertyAll<BorderSide>(
      BorderSide(color: accent.outline, width: 1),
    ),
    shape: WidgetStatePropertyAll<OutlinedBorder>(
      RoundedRectangleBorder(
        borderRadius: context.shellTheme.outerBorderRadius(10),
      ),
    ),
    visualDensity: VisualDensity.compact,
  );
}

/// A row of the desktop's menus.
ButtonStyle desktopMenuButtonStyle(
  BuildContext context, {
  bool destructive = false,
}) {
  final accent = ShellTheme.of(context).accentPalette;
  return ButtonStyle(
    foregroundColor: WidgetStateProperty.resolveWith<Color>((states) {
      if (states.contains(WidgetState.disabled)) {
        return context.shellColors.textTertiary;
      }
      return destructive
          ? context.shellColors.performanceBad
          : context.shellColors.textPrimary;
    }),
    iconColor: WidgetStateProperty.resolveWith<Color>((states) {
      if (states.contains(WidgetState.disabled)) {
        return context.shellColors.textTertiary;
      }
      return destructive
          ? context.shellColors.performanceBad
          : context.shellColors.textSecondary;
    }),
    backgroundColor: WidgetStateProperty.resolveWith<Color>((states) {
      if (states.contains(WidgetState.hovered) ||
          states.contains(WidgetState.focused)) {
        return accent.subtle;
      }
      return ShellMediaColors.transparentDark;
    }),
    overlayColor: WidgetStatePropertyAll<Color>(
      ShellMediaColors.transparentDark,
    ),
    textStyle: WidgetStatePropertyAll<TextStyle>(
      TextStyle(
        fontFamilyFallback: ShellText.fallbackFontFamilies,
        fontSize: 12,
        height: 1.25,
        leadingDistribution: TextLeadingDistribution.even,
        fontWeight: FontWeight.w500,
        decoration: TextDecoration.none,
      ),
    ),
    padding: WidgetStatePropertyAll<EdgeInsetsGeometry>(
      EdgeInsets.symmetric(horizontal: 10),
    ),
    minimumSize: WidgetStatePropertyAll<Size>(Size(164, 28)),
    maximumSize: WidgetStatePropertyAll<Size>(Size(320, 28)),
    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
    visualDensity: VisualDensity.standard,
    shape: WidgetStatePropertyAll<OutlinedBorder>(
      RoundedRectangleBorder(borderRadius: context.shellTheme.borderRadius(6)),
    ),
    alignment: AlignmentDirectional.centerStart,
  );
}

/// The name on a row of the desktop's menus.
class DesktopMenuLabel extends StatelessWidget {
  const DesktopMenuLabel(this.label, {super.key});

  final String label;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 2),
      child: Text(
        label,
        maxLines: 1,
        softWrap: false,
        overflow: TextOverflow.ellipsis,
        textHeightBehavior: const TextHeightBehavior(
          applyHeightToFirstAscent: true,
          applyHeightToLastDescent: true,
          leadingDistribution: TextLeadingDistribution.even,
        ),
      ),
    );
  }
}

/// The line between groups of rows in the desktop's menus.
class DesktopMenuDivider extends StatelessWidget {
  const DesktopMenuDivider({super.key});

  @override
  Widget build(BuildContext context) {
    return Divider(
      height: 1,
      thickness: 1,
      indent: 6,
      endIndent: 6,
      color: context.shellColors.hairlineSoft,
    );
  }
}
