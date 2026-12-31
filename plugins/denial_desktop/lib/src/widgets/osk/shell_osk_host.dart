import 'package:denial_flutter_sdk/models.dart'
    show
        ClipboardHistoryContentKind,
        ClipboardHistoryEntry,
        ClipboardHistorySnapshot,
        DenialKeyboardConfiguration;
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../state/osk_shape.dart';
import '../../state/phone_desk.dart';
import '../../state/reference_shell_controller.dart';
import '../../state/reference_shell_profile.dart';
import '../input_deck/input_deck_touchpad.dart';
import '../../features/mobile/mobile_selection_overlay_layer.dart'
    show mobileSelectionOverlayVisibleProvider;
import 'osk_layouts.dart';
import 'shell_osk_panel.dart';

/// Connects [ShellOskPanel] to the compositor bridge, haptics, active layout,
/// predictions, glide typing, clipboard quick-paste, and fcitx5 input methods.
///
/// Shared by both the slide-in edge sheet and the input-deck keyboard so both
/// presentations behave identically and differ only in layout and chrome.
class ShellOskHost extends ConsumerStatefulWidget {
  const ShellOskHost({
    super.key,
    this.presentation = ShellOskPresentation.sheet,
    this.bridge,
    this.shortcuts = false,
    this.onShortcutsChanged,
    this.onStripDragStart,
    this.onStripDragUpdate,
    this.onStripDragEnd,
    this.onStripDragCancel,
    this.onTyped,
  });

  final ShellOskPresentation presentation;
  final DenialBridge? bridge;
  final bool shortcuts;
  final ValueChanged<bool>? onShortcutsChanged;
  final VoidCallback? onStripDragStart;
  final ValueChanged<double>? onStripDragUpdate;
  final ValueChanged<double>? onStripDragEnd;
  final VoidCallback? onStripDragCancel;

  /// Every key that types, but no shortcut.
  final VoidCallback? onTyped;

  @override
  ConsumerState<ShellOskHost> createState() => _ShellOskHostState();
}

class _ShellOskHostState extends ConsumerState<ShellOskHost> {
  int? _pastedClipboardRevision;

  static ClipboardHistoryEntry? _activeTextClipboardEntry(
    ClipboardHistorySnapshot? snapshot,
  ) {
    if (snapshot == null || snapshot.locked || snapshot.entries.isEmpty) {
      return null;
    }
    ClipboardHistoryEntry? current;
    final activeId = snapshot.activeId;
    if (activeId != null) {
      for (final entry in snapshot.entries) {
        if (entry.id == activeId) {
          current = entry;
          break;
        }
      }
    }
    current ??= snapshot.entries.first;
    if (current.kind != ClipboardHistoryContentKind.text) {
      return null;
    }
    final preview = current.preview.replaceAll(RegExp(r'\s+'), ' ').trim();
    return preview.isEmpty ? null : current;
  }

