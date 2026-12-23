import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/input.dart' show KeyboardOnTap;
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/rendering.dart' show ShellMouseCursors;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

/// The app drawer's search field: a pill in the dark of the drawer's sheet.
///
/// It is nearly opaque rather than glass of its own: apps scroll under it,
/// and glass over the sheet's glass would be blurred again on every frame
/// the drawer slides.
class HomeDrawerSearchBar extends StatelessWidget {
  const HomeDrawerSearchBar({
    super.key,
    required this.controller,
    required this.focusNode,
    required this.onSubmit,
  });

  static const double height = 54;
  static const double maxWidth = 560;

  final TextEditingController controller;
  final FocusNode focusNode;

  /// The keyboard's search key.
  final VoidCallback onSubmit;

  static final _inputFormatters = <TextInputFormatter>[
    FilteringTextInputFormatter.deny(RegExp(r'[\u0000-\u001F\u007F]')),
  ];

  @override
  Widget build(BuildContext context) {
    final accent = context.shellTheme.accentPalette;
    final l10n = context.l10n;
    final style = ShellText.base.copyWith(
      color: ShellMediaColors.lightForeground,
      fontSize: 17,
    );
    return Semantics(
      textField: true,
      label: l10n.desktopSearchApplications,
      child: GestureDetector(
        // The whole pill takes the tap, not only the line of text.
        behavior: HitTestBehavior.opaque,
        onTap: focusNode.requestFocus,
        child: SizedBox(
          height: height,
          child: ListenableBuilder(
            listenable: Listenable.merge([controller, focusNode]),
            builder: (context, field) {
              final hasQuery = controller.text.isNotEmpty;
              return DecoratedBox(
                decoration: BoxDecoration(
                  color: ShellMediaColors.glassSurfaceStrong,
                  borderRadius: context.shellTheme.borderRadius(height / 2),
                  border: Border.all(
                    color: focusNode.hasFocus
                        ? accent.primary
                        : ShellMediaColors.lightOutline,
                  ),
                ),
                child: Row(
                  children: [
                    const SizedBox(width: 18),
                    const Icon(
                      Icons.search_rounded,
                      size: 24,
                      color: ShellMediaColors.lightForegroundSecondary,
                    ),
                    const SizedBox(width: 12),
                    Expanded(
                      child: Stack(
                        alignment: AlignmentDirectional.centerStart,
                        children: [
                          if (!hasQuery)
                            IgnorePointer(
                              child: ExcludeSemantics(
                                child: Text(
                                  l10n.desktopSearchApplications,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: style.copyWith(
                                    color: ShellMediaColors
                                        .lightForegroundSecondary,
                                  ),
                                ),
                              ),
                            ),
                          field!,
                        ],
                      ),
                    ),
                    if (hasQuery)
                      Semantics(
                        button: true,
                        label: l10n.desktopClearApplicationSearch,
                        child: GestureDetector(
                          behavior: HitTestBehavior.opaque,
                          onTap: controller.clear,
                          child: const SizedBox.square(
                            dimension: height,
                            child: Icon(
                              Icons.close_rounded,
                              size: 22,
                              color: ShellMediaColors.lightForegroundSecondary,
                            ),
                          ),
                        ),
                      )
                    else
                      const SizedBox(width: 18),
                  ],
                ),
              );
            },
            child: KeyboardOnTap(
              focusNode: focusNode,
              child: EditableText(
                controller: controller,
                focusNode: focusNode,
                mouseCursor: ShellMouseCursors.text,
                maxLines: 1,
                keyboardType: TextInputType.text,
                textInputAction: TextInputAction.search,
                // The search key opens an app; it does not end the search.
                onEditingComplete: () {},
                onSubmitted: (_) => onSubmit(),
                style: style,
                cursorColor: accent.primary,
                backgroundCursorColor:
                    ShellMediaColors.lightForegroundSecondary,
                selectionColor: accent.selection,
                inputFormatters: _inputFormatters,
              ),
            ),
          ),
        ),
      ),
    );
  }
}
