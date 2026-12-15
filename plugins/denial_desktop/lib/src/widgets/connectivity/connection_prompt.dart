import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../shade/quick_settings_tiles.dart';
import '../shade/shade_reference_geometry.dart';

/// Wi-Fi passwords and Bluetooth pairing use the same focused response UI.
/// In the phone dialog it takes the place of the list until answered.
class ConnectionPrompt extends StatelessWidget {
  const ConnectionPrompt({
    required this.title,
    required this.fieldLabel,
    required this.controller,
    required this.focusNode,
    required this.error,
    required this.cancelLabel,
    required this.onCancel,
    required this.submitLabel,
    required this.onSubmit,
    this.message,
    this.keyboardType = TextInputType.visiblePassword,
    this.inputFormatters,
    super.key,
  });

  final String title;
  final String? message;
  final String? fieldLabel;
  final TextEditingController controller;
  final FocusNode focusNode;
  final TextInputType keyboardType;
  final List<TextInputFormatter>? inputFormatters;
  final String? error;
  final String cancelLabel;
  final VoidCallback onCancel;
  final String submitLabel;
  final VoidCallback? onSubmit;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final grid = QuickTileDialogGrid.maybeOf(context);
    final mobile = grid != null;
    final gap = grid?.gutter ?? 9;
    final content = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            if (message != null || mobile) ...[
              Icon(
                message == null ? Icons.lock_rounded : Icons.security_rounded,
                size: mobile ? 26 : 19,
                color: theme.accent,
              ),
              const SizedBox(width: 8),
            ],
            Expanded(
              child: Text(
                title,
                maxLines: mobile ? null : 1,
                overflow: mobile ? TextOverflow.visible : TextOverflow.ellipsis,
                style: mobile
                    ? ShellText.cardTitle.copyWith(fontSize: 18)
                    : ShellText.cardTitle,
              ),
            ),
          ],
        ),
        if (message case final text?) ...[
          SizedBox(height: mobile ? gap : 6),
          Text(
            text,
            style: ShellText.base.copyWith(
              color: colors.textSecondary,
              fontSize: mobile ? 16 : 11,
              height: 1.35,
            ),
          ),
        ],
        if (fieldLabel case final label?) ...[
          SizedBox(height: gap),
          Semantics(
            textField: true,
            obscured: true,
            label: label,
            child: Container(
              constraints: BoxConstraints(minHeight: grid?.capsule ?? 0),
              alignment: AlignmentDirectional.centerStart,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              decoration: BoxDecoration(
                color: theme.cardColor(colors.panelBackground),
                borderRadius: theme.borderRadius(
                  mobile ? ShadeReferenceGeometry.cardRadius : 12,
                ),
                border: Border.all(
                  color: mobile || focusNode.hasFocus
                      ? theme.accent
                      : colors.hairline,
                ),
              ),
              child: KeyboardOnTap(
                focusNode: focusNode,
                child: EditableText(
                  controller: controller,
                  focusNode: focusNode,
                  autofocus: true,
                  obscureText: true,
                  enableSuggestions: false,
                  autocorrect: false,
                  keyboardType: keyboardType,
                  inputFormatters: inputFormatters,
                  textInputAction: TextInputAction.done,
                  onSubmitted: (_) => onSubmit?.call(),
                  style: mobile
                      ? theme.text.base.copyWith(fontSize: 18)
                      : theme.text.base,
                  cursorColor: theme.accent,
                  backgroundCursorColor: colors.textSecondary,
                  selectionColor: theme.accentPalette.container,
                ),
              ),
            ),
          ),
        ],
        if (error case final text?) ...[
          const SizedBox(height: 7),
          Text(
            text,
            style: ShellText.base.copyWith(
              color: colors.performanceBad,
              fontSize: mobile ? 14 : 10.5,
              fontWeight: FontWeight.w600,
            ),
          ),
        ],
        if (onSubmit != null || mobile) ...[
          SizedBox(height: gap),
          Row(
            mainAxisAlignment: MainAxisAlignment.end,
            children: [
              _ResponseButton(label: cancelLabel, onPressed: onCancel),
              if (onSubmit case final submit?) ...[
                SizedBox(width: grid?.gutter ?? 8),
                _ResponseButton(
                  label: submitLabel,
                  emphasized: true,
                  onPressed: submit,
                ),
              ],
            ],
          ),
        ],
      ],
    );
    if (mobile) return content;
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: colors.surfaceContainerHigh,
        borderRadius: theme.borderRadius(16),
        border: Border.all(
          color: error == null ? colors.hairlineSoft : colors.performanceBad,
        ),
      ),
      child: content,
    );
  }
}

class _ResponseButton extends StatefulWidget {
  const _ResponseButton({
    required this.label,
    required this.onPressed,
    this.emphasized = false,
  });

  final String label;
  final VoidCallback onPressed;
  final bool emphasized;

  @override
  State<_ResponseButton> createState() => _ResponseButtonState();
}

class _ResponseButtonState extends State<_ResponseButton> {
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final accent = ShellTheme.of(context).accent;
    final grid = QuickTileDialogGrid.maybeOf(context);
    if (grid != null) {
      return Expanded(
        child: SizedBox(
          height: grid.capsule,
          child: QuickTile(
            wide: true,
            isAction: true,
            active: widget.emphasized,
            icon: widget.emphasized ? Icons.check_rounded : Icons.close_rounded,
            title: widget.label,
            onTap: widget.onPressed,
          ),
        ),
      );
    }
    return Semantics(
      button: true,
      label: widget.label,
      child: FocusableActionDetector(
        mouseCursor: SystemMouseCursors.click,
        onShowFocusHighlight: (value) => setState(() => _focused = value),
        shortcuts: const <ShortcutActivator, Intent>{
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              widget.onPressed();
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: widget.onPressed,
          child: AnimatedContainer(
            duration: MediaQuery.disableAnimationsOf(context)
                ? Duration.zero
                : Motion.pill,
            decoration: BoxDecoration(
              color: widget.emphasized
                  ? context.shellTheme.accentPalette.container
                  : context.shellColors.surfaceContainerHighest,
              borderRadius: context.shellTheme.borderRadius(11),
              border: Border.all(
                color: _focused ? accent : context.shellColors.hairlineSoft,
              ),
            ),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 8),
              child: Text(
                widget.label,
                style: ShellText.cardTitle.copyWith(
                  color: widget.emphasized
                      ? context.shellTheme.accentPalette.onContainer
                      : context.shellColors.textSecondary,
                  fontSize: 11.5,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