  @override
  Widget build(BuildContext context) {
    final DenialBridge activeBridge =
        widget.bridge ?? ref.read(denialBridgeProvider);
    final haptics = ref.read(hapticsServiceProvider);
    // Read now: the keyboard lets go of Super as it closes, after this
    // widget is gone.
    final shell = ref.read(referenceShellProvider.notifier);
    final (vibrate, swipeVibrate, osk) = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          settings.sound.keyboardVibration,
          settings.sound.swipeVibration,
          settings.osk,
        ),
      ),
    );
    final keyboard =
        ref.watch(
          keyboardConfigurationProvider.select((state) => state.configuration),
        ) ??
        const DenialKeyboardConfiguration.defaults();
    final layout = keyboard.active;
    // In desktop mode the sheet carries the input deck's touchpad, where
    // its split board has the room.
    final desktop =
        widget.presentation == ShellOskPresentation.sheet &&
        ref.watch(effectiveShellPresentationProvider) ==
            ReferenceShellProfile.desktop;
    final touchpadSettings = desktop
        ? ref.watch(
            shellSettingsProvider.select((settings) => settings.inputDeck),
          )
        : null;
    final settingsController = ref.read(shellSettingsProvider.notifier);
    final clipboardSnapshot = ref.watch(
      clipboardHistoryProvider.select((state) => state.snapshot),
    );
    final selectionOverlayVisible = ref.watch(
      mobileSelectionOverlayVisibleProvider,
    );
    final activeClipboard = _activeTextClipboardEntry(clipboardSnapshot);
    final clipboardRevision = clipboardSnapshot?.revision;
    final clipboardPreview =
        !selectionOverlayVisible &&
            activeClipboard != null &&
            clipboardRevision != _pastedClipboardRevision
        ? activeClipboard.preview.replaceAll(RegExp(r'\s+'), ' ').trim()
        : null;

    final String? layoutName;
    final VoidCallback? onNextLayout;
    VoidCallback? onLanguageKeyHeld;
    if (osk.canCyclePredictionLanguage) {
      layoutName = osk.predictionLanguageLabel;
      onNextLayout = settingsController.cycleOskPredictionLanguage;
      // The tap is taken by the languages: holding the key switches layouts.
      if (keyboard.layouts.length > 1) {
        onLanguageKeyHeld = activeBridge.nextKeyboardLayout;
      }
    } else if (keyboard.layouts.length > 1) {
      layoutName = layout.label;
      onNextLayout = activeBridge.nextKeyboardLayout;
    } else {
      layoutName = null;
      onNextLayout = null;
    }

    final shape = ref.watch(oskShapeProvider);
    return ShellOskPanel(
      presentation: widget.presentation,
      layout: oskLetterLayout(layout.layout, layout.variant),
      layoutName: layoutName,
      onNextLayout: onNextLayout,
      onLanguageKeyHeld: onLanguageKeyHeld,
      onKeyDown: vibrate ? haptics.tick : null,
      onSwipeKey: vibrate && swipeVibrate ? haptics.textureTick : null,
      autocorrect: osk.autocorrect,
      autoCapitals: osk.autoCapitals,
      showKeyPopup: osk.keyPopup,
      split: shape.split,
      height: shape.height,
      onKey: (intent) {
        if (!intent.ctrl && !intent.alt) widget.onTyped?.call();
        sendShellOskIntent(activeBridge, intent);
      },
      onSuperChanged: (pressed) {
        shell.noteKeyboardSuper(pressed);
        if (pressed) {
          activeBridge.pressKeyboardKey('Super');
        } else {
          activeBridge.releaseKeyboardKey('Super');
        }
      },
      onShiftChanged: (held) {
        if (held) {
          activeBridge.pressKeyboardKey('Shift');
        } else {
          activeBridge.releaseKeyboardKey('Shift');
        }
      },
      shortcuts: widget.shortcuts,
      onShortcutsChanged: widget.onShortcutsChanged,
      onStripDragStart: widget.onStripDragStart,
      onStripDragUpdate: widget.onStripDragUpdate,
      onStripDragEnd: widget.onStripDragEnd,
      onStripDragCancel: widget.onStripDragCancel,
      touchpad: touchpadSettings == null
          ? null
          : InputDeckTouchpad(bridge: activeBridge, settings: touchpadSettings),
      textInputState: activeBridge.currentTextInputState,
      textInputStates: activeBridge.textInputStates,
      predictions: activeBridge.textPredictions,
      onPredict: (word) => activeBridge.requestTextPrediction(
        serial: word.serial,
        word: word.word,
        touchX: word.touchX,
        touchY: word.touchY,
        manualCapital: word.manualCapital,
      ),
      onSwipe: (swipe) {
        widget.onTyped?.call();
        activeBridge.requestSwipePrediction(
          serial: swipe.serial,
          x: swipe.x,
          y: swipe.y,
          milliseconds: swipe.milliseconds,
        );
      },
      clipboardPreview: clipboardPreview,
      onPasteClipboard: clipboardPreview == null
          ? null
          : () {
              if (vibrate) haptics.tick();
              activeBridge.sendKeyboardPaste();
              setState(() {
                _pastedClipboardRevision = clipboardRevision;
              });
            },
      inputMethodPanels: activeBridge.inputMethodPanels,
      inputMethodPanel: activeBridge.currentInputMethodPanel,
      onInputMethod: activeBridge.switchInputMethod,
      onCandidate: activeBridge.selectInputMethodCandidate,
      onCandidatePage: (forward) =>
          activeBridge.turnInputMethodPage(forward: forward),
    );
  }
}

void sendShellOskIntent(DenialBridge bridge, ShellOskKeyIntent intent) {
  // Alt is held around the key; Ctrl travels with it. Super and Shift are
  // already down: the keyboard holds them.
  if (intent.alt) bridge.pressKeyboardKey('Alt');
  switch (intent.action) {
    case ShellOskKeyAction.text:
      bridge.sendKeyboardText(intent.text ?? '');
    case ShellOskKeyAction.key:
      bridge.sendKeyboardKey(intent.key ?? '', ctrl: intent.ctrl);
    case ShellOskKeyAction.space:
      if (intent.ctrl || intent.alt || intent.superKey) {
        bridge.sendKeyboardKey(intent.key ?? 'space', ctrl: intent.ctrl);
      } else {
        bridge.sendKeyboardText(' ');
      }
    case ShellOskKeyAction.backspace:
      bridge.sendKeyboardKey(intent.key ?? 'BackSpace', ctrl: intent.ctrl);
    case ShellOskKeyAction.enter:
      bridge.sendKeyboardKey(intent.key ?? 'Return', ctrl: intent.ctrl);
    case ShellOskKeyAction.replace:
      bridge.sendKeyboardReplace(intent.replaced ?? '', intent.text ?? '');
  }
  if (intent.alt) bridge.releaseKeyboardKey('Alt');
}
