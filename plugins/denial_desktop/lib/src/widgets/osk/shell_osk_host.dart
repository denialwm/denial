import 'package:denial_flutter_sdk/models.dart'
    show DenialKeyboardConfiguration;
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../state/osk_split.dart';
import '../../state/phone_desk.dart';
import '../../state/reference_shell_controller.dart';
import '../../state/reference_shell_profile.dart';
import '../input_deck/input_deck_touchpad.dart';
import 'osk_layouts.dart';
import 'shell_osk_panel.dart';

/// Connects [ShellOskPanel] to the compositor bridge, haptics, active layout,
/// predictions, glide typing, and fcitx5 input methods.
///
/// Shared by both the slide-in edge sheet and the input-deck keyboard so both
/// presentations behave identically and differ only in layout and chrome.
class ShellOskHost extends ConsumerWidget {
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
  });

  final ShellOskPresentation presentation;
  final DenialBridge? bridge;
  final bool shortcuts;
  final ValueChanged<bool>? onShortcutsChanged;
  final VoidCallback? onStripDragStart;
  final ValueChanged<double>? onStripDragUpdate;
  final ValueChanged<double>? onStripDragEnd;
  final VoidCallback? onStripDragCancel;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final DenialBridge activeBridge = bridge ?? ref.read(denialBridgeProvider);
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
        presentation == ShellOskPresentation.sheet &&
        ref.watch(effectiveShellPresentationProvider) ==
            ReferenceShellProfile.desktop;
    final touchpadSettings = desktop
        ? ref.watch(
            shellSettingsProvider.select((settings) => settings.inputDeck),
          )
        : null;
    final settingsController = ref.read(shellSettingsProvider.notifier);

    final String? layoutName;
    final VoidCallback? onNextLayout;
    if (osk.canCyclePredictionLanguage) {
      layoutName = osk.predictionLanguageLabel;
      onNextLayout = settingsController.cycleOskPredictionLanguage;
    } else if (keyboard.layouts.length > 1) {
      layoutName = layout.label;
      onNextLayout = activeBridge.nextKeyboardLayout;
    } else {
      layoutName = null;
      onNextLayout = null;
    }

    return ShellOskPanel(
      presentation: presentation,
      layout: oskLetterLayout(layout.layout, layout.variant),
      layoutName: layoutName,
      onNextLayout: onNextLayout,
      onKeyDown: vibrate ? haptics.tick : null,
      onSwipeKey: vibrate && swipeVibrate ? haptics.textureTick : null,
      autocorrect: osk.autocorrect,
      showKeyPopup: osk.keyPopup,
      split: ref.watch(oskSplitProvider),
      onKey: (intent) => sendShellOskIntent(activeBridge, intent),
      onSuperChanged: (pressed) {
        shell.noteKeyboardSuper(pressed);
        if (pressed) {
          activeBridge.pressKeyboardKey('Super');
        } else {
          activeBridge.releaseKeyboardKey('Super');
        }
      },
      shortcuts: shortcuts,
      onShortcutsChanged: onShortcutsChanged,
      onStripDragStart: onStripDragStart,
      onStripDragUpdate: onStripDragUpdate,
      onStripDragEnd: onStripDragEnd,
      onStripDragCancel: onStripDragCancel,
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
      onSwipe: (swipe) => activeBridge.requestSwipePrediction(
        serial: swipe.serial,
        x: swipe.x,
        y: swipe.y,
        milliseconds: swipe.milliseconds,
      ),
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
  // Alt is held around the key; Ctrl travels with it. Super is already
  // down: the keyboard holds it between two taps.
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
