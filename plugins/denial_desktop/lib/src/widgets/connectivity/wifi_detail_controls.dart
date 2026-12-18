part of 'wifi_detail_surface.dart';

class _WifiCredentialPanel extends StatelessWidget {
  const _WifiCredentialPanel({
    required this.network,
    required this.controller,
    required this.focusNode,
    required this.error,
    required this.onCancel,
    required this.onSubmit,
  });

  final WifiNetwork network;
  final TextEditingController controller;
  final FocusNode focusNode;
  final String? error;
  final VoidCallback onCancel;
  final VoidCallback onSubmit;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;

    return ConnectionPrompt(
      title: l10n.wifiPasswordFor(network.ssid),
      fieldLabel: l10n.wifiPasswordField(network.ssid),
      controller: controller,
      focusNode: focusNode,
      error: error,
      cancelLabel: l10n.commonCancel,
      onCancel: onCancel,
      submitLabel: l10n.settingsConnect,
      onSubmit: onSubmit,
    );
  }
}

class _WifiNotice extends StatelessWidget {
  const _WifiNotice({required this.icon, required this.message});

  final IconData icon;
  final String message;

  @override
  Widget build(BuildContext context) {
    return DecoratedBox(
      decoration: BoxDecoration(
        color: context.shellTheme.accentPalette.mutedContainer,
        borderRadius: context.shellTheme.borderRadius(12),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
        child: Row(
          children: [
            Icon(
              icon,
              size: 16,
              color: context.shellTheme.accentPalette.onMutedContainer,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                message,
                style: ShellText.base.copyWith(
                  color: context.shellTheme.accentPalette.onMutedContainer,
                  fontSize: QuickTileDialogGrid.maybeOf(context) == null
                      ? 10.5
                      : 14,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// The connected network's captive portal asks for a sign-in; the button
/// opens its page.
class _WifiSignInNotice extends StatelessWidget {
  const _WifiSignInNotice({
    required this.message,
    required this.actionLabel,
    required this.onSignIn,
  });

  final String message;
  final String actionLabel;
  final VoidCallback onSignIn;

  @override
  Widget build(BuildContext context) {
    final palette = context.shellTheme.accentPalette;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: palette.mutedContainer,
        borderRadius: context.shellTheme.borderRadius(12),
      ),
      child: Padding(
        padding: const EdgeInsets.only(left: 10, top: 7, bottom: 7),
        child: Row(
          children: [
            Icon(
              Icons.login_rounded,
              size: 16,
              color: palette.onMutedContainer,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                message,
                maxLines: 3,
                overflow: TextOverflow.ellipsis,
                style: ShellText.base.copyWith(
                  color: palette.onMutedContainer,
                  fontSize: QuickTileDialogGrid.maybeOf(context) == null
                      ? 10.5
                      : 14,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            _WifiInlineButton(
              label: actionLabel,
              icon: Icons.open_in_new_rounded,
              onPressed: onSignIn,
            ),
          ],
        ),
      ),
    );
  }
}

class _WifiErrorNotice extends StatelessWidget {
  const _WifiErrorNotice({required this.message, required this.onDismiss});

  final String message;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    return DecoratedBox(
      decoration: BoxDecoration(
        color: context.shellColors.surfaceContainerHigh,
        borderRadius: context.shellTheme.borderRadius(12),
        border: Border.all(color: context.shellColors.performanceBad),
      ),
      child: Padding(
        padding: const EdgeInsets.only(left: 10, top: 7, bottom: 7),
        child: Row(
          children: [
            Icon(
              Icons.error_outline_rounded,
              size: 17,
              color: context.shellColors.performanceBad,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                message,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: ShellText.base.copyWith(
                  color: context.shellColors.performanceBad,
                  fontSize: QuickTileDialogGrid.maybeOf(context) == null
                      ? 10.5
                      : 14,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            _WifiInlineButton(
              label: context.l10n.wifiDismissError,
              icon: Icons.close_rounded,
              onPressed: onDismiss,
            ),
          ],
        ),
      ),
    );
  }
}

String _wifiSecurityLabel(AppLocalizations l10n, WifiSecurity security) {
  return switch (security) {
    WifiSecurity.open => l10n.wifiSecurityOpen,
    WifiSecurity.wep => l10n.wifiSecurityWep,
    WifiSecurity.wpaPersonal => l10n.wifiSecurityWpaPersonal,
    WifiSecurity.wpa3Personal => l10n.wifiSecurityWpa3Personal,
    WifiSecurity.owe => l10n.wifiSecurityEnhancedOpen,
    WifiSecurity.enterprise => l10n.wifiSecurityEnterprise,
    WifiSecurity.unknown => l10n.wifiSecurityUnsupported,
  };
}

class _WifiIconButton extends StatefulWidget {
  const _WifiIconButton({
    required this.label,
    required this.icon,
    required this.onPressed,
    this.active = false,
    this.busy = false,
    this.enabled = true,
  });

  final String label;
  final IconData icon;
  final VoidCallback onPressed;
  final bool active;
  final bool busy;
  final bool enabled;

  @override
  State<_WifiIconButton> createState() => _WifiIconButtonState();
}

class _WifiIconButtonState extends State<_WifiIconButton> {
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final accent = ShellTheme.of(context).accent;
    return Semantics(
      button: true,
      enabled: widget.enabled,
      toggled: widget.active,
      label: widget.label,
      child: FocusableActionDetector(
        enabled: widget.enabled,
        mouseCursor: widget.enabled
            ? SystemMouseCursors.click
            : SystemMouseCursors.basic,
        onShowFocusHighlight: (focused) => setState(() => _focused = focused),
        shortcuts: const <ShortcutActivator, Intent>{
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              if (widget.enabled) {
                widget.onPressed();
              }
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: widget.enabled ? widget.onPressed : null,
          child: AnimatedContainer(
            duration: MediaQuery.disableAnimationsOf(context)
                ? Duration.zero
                : Motion.pill,
            width: 36,
            height: 36,
            decoration: BoxDecoration(
              color: widget.active
                  ? context.shellTheme.accentPalette.container
                  : context.shellColors.surfaceContainerHigh,
              borderRadius: context.shellTheme.borderRadius(12),
              border: Border.all(
                color: _focused ? accent : context.shellColors.hairlineSoft,
              ),
            ),
            child: widget.busy
                ? Padding(
                    padding: const EdgeInsets.all(9),
                    child: CircularProgressIndicator(
                      strokeWidth: 2,
                      color: accent,
                    ),
                  )
                : Icon(
                    widget.icon,
                    size: 18,
                    color: widget.enabled
                        ? widget.active
                              ? context.shellTheme.accentPalette.onContainer
                              : context.shellColors.textSecondary
                        : context.shellColors.glyphInactive,
                  ),
          ),
        ),
      ),
    );
  }
}

class _WifiInlineButton extends StatefulWidget {
  const _WifiInlineButton({
    required this.label,
    required this.icon,
    required this.onPressed,
    this.enabled = true,
  });

  final String label;
  final IconData icon;
  final VoidCallback onPressed;
  final bool enabled;

  @override
  State<_WifiInlineButton> createState() => _WifiInlineButtonState();
}

class _WifiInlineButtonState extends State<_WifiInlineButton> {
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final accent = ShellTheme.of(context).accent;
    return Semantics(
      button: true,
      enabled: widget.enabled,
      label: widget.label,
      child: FocusableActionDetector(
        enabled: widget.enabled,
        mouseCursor: widget.enabled
            ? SystemMouseCursors.click
            : SystemMouseCursors.basic,
        onShowFocusHighlight: (value) => setState(() => _focused = value),
        shortcuts: const <ShortcutActivator, Intent>{
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              if (widget.enabled) {
                widget.onPressed();
              }
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: widget.enabled ? widget.onPressed : null,
          child: AnimatedContainer(
            duration: MediaQuery.disableAnimationsOf(context)
                ? Duration.zero
                : Motion.pill,
            width: QuickTileDialogGrid.maybeOf(context) == null ? 30 : 48,
            height: QuickTileDialogGrid.maybeOf(context) == null ? 30 : 48,
            decoration: BoxDecoration(
              borderRadius: context.shellTheme.borderRadius(9),
              border: _focused ? Border.all(color: accent) : null,
            ),
            child: Icon(
              widget.icon,
              size: 17,
              color: widget.enabled
                  ? context.shellColors.textSecondary
                  : context.shellColors.glyphInactive,
            ),
          ),
        ),
      ),
    );
  }
}

IconData _strengthIcon(int strength) {
  if (strength >= 70) {
    return Icons.wifi_rounded;
  }
  if (strength >= 40) {
    return Icons.network_wifi_2_bar_rounded;
  }
  if (strength > 0) {
    return Icons.network_wifi_1_bar_rounded;
  }
  return Icons.wifi_find_rounded;
}

bool _validPersonalPassword(String value) {
  return (value.length >= 8 && value.length <= 63) ||
      RegExp(r'^[0-9a-fA-F]{64}$').hasMatch(value);
}
