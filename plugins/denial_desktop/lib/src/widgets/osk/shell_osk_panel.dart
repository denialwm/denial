import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart'
    show ValueListenable, listEquals, setEquals;
import 'package:flutter/gestures.dart';
import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/scheduler.dart' show Ticker;
import 'package:flutter/widgets.dart';
import 'package:flutter_svg/flutter_svg.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import 'package:denial_desktop/src/state/reference_shell_metrics.dart';
import 'package:denial_desktop/src/widgets/osk/osk_denial_mark.dart';
import 'package:denial_desktop/src/widgets/osk/osk_layouts.dart';

enum ShellOskKeyAction { text, key, space, backspace, enter, replace }

/// Visual presentation of [ShellOskPanel]: the compact bottom slide-in sheet
/// or the spacious input-deck keyboard with number/function row and full wings.
enum ShellOskPresentation { sheet, deck }

class ShellOskKeyIntent {
  const ShellOskKeyIntent._({
    required this.action,
    this.text,
    this.key,
    this.ctrl = false,
    this.alt = false,
    this.superKey = false,
    this.replaced,
  });

  const ShellOskKeyIntent.text(String value)
    : this._(action: ShellOskKeyAction.text, text: value);

  const ShellOskKeyIntent.key(
    String value, {
    bool ctrl = false,
    bool alt = false,
    bool superKey = false,
  }) : this._(
         action: ShellOskKeyAction.key,
         key: value,
         ctrl: ctrl,
         alt: alt,
         superKey: superKey,
       );

  const ShellOskKeyIntent.space({
    bool ctrl = false,
    bool alt = false,
    bool superKey = false,
  }) : this._(
         action: ShellOskKeyAction.space,
         text: ' ',
         key: 'space',
         ctrl: ctrl,
         alt: alt,
         superKey: superKey,
       );

  const ShellOskKeyIntent.backspace({
    bool ctrl = false,
    bool alt = false,
    bool superKey = false,
  }) : this._(
         action: ShellOskKeyAction.backspace,
         key: 'BackSpace',
         ctrl: ctrl,
         alt: alt,
         superKey: superKey,
       );

  const ShellOskKeyIntent.enter({
    bool ctrl = false,
    bool alt = false,
    bool superKey = false,
  }) : this._(
         action: ShellOskKeyAction.enter,
         key: 'Return',
         ctrl: ctrl,
         alt: alt,
         superKey: superKey,
       );

  /// Replaces [replaced], the text just before the cursor, with [text].
  const ShellOskKeyIntent.replace(String replaced, String text)
    : this._(action: ShellOskKeyAction.replace, text: text, replaced: replaced);

  final ShellOskKeyAction action;
  final String? text;
  final String? key;
  final bool ctrl;
  final bool alt;

  /// The keyboard holds Super down while the key goes: a key, never text.
  final bool superKey;
  final String? replaced;
}

/// The word being typed, for suggestions.
class ShellOskWordRequest {
  const ShellOskWordRequest({
    required this.serial,
    required this.word,
    required this.touchX,
    required this.touchY,
    required this.manualCapital,
  });

  final int serial;
  final String word;

  /// Where each letter's key was touched, in key pitches from its center;
  /// NaN when unknown. One per character, or both empty.
  final List<double> touchX;
  final List<double> touchY;

  /// The user capitalized the first letter, not automatic capitals.
  final bool manualCapital;
}

/// A finger's path across the letters, from touch down to lift.
class ShellOskSwipe {
  const ShellOskSwipe({
    required this.serial,
    required this.x,
    required this.y,
    required this.milliseconds,
  });

  /// Shares [ShellOskWordRequest.serial]'s count: the newest request wins.
  final int serial;

  /// One entry per sample: [x] in letter pitches right of the center of the
  /// top letter row's first key, [y] in row pitches below it,
  /// [milliseconds] since the finger landed, never decreasing.
  final List<double> x;
  final List<double> y;
  final List<int> milliseconds;
}

/// The software keyboard's keys.
///
/// One recognizer takes every touch on the panel and maps it to the key
/// whose square band contains it, gaps and margins included. A key types
/// when its finger lifts, or when the next finger lands first. Shift and
/// Backspace act as soon as they are touched.
///
/// With [predictions] the panel shows suggestions for the word being typed
/// above the keys, corrects a mistyped word when a space or punctuation
/// follows it, and undoes that correction on the next Backspace. Space
/// tapped twice after a word ends the sentence: a full stop and one space.
///
/// With [onSwipe] too, a finger that lands on a letter and travels past its
/// neighbours swipes instead of typing: it leaves a trail in the accent
/// color, and its path goes to [onSwipe] when it lifts.
///
/// Esc, Tab, Ctrl, Alt and the four arrows sit at the sides of a landscape
/// panel, and in a row above the keys of a portrait one while [shortcuts];
/// a key at the strip's right end shows and hides that row. Ctrl and Alt
/// hold for the next key; Backspace and the arrows repeat while held. A
/// Shift the user turned on goes with those keys too, see [onShiftChanged].
///
/// The letters follow [layout]. With [onNextLayout] a language key beside
/// the numbers key switches to the next layout, and the space bar names
/// the current one, [layoutName]. Holding that key runs
/// [onLanguageKeyHeld].
class ShellOskPanel extends StatefulWidget {
  const ShellOskPanel({
    super.key,
    this.presentation = ShellOskPresentation.sheet,
    this.layout,
    this.layoutName,
    this.onNextLayout,
    this.onLanguageKeyHeld,
    this.onKey,
    this.onSuperChanged,
    this.onShiftChanged,
    this.onKeyDown,
    this.onSwipeKey,
    this.autocorrect = true,
    this.autoCapitals = true,
    this.showKeyPopup = true,
    this.split = true,
    this.height = 1.0,
    this.textInputState,
    this.textInputStates,
    this.predictions,
    this.onPredict,
    this.onSwipe,
    this.clipboardPreview,
    this.onPasteClipboard,
    this.inputMethodPanels,
    this.onCandidate,
    this.onCandidatePage,
    this.inputMethodPanel = DenialInputMethodPanel.empty,
    this.onInputMethod,
    this.shortcuts = false,
    this.onShortcutsChanged,
    this.onStripDragStart,
    this.onStripDragUpdate,
    this.onStripDragEnd,
    this.onStripDragCancel,
    this.touchpad,
  });

  final ShellOskPresentation presentation;

  /// The letters to show; US QWERTY without one.
  final OskLetterLayout? layout;
  final String? layoutName;
  final VoidCallback? onNextLayout;

  /// A long press on the language key, where a tap already switches something
  /// else: the next layout while [onNextLayout] cycles prediction languages.
  final VoidCallback? onLanguageKeyHeld;

  final ValueChanged<ShellOskKeyIntent>? onKey;

  /// Presses Super, or lets it go. A tap on the Super key holds it down
  /// until the next tap, so Super+Tab cycles windows and Super with the
  /// touchpad moves them. Let go with nothing in between, Super alone opens
  /// the applications.
  final ValueChanged<bool>? onSuperChanged;

  /// Presses Shift, or lets it go. A Shift the user turned on, never one of
  /// automatic capitals, is down for the arrows, Tab and the other keys that
  /// type no text, and for taps and clicks in the app. Text has the capitals
  /// and symbols it needs without it: typing lets it go, and so does turning
  /// Shift off.
  final ValueChanged<bool>? onShiftChanged;

  /// A finger landed on a key.
  final VoidCallback? onKeyDown;

  /// A swiping finger crossed onto another key.
  final VoidCallback? onSwipeKey;

  /// Replaces a mistyped word with its top correction on space or punctuation.
  final bool autocorrect;

  /// Turns Shift on by itself where the editor wants a capital; without it
  /// only the user does.
  final bool autoCapitals;

  /// Shows a key bubble above the finger while a key is pressed.
  final bool showKeyPopup;

  /// A panel wide enough for it splits in two halves
  /// ([ReferenceShellMetrics.oskSplit]); without it the panel stays whole.
  final bool split;

  /// The keys' height against the tuned one, as the panel around them.
  final double height;

  /// Initial editor state when the keyboard mounts; [textInputStates] delivers
  /// subsequent updates.
  final DenialTextInputState? textInputState;

  /// The focused editor's state; its content type drives automatic
  /// capitals and the first layer.
  final Stream<DenialTextInputState>? textInputStates;

  /// Answers to [onPredict]. Without them the panel has no strip.
  final Stream<DenialTextPrediction>? predictions;
  final ValueChanged<ShellOskWordRequest>? onPredict;
  final ValueChanged<ShellOskSwipe>? onSwipe;

  /// Latest plain-text clipboard entry offered for one-tap paste when the
  /// suggestion strip has no active word predictions.
  final String? clipboardPreview;
  final VoidCallback? onPasteClipboard;

  /// An input method's candidates while it composes: the strip shows them
  /// in place of suggestions, and [onCandidate] picks one by its index.
  /// [onCandidatePage] turns forward with true.
  final Stream<DenialInputMethodPanel>? inputMethodPanels;
  final ValueChanged<int>? onCandidate;
  final ValueChanged<bool>? onCandidatePage;

  /// The input method panel when the keyboard opens; [inputMethodPanels]
  /// brings its changes.
  final DenialInputMethodPanel inputMethodPanel;

  /// Makes fcitx's input method of this name the active one. With it, while
  /// fcitx composes the editor and has two or more input methods, the
  /// language key cycles them in place of [onNextLayout], the space bar
  /// names the active one, and the letters follow its layout.
  final ValueChanged<String>? onInputMethod;

  /// A portrait panel shows its row of shortcut keys.
  final bool shortcuts;
  final ValueChanged<bool>? onShortcutsChanged;

  /// Vertical drags on the suggestion strip close the sheet alongside the
  /// handle directly above it.
  final VoidCallback? onStripDragStart;
  final ValueChanged<double>? onStripDragUpdate;
  final ValueChanged<double>? onStripDragEnd;
  final VoidCallback? onStripDragCancel;

  /// Shown between a split board's halves where it fits: the touchpad of
  /// desktop mode.
  final Widget? touchpad;

  /// The input deck's keyboard, in letters: ten of them between a narrow
  /// column of one key a row and the arrows.
  static const _deckLeftColumns = 1.4;
  static const _deckRightColumns = 2.6;
  static const deckColumns = 10 + _deckLeftColumns + _deckRightColumns;

  @override
  State<ShellOskPanel> createState() => _ShellOskPanelState();
}

enum _Shift { off, once, locked }

enum _AutoCapitals { none, sentences, words }

/// zwp_text_input_v3 content hints and purposes the panel acts on.
abstract final class _ContentType {
  static const hintCompletion = 0x1;
  static const hintSpellcheck = 0x2;
  static const hintAutoCapitalization = 0x4;
  static const hintLowercase = 0x8;
  static const hintUppercase = 0x10;
  static const hintTitlecase = 0x20;
  static const hintHidden = 0x40;
  static const hintSensitive = 0x80;
  static const hintLatin = 0x100;
  static const hintMultiline = 0x200;

  static const purposeNormal = 0;
  static const purposeAlpha = 1;
  static const purposeName = 7;
  static const numericPurposes = {2, 3, 4, 9};
}

class _Touch {
  _Touch(this.key, this.position);

  _PlacedKey key;
  Offset position;
  final Stopwatch held = Stopwatch()..start();

  /// The key already acted; lifting the finger only releases it.
  bool done = false;

  /// A repeating key (such as Backspace) has fired at least one repeat while held.
  bool repeated = false;
  Timer? longPress;

  /// Accented letters a long press opened, and the one under the finger.
  List<String>? accents;
  int accent = 0;

  /// Where the finger went and when, while it may still swipe.
  List<({Offset position, Duration time})>? path;

  /// The finger swipes: it types no key, and its path is the word.
  bool swiping = false;

  /// The key under a swiping finger.
  _OskKeySpec? swipeKey;
}

/// A correction the next Backspace takes back.
class _Autocorrection {
  const _Autocorrection(this.typed, this.correction, this.separator);

  final String typed;
  final String correction;
  final String separator;
}

class _SwipedWord {
  const _SwipedWord(this.prefix, this.word, this.alternatives);

  final String prefix;
  final String word;
  final List<String> alternatives;
}

class _StripSuggestions {
  const _StripSuggestions({required this.words, this.autoCommit = false});

  const _StripSuggestions.empty() : words = const [], autoCommit = false;

  final List<String> words;

  /// True when Space or punctuation automatically commits [words.first].
  final bool autoCommit;
}

/// Every row but the bottom one is this much taller than it.
const _tallRow = 1.067;

/// Height of the deck's top number/function row relative to the bottom row.
const _deckTopRow = 0.84;

const _separators = ' \n.,!?;:';
const _punctuation = '.,!?;:';

/// What a sentence may end with before its full stop: a letter, a digit, an
/// emoji, or a mark that closes a word.
final _sentenceEnd = RegExp(
  r"""[\p{L}\p{M}\p{N}\p{So}\p{Sk}'"\u2019\u201D\u00BB)\]%]$""",
  unicode: true,
);

class _ShellOskPanelState extends State<ShellOskPanel> {
  static const _shiftDoubleTap = Duration(milliseconds: 350);
  static const _spaceDoubleTap = Duration(milliseconds: 1100);
  static const _longPress = Duration(milliseconds: 450);
  static const _repeatDelay = Duration(milliseconds: 400);
  static const _repeatInterval = Duration(milliseconds: 55);
  static const _editorSyncGrace = Duration(milliseconds: 200);

  /// How far a finger travels from where it landed, in key pitches, before
  /// it swipes: past the next key, so a finger that slides onto its
  /// neighbour still types the neighbour.
  static const _swipeStart = 1.0;

  /// Samples kept of one swipe; deniald takes no more.
  static const _swipeSamples = 4096;

  late final _OskTouchRecognizer _recognizer = _OskTouchRecognizer(this);
  final _pressed = _PressedKeys();
  final _popup = ValueNotifier<_Bubble?>(null);
  final _trail = _SwipeTrail();
  final _touches = <int, _Touch>{};
  _OskGeometry? _geometry;
  bool _visible = true;

  _OskLayer _layer = _OskLayer.letters;
  _Shift _shift = _Shift.off;

  /// Shift was set by automatic capitals, which may also clear it.
  bool _shiftAutomatic = false;

  /// The user tapped Shift since the editor began: a Shift that is on and
  /// not automatic is theirs, not one the editor asked for.
  bool _shiftTapped = false;

  /// What [ShellOskPanel.onShiftChanged] last said.
  bool _shiftHeld = false;
  bool _ctrlArmed = false;
  bool _altArmed = false;
  bool _superArmed = false;

  /// Ctrl shows on the symbols key, which a long press armed it from: no
  /// Ctrl key is on screen.
  bool _ctrlOnSymbols = true;
  Duration? _lastShiftDown;
  Timer? _repeat;

  StreamSubscription<DenialTextInputState>? _inputSubscription;
  DenialTextInputState? _input;

  /// The end of what was typed into the focused editor, as far as the panel
  /// knows, and whether it reaches back to the editor's activation.
  String _typed = '';
  bool _typedFromStart = false;

  /// True once [_typed] has held known text in this editor session (typed or
  /// reported by the editor), so extra Backspaces at empty keep start-of-field
  /// capitalization instead of treating the box as unknown pre-existing text.
  bool _typedSinceBegin = false;

  StreamSubscription<DenialTextPrediction>? _predictionSubscription;
  final _strip = ValueNotifier<_StripSuggestions>(
    const _StripSuggestions.empty(),
  );
  int _predictionSerial = 0;

  StreamSubscription<DenialInputMethodPanel>? _candidateSubscription;
  final _candidates = ValueNotifier<DenialInputMethodPanel>(
    DenialInputMethodPanel.empty,
  );

  /// The word last asked about, and its answer once it came.
  String? _requestedWord;
  DenialTextPrediction? _prediction;

  /// Where each letter of the current word was touched; see
  /// [ShellOskWordRequest.touchX].
  final _wordTouches = <Offset>[];
  bool _wordManualCapital = false;
  Set<String> _languages = const {};
  final _rejectedCorrections = <String>{};
  _Autocorrection? _undo;
  _SwipedWord? _swiped;
  bool _autoSpace = false;

  /// The spaces a second tap on Space turns into a full stop, until the next
  /// action: the one just tapped, and the one a suggestion put before it.
  String? _tappedSpaces;
  final _lastOskEdit = Stopwatch();
  int? _pendingSwipeSerial;
  _Shift _pendingSwipeShift = _Shift.off;

  @override
  void initState() {
    super.initState();
    if (widget.textInputState != null) {
      _input = widget.textInputState;
      _beginEditor();
    }
    _inputSubscription = widget.textInputStates?.listen(_handleInput);
    _listenPredictions();
    _listenCandidates();
  }

  void _listenCandidates() {
    _candidates.value = widget.inputMethodPanel;
    _candidateSubscription = widget.inputMethodPanels?.listen((panel) {
      final before = _candidates.value;
      _candidates.value = panel;
      if (before.current != panel.current ||
          !listEquals(before.methods, panel.methods)) {
        setState(() {});
      }
    });
  }

  /// fcitx composes the editor: its active input method, when the keyboard
  /// follows fcitx's.
  DenialInputMethod? get _inputMethod {
    if (widget.onInputMethod == null || _input?.inputMethod != true) {
      return null;
    }
    return _candidates.value.currentMethod;
  }

  /// The language key's action: fcitx's next input method while it
  /// composes, else [ShellOskPanel.onNextLayout].
  VoidCallback? get _onNextLayout {
    if (_inputMethod != null) {
      final next = _candidates.value.nextMethod;
      final onInputMethod = widget.onInputMethod;
      if (next == null || onInputMethod == null) return null;
      return () => onInputMethod(next.name);
    }
    return widget.onNextLayout;
  }

  /// The language key's long press. An input method brings its own layout,
  /// so there is none to switch while one composes.
  VoidCallback? get _onLanguageKeyHeld =>
      _inputMethod == null ? widget.onLanguageKeyHeld : null;

  String? get _layoutName {
    final method = _inputMethod;
    if (method != null) return method.label;
    return widget.layoutName;
  }

  @override
  void didUpdateWidget(ShellOskPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.textInputStates != widget.textInputStates) {
      unawaited(_inputSubscription?.cancel());
      _inputSubscription = widget.textInputStates?.listen(_handleInput);
    }
    if (oldWidget.predictions != widget.predictions) {
      unawaited(_predictionSubscription?.cancel());
      _listenPredictions();
    }
    if (oldWidget.inputMethodPanels != widget.inputMethodPanels) {
      unawaited(_candidateSubscription?.cancel());
      _listenCandidates();
    }
    // An automatic Shift must not open the other letters of a script without
    // capitals, nor outlast the setting.
    if (oldWidget.layout != widget.layout ||
        oldWidget.autoCapitals != widget.autoCapitals) {
      _updateAutoShift();
    }
    // Only a split sheet has a Super key: a board turned whole must not
    // keep it down with no key to let it go.
    if (_superArmed &&
        oldWidget.split &&
        !widget.split &&
        widget.presentation == ShellOskPresentation.sheet) {
      _superArmed = false;
      widget.onSuperChanged?.call(false);
    }
  }

  void _listenPredictions() {
    _predictionSubscription = widget.predictions?.listen(_handlePrediction);
    // An empty word tells which languages are installed.
    widget.onPredict?.call(
      ShellOskWordRequest(
        serial: ++_predictionSerial,
        word: '',
        touchX: const [],
        touchY: const [],
        manualCapital: false,
      ),
    );
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final visible = TickerMode.valuesOf(context).enabled;
    if (visible == _visible) return;
    _visible = visible;
    // The mobile sheet is retained while hidden: each showing starts fresh.
    _releaseAll();
    _beginEditor();
  }

  @override
  void dispose() {
    unawaited(_inputSubscription?.cancel());
    unawaited(_predictionSubscription?.cancel());
    unawaited(_candidateSubscription?.cancel());
    _releaseAll();
    if (_superArmed) widget.onSuperChanged?.call(false);
    _holdShift(false);
    _recognizer.dispose();
    _pressed.dispose();
    _popup.dispose();
    _trail.dispose();
    _strip.dispose();
    _candidates.dispose();
    super.dispose();
  }

  void _handleInput(DenialTextInputState input) {
    final previous = _input;
    _input = input;
    final begins =
        input.active &&
        (previous == null ||
            !previous.active ||
            previous.activationSerial != input.activationSerial ||
            previous.contentPurpose != input.contentPurpose ||
            previous.contentHint != input.contentHint);
    if (begins) {
      setState(_beginEditor);
    } else if (input.inputMethod != previous?.inputMethod) {
      // An input method takes the field a moment after it opens: drop the
      // sentence capital and suggestions it would turn into other words.
      setState(() {
        _requestedWord = null;
        _prediction = null;
        _strip.value = const _StripSuggestions.empty();
        _updateAutoShift();
      });
    } else {
      final enterChanged =
          input.enterAction != previous?.enterAction ||
          input.active != previous?.active;
      var needsRebuild = enterChanged;
      if (input.active &&
          input.textBeforeCursor != null &&
          (input.textBeforeCursor != previous?.textBeforeCursor ||
              input.textBeforeCursorAtStart !=
                  previous?.textBeforeCursorAtStart)) {
        final before = input.textBeforeCursor!;
        final cleared = before.isEmpty && _typed.isNotEmpty;
        final atEmptyStart =
            before.isEmpty && input.textBeforeCursorAtStart && !_typedFromStart;
        final settled =
            !_lastOskEdit.isRunning || _lastOskEdit.elapsed >= _editorSyncGrace;
        if ((before != _typed && (cleared || settled)) ||
            (before == _typed && atEmptyStart)) {
          final beforeShift = _shift;
          _typed = before;
          _typedFromStart = input.textBeforeCursorAtStart;
          if (before.isNotEmpty) _typedSinceBegin = true;
          _undo = null;
          _swiped = null;
          _autoSpace = false;
          _wordTouches.clear();
          _wordManualCapital = false;
          _updateAutoShift();
          _wordChanged();
          if (_shift != beforeShift) needsRebuild = true;
        }
      }
      if (needsRebuild) setState(() {});
    }
  }

  void _noteOskEdit() {
    _lastOskEdit
      ..reset()
      ..start();
  }

  bool get _isNumericEditor {
    final input = _input;
    return input != null &&
        input.active &&
        _ContentType.numericPurposes.contains(input.contentPurpose);
  }

  DenialTextInputEnterAction get _enterAction {
    final input = _input;
    if (input == null ||
        !input.active ||
        _ctrlArmed ||
        _altArmed ||
        _superArmed) {
      return DenialTextInputEnterAction.standard;
    }
    return input.enterAction;
  }

  void _beginEditor() {
    final input = _input;
    final active = input != null && input.active;
    final before = active ? input.textBeforeCursor : null;
    if (before != null) {
      _typed = before;
      _typedFromStart = input!.textBeforeCursorAtStart;
      _typedSinceBegin = before.isNotEmpty;
    } else {
      _typed = '';
      _typedFromStart = true;
      _typedSinceBegin = false;
    }
    // Super stays down: Super+Tab moves to another window, and with it
    // to another editor, between two Tabs.
    _ctrlArmed = false;
    _altArmed = false;
    _holdShift(false);
    _shiftTapped = false;
    _undo = null;
    _swiped = null;
    _autoSpace = false;
    _tappedSpaces = null;
    _rejectedCorrections.clear();
    _lastOskEdit
      ..stop()
      ..reset();
    _pendingSwipeSerial = null;
    _wordTouches.clear();
    _wordManualCapital = false;
    _requestedWord = null;
    _prediction = null;
    _strip.value = const _StripSuggestions.empty();
    _layer = _isNumericEditor ? _OskLayer.numbers : _OskLayer.letters;
    _shiftAutomatic = false;
    _shift =
        active &&
            widget.autoCapitals &&
            _layout.hasCapitals &&
            input.contentHint & _ContentType.hintUppercase != 0
        ? _Shift.locked
        : _Shift.off;
    _updateAutoShift();
  }

  _AutoCapitals get _autoCapitals {
    final input = _input;
    // An input method composes what the keys spell; a capital changes it.
    if (!widget.autoCapitals ||
        input == null ||
        !input.active ||
        input.inputMethod ||
        !_layout.hasCapitals) {
      return _AutoCapitals.none;
    }
    final hint = input.contentHint;
    const refused =
        _ContentType.hintLowercase |
        _ContentType.hintHidden |
        _ContentType.hintSensitive;
    if (hint & refused != 0) return _AutoCapitals.none;
    if (hint & _ContentType.hintTitlecase != 0 ||
        input.contentPurpose == _ContentType.purposeName) {
      return _AutoCapitals.words;
    }
    if (hint & _ContentType.hintAutoCapitalization != 0) {
      return _AutoCapitals.sentences;
    }
    // Multiline and Latin are structural/script hints, not a refusal of
    // automatic capitals.
    final meaningful =
        hint & ~(_ContentType.hintMultiline | _ContentType.hintLatin);
    // An editor that states other hints without capitals does not want them.
    if (meaningful != 0 || input.legacy) return _AutoCapitals.none;
    return input.contentPurpose == _ContentType.purposeNormal ||
            input.contentPurpose == _ContentType.purposeAlpha
        ? _AutoCapitals.sentences
        : _AutoCapitals.none;
  }

  bool get _wantsCapital {
    final mode = _autoCapitals;
    if (mode == _AutoCapitals.none || _layer != _OskLayer.letters) {
      return false;
    }
    if (_typed.isEmpty) return _typedFromStart;
    final last = _typed[_typed.length - 1];
    if (last == '\n') return true;
    if (last != ' ') return false;
    if (mode == _AutoCapitals.words) return true;
    final sentence = _typed.trimRight();
    if (sentence.isEmpty) return _typedFromStart;
    return '.!?'.contains(sentence[sentence.length - 1]);
  }

  /// Turns automatic Shift on where a capital is due and off where it is
  /// no longer, leaving a Shift the user chose alone.
  void _updateAutoShift() {
    if (_shift == _Shift.locked) return;
    final wanted = _wantsCapital;
    if (wanted && _shift == _Shift.off) {
      _shift = _Shift.once;
      _shiftAutomatic = true;
    } else if (!wanted && _shift == _Shift.once && _shiftAutomatic) {
      _shift = _Shift.off;
      _shiftAutomatic = false;
    }
  }

  /// Shift is on because the user turned it on.
  bool get _shiftPressed =>
      _shiftTapped && _shift != _Shift.off && !_shiftAutomatic;

  void _holdShift(bool held) {
    if (held == _shiftHeld) return;
    _shiftHeld = held;
    widget.onShiftChanged?.call(held);
  }

  /// Sends text, or a Space, Enter or Backspace that edits it.
  void _type(ShellOskKeyIntent intent) {
    _holdShift(false);
    widget.onKey?.call(intent);
  }

  void _remember(String text) {
    if (text.isNotEmpty) _typedSinceBegin = true;
    _typed += text;
    if (_typed.length > 64) {
      _typed = _typed.substring(_typed.length - 32);
      _typedFromStart = false;
    }
  }

  /// The cursor moved or text changed in a way the panel cannot follow.
  void _forgetTyped() {
    _typed = '';
    _typedFromStart = false;
  }

  void _replaceTyped(String replaced, String text) {
    if (_typed.endsWith(replaced)) {
      _typed = _typed.substring(0, _typed.length - replaced.length) + text;
    } else {
      _forgetTyped();
    }
  }

  // Words.

  static bool _isWordCharacter(String character) =>
      character == "'" || character.toLowerCase() != character.toUpperCase();

  /// The word just before the cursor.
  String get _word {
    var start = _typed.length;
    while (start > 0 && _isWordCharacter(_typed[start - 1])) {
      start--;
    }
    while (start < _typed.length && _typed[start] == "'") {
      start++;
    }
    return _typed.substring(start);
  }

  /// Suggestions suit the editor, and no input method offers its own.
  bool get _predicts {
    final input = _input;
    if (widget.onPredict == null || input == null || !input.active) {
      return false;
    }
    if (input.legacy ||
        input.inputMethod ||
        input.contentHint &
                (_ContentType.hintHidden | _ContentType.hintSensitive) !=
            0) {
      return false;
    }
    return input.contentPurpose == _ContentType.purposeNormal ||
        input.contentPurpose == _ContentType.purposeAlpha ||
        input.contentPurpose == _ContentType.purposeName;
  }

  /// A finger may swipe across the letters, with or without an editor:
  /// never in a secret field, nor in one an input method composes.
  bool get _swipes {
    if (widget.onSwipe == null || _layer != _OskLayer.letters) return false;
    final input = _input;
    if (input == null || !input.active) return true;
    return !input.inputMethod &&
        input.contentHint &
                (_ContentType.hintHidden | _ContentType.hintSensitive) ==
            0;
  }

  bool get _autocorrects => widget.autocorrect && _takesProse;

  /// Corrections and full stops suit the editor: not names, and not an
  /// editor that states hints without asking for spellchecking or completion.
  bool get _takesProse {
    final input = _input;
    if (!_predicts || input!.contentPurpose == _ContentType.purposeName) {
      return false;
    }
    final hint = input.contentHint;
    final meaningful =
        hint & ~(_ContentType.hintMultiline | _ContentType.hintLatin);
    return meaningful == 0 ||
        hint & (_ContentType.hintSpellcheck | _ContentType.hintCompletion) != 0;
  }

  static const _unknownTouch = Offset(double.nan, double.nan);

  /// Keeps the word's touches in step with [_typed] and asks about a
  /// changed word.
  void _wordChanged() {
    final word = _word;
    final length = word.runes.length;
    if (_wordTouches.length > length) {
      _wordTouches.removeRange(length, _wordTouches.length);
    }
    while (_wordTouches.length < length) {
      // A word Backspace returned to: where it was touched is gone.
      _wordTouches.insert(0, _unknownTouch);
    }
    if (length == 0) _wordManualCapital = false;
    if (word == _requestedWord) return;
    _requestedWord = word;
    _prediction = null;
    if (word.isEmpty || !_predicts) {
      _strip.value = const _StripSuggestions.empty();
      return;
    }
    widget.onPredict?.call(
      ShellOskWordRequest(
        serial: ++_predictionSerial,
        word: word,
        touchX: [for (final touch in _wordTouches) touch.dx],
        touchY: [for (final touch in _wordTouches) touch.dy],
        manualCapital: _wordManualCapital,
      ),
    );
  }

  String _formatSwipedWord(String word, _Shift shift) {
    if (word.isEmpty || shift == _Shift.off) return word;
    if (shift == _Shift.locked) return word.toUpperCase();
    // Keep words that already have their own capitals ("I'm", "Monday").
    if (word != word.toLowerCase()) return word;
    final first = word[0];
    final upper = _layout.capitals[first] ?? first.toUpperCase();
    return upper + word.substring(1);
  }

  bool get _needsSwipeSpace {
    if (_typed.isEmpty) return false;
    final last = _typed[_typed.length - 1];
    return !' \n\t([{"\'/-'.contains(last);
  }

  void _handlePrediction(DenialTextPrediction prediction) {
    final nextLanguages = prediction.languages.toSet();
    final languagesChanged = !setEquals(_languages, nextLanguages);
    _languages = nextLanguages;
    final word = prediction.word;
    if (prediction.serial != _predictionSerial) {
      if (languagesChanged && _word.isNotEmpty && _predicts) {
        _requestedWord = null;
        _prediction = null;
        _wordChanged();
      }
      return;
    }
    if (word.isEmpty) {
      if (prediction.serial != _pendingSwipeSerial) return;
      _pendingSwipeSerial = null;
      final best = prediction.correction;
      if (best == null || best.isEmpty) return;
      final shift = _pendingSwipeShift;
      final committed = _formatSwipedWord(best, shift);
      final alts = <String>[
        committed,
        for (final suggestion in prediction.suggestions)
          if (suggestion.isNotEmpty) _formatSwipedWord(suggestion, shift),
      ];
      final uniqueAlts = <String>[];
      for (final alt in alts) {
        if (!uniqueAlts.contains(alt)) uniqueAlts.add(alt);
        if (uniqueAlts.length >= 3) break;
      }
      final prefix = _needsSwipeSpace ? ' ' : '';
      final beforeShift = _shift;
      _noteOskEdit();
      _type(ShellOskKeyIntent.text(prefix + committed));
      _remember(prefix + committed);
      _undo = null;
      _autoSpace = false;
      _wordTouches.clear();
      _wordManualCapital = false;
      _requestedWord = null;
      _prediction = null;
      _swiped = _SwipedWord(prefix, committed, uniqueAlts);
      _strip.value = _StripSuggestions(words: uniqueAlts);
      if (_shift == _Shift.once) {
        _shift = _Shift.off;
        _shiftAutomatic = false;
      }
      _updateAutoShift();
      if (_shift != beforeShift) setState(() {});
      return;
    }
    if (word != _requestedWord) {
      return;
    }
    _prediction = prediction;
    final correction = prediction.correction;
    final rejected = _rejectedCorrections.contains(word.toLowerCase());
    final committed = _autocorrects && !rejected ? correction : null;
    _strip.value = _StripSuggestions(
      words: [
        committed ?? word,
        if (committed != null) word else ?correction,
        ...prediction.suggestions,
      ].take(3).toList(growable: false),
      autoCommit: committed != null,
    );
  }

  /// A space or punctuation mark that replaces a mistyped word with its
  /// correction, the mark included: one replacement, never a replacement
  /// and a key, which an editor may apply in either order. Enter types
  /// as it is; it may submit.
  _Autocorrection? _correctWord(String separator) {
    final word = _word;
    final correction = _prediction?.correction;
    if (!_autocorrects ||
        separator == '\n' ||
        correction == null ||
        word.isEmpty ||
        word != _requestedWord ||
        _rejectedCorrections.contains(word.toLowerCase())) {
      return null;
    }
    _type(ShellOskKeyIntent.replace(word, correction + separator));
    _replaceTyped(word, correction + separator);
    return _Autocorrection(word, correction, separator);
  }

  void _pickSuggestion(String choice) {
    final swiped = _swiped;
    if (swiped != null) {
      widget.onKeyDown?.call();
      if (choice != swiped.word) {
        _noteOskEdit();
        _type(ShellOskKeyIntent.replace(swiped.word, choice));
        _replaceTyped(swiped.word, choice);
        final reordered = [
          choice,
          for (final alt in swiped.alternatives)
            if (alt != choice) alt,
        ];
        _swiped = _SwipedWord(swiped.prefix, choice, reordered);
        _strip.value = _StripSuggestions(words: reordered);
      }
      return;
    }
    final word = _word;
    if (word.isEmpty) return;
    widget.onKeyDown?.call();
    _noteOskEdit();
    _update(() {
      if (choice == word) {
        _rejectedCorrections.add(word.toLowerCase());
        _type(const ShellOskKeyIntent.space());
      } else {
        _type(ShellOskKeyIntent.replace(word, '$choice '));
      }
      _replaceTyped(word, '$choice ');
      _autoSpace = true;
      if (_layer != _OskLayer.letters && !_isNumericEditor) {
        _layer = _OskLayer.letters;
        _shift = _Shift.off;
        _shiftAutomatic = false;
      }
    });
  }

  /// The layout's own accents first, then those of the languages
  /// predictions are installed for.
  List<String> _accentsFor(_OskKeySpec spec) {
    if (spec.control != null) return const [];
    return {
      for (final language in {_layout.language, ..._languages})
        ...?oskAccents[language]?[spec.value],
    }.toList(growable: false);
  }

  Offset _touchOffset(_Touch touch) {
    final geometry = _geometry;
    if (geometry == null) return _unknownTouch;
    final center = touch.key.rect.center;
    return Offset(
      (touch.position.dx - center.dx) / geometry.pitch,
      (touch.position.dy - center.dy) / geometry.rowPitch,
    );
  }

  // Touches, called by the recognizer.

  bool _touchDown(int pointer, Offset position, Duration time) {
    final key = _geometry?.keyAt(position);
    if (!_visible || key == null) return false;
    // A swipe is one finger's.
    if (_touches.values.any((touch) => touch.swiping)) return false;
    final swipes =
        _touches.isEmpty &&
        _swipes &&
        key.spec.isLetter &&
        !_ctrlArmed &&
        !_altArmed &&
        !_superArmed;
    // A finger that lands commits the keys still held: fast typists touch
    // the next key before lifting the last.
    for (final MapEntry(key: other, value: touch)
        in _touches.entries.toList()) {
      if (!touch.done && touch.key.spec.rollsOver) {
        _recognizer.claim(other);
        touch.done = true;
        touch.longPress?.cancel();
        _commit(touch.key.spec, touch: touch);
      }
    }
    for (final touch in _touches.values) {
      touch.path = null;
    }
    final touch = _Touch(key, position);
    if (swipes) touch.path = [(position: position, time: time)];
    _touches[pointer] = touch;
    widget.onKeyDown?.call();
    _pressed.press(key.spec);
    _popup.value = widget.showKeyPopup && key.spec.showsPopup
        ? _Bubble(key)
        : null;
    if (!_superArmed && _accentsFor(key.spec).isNotEmpty) {
      touch.longPress = Timer(_longPress, () => _openAccents(touch));
    }
    final control = key.spec.control;
    if (control != null && key.spec.repeats) {
      touch.done = true;
      // A key with Ctrl, Alt, Super or a Shift for one key acts once.
      final shiftOnce =
          _shiftPressed &&
          _shift == _Shift.once &&
          control != _OskControl.backspace;
      final repeat = !_ctrlArmed && !_altArmed && !_superArmed && !shiftOnce;
      _handleControl(control, key.spec);
      if (repeat) {
        _repeat?.cancel();
        _repeat = Timer(_repeatDelay, () {
          touch.repeated = true;
          _handleControl(control, key.spec);
          _repeat = Timer.periodic(_repeatInterval, (_) {
            touch.repeated = true;
            _handleControl(control, key.spec);
          });
        });
      }
      return true;
    }
    switch (control) {
      case _OskControl.shift:
        touch.done = true;
        _tapShift(time);
      case _OskControl.ctrl || _OskControl.alt || _OskControl.superKey:
        touch.done = true;
        _handleControl(control!, key.spec);
      case _OskControl.symbols:
        touch.longPress = Timer(_longPress, () => _armCtrl(touch));
      case _OskControl.language when _onLanguageKeyHeld != null:
        touch.longPress = Timer(_longPress, () => _holdLanguageKey(touch));
      default:
        break;
    }
    return true;
  }

  void _touchMove(int pointer, Offset position, Duration time) {
    final touch = _touches[pointer];
    final geometry = _geometry;
    if (touch == null || geometry == null) return;
    final path = touch.path;
    if (path != null && path.length < _swipeSamples) {
      path.add((position: position, time: time));
    }
    if (touch.swiping) {
      _trail.add(position);
      final under = geometry.keyAt(position)?.spec;
      if (under != null && under != touch.swipeKey) {
        touch.swipeKey = under;
        widget.onSwipeKey?.call();
      }
      return;
    }
    if (touch.done) return;
    if (path != null &&
        touch.accents == null &&
        (position - path.first.position).distance >=
            geometry.pitch * _swipeStart) {
      _startSwipe(touch);
      return;
    }
    final accents = touch.accents;
    if (accents != null) {
      final bubble = _Bubble(touch.key, accents, 0);
      final cell = bubble.cellWidth;
      final left = bubble.left(geometry.size.width);
      final index = ((position.dx - left) / cell).floor().clamp(
        0,
        accents.length - 1,
      );
      if (index != touch.accent) {
        touch.accent = index;
        _popup.value = _Bubble(touch.key, accents, index);
      }
      return;
    }
    touch.position = position;
    if (touch.key.hit.inflate(geometry.slideMargin).contains(position)) return;
    final next = geometry.keyAt(position);
    if (next == null || next.spec == touch.key.spec) return;
    // The finger slid to another key: it types that one instead.
    touch.longPress?.cancel();
    touch.longPress = null;
    _pressed.lift(touch.key.spec, heldFor: _PressedKeys.minimum);
    touch.key = next;
    _pressed.press(next.spec);
    _popup.value = widget.showKeyPopup && next.spec.showsPopup
        ? _Bubble(next)
        : null;
    if (_accentsFor(next.spec).isNotEmpty) {
      touch.longPress = Timer(_longPress, () => _openAccents(touch));
    }
  }

  /// The finger swipes from here on: its key does not type, and the trail
  /// starts where it landed.
  void _startSwipe(_Touch touch) {
    touch.swiping = true;
    touch.done = true;
    touch.swipeKey = _geometry?.keyAt(touch.path!.last.position)?.spec;
    touch.longPress?.cancel();
    touch.longPress = null;
    _pressed.lift(touch.key.spec, heldFor: _PressedKeys.minimum);
    _popup.value = null;
    _trail.begin([for (final sample in touch.path!) sample.position]);
  }

  /// Sends the swiped path, in the units of [ShellOskSwipe].
  void _sendSwipe(List<({Offset position, Duration time})> path) {
    final geometry = _geometry;
    final onSwipe = widget.onSwipe;
    if (geometry == null || onSwipe == null || geometry.rows.isEmpty) return;
    final top = geometry.rows.first;
    if (top.isEmpty) return;
    final origin = top.first.rect.center;
    final start = path.first.time;
    final milliseconds = <int>[];
    var last = 0;
    for (final sample in path) {
      last = math.max(last, (sample.time - start).inMilliseconds);
      milliseconds.add(last);
    }
    // Suggestions for the word before belong to it no more.
    _requestedWord = null;
    _prediction = null;
    _swiped = null;
    _tappedSpaces = null;
    _strip.value = const _StripSuggestions.empty();
    final serial = ++_predictionSerial;
    _pendingSwipeSerial = serial;
    _pendingSwipeShift = _shift;
    onSwipe(
      ShellOskSwipe(
        serial: serial,
        // A split board's path as if drawn on the unsplit one, which the
        // decoder knows.
        x: [
          for (final sample in path)
            (geometry.unsplit(sample.position).dx - origin.dx) / geometry.pitch,
        ],
        y: [
          for (final sample in path)
            (sample.position.dy - origin.dy) / geometry.rowPitch,
        ],
        milliseconds: milliseconds,
      ),
    );
  }

  void _openAccents(_Touch touch) {
    touch.longPress = null;
    final accents = _accentsFor(touch.key.spec);
    if (touch.done || accents.isEmpty) return;
    touch.accents = accents;
    touch.accent = 0;
    widget.onKeyDown?.call();
    _popup.value = _Bubble(touch.key, accents, 0);
  }

  void _touchUp(int pointer) {
    final touch = _touches.remove(pointer);
    if (touch == null) return;
    if (touch.swiping) {
      _trail.end();
      widget.onKeyDown?.call();
      _sendSwipe(touch.path!);
    } else if (!touch.done) {
      _commit(touch.key.spec, touch: touch);
    } else if (touch.repeated) {
      widget.onKeyDown?.call();
    }
    _release(touch, pointer: pointer);
  }

  void _touchCancel(int pointer) {
    final touch = _touches.remove(pointer);
    if (touch == null) return;
    if (touch.swiping) _trail.end();
    _release(touch, pointer: pointer);
  }

  void _release(_Touch touch, {required int pointer}) {
    touch.longPress?.cancel();
    if (touch.key.spec.repeats) {
      _repeat?.cancel();
      _repeat = null;
    }
    _pressed.lift(touch.key.spec, heldFor: touch.held.elapsed);
    if (_popup.value?.placed.spec == touch.key.spec) _popup.value = null;
  }

  void _releaseAll() {
    for (final touch in _touches.values) {
      touch.longPress?.cancel();
    }
    _touches.clear();
    _repeat?.cancel();
    _repeat = null;
    _pressed.clear();
    _popup.value = null;
    _trail.clear();
  }

  // Key actions.

  /// Applies [change], then automatic capitals, and rebuilds only when
  /// the keys look different.
  /// A correction survives only until the next action.
  void _update(VoidCallback change) {
    final before = (_layer, _shift, _ctrlArmed, _altArmed, _superArmed);
    final undo = _undo;
    final swiped = _swiped;
    final autoSpace = _autoSpace;
    change();
    if (identical(_undo, undo)) _undo = null;
    if (identical(_swiped, swiped)) _swiped = null;
    if (_autoSpace && autoSpace) _autoSpace = false;
    _tappedSpaces = null;
    _pendingSwipeSerial = null;
    _updateAutoShift();
    if (!_shiftPressed) _holdShift(false);
    _wordChanged();
    if ((_layer, _shift, _ctrlArmed, _altArmed, _superArmed) != before) {
      setState(() {});
    }
  }

  void _commit(_OskKeySpec spec, {_Touch? touch}) {
    final control = spec.control;
    if (control != null) {
      _handleControl(control, spec);
      return;
    }
    final capital = _shift != _Shift.off;
    final named = _ctrlArmed || _altArmed || _superArmed
        ? spec.namedKey(capital: capital)
        : null;
    if (named != null) {
      _sendCursorKey(_modifiedKey(named));
      return;
    }
    final accent = touch == null ? null : touch.accents?[touch.accent];
    final text = accent == null
        ? spec.outputText(capital: capital)
        : capital
        ? accent.toUpperCase()
        : accent;
    if (text.isNotEmpty &&
        _punctuation.contains(text) &&
        _autoSpace &&
        _typed.endsWith(' ')) {
      _noteOskEdit();
      _type(ShellOskKeyIntent.replace(' ', text));
      _update(() {
        _replaceTyped(' ', text);
        _releaseShift(spec);
      });
      return;
    }
    if (text.isNotEmpty && _separators.contains(text)) {
      _sendSeparator(ShellOskKeyIntent.text(text), text, key: spec);
      return;
    }
    _noteOskEdit();
    _type(ShellOskKeyIntent.text(text));
    _update(() {
      if (_isWordCharacter(text)) {
        if (_word.isEmpty) {
          _wordManualCapital = capital && !_shiftAutomatic;
        }
        _wordTouches.add(
          touch == null || !spec.isLetter ? _unknownTouch : _touchOffset(touch),
        );
      }
      _remember(text);
      _releaseShift(spec);
    });
  }

  /// A Shift for one key ends with the key it changed.
  void _releaseShift(_OskKeySpec spec) {
    if (_shift != _Shift.once || !spec.hasShift) return;
    _shift = _Shift.off;
    _shiftAutomatic = false;
  }

  /// A space, newline or punctuation mark, after correcting the word
  /// before it.
  void _sendSeparator(
    ShellOskKeyIntent intent,
    String text, {
    _OskLayer? nextLayer,
    _OskKeySpec? key,
  }) {
    _noteOskEdit();
    _update(() {
      if (key != null) _releaseShift(key);
      final correction = _correctWord(text);
      if (correction == null) {
        _type(intent);
        _remember(text);
      } else {
        _undo = correction;
      }
      if (nextLayer != null && nextLayer != _layer) {
        _layer = nextLayer;
        _shift = _Shift.off;
        _shiftAutomatic = false;
      }
    });
  }

  void _handleControl(_OskControl control, [_OskKeySpec? spec]) {
    switch (control) {
      case _OskControl.shift:
        _tapShift(null);
      case _OskControl.symbols when _ctrlArmed && _ctrlOnSymbols:
        _toggleModifier(_OskControl.ctrl);
      case _OskControl.symbols:
        _setLayer(_OskLayer.numbers);
      case _OskControl.extraSymbols:
        _setLayer(_OskLayer.symbols);
      case _OskControl.letters:
        _setLayer(_OskLayer.letters);
      case _OskControl.space:
        _sendTyped(const ShellOskKeyIntent.space(), ' ');
      case _OskControl.backspace:
        _backspace();
      case _OskControl.enter:
        _sendTyped(const ShellOskKeyIntent.enter(), '\n');
      case _OskControl.ctrl || _OskControl.alt:
        _toggleModifier(control);
      case _OskControl.superKey:
        _setSuper(!_superArmed);
      case _OskControl.escape:
        _sendCursorKey(_modifiedKey('Escape'));
      case _OskControl.tab:
        _sendCursorKey(_modifiedKey('Tab'));
      case _OskControl.deleteKey:
        _sendCursorKey(_modifiedKey('Delete'));
      case _OskControl.homeKey:
        _sendCursorKey(_modifiedKey('Home'));
      case _OskControl.endKey:
        _sendCursorKey(_modifiedKey('End'));
      case _OskControl.pageUpKey:
        _sendCursorKey(_modifiedKey('PageUp'));
      case _OskControl.pageDownKey:
        _sendCursorKey(_modifiedKey('PageDown'));
      case _OskControl.functionKey:
        final name = spec?.value;
        if (name != null) _sendCursorKey(_modifiedKey(name));
      case _OskControl.arrowUp:
        _sendCursorKey(_modifiedKey('Up'));
      case _OskControl.arrowDown:
        _sendCursorKey(_modifiedKey('Down'));
      case _OskControl.arrowLeft:
        _sendCursorKey(_modifiedKey('Left'));
      case _OskControl.arrowRight:
        _sendCursorKey(_modifiedKey('Right'));
      case _OskControl.language:
        _onNextLayout?.call();
    }
  }

  ShellOskKeyIntent _modifiedKey(String key) => ShellOskKeyIntent.key(
    key,
    ctrl: _ctrlArmed,
    alt: _altArmed,
    superKey: _superArmed,
  );

  void _setSuper(bool held) {
    if (held == _superArmed) return;
    setState(() => _superArmed = held);
    widget.onSuperChanged?.call(held);
  }

  /// Ctrl or Alt holds for the next key, or lets go. Shift starts
  /// over: a capital typed after it is Shift with the modifier.
  void _toggleModifier(_OskControl control) {
    setState(() {
      switch (control) {
        case _OskControl.ctrl:
          _ctrlArmed = !_ctrlArmed;
        default:
          _altArmed = !_altArmed;
      }
      _shift = _Shift.off;
      _shiftAutomatic = false;
    });
    _holdShift(false);
  }

  void _tapShift(Duration? time) {
    final last = _lastShiftDown;
    final quick = time != null && last != null && time - last < _shiftDoubleTap;
    _lastShiftDown = time;
    setState(() {
      _shiftAutomatic = false;
      _shift = switch (_shift) {
        _Shift.off => quick ? _Shift.locked : _Shift.once,
        _Shift.once => quick ? _Shift.locked : _Shift.off,
        _Shift.locked => _Shift.off,
      };
    });
    _shiftTapped = true;
    _holdShift(_shiftPressed);
  }

  static String _dropLastCodePoint(String text) {
    if (text.isEmpty) return text;
    final last = text.codeUnitAt(text.length - 1);
    final drop = text.length >= 2 && last >= 0xDC00 && last <= 0xDFFF ? 2 : 1;
    return text.substring(0, text.length - drop);
  }

  void _backspace() {
    if (_ctrlArmed || _altArmed || _superArmed) {
      _sendCursorKey(
        ShellOskKeyIntent.backspace(
          ctrl: _ctrlArmed,
          alt: _altArmed,
          superKey: _superArmed,
        ),
      );
      return;
    }
    final swiped = _swiped;
    if (swiped != null) {
      final full = swiped.prefix + swiped.word;
      _noteOskEdit();
      _type(ShellOskKeyIntent.replace(full, ''));
      _update(() {
        _replaceTyped(full, '');
        _strip.value = const _StripSuggestions.empty();
      });
      return;
    }
    final undo = _undo;
    if (undo != null) {
      final corrected = undo.correction + undo.separator;
      final typed = undo.typed + undo.separator;
      _rejectedCorrections.add(undo.typed.toLowerCase());
      _noteOskEdit();
      _type(ShellOskKeyIntent.replace(corrected, typed));
      _update(() => _replaceTyped(corrected, typed));
      return;
    }
    _noteOskEdit();
    _type(const ShellOskKeyIntent.backspace());
    _update(() {
      if (_typed.isNotEmpty) {
        _typed = _dropLastCodePoint(_typed);
      } else if (!_typedSinceBegin) {
        // Backspace before anything was known in this session deletes
        // pre-existing text before our buffer, unless the editor confirms
        // the field is already empty at its start.
        final input = _input;
        _typedFromStart =
            input != null &&
            input.textBeforeCursor != null &&
            input.textBeforeCursor!.isEmpty &&
            input.textBeforeCursorAtStart;
      }
    });
  }

  void _armCtrl(_Touch touch) {
    touch.longPress = null;
    if (touch.done) return;
    touch.done = true;
    widget.onKeyDown?.call();
    setState(() {
      _ctrlArmed = true;
      _shift = _Shift.off;
      _shiftAutomatic = false;
    });
    _holdShift(false);
  }

  void _holdLanguageKey(_Touch touch) {
    touch.longPress = null;
    final held = _onLanguageKeyHeld;
    if (touch.done || held == null) return;
    touch.done = true;
    widget.onKeyDown?.call();
    held();
  }

  void _setLayer(_OskLayer layer) {
    _update(() {
      _layer = layer;
      _shift = _Shift.off;
      _shiftAutomatic = false;
    });
  }

  /// Space or Enter: typed text, or a shortcut while Ctrl, Alt, or Super is held.
  void _sendTyped(ShellOskKeyIntent intent, String text) {
    if (_ctrlArmed || _altArmed || _superArmed) {
      _sendCursorKey(
        intent.action == ShellOskKeyAction.space
            ? ShellOskKeyIntent.space(
                ctrl: _ctrlArmed,
                alt: _altArmed,
                superKey: _superArmed,
              )
            : ShellOskKeyIntent.enter(
                ctrl: _ctrlArmed,
                alt: _altArmed,
                superKey: _superArmed,
              ),
      );
      return;
    }
    if (intent.action != ShellOskKeyAction.space) {
      _sendSeparator(intent, text);
      return;
    }
    if (_endSentence()) return;
    _OskLayer? nextLayer;
    if (_layer != _OskLayer.letters) {
      nextLayer = _isNumericEditor ? _OskLayer.numbers : _OskLayer.letters;
    }
    final spaces = _autoSpace ? '  ' : ' ';
    _sendSeparator(intent, text, nextLayer: nextLayer);
    _tappedSpaces = spaces;
  }

  /// The second of two quick taps on Space after a word types a full stop
  /// before the space; the next Backspace takes it back.
  bool _endSentence() {
    final spaces = _tappedSpaces;
    if (spaces == null ||
        !_takesProse ||
        _lastOskEdit.elapsed >= _spaceDoubleTap ||
        !_typed.endsWith(spaces) ||
        !_sentenceEnd.hasMatch(
          _typed.substring(0, _typed.length - spaces.length),
        )) {
      return false;
    }
    // Denial refuses to replace what the editor does not show before its
    // cursor: type the space instead of losing the tap.
    final shown = _input?.textBeforeCursor;
    if (shown != null && !shown.endsWith(spaces)) return false;
    _noteOskEdit();
    _type(ShellOskKeyIntent.replace(spaces, '. '));
    _update(() {
      _replaceTyped(spaces, '. ');
      _undo = _Autocorrection(spaces, '.', ' ');
    });
    return true;
  }

  /// A key after which the panel no longer knows what precedes the cursor.
  void _sendCursorKey(ShellOskKeyIntent intent) {
    _noteOskEdit();
    _holdShift(_shiftPressed);
    widget.onKey?.call(intent);
    _update(() {
      _ctrlArmed = false;
      _altArmed = false;
      if (_shift == _Shift.once) {
        _shift = _Shift.off;
        _shiftAutomatic = false;
      }
      _forgetTyped();
    });
  }

  // Layout.

  static final _usLayout = oskLetterLayout('us', '');

  OskLetterLayout get _layout {
    final method = _inputMethod;
    if (method != null) return oskLetterLayout(method.layout, method.variant);
    return widget.layout ?? _usLayout;
  }

  (OskLetterLayout, bool)? _lettersFor;
  List<_OskRowData> _letters = const [];

  List<_OskRowData> get _letterRows {
    final key = (_layout, _onNextLayout != null);
    if (_lettersFor != key) {
      _lettersFor = key;
      _letters = _buildLetterRows(_layout, languageKey: key.$2);
    }
    return _letters;
  }

  List<_OskRowData> get _rows => switch (_layer) {
    _OskLayer.letters => _letterRows,
    _OskLayer.numbers => _numberRows,
    _OskLayer.symbols => _extraSymbolRows,
  };

  void _toggleShortcuts() {
    widget.onKeyDown?.call();
    widget.onShortcutsChanged?.call(!widget.shortcuts);
  }

  @override
  Widget build(BuildContext context) {
    final rows = _rows;
    final deck = widget.presentation == ShellOskPresentation.deck;
    final safeBottom = deck ? 0.0 : MediaQuery.paddingOf(context).bottom;
    final suggestions =
        widget.predictions == null && widget.inputMethodPanels == null
        ? null
        : _strip;
    final view = MediaQuery.sizeOf(context);
    final split =
        !deck && ReferenceShellMetrics.oskSplit(view, split: widget.split);
    final atSides =
        !deck &&
        ReferenceShellMetrics.oskShortcutsAtSides(view, split: widget.split);
    final shortcutRow = !deck && widget.shortcuts && !atSides && !split;
    _ctrlOnSymbols = !deck && !atSides && !shortcutRow && !split;

    return LayoutBuilder(
      builder: (context, constraints) {
        final compact =
            constraints.maxWidth < 560 || constraints.maxHeight < 390;
        final stripHeight = suggestions == null || split
            ? 0.0
            : deck
            ? (constraints.maxHeight * 0.13)
                  .clamp(38.0, ReferenceShellMetrics.oskSuggestionStripHeight)
                  .toDouble()
            : ReferenceShellMetrics.oskSuggestionStripHeight;
        // The split halves stand clear of the thumbs' grip on the edges;
        // touches there still reach the outer keys.
        final horizontalPadding = deck
            ? 10.0
            : split
            ? 32.0
            : (compact ? 8.0 : 12.0);
        final padding = deck
            ? const EdgeInsets.all(10.0)
            : EdgeInsets.fromLTRB(
                horizontalPadding,
                suggestions != null && !split ? 2.0 : (compact ? 10.0 : 14.0),
                horizontalPadding,
                math.max(safeBottom + 6, compact ? 22.0 : 26.0),
              );
        final keyGap = compact ? 5.0 : 6.0;
        final rowGap = compact ? 6.0 : 7.0;
        final size = Size(
          constraints.maxWidth,
          math.max(0, constraints.maxHeight - stripHeight),
        );
        final deckSides = deck && size.width >= 640;
        final double rowHeight;
        final double topRowHeight;
        final _OskRowData? topRow;
        if (deck) {
          final units =
              rows.length + (rows.length - 1) * (_tallRow - 1) + _deckTopRow;
          rowHeight =
              ((size.height - padding.vertical - rowGap * rows.length) / units)
                  .clamp(0.0, 148.0)
                  .toDouble();
          topRowHeight = rowHeight * _deckTopRow;
          topRow = deckSides
              ? (_layer == _OskLayer.letters
                    ? _deckNumberRow
                    : _deckFunctionRow)
              : _deckCompactShortcutRow;
        } else {
          final maxRowHeight =
              (rows.length <= 4
                  ? (compact ? 78.0 : 88.0)
                  : (compact ? 70.0 : 76.0)) *
              widget.height;
          // The panel grew by the shortcut row; the other rows keep their size.
          final shortcutSpace = shortcutRow
              ? ReferenceShellMetrics.oskShortcutRowExtent
              : 0.0;
          // Rows always fit the panel, however short a landscape view makes it.
          rowHeight =
              ((size.height -
                          padding.vertical -
                          shortcutSpace -
                          rowGap * (rows.length - 1)) /
                      (rows.length + (rows.length - 1) * (_tallRow - 1)))
                  .clamp(0.0, maxRowHeight)
                  .toDouble();
          topRow = shortcutRow ? _shortcutRow : null;
          topRowHeight = shortcutSpace - rowGap;
        }
        final ({double keys, double side, double? left})? sides;
        if (deckSides) {
          final inner = size.width - padding.horizontal;
          final wingGap = (keyGap * 2.5).clamp(10.0, 18.0);
          final column =
              math.max(0.0, inner - wingGap * 2) / ShellOskPanel.deckColumns;
          sides = (
            keys: column * 10,
            side: math.max(
              0.0,
              (column * ShellOskPanel._deckRightColumns - keyGap * 2) / 3,
            ),
            left: column * ShellOskPanel._deckLeftColumns,
          );
        } else if (atSides) {
          sides = (
            keys: math.min(view.shortestSide, size.width * 0.6),
            side: (rowHeight * 1.1).clamp(44.0, 76.0).toDouble(),
            left: null,
          );
        } else {
          sides = null;
        }
        final letterColumns = _letterRows.first.columns;
        final geometry = _geometry = split
            ? _OskGeometry.split(
                rows,
                columns: letterColumns > 0 ? letterColumns : 10,
                size: size,
                padding: padding,
                keyGap: keyGap,
                rowGap: rowGap,
                rowHeight: rowHeight,
                touchpad: widget.touchpad != null,
              )
            : _OskGeometry.layout(
                rows,
                size: size,
                padding: padding,
                keyGap: keyGap,
                rowGap: rowGap,
                rowHeight: rowHeight,
                topRow: topRow,
                topRowHeight: topRowHeight,
                sides: sides,
                deckSides: deckSides,
              );
        final strip = suggestions == null
            ? null
            : _buildStrip(
                suggestions,
                height: stripHeight,
                deck: deck,
                shortcuts: (deck || atSides || split) ? null : widget.shortcuts,
                narrow: split,
              );
        final stripRect = geometry.split?.strip;

        final spaceLabel = _onNextLayout == null ? null : _layoutName;
        final keys = Listener(
          behavior: HitTestBehavior.opaque,
          onPointerDown: _recognizer.addPointer,
          child: SizedBox.fromSize(
            size: size,
            child: Stack(
              clipBehavior: Clip.none,
              children: [
                Positioned.fill(
                  child: RepaintBoundary(
                    child: Stack(
                      children: [
                        for (final key in geometry.keys)
                          Positioned.fromRect(
                            rect: key.rect,
                            child: _OskKeyCap(
                              spec: key.spec,
                              deck: deck,
                              keyHeight: key.rect.height,
                              spaceLabel: spaceLabel,
                              shift: _shift,
                              ctrlArmed: _ctrlArmed,
                              altArmed: _altArmed,
                              superArmed: _superArmed,
                              ctrlOnSymbols: _ctrlOnSymbols,
                              enterAction: _enterAction,
                              pressed: _pressed.listenableFor(key.spec),
                              onActivate: () => _commit(key.spec),
                            ),
                          ),
                      ],
                    ),
                  ),
                ),
                if (strip != null && stripRect != null)
                  Positioned.fromRect(rect: stripRect, child: strip),
                if (geometry.split?.touchpad case final touchpadRect?)
                  Positioned.fromRect(
                    rect: touchpadRect,
                    child: widget.touchpad ?? const SizedBox(),
                  ),
                Positioned.fill(
                  child: IgnorePointer(
                    child: RepaintBoundary(
                      child: _SwipeTrailLayer(
                        trail: _trail,
                        color: context.shellTheme.accentPalette.primary,
                      ),
                    ),
                  ),
                ),
                ValueListenableBuilder<_Bubble?>(
                  valueListenable: _popup,
                  builder: (context, bubble, _) => bubble == null
                      ? const Positioned(left: 0, top: 0, child: SizedBox())
                      : _KeyPopup(
                          bubble: bubble,
                          capital: _shift != _Shift.off,
                          width: size.width,
                        ),
                ),
              ],
            ),
          ),
        );
        if (strip == null || stripRect != null) return keys;
        return Column(children: [strip, keys]);
      },
    );
  }

  /// The suggestions, or the input method's candidates while it composes:
  /// above the keys, or between a split board's halves when [narrow].
  Widget _buildStrip(
    ValueListenable<_StripSuggestions> suggestions, {
    required double height,
    required bool deck,
    required bool? shortcuts,
    required bool narrow,
  }) {
    Widget strip = ValueListenableBuilder<DenialInputMethodPanel>(
      valueListenable: _candidates,
      builder: (context, candidates, _) => candidates.composing
          ? _CandidateStrip(
              panel: candidates,
              onSelected: (index) {
                widget.onKeyDown?.call();
                widget.onCandidate?.call(index);
              },
              onPage: (forward) {
                widget.onKeyDown?.call();
                widget.onCandidatePage?.call(forward);
              },
              shortcuts: shortcuts,
              onShortcuts: _toggleShortcuts,
              narrow: narrow,
            )
          : ValueListenableBuilder<_StripSuggestions>(
              valueListenable: suggestions,
              builder: (context, stripState, _) => _SuggestionStrip(
                words: stripState.words,
                autoCommit: stripState.autoCommit,
                onSelected: _pickSuggestion,
                shortcuts: shortcuts,
                onShortcuts: _toggleShortcuts,
                narrow: narrow,
                clipboardPreview: widget.clipboardPreview,
                onPasteClipboard: widget.onPasteClipboard,
              ),
            ),
    );
    if (!narrow) strip = SizedBox(height: height, child: strip);
    if (deck) {
      strip = DecoratedBox(
        decoration: BoxDecoration(
          border: Border(
            bottom: BorderSide(color: context.shellColors.hairlineSoft),
          ),
        ),
        child: strip,
      );
    }
    if (widget.onStripDragStart != null ||
        widget.onStripDragUpdate != null ||
        widget.onStripDragEnd != null) {
      strip = GestureDetector(
        behavior: HitTestBehavior.opaque,
        onVerticalDragStart: (_) => widget.onStripDragStart?.call(),
        onVerticalDragUpdate: (details) =>
            widget.onStripDragUpdate?.call(details.delta.dy),
        onVerticalDragEnd: (details) =>
            widget.onStripDragEnd?.call(details.primaryVelocity ?? 0.0),
        onVerticalDragCancel: () => widget.onStripDragCancel?.call(),
        child: strip,
      );
    }
    return strip;
  }
}

/// Takes the panel's touches in the gesture arena. A key types only once
/// this recognizer owns its touch, so a gesture above the panel that wins
/// first cancels the key instead of typing it.
class _OskTouchRecognizer extends OneSequenceGestureRecognizer {
  _OskTouchRecognizer(this._panel) : super(debugOwner: _panel);

  final _ShellOskPanelState _panel;

  void claim(int pointer) =>
      resolvePointer(pointer, GestureDisposition.accepted);

  @override
  void handleEvent(PointerEvent event) {
    switch (event) {
      case PointerDownEvent():
        if (!_panel._touchDown(
          event.pointer,
          event.localPosition,
          event.timeStamp,
        )) {
          resolvePointer(event.pointer, GestureDisposition.rejected);
        }
      case PointerMoveEvent():
        _panel._touchMove(event.pointer, event.localPosition, event.timeStamp);
      case PointerUpEvent():
        claim(event.pointer);
        _panel._touchUp(event.pointer);
      case PointerCancelEvent():
        resolvePointer(event.pointer, GestureDisposition.rejected);
        _panel._touchCancel(event.pointer);
      default:
        break;
    }
    stopTrackingIfPointerNoLongerDown(event);
  }

  @override
  void rejectGesture(int pointer) {
    _panel._touchCancel(pointer);
    stopTrackingPointer(pointer);
  }

  @override
  void didStopTrackingLastPointer(int pointer) {}

  @override
  String get debugDescription => 'keyboard keys';
}

/// Keys under a finger, and keys just released that stay lit a moment so
/// a quick tap still shows.
class _PressedKeys {
  static const minimum = Duration(milliseconds: 90);

  final _held = <_OskKeySpec, int>{};
  final _lingering = <_OskKeySpec, Timer>{};
  final _notifiers = <_OskKeySpec, ValueNotifier<bool>>{};

  bool contains(_OskKeySpec spec) =>
      _held.containsKey(spec) || _lingering.containsKey(spec);

  ValueListenable<bool> listenableFor(_OskKeySpec spec) =>
      _notifiers.putIfAbsent(spec, () => ValueNotifier<bool>(contains(spec)));

  void press(_OskKeySpec spec) {
    _lingering.remove(spec)?.cancel();
    _held.update(spec, (count) => count + 1, ifAbsent: () => 1);
    _notifiers[spec]?.value = true;
  }

  void lift(_OskKeySpec spec, {required Duration heldFor}) {
    final count = _held[spec];
    if (count == null) return;
    if (count > 1) {
      _held[spec] = count - 1;
      return;
    }
    _held.remove(spec);
    final remaining = minimum - heldFor;
    if (remaining > Duration.zero) {
      _lingering[spec] = Timer(remaining, () {
        _lingering.remove(spec);
        _notifiers[spec]?.value = _held.containsKey(spec);
      });
    } else {
      _notifiers[spec]?.value = false;
    }
  }

  void clear() {
    if (_held.isEmpty && _lingering.isEmpty) return;
    for (final timer in _lingering.values) {
      timer.cancel();
    }
    _lingering.clear();
    _held.clear();
    // Reset in place without disposing: the mobile sheet stays mounted while
    // hidden and reuses these notifiers when shown again.
    for (final notifier in _notifiers.values) {
      notifier.value = false;
    }
  }

  void dispose() {
    for (final timer in _lingering.values) {
      timer.cancel();
    }
    _lingering.clear();
    _held.clear();
    for (final notifier in _notifiers.values) {
      notifier.dispose();
    }
    _notifiers.clear();
  }
}

class _PlacedKey {
  const _PlacedKey(this.spec, this.rect, this.hit);

  final _OskKeySpec spec;

  /// Where the key is drawn.
  final Rect rect;

  /// Where a touch reaches it: the key with half of each gap around it,
  /// out to the panel's edges for the outer keys.
  final Rect hit;
}

/// How the split board's right half moved, and each row's two inner edges:
/// enough to take a point back to the unsplit board.
class _OskSplit {
  const _OskSplit(this.shift, this.rows, this.strip, this.touchpad);

  final double shift;
  final List<({double bottom, double leftEnd, double rightStart})> rows;

  /// Where the suggestions stand, over the shortcut keys.
  final Rect strip;

  /// Where the touchpad stands in desktop mode, where it fits.
  final Rect? touchpad;
}

class _OskGeometry {
  const _OskGeometry._(
    this.rows,
    this.shortcuts,
    this.keys,
    this.slideMargin,
    this.size,
    this.pitch,
    this.rowPitch, [
    this.split,
  ]);

  /// The split board's keys are this many times as wide as their rows are
  /// tall, within [_splitPitch]; past its max, which keeps a phone's halves
  /// in reach of the thumbs, they are as wide as tall at least.
  static const _splitKeyAspect = 1.4;
  static const _splitPitch = (min: 40.0, max: 60.0);

  /// Room between the halves, at least: three shortcut keys a row, under
  /// the suggestions.
  static const _splitMiddleMin = 170.0;

  /// The suggestions are as wide as the shortcut keys under them, and this
  /// wide where the middle has the room.
  static const _splitStripWidth = 288.0;

  /// The number pad's keys and the shortcut keys beside the touchpad are
  /// never narrower than this; with less room the number pad, then the
  /// touchpad, is left out, and the digits stay on the numbers layer.
  static const _splitNumpadKeyMin = 40.0;

  /// The touchpad between the blocks in desktop mode, at least this wide.
  static const _splitTouchpadMin = 160.0;

  /// Beside the right half, three keys a row over the bottom rows, the
  /// arrows as an inverted T at the bottom, under the suggestions.
  static const _splitArrows = [
    [_escapeKey, _tabKey, _deleteKey],
    [_ctrlKey, _upKey, _altKey],
    [_leftKey, _downKey, _rightKey],
  ];

  /// Beside the left half, the number pad, over all the rows.
  static const _splitNumpad = [
    [
      _OskKeySpec.text('7', part: 3),
      _OskKeySpec.text('8', part: 3),
      _OskKeySpec.text('9', part: 3),
    ],
    [
      _OskKeySpec.text('4', part: 3),
      _OskKeySpec.text('5', part: 3),
      _OskKeySpec.text('6', part: 3),
    ],
    [
      _OskKeySpec.text('1', part: 3),
      _OskKeySpec.text('2', part: 3),
      _OskKeySpec.text('3', part: 3),
    ],
    [_OskKeySpec.text('0', flex: 20, part: 3), _OskKeySpec.text('.', part: 3)],
  ];

  /// The board in two halves, one under each thumb, [columns] letters wide
  /// together. Between them: the number pad beside the left half where it
  /// fits, beside the right half the shortcut keys, with the suggestions
  /// over them, and with [touchpad] a touchpad between the two.
  /// The board is laid out whole at the halves' pitch, then its right half
  /// moves right: each half keeps the unsplit stagger, and [unsplit] takes
  /// a point back by moving it back. A key whose middle is on the seam goes
  /// left; the space bar is cut in two.
  factory _OskGeometry.split(
    List<_OskRowData> data, {
    required int columns,
    required Size size,
    required EdgeInsets padding,
    required double keyGap,
    required double rowGap,
    required double rowHeight,
    bool touchpad = false,
  }) {
    final inner = size.width - padding.horizontal;
    // The rows of a half start up to half a key past the seam, so the
    // middle is that much narrower than the shift.
    final pitch = math.max(
      0.0,
      math.min(
        (rowHeight * _splitKeyAspect)
            .clamp(_splitPitch.min, math.max(_splitPitch.max, rowHeight))
            .toDouble(),
        (inner - _splitMiddleMin) / (columns + 0.5),
      ),
    );
    final board = math.max(0.0, columns * pitch - keyGap);
    final shift = inner - board;
    final whole = _OskGeometry.layout(
      data,
      size: Size(board + padding.horizontal, size.height),
      padding: padding,
      keyGap: keyGap,
      rowGap: rowGap,
      rowHeight: rowHeight,
    );
    final seam = padding.left + board / 2;
    final middleLeft = seam + pitch / 2 + keyGap / 2;
    final middleRight = seam + shift - keyGap / 2;

    /// [rects] across from [left] to [right], each reaching to the middle
    /// of the gap to the next.
    List<_PlacedKey> place(
      List<(_OskKeySpec, Rect)> rects,
      Rect band, {
      required double left,
      required double right,
    }) => [
      for (var index = 0; index < rects.length; index++)
        _PlacedKey(
          rects[index].$1,
          rects[index].$2,
          Rect.fromLTRB(
            index == 0
                ? left
                : (rects[index - 1].$2.right + rects[index].$2.left) / 2,
            band.top,
            index == rects.length - 1
                ? right
                : (rects[index].$2.right + rects[index + 1].$2.left) / 2,
            band.bottom,
          ),
        ),
    ];

    final rows = <List<_PlacedKey>>[];
    final edges = <({double bottom, double leftEnd, double rightStart})>[];
    for (final row in whole.rows) {
      if (row.isEmpty) {
        rows.add(const []);
        continue;
      }
      final left = <(_OskKeySpec, Rect)>[];
      final right = <(_OskKeySpec, Rect)>[];
      for (final key in row) {
        final rect = key.rect;
        if (key.spec.control == _OskControl.space &&
            rect.left < seam - keyGap &&
            rect.right > seam + keyGap) {
          // The space bar stays under the right thumb; the left gets Super.
          left.add((
            _superKey,
            Rect.fromLTRB(rect.left, rect.top, seam - keyGap / 2, rect.bottom),
          ));
          right.add((
            key.spec,
            Rect.fromLTRB(
              seam + keyGap / 2 + shift,
              rect.top,
              rect.right + shift,
              rect.bottom,
            ),
          ));
        } else if (rect.center.dx <= seam + 0.5) {
          // The odd row wider than the letters gives way to the middle.
          left.add((
            key.spec,
            Rect.fromLTRB(
              rect.left,
              rect.top,
              math.min(rect.right, middleLeft - keyGap),
              rect.bottom,
            ),
          ));
        } else {
          right.add((
            key.spec,
            Rect.fromLTRB(
              math.max(rect.left + shift, middleRight + keyGap),
              rect.top,
              rect.right + shift,
              rect.bottom,
            ),
          ));
        }
      }
      final band = row.first.hit;
      rows.add([
        ...place(left, band, left: 0, right: middleLeft),
        ...place(right, band, left: middleRight, right: size.width),
      ]);
      edges.add((
        bottom: band.bottom,
        leftEnd: left.isEmpty ? seam : left.last.$2.right,
        rightStart: right.isEmpty ? seam + shift : right.first.$2.left,
      ));
    }

    final room = math.max(0.0, middleRight - middleLeft);
    // What the middle holds, in this order while it has the room: the
    // shortcut keys up to the right half, the touchpad, the number pad from
    // the left half, a wider gap between each.
    final between = keyGap * 3;
    double blockWidth(double key) => key * 3 + keyGap * 2;
    double keyFor(int blocks, bool pad) => math.min(
      pitch - keyGap,
      (room -
              between * (blocks - 1) -
              (pad ? _splitTouchpadMin + between : 0) -
              keyGap * 2 * blocks) /
          (blocks * 3),
    );
    var key = keyFor(1, false);
    var hasTouchpad = false;
    if (touchpad && keyFor(1, true) >= _splitNumpadKeyMin) {
      hasTouchpad = true;
      key = keyFor(1, true);
    }
    final numpad = keyFor(2, hasTouchpad) >= _splitNumpadKeyMin;
    if (numpad) key = keyFor(2, hasTouchpad);
    key = math.max(0.0, key);
    final numpadRight = middleLeft + blockWidth(key);
    final arrowsLeft = middleRight - blockWidth(key);
    final reach = numpad ? (numpadRight + arrowsLeft) / 2 : middleLeft;
    final drawn = whole.rows.where((row) => row.isNotEmpty).toList();
    final top = drawn.isEmpty ? 0.0 : drawn.first.first.rect.top;
    final bottom = drawn.isEmpty ? 0.0 : drawn.last.first.rect.bottom;
    final stripLeft =
        middleRight -
        (hasTouchpad
            ? blockWidth(key)
            : math.max(
                blockWidth(key),
                math.min(_splitStripWidth, middleRight - reach),
              ));
    final strip = drawn.isEmpty
        ? Rect.zero
        : Rect.fromLTRB(
            stripLeft,
            top,
            middleRight,
            drawn.first.first.rect.bottom,
          );
    final touchpadRect = hasTouchpad
        ? Rect.fromLTRB(
            numpad ? numpadRight + between : middleLeft,
            top,
            arrowsLeft - between,
            bottom,
          )
        : null;

    final shortcuts = <_PlacedKey>[];
    void placeBlock(
      List<List<_OskKeySpec>> keys,
      double left,
      double hitLeft,
      double hitRight,
    ) {
      final first = math.max(0, whole.rows.length - keys.length);
      for (var index = first; index < whole.rows.length; index++) {
        final row = whole.rows[index];
        if (row.isEmpty || index - first >= keys.length) continue;
        final band = row.first.hit;
        shortcuts.addAll(
          _placeRow(
            keys[index - first],
            left: left,
            width: blockWidth(key),
            inset: 0,
            y: row.first.rect.top,
            height: row.first.rect.height,
            keyGap: keyGap,
            // The top row's touches stop at the suggestions.
            hit: Rect.fromLTRB(
              hitLeft,
              band.top,
              index == 0 ? math.min(hitRight, strip.left) : hitRight,
              band.bottom,
            ),
          ),
        );
      }
    }

    // Touches between the blocks go to the nearer, or to the touchpad.
    if (numpad) {
      placeBlock(
        _splitNumpad,
        middleLeft,
        middleLeft,
        hasTouchpad ? numpadRight + keyGap : reach,
      );
    }
    placeBlock(
      _splitArrows,
      arrowsLeft,
      hasTouchpad ? arrowsLeft - keyGap : reach,
      middleRight,
    );

    final keys = <_PlacedKey>[for (final row in rows) ...row, ...shortcuts];
    return _OskGeometry._(
      rows,
      shortcuts,
      keys,
      whole.slideMargin,
      size,
      whole.pitch,
      whole.rowPitch,
      _OskSplit(shift, edges, strip, touchpadRect),
    );
  }

  /// [topRow] goes [topRowHeight] tall above the rows. With [sides] the
  /// rows are [sides].keys wide in the middle, and the shortcut keys stand
  /// in blocks three [sides].side keys wide at the edges, beside the two
  /// bottom rows: Esc and Tab over Ctrl and Alt on the left, the arrows as
  /// an inverted T on the right. The input deck's left block holds one key a
  /// row and is [sides].left wide.
  factory _OskGeometry.layout(
    List<_OskRowData> data, {
    required Size size,
    required EdgeInsets padding,
    required double keyGap,
    required double rowGap,
    required double rowHeight,
    _OskRowData? topRow,
    double topRowHeight = 0,
    ({double keys, double side, double? left})? sides,
    bool deckSides = false,
  }) {
    final count = data.length;
    double heightOf(int index) =>
        index == count - 1 ? rowHeight : rowHeight * _tallRow;
    final top =
        size.height -
        padding.bottom -
        rowGap * (count - 1) -
        List.generate(count, heightOf).fold(0.0, (sum, h) => sum + h);
    final inner = size.width - padding.horizontal;
    final block = sides == null ? 0.0 : sides.side * 3 + keyGap * 2;
    final leftBlock = sides?.left ?? block;
    final keysWidth = sides == null
        ? inner
        : math.min(sides.keys, inner - leftBlock - block - keyGap * 4);
    final keysLeft = sides == null
        ? padding.left
        : padding.left +
              leftBlock +
              (inner - keysWidth - leftBlock - block) / 2;
    // A touch between a side block and the rows goes to the nearer.
    final leftEdge = sides == null
        ? 0.0
        : (padding.left + leftBlock + keysLeft) / 2;
    final rightEdge = sides == null
        ? size.width
        : (keysLeft + keysWidth + size.width - padding.right - block) / 2;

    final rows = <List<_PlacedKey>>[];
    final shortcuts = <_PlacedKey>[];
    var y = top;
    for (var index = 0; index < count; index++) {
      final row = data[index];
      final height = heightOf(index);
      final hitTop = index == 0 && topRow == null ? 0.0 : y - rowGap / 2;
      final hitBottom = index == count - 1
          ? size.height
          : y + height + rowGap / 2;
      rows.add(
        _placeRow(
          row.keys,
          left: keysLeft,
          width: keysWidth,
          inset: row.columns > 0
              ? row.sideKeys * (keysWidth + keyGap) / row.columns
              : math.min(row.sideInset, keysWidth * 0.08),
          y: y,
          height: height,
          keyGap: keyGap,
          hit: Rect.fromLTRB(leftEdge, hitTop, rightEdge, hitBottom),
        ),
      );
      if (sides != null && deckSides) {
        final leftHit = Rect.fromLTRB(0, hitTop, leftEdge, hitBottom);
        final rightHit = Rect.fromLTRB(
          rightEdge,
          hitTop,
          size.width,
          hitBottom,
        );
        // Four letter rows give the blocks one row more.
        final leftKeys = switch (count - index) {
          > 4 => const [_tabKey],
          4 => count > 4 ? const [_sideShiftKey] : const [_tabKey],
          3 => const [_ctrlKey],
          2 => const [_altKey],
          _ => const [_superKey],
        };
        shortcuts.addAll(
          _placeRow(
            leftKeys,
            left: padding.left,
            width: leftBlock,
            inset: 0,
            y: y,
            height: height,
            keyGap: keyGap,
            hit: leftHit,
          ),
        );
        final (rightKeys, rightInset) = switch (count - index) {
          > 4 => (const [_homeKey, _endKey], 0.0),
          4 when count > 4 => (const [_pageUpKey], 0.0),
          3 when count > 4 => (const [_pageDownKey], 0.0),
          4 => (const [_homeKey, _endKey], 0.0),
          3 => (const [_pageUpKey, _pageDownKey], 0.0),
          2 => (const [_upKey], sides.side + keyGap),
          _ => (const [_leftKey, _downKey, _rightKey], 0.0),
        };
        shortcuts.addAll(
          _placeRow(
            rightKeys,
            left: size.width - padding.right - block,
            width: block,
            inset: rightInset,
            y: y,
            height: height,
            keyGap: keyGap,
            hit: rightHit,
          ),
        );
      } else if (sides != null && index >= count - 2) {
        final upper = index == count - 2;
        final hit = Rect.fromLTRB(0, hitTop, leftEdge, hitBottom);
        shortcuts
          ..addAll(
            _placeRow(
              upper ? const [_escapeKey, _tabKey] : const [_ctrlKey, _altKey],
              left: padding.left,
              width: block,
              inset: 0,
              y: y,
              height: height,
              keyGap: keyGap,
              hit: hit,
            ),
          )
          ..addAll(
            _placeRow(
              upper ? const [_upKey] : const [_leftKey, _downKey, _rightKey],
              left: size.width - padding.right - block,
              width: block,
              // Up stands over Down, its touches across the block.
              inset: upper ? sides.side + keyGap : 0,
              y: y,
              height: height,
              keyGap: keyGap,
              hit: Rect.fromLTRB(rightEdge, hitTop, size.width, hitBottom),
            ),
          );
      }
      y += height + rowGap;
    }
    if (topRow != null) {
      final topY = top - rowGap - topRowHeight;
      final topHitBottom = top - rowGap / 2;
      shortcuts.addAll(
        _placeRow(
          topRow.keys,
          left: deckSides ? keysLeft : padding.left,
          width: deckSides ? keysWidth : inner,
          inset: 0,
          y: topY,
          height: topRowHeight,
          keyGap: keyGap,
          hit: Rect.fromLTRB(
            deckSides ? leftEdge : 0,
            0,
            deckSides ? rightEdge : size.width,
            topHitBottom,
          ),
        ),
      );
      if (sides != null && deckSides) {
        shortcuts
          ..addAll(
            _placeRow(
              const [_escapeKey],
              left: padding.left,
              width: leftBlock,
              inset: 0,
              y: topY,
              height: topRowHeight,
              keyGap: keyGap,
              hit: Rect.fromLTRB(0, 0, leftEdge, topHitBottom),
            ),
          )
          ..addAll(
            _placeRow(
              const [_deleteKey],
              left: size.width - padding.right - block,
              width: block,
              inset: 0,
              y: topY,
              height: topRowHeight,
              keyGap: keyGap,
              hit: Rect.fromLTRB(rightEdge, 0, size.width, topHitBottom),
            ),
          );
      }
    }
    // A finger must leave its key by a quarter key before it slides on.
    final slideMargin = rows.isEmpty || rows.first.isEmpty
        ? 0.0
        : rows.first.first.rect.width * 0.25;
    final first = rows.isEmpty ? const <_PlacedKey>[] : rows.first;
    final pitch = first.length < 2
        ? 1.0
        : first[1].rect.left - first[0].rect.left;
    final rowPitch = rows.length < 2 || rows[1].isEmpty || rows[0].isEmpty
        ? rowHeight + rowGap
        : rows[1].first.rect.top - rows[0].first.rect.top;
    final keys = <_PlacedKey>[for (final row in rows) ...row, ...shortcuts];
    return _OskGeometry._(
      rows,
      shortcuts,
      keys,
      slideMargin,
      size,
      pitch,
      rowPitch,
    );
  }

  /// One row of [keys] across [width] from [left], less [inset] each side;
  /// touches reach out to [hit]'s sides and span its height.
  static List<_PlacedKey> _placeRow(
    List<_OskKeySpec> keys, {
    required double left,
    required double width,
    required double inset,
    required double y,
    required double height,
    required double keyGap,
    required Rect hit,
  }) {
    final flex = keys.fold<int>(0, (sum, key) => sum + key.flex);
    final unit = (width - 2 * inset - keyGap * (keys.length - 1)) / flex;
    var x = left + inset;
    final placed = <_PlacedKey>[];
    for (var column = 0; column < keys.length; column++) {
      final spec = keys[column];
      final keyWidth = unit * spec.flex;
      placed.add(
        _PlacedKey(
          spec,
          Rect.fromLTWH(x, y, keyWidth, height),
          Rect.fromLTRB(
            column == 0 ? hit.left : x - keyGap / 2,
            hit.top,
            column == keys.length - 1 ? hit.right : x + keyWidth + keyGap / 2,
            hit.bottom,
          ),
        ),
      );
      x += keyWidth + keyGap;
    }
    return placed;
  }

  final List<List<_PlacedKey>> rows;

  /// The shortcut keys, in their row or at the sides.
  final List<_PlacedKey> shortcuts;
  final List<_PlacedKey> keys;
  final double slideMargin;
  final Size size;

  /// From one letter's center to the next, and from row to row.
  final double pitch;
  final double rowPitch;

  /// How the board is split, if it is.
  final _OskSplit? split;

  /// Where [position] would be on the unsplit board: the right half moves
  /// back, and a point between the halves to the same place between the
  /// two keys of its row.
  Offset unsplit(Offset position) {
    final split = this.split;
    if (split == null || split.rows.isEmpty) return position;
    final row = split.rows.firstWhere(
      (row) => position.dy < row.bottom,
      orElse: () => split.rows.last,
    );
    final x = position.dx;
    if (x <= row.leftEnd) return position;
    if (x >= row.rightStart) return Offset(x - split.shift, position.dy);
    final across = (x - row.leftEnd) / (row.rightStart - row.leftEnd);
    return Offset(
      row.leftEnd + across * (row.rightStart - split.shift - row.leftEnd),
      position.dy,
    );
  }

  _PlacedKey? keyAt(Offset position) {
    for (final key in shortcuts) {
      if (key.hit.contains(position)) return key;
    }
    for (final row in rows) {
      if (row.isEmpty) continue;
      final band = row.first.hit;
      if (position.dy < band.top || position.dy >= band.bottom) continue;
      for (final key in row) {
        if (position.dx >= key.hit.left && position.dx < key.hit.right) {
          return key;
        }
      }
    }
    return null;
  }
}

class _OskKeyCap extends StatelessWidget {
  const _OskKeyCap({
    required this.spec,
    this.deck = false,
    this.keyHeight = 0,
    this.spaceLabel,
    required this.shift,
    required this.ctrlArmed,
    required this.altArmed,
    this.superArmed = false,
    required this.ctrlOnSymbols,
    required this.enterAction,
    required this.pressed,
    required this.onActivate,
  });

  final _OskKeySpec spec;
  final bool deck;
  final double keyHeight;

  /// Shown on the space bar in place of its icon.
  final String? spaceLabel;
  final _Shift shift;
  final bool ctrlArmed;
  final bool altArmed;
  final bool superArmed;
  final bool ctrlOnSymbols;
  final DenialTextInputEnterAction enterAction;
  final ValueListenable<bool> pressed;

  /// Types the key for assistive technology, which has no touch.
  final VoidCallback onActivate;

  @override
  Widget build(BuildContext context) {
    final control = spec.control;
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final accentPalette = theme.accentPalette;
    final accent = ShellTheme.of(context).accent;
    final l10n = context.l10n;
    final selected = spec.isSelected(
      shift: shift,
      ctrlArmed: ctrlArmed,
      altArmed: altArmed,
      superArmed: superArmed,
      ctrlOnSymbols: ctrlOnSymbols,
    );
    final enterActionAccent =
        control == _OskControl.enter &&
        enterAction != DenialTextInputEnterAction.standard &&
        enterAction != DenialTextInputEnterAction.newline;
    final highlighted = selected || enterActionAccent;
    final capital = shift != _Shift.off;
    Color surface(Color color) => deck ? theme.cardColor(color) : color;
    final baseBackground = highlighted
        ? accentPalette.container
        : control == _OskControl.space
        ? surface(colors.surfaceContainerHighest)
        : control != null
        ? surface(colors.surfaceContainer)
        : surface(colors.surfaceContainerHigh);
    Color foregroundFor(bool isPressed) => highlighted || (deck && isPressed)
        ? accentPalette.onContainer
        : control == null || isPressed
        ? colors.panelText
        : colors.textSecondary;
    final icon = switch (control) {
      _OskControl.shift when shift == _Shift.locked =>
        Icons.keyboard_capslock_rounded,
      _OskControl.enter => switch (enterAction) {
        DenialTextInputEnterAction.search => Icons.search_rounded,
        DenialTextInputEnterAction.go => Icons.arrow_forward_rounded,
        DenialTextInputEnterAction.send => Icons.send_rounded,
        DenialTextInputEnterAction.next => Icons.keyboard_tab_rounded,
        DenialTextInputEnterAction.done => Icons.check_rounded,
        DenialTextInputEnterAction.previous => Icons.arrow_back_rounded,
        DenialTextInputEnterAction.standard ||
        DenialTextInputEnterAction.newline => Icons.keyboard_return_rounded,
      },
      _ => spec.icon,
    };

    final double? fontSize = deck && keyHeight > 0
        ? (spec.isShortcut
              ? (keyHeight * 0.21).clamp(12.0, 19.0)
              : spec.flex >= 28
              ? (keyHeight * 0.23).clamp(14.0, 22.0)
              : (keyHeight * 0.31).clamp(18.0, 30.0))
        : null;
    final double iconSize = deck && keyHeight > 0
        ? (keyHeight * 0.32).clamp(18.0, 30.0)
        : (spec.isShortcut ? 26.0 : 30.0);

    final isLabeledSpace = control == _OskControl.space && spaceLabel != null;
    final String? labelText;
    if (isLabeledSpace) {
      labelText = spaceLabel!;
    } else if (icon == null) {
      labelText = spec.labelText(
        capital: capital,
        ctrlArmed: ctrlArmed && ctrlOnSymbols,
        l10n: l10n,
      );
    } else {
      labelText = null;
    }

    Widget buildContent(Color color) {
      if (control == _OskControl.superKey) {
        return SvgPicture.string(
          oskDenialMark,
          width: iconSize,
          height: iconSize,
          colorFilter: ColorFilter.mode(color, BlendMode.srcIn),
        );
      }
      if (isLabeledSpace) {
        return _OskKeyLabel(
          label: labelText!,
          color: color,
          size: _OskLabelSize.shortcut,
          fontSize: fontSize,
        );
      }
      if (icon == null) {
        return _OskKeyLabel(
          label: labelText!,
          color: color,
          size: spec.isShortcut
              ? _OskLabelSize.shortcut
              : spec.flex >= 28
              ? _OskLabelSize.wide
              : _OskLabelSize.key,
          fontSize: fontSize,
        );
      }
      return Icon(icon, color: color, size: iconSize);
    }

    final unpressedContentColor = isLabeledSpace
        ? colors.textSecondary
        : foregroundFor(false);
    final pressedContentColor = isLabeledSpace
        ? (deck ? foregroundFor(true) : colors.textSecondary)
        : foregroundFor(true);
    final staticChild = unpressedContentColor == pressedContentColor
        ? Center(child: buildContent(unpressedContentColor))
        : null;
    final borderRadius = theme.borderRadius(12);

    return Semantics(
      button: true,
      selected: selected,
      label: spec.semanticLabel(shift: shift, l10n: l10n),
      onTap: onActivate,
      child: ValueListenableBuilder<bool>(
        valueListenable: pressed,
        child: staticChild,
        builder: (context, isPressed, child) {
          final background = isPressed
              ? Color.lerp(
                  baseBackground,
                  highlighted
                      ? accentPalette.onContainer
                      : (deck ? accentPalette.container : accent),
                  deck ? 0.85 : 0.4,
                )!
              : baseBackground;

          final BoxDecoration decoration;
          if (deck) {
            final topColor = isPressed
                ? background
                : Color.alphaBlend(
                    ShellMediaColors.contrastLight.withValues(alpha: 0.07),
                    background,
                  );
            decoration = BoxDecoration(
              gradient: LinearGradient(
                begin: Alignment.topCenter,
                end: Alignment.bottomCenter,
                colors: [topColor, background],
              ),
              borderRadius: borderRadius,
              border: Border.all(
                color: highlighted || isPressed ? accent : colors.hairlineSoft,
              ),
              boxShadow: isPressed
                  ? [
                      BoxShadow(
                        color: accentPalette.primary.withValues(alpha: 0.38),
                        blurRadius: 16,
                      ),
                    ]
                  : null,
            );
          } else {
            decoration = BoxDecoration(
              color: background,
              borderRadius: borderRadius,
              border: Border.all(
                color: highlighted || isPressed ? accent : colors.hairlineSoft,
              ),
            );
          }

          Widget cap = DecoratedBox(
            decoration: decoration,
            child:
                child ??
                Center(
                  child: buildContent(
                    isPressed ? pressedContentColor : unpressedContentColor,
                  ),
                ),
          );
          if (deck && isPressed) {
            cap = Transform.scale(scale: 0.97, child: cap);
          }
          return cap;
        },
      ),
    );
  }
}

enum _OskLabelSize { key, wide, shortcut }

class _OskKeyLabel extends StatelessWidget {
  const _OskKeyLabel({
    required this.label,
    required this.color,
    required this.size,
    this.fontSize,
  });

  final String label;
  final Color color;
  final _OskLabelSize size;
  final double? fontSize;

  @override
  Widget build(BuildContext context) {
    final style = ShellText.cardTitle.copyWith(
      color: color,
      fontSize:
          fontSize ??
          switch (size) {
            _OskLabelSize.key => 25,
            _OskLabelSize.wide => 22.5,
            _OskLabelSize.shortcut => 17,
          },
      fontWeight: size == _OskLabelSize.key ? FontWeight.w600 : FontWeight.w700,
      height: 1,
    );

    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 4),
      child: FittedBox(
        fit: BoxFit.scaleDown,
        child: Text(label, softWrap: false, style: style),
      ),
    );
  }
}

/// What shows above a held key: its character, or the accented letters
/// a long press offered with the chosen one lit.
class _Bubble {
  const _Bubble(this.placed, [this.choices, this.selected = 0]);

  final _PlacedKey placed;
  final List<String>? choices;
  final int selected;

  int get _count => choices?.length ?? 1;

  double get cellWidth => math.max(placed.rect.width + 12, 48.0);

  double get width => cellWidth * _count;

  double left(double panelWidth) => (placed.rect.center.dx - cellWidth / 2)
      .clamp(0.0, math.max(0.0, panelWidth - width))
      .toDouble();
}

class _KeyPopup extends StatelessWidget {
  const _KeyPopup({
    required this.bubble,
    required this.capital,
    required this.width,
  });

  final _Bubble bubble;
  final bool capital;
  final double width;

  @override
  Widget build(BuildContext context) {
    final rect = bubble.placed.rect;
    final popupHeight = rect.height * 1.15;
    final choices = bubble.choices;
    String shown(String text) => capital ? text.toUpperCase() : text;
    final labels = choices == null
        ? [bubble.placed.spec.shownText(capital: capital)]
        : [for (final choice in choices) shown(choice)];
    final style = ShellText.cardTitle.copyWith(
      color: context.shellColors.panelText,
      fontSize: 37.5,
      fontWeight: FontWeight.w600,
      height: 1,
    );
    return Positioned(
      left: bubble.left(width),
      top: rect.top - popupHeight - 6,
      width: bubble.width,
      height: popupHeight,
      child: IgnorePointer(
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: context.shellColors.surfaceContainerHighest,
            borderRadius: context.shellTheme.borderRadius(14),
            border: Border.all(color: context.shellColors.hairline),
            boxShadow: const [
              BoxShadow(
                color: Color(0x40000000),
                blurRadius: 12,
                offset: Offset(0, 3),
              ),
            ],
          ),
          child: Row(
            children: [
              for (var index = 0; index < labels.length; index++)
                Expanded(
                  child: Padding(
                    padding: const EdgeInsets.all(4),
                    child: DecoratedBox(
                      decoration: BoxDecoration(
                        color: choices != null && index == bubble.selected
                            ? context.shellTheme.accentPalette.container
                            : null,
                        borderRadius: context.shellTheme.borderRadius(10),
                      ),
                      child: Center(
                        child: Text(
                          labels[index],
                          softWrap: false,
                          style: choices != null && index == bubble.selected
                              ? style.copyWith(
                                  color: context
                                      .shellTheme
                                      .accentPalette
                                      .onContainer,
                                )
                              : style,
                        ),
                      ),
                    ),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The points a swiping finger passed and when, oldest first. Each fades
/// out [fade] after the finger passed it, the rest of the trail once the
/// finger lifts.
class _SwipeTrail extends ChangeNotifier {
  static const fade = Duration(milliseconds: 400);

  final _clock = Stopwatch()..start();
  final points = <({Offset position, Duration at})>[];

  /// A finger still draws the trail.
  bool drawing = false;

  Duration get now => _clock.elapsed;

  void begin(List<Offset> positions) {
    points.clear();
    final at = now;
    for (final position in positions) {
      points.add((position: position, at: at));
    }
    drawing = true;
    notifyListeners();
  }

  void add(Offset position) {
    points.add((position: position, at: now));
    notifyListeners();
  }

  void end() {
    drawing = false;
    notifyListeners();
  }

  void clear() {
    if (points.isEmpty && !drawing) return;
    points.clear();
    drawing = false;
    notifyListeners();
  }

  /// Drops the points that faded out; true while something still shows.
  bool prune() {
    final oldest = now - fade;
    final faded = points.indexWhere((point) => point.at > oldest);
    if (faded < 0) {
      points.clear();
    } else if (faded > 0) {
      // Keep the last faded point: the oldest segment ends there.
      points.removeRange(0, faded - 1);
    }
    notifyListeners();
    return drawing || points.isNotEmpty;
  }
}

/// Draws a [_SwipeTrail], ticking while any of it shows so it fades even
/// when the finger rests.
class _SwipeTrailLayer extends StatefulWidget {
  const _SwipeTrailLayer({required this.trail, required this.color});

  final _SwipeTrail trail;
  final Color color;

  @override
  State<_SwipeTrailLayer> createState() => _SwipeTrailLayerState();
}

class _SwipeTrailLayerState extends State<_SwipeTrailLayer>
    with SingleTickerProviderStateMixin {
  late final Ticker _ticker = createTicker((_) {
    if (!widget.trail.prune()) _ticker.stop();
  });

  @override
  void initState() {
    super.initState();
    widget.trail.addListener(_changed);
  }

  @override
  void didUpdateWidget(_SwipeTrailLayer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.trail != widget.trail) {
      oldWidget.trail.removeListener(_changed);
      widget.trail.addListener(_changed);
    }
  }

  void _changed() {
    final trail = widget.trail;
    if ((trail.drawing || trail.points.isNotEmpty) && !_ticker.isActive) {
      _ticker.start();
    }
  }

  @override
  void dispose() {
    widget.trail.removeListener(_changed);
    _ticker.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) =>
      CustomPaint(painter: _SwipeTrailPainter(widget.trail, widget.color));
}

class _SwipeTrailPainter extends CustomPainter {
  _SwipeTrailPainter(this.trail, this.color) : super(repaint: trail);

  final _SwipeTrail trail;
  final Color color;

  static const double _baseHalfWidth = 6.2;
  static const double _speedBoost = 2.4;

  @override
  void paint(Canvas canvas, Size size) {
    final raw = trail.points;
    if (raw.length < 2) return;
    final now = trail.now;
    final fade = _SwipeTrail.fade.inMicroseconds.toDouble();

    // 1. Keep live points, deduplicating jittery near-identical samples while
    //    always preserving the leading fingertip.
    final live = <({Offset pos, double life, double speed})>[];
    for (var i = 0; i < raw.length; i++) {
      final p = raw[i];
      final life = (1.0 - (now - p.at).inMicroseconds / fade).clamp(0.0, 1.0);
      if (life <= 0.0 && i < raw.length - 1) continue;
      if (live.isNotEmpty) {
        final prev = live.last;
        final dist = (p.position - prev.pos).distance;
        if (dist < 2.2 && i < raw.length - 1) continue;
        final dtMs = math.max(
          1.0,
          (p.at - raw[math.max(0, i - 1)].at).inMicroseconds / 1000.0,
        );
        final speed = ((dist / dtMs - 0.3) / 1.8).clamp(0.0, 1.0);
        live.add((pos: p.position, life: life, speed: speed));
      } else {
        live.add((pos: p.position, life: life, speed: 0.0));
      }
    }
    if (live.length < 2) return;

    // 2. Smooth interior spine points and subdivide long segments for a fluid
    //    curved blade arc.
    final smoothed = <({Offset pos, double life, double speed})>[live.first];
    for (var i = 1; i < live.length - 1; i++) {
      final prev = live[i - 1];
      final cur = live[i];
      final next = live[i + 1];
      final pos = Offset(
        0.25 * prev.pos.dx + 0.5 * cur.pos.dx + 0.25 * next.pos.dx,
        0.25 * prev.pos.dy + 0.5 * cur.pos.dy + 0.25 * next.pos.dy,
      );
      final speed = 0.25 * prev.speed + 0.5 * cur.speed + 0.25 * next.speed;
      smoothed.add((pos: pos, life: cur.life, speed: speed));
    }
    smoothed.add(live.last);

    final spine = <({Offset pos, double life, double speed})>[smoothed.first];
    for (var i = 1; i < smoothed.length; i++) {
      final a = smoothed[i - 1];
      final b = smoothed[i];
      final dist = (b.pos - a.pos).distance;
      if (dist > 14.0) {
        final steps = (dist / 12.0).ceil().clamp(2, 6);
        for (var s = 1; s < steps; s++) {
          final t = s / steps;
          spine.add((
            pos: Offset.lerp(a.pos, b.pos, t)!,
            life: a.life + (b.life - a.life) * t,
            speed: a.speed + (b.speed - a.speed) * t,
          ));
        }
      }
      spine.add(b);
    }

    final n = spine.length;
    if (n < 2) return;

    // 3. Compute cumulative arc length and unit normals along the spine.
    final arc = List<double>.filled(n, 0.0);
    for (var i = 1; i < n; i++) {
      arc[i] = arc[i - 1] + (spine[i].pos - spine[i - 1].pos).distance;
    }
    final totalArc = arc.last;
    if (totalArc < 1.0) return;

    final normals = List<Offset>.filled(n, Offset.zero);
    for (var i = 0; i < n; i++) {
      final prev = spine[i > 0 ? i - 1 : i].pos;
      final next = spine[i + 1 < n ? i + 1 : i].pos;
      var tangent = next - prev;
      var len = tangent.distance;
      if (len < 1e-3 && i > 0) {
        tangent = spine[i].pos - spine[i - 1].pos;
        len = tangent.distance;
      }
      if (len < 1e-3) {
        normals[i] = i > 0 ? normals[i - 1] : const Offset(0, 1);
      } else {
        normals[i] = Offset(-tangent.dy / len, tangent.dx / len);
      }
    }

    // 4. Build tapered blade ribbon helper: needle tail -> swelling speed-
    //    reactive blade belly -> razor leading point.
    Path buildRibbon({
      required double widthScale,
      required double minLife,
      required double power,
    }) {
      final left = <Offset>[];
      final right = <Offset>[];
      final tipWindow = math.min(26.0, totalArc * 0.22);
      for (var i = 0; i < n; i++) {
        final s = spine[i];
        if (s.life < minLife && i < n - 1) continue;
        final normLife = ((s.life - minLife) / (1.0 - minLife)).clamp(0.0, 1.0);
        final tail = math.pow(normLife, power).toDouble();
        final distFromTip = totalArc - arc[i];
        final head = tipWindow > 0.5
            ? (distFromTip / tipWindow).clamp(0.0, 1.0)
            : 1.0;
        // Smooth blade tip swell: 0 at exact tip, sharp curve to 1 just behind.
        final tipProfile = math.sqrt(head);
        final halfW =
            (_baseHalfWidth + _speedBoost * s.speed) *
            widthScale *
            tail *
            tipProfile;
        final off = normals[i] * halfW;
        left.add(s.pos + off);
        right.add(s.pos - off);
      }
      final path = Path();
      if (left.length < 2) return path;
      path.moveTo(left.first.dx, left.first.dy);
      for (var i = 1; i < left.length; i++) {
        path.lineTo(left[i].dx, left[i].dy);
      }
      for (var i = right.length - 1; i >= 0; i--) {
        path.lineTo(right[i].dx, right[i].dy);
      }
      path.close();
      return path;
    }

    final headLife = spine.last.life;
    final baseAlpha = color.a * headLife.clamp(0.0, 1.0);

    // Pass 1: Soft outer energy aura.
    final auraPath = buildRibbon(widthScale: 1.75, minLife: 0.0, power: 1.35);
    canvas.drawPath(
      auraPath,
      Paint()
        ..style = PaintingStyle.fill
        ..color = color.withValues(alpha: baseAlpha * 0.34)
        ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 6.5),
    );

    // Pass 2: Main slash ribbon (unified filled polygon, zero joint dots).
    final bladePath = buildRibbon(widthScale: 1.0, minLife: 0.0, power: 1.45);
    canvas.drawPath(
      bladePath,
      Paint()
        ..style = PaintingStyle.fill
        ..color = color.withValues(alpha: baseAlpha * 0.88),
    );

    // Pass 3: Luminous white-hot inner edge along the newest 68% of the arc.
    const white = Color(0xFFFFFFFF);
    final coreColor = Color.lerp(color, white, 0.76) ?? white;
    final corePath = buildRibbon(widthScale: 0.38, minLife: 0.32, power: 1.25);
    canvas.drawPath(
      corePath,
      Paint()
        ..style = PaintingStyle.fill
        ..color = coreColor.withValues(alpha: baseAlpha * 0.92),
    );

    // Subtle glint right at the cutting edge while the finger is moving.
    if (trail.drawing && headLife > 0.5) {
      final tip = spine.last.pos;
      canvas.drawCircle(
        tip,
        5.0 + 2.0 * spine.last.speed,
        Paint()
          ..color = coreColor.withValues(alpha: baseAlpha * 0.55)
          ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 4.0),
      );
    }
  }

  @override
  bool shouldRepaint(_SwipeTrailPainter oldDelegate) =>
      oldDelegate.trail != trail || oldDelegate.color != color;
}

/// Three suggestions, the one a space commits in the middle, and at the
/// right end the key that shows and hides the shortcut row, lit while it
/// shows; none where [shortcuts] is null.
class _SuggestionStrip extends StatelessWidget {
  const _SuggestionStrip({
    required this.words,
    required this.autoCommit,
    required this.onSelected,
    required this.shortcuts,
    required this.onShortcuts,
    this.narrow = false,
    this.clipboardPreview,
    this.onPasteClipboard,
  });

  final List<String> words;
  final bool autoCommit;
  final ValueChanged<String>? onSelected;
  final bool? shortcuts;
  final VoidCallback onShortcuts;

  /// Between a split board's halves: a long word shrinks to fit its slot.
  final bool narrow;

  final String? clipboardPreview;
  final VoidCallback? onPasteClipboard;

  static const double _toggleWidth = 56;

  @override
  Widget build(BuildContext context) {
    final shortcuts = this.shortcuts;
    if (words.isEmpty &&
        clipboardPreview != null &&
        clipboardPreview!.isNotEmpty &&
        onPasteClipboard != null) {
      return Row(
        children: [
          if (shortcuts != null) const SizedBox(width: _toggleWidth),
          Expanded(
            child: Center(
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 3,
                ),
                child: _ClipboardPasteChip(
                  narrow: narrow,
                  label: narrow
                      ? context.l10n.selectionActionPaste
                      : clipboardPreview!,
                  semanticLabel: context.l10n.selectionActionPaste,
                  onTap: onPasteClipboard!,
                ),
              ),
            ),
          ),
          if (shortcuts != null)
            _ShortcutsToggle(
              width: _toggleWidth,
              shown: shortcuts,
              onTap: onShortcuts,
            ),
        ],
      );
    }
    String? at(int index) => index < words.length ? words[index] : null;
    final slots = [at(1), at(0), at(2)];
    final divider = SizedBox(
      width: 1,
      height: 26,
      child: ColoredBox(color: context.shellColors.hairline),
    );
    return Row(
      children: [
        // The middle suggestion stays over the space bar.
        if (shortcuts != null) const SizedBox(width: _toggleWidth),
        for (var index = 0; index < slots.length; index++) ...[
          if (index > 0) divider,
          Expanded(
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: slots[index] == null || onSelected == null
                  ? null
                  : () => onSelected!(slots[index]!),
              child: Center(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 6),
                  child: _fit(
                    Text(
                      slots[index] ?? '',
                      maxLines: 1,
                      softWrap: false,
                      overflow: narrow ? null : TextOverflow.ellipsis,
                      style: ShellText.cardTitle.copyWith(
                        color: context.shellColors.panelText,
                        // The letter keys' label size.
                        fontSize: narrow ? 22 : 25,
                        fontWeight: index == 1 && autoCommit
                            ? FontWeight.w600
                            : FontWeight.w400,
                        height: 1,
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ],
        if (shortcuts != null)
          _ShortcutsToggle(
            width: _toggleWidth,
            shown: shortcuts,
            onTap: onShortcuts,
          ),
      ],
    );
  }

  Widget _fit(Widget text) =>
      narrow ? FittedBox(fit: BoxFit.scaleDown, child: text) : text;
}

class _ClipboardPasteChip extends StatefulWidget {
  const _ClipboardPasteChip({
    required this.narrow,
    required this.label,
    required this.semanticLabel,
    required this.onTap,
  });

  final bool narrow;
  final String label;
  final String semanticLabel;
  final VoidCallback onTap;

  @override
  State<_ClipboardPasteChip> createState() => _ClipboardPasteChipState();
}

class _ClipboardPasteChipState extends State<_ClipboardPasteChip> {
  bool _pressed = false;

  void _setPressed(bool pressed) {
    if (_pressed != pressed) {
      setState(() => _pressed = pressed);
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final radius = BorderRadius.circular(theme.chipRadius.clamp(16.0, 24.0));
    final fill = theme.cardColor(
      _pressed ? colors.surfaceContainerHighest : colors.surfaceContainerHigh,
    );
    return Semantics(
      button: true,
      label: widget.semanticLabel,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: (_) => _setPressed(true),
        onTapCancel: () => _setPressed(false),
        onTapUp: (_) => _setPressed(false),
        onTap: widget.onTap,
        child: DecoratedBox(
          decoration: BoxDecoration(
            borderRadius: radius,
            border: Border.all(
              color: _pressed ? theme.accent : colors.hairlineSoft,
            ),
            color: fill,
          ),
          child: Padding(
            padding: EdgeInsets.symmetric(
              horizontal: widget.narrow ? 14 : 20,
              vertical: 8,
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(
                  Icons.content_paste_rounded,
                  size: widget.narrow ? 20 : 22,
                  color: colors.panelText,
                ),
                const SizedBox(width: 9),
                Flexible(
                  child: Text(
                    widget.label,
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.ellipsis,
                    style: ShellText.cardTitle.copyWith(
                      color: colors.panelText,
                      fontSize: widget.narrow ? 19 : 21,
                      fontWeight: FontWeight.w500,
                      height: 1.0,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// An input method's candidates after the text they come from, scrolled
/// sideways, with arrows for its pages. A candidate types when tapped.
class _CandidateStrip extends StatelessWidget {
  const _CandidateStrip({
    required this.panel,
    required this.onSelected,
    required this.onPage,
    required this.shortcuts,
    required this.onShortcuts,
    this.narrow = false,
  });

  final DenialInputMethodPanel panel;
  final ValueChanged<int> onSelected;
  final ValueChanged<bool> onPage;
  final bool? shortcuts;
  final VoidCallback onShortcuts;

  /// Between a split board's halves: the text being composed takes less.
  final bool narrow;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final candidates = panel.candidates;
    final shortcuts = this.shortcuts;
    Widget arrow(IconData icon, bool forward) => GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: () => onPage(forward),
      child: SizedBox(
        width: narrow ? 32 : 44,
        child: Icon(icon, size: 26, color: colors.textSecondary),
      ),
    );
    return Row(
      children: [
        if (panel.preedit.isNotEmpty)
          Padding(
            padding: const EdgeInsets.only(left: 10, right: 6),
            child: ConstrainedBox(
              constraints: BoxConstraints(maxWidth: narrow ? 64 : 140),
              child: Text(
                panel.preedit,
                maxLines: 1,
                softWrap: false,
                overflow: TextOverflow.fade,
                style: ShellText.cardTitle.copyWith(
                  color: colors.textSecondary,
                  fontSize: 16,
                  height: 1,
                ),
              ),
            ),
          ),
        if (panel.previous) arrow(Icons.keyboard_arrow_left_rounded, false),
        Expanded(
          child: ListView.builder(
            // A new word starts at its first candidate.
            key: ValueKey(panel.preedit),
            scrollDirection: Axis.horizontal,
            itemCount: candidates.length,
            itemBuilder: (context, index) => GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: () => onSelected(index),
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 12),
                child: Center(
                  child: Text(
                    candidates[index],
                    maxLines: 1,
                    softWrap: false,
                    style: ShellText.cardTitle.copyWith(
                      color: colors.panelText,
                      fontSize: 22,
                      fontWeight: index == panel.cursor
                          ? FontWeight.w600
                          : FontWeight.w400,
                      height: 1,
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
        if (panel.next) arrow(Icons.keyboard_arrow_right_rounded, true),
        if (shortcuts != null)
          _ShortcutsToggle(
            width: _SuggestionStrip._toggleWidth,
            shown: shortcuts,
            onTap: onShortcuts,
          ),
      ],
    );
  }
}

class _ShortcutsToggle extends StatelessWidget {
  const _ShortcutsToggle({
    required this.width,
    required this.shown,
    required this.onTap,
  });

  final double width;
  final bool shown;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final accent = context.shellTheme.accentPalette;
    return Semantics(
      button: true,
      toggled: shown,
      label: context.l10n.oskShortcutKeys,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: onTap,
        child: SizedBox(
          width: width,
          child: Center(
            child: Container(
              width: 44,
              height: 40,
              decoration: BoxDecoration(
                color: shown ? accent.container : null,
                borderRadius: context.shellTheme.borderRadius(12),
              ),
              child: Icon(
                Icons.terminal_rounded,
                size: 24,
                color: shown
                    ? accent.onContainer
                    : context.shellColors.textSecondary,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

enum _OskLayer { letters, numbers, symbols }

enum _OskControl {
  shift,
  symbols,
  extraSymbols,
  letters,
  space,
  backspace,
  enter,
  escape,
  tab,
  ctrl,
  alt,
  superKey,
  deleteKey,
  homeKey,
  endKey,
  pageUpKey,
  pageDownKey,
  functionKey,
  arrowUp,
  arrowDown,
  arrowLeft,
  arrowRight,
  language,
}

class _OskRowData {
  const _OskRowData(
    this.keys, {
    this.sideInset = 0,
    this.sideKeys = 0,
    this.columns = 0,
  });

  final List<_OskKeySpec> keys;
  final double sideInset;

  /// With [columns], the row is as wide as that many letters, and leaves
  /// [sideKeys] letters of space at each side: its keys line up with a
  /// longer row's.
  final double sideKeys;
  final int columns;
}

@immutable
class _OskKeySpec {
  const _OskKeySpec.text(
    this.value, {
    this.flex = 10,
    this.capital,
    this.part = 0,
  }) : control = null,
       icon = null;

  const _OskKeySpec.control(this.control, {this.icon, this.flex = 14})
    : value = null,
      capital = null,
      part = 0;

  const _OskKeySpec.functionKey(this.value)
    : control = _OskControl.functionKey,
      icon = null,
      flex = 10,
      capital = null,
      part = 0;

  final String? value;
  final _OskControl? control;
  final IconData? icon;
  final int flex;

  /// Another copy of a key the layers have, such as the split board's
  /// number pad: each copy lights alone under its finger.
  final int part;

  /// What Shift types where that is not the letter's `toUpperCase`.
  final String? capital;

  /// A letter of a script with capitals.
  bool get isLetter {
    final text = value;
    return text != null &&
        text.length == 1 &&
        text.toUpperCase() != text.toLowerCase();
  }

  /// Types something else with Shift.
  bool get hasShift => capital != null || isLetter;

  bool get showsPopup => control == null;

  /// Acts as the finger lands and again and again while it stays.
  bool get repeats => switch (control) {
    _OskControl.backspace ||
    _OskControl.deleteKey ||
    _OskControl.arrowUp ||
    _OskControl.arrowDown ||
    _OskControl.arrowLeft ||
    _OskControl.arrowRight => true,
    _ => false,
  };

  /// One of the shortcut keys, smaller than the letters.
  bool get isShortcut => switch (control) {
    _OskControl.escape ||
    _OskControl.tab ||
    _OskControl.ctrl ||
    _OskControl.alt ||
    _OskControl.superKey ||
    _OskControl.deleteKey ||
    _OskControl.homeKey ||
    _OskControl.endKey ||
    _OskControl.pageUpKey ||
    _OskControl.pageDownKey ||
    _OskControl.functionKey ||
    _OskControl.arrowUp ||
    _OskControl.arrowDown ||
    _OskControl.arrowLeft ||
    _OskControl.arrowRight => true,
    _ => false,
  };

  /// Types when the next finger lands, without waiting for its own lift.
  bool get rollsOver => control == null || control == _OskControl.space;

  String outputText({required bool capital}) {
    final text = value ?? '';
    return capital && hasShift ? this.capital ?? text.toUpperCase() : text;
  }

  /// [outputText] as the key shows it: a vowel or tone mark that sits on
  /// another letter stands on a dotted circle.
  String shownText({required bool capital}) {
    final text = outputText(capital: capital);
    return _mark.hasMatch(text) ? '\u25CC$text' : text;
  }

  static final _mark = RegExp(r'^\p{Mn}', unicode: true);

  String labelText({
    required bool capital,
    required bool ctrlArmed,
    required AppLocalizations l10n,
  }) {
    if (control == _OskControl.symbols && ctrlArmed) {
      return l10n.oskControlKey;
    }
    if (control == _OskControl.symbols) {
      return l10n.oskNumbersAndSymbolsKey;
    }
    if (control == _OskControl.extraSymbols) {
      return l10n.oskMoreSymbolsKey;
    }
    if (control == _OskControl.letters) {
      return l10n.oskLettersKey;
    }
    switch (control) {
      case _OskControl.escape:
        return l10n.oskEscapeKey;
      case _OskControl.tab:
        return l10n.oskTabKey;
      case _OskControl.ctrl:
        return l10n.oskControlKey;
      case _OskControl.alt:
        return l10n.oskAltKey;
      case _OskControl.superKey:
        return 'SUPER';
      case _OskControl.deleteKey:
        return 'DEL';
      case _OskControl.homeKey:
        return 'HOME';
      case _OskControl.endKey:
        return 'END';
      case _OskControl.pageUpKey:
        return 'PGUP';
      case _OskControl.pageDownKey:
        return 'PGDN';
      case _OskControl.functionKey:
        return value ?? '';
      default:
        break;
    }
    return shownText(capital: capital);
  }

  String semanticLabel({
    required _Shift shift,
    required AppLocalizations l10n,
  }) {
    return switch (control) {
      _OskControl.shift =>
        shift == _Shift.locked ? l10n.oskCapsLock : l10n.oskShift,
      _OskControl.symbols => l10n.oskNumbersAndSymbols,
      _OskControl.extraSymbols => l10n.oskMoreSymbols,
      _OskControl.letters => l10n.oskLetters,
      _OskControl.space => l10n.oskSpace,
      _OskControl.backspace => l10n.oskBackspace,
      _OskControl.enter => l10n.oskEnter,
      _OskControl.escape => l10n.oskEscape,
      _OskControl.tab => l10n.oskTab,
      _OskControl.ctrl => l10n.oskControl,
      _OskControl.alt => l10n.oskAlt,
      _OskControl.superKey => 'Super',
      _OskControl.deleteKey => 'Delete',
      _OskControl.homeKey => 'Home',
      _OskControl.endKey => 'End',
      _OskControl.pageUpKey => 'Page Up',
      _OskControl.pageDownKey => 'Page Down',
      _OskControl.functionKey => value ?? '',
      _OskControl.arrowUp => l10n.oskArrowUp,
      _OskControl.arrowDown => l10n.oskArrowDown,
      _OskControl.arrowLeft => l10n.oskArrowLeft,
      _OskControl.arrowRight => l10n.oskArrowRight,
      _OskControl.language => l10n.settingsShortcutActionNextKeyboardLayout,
      null => labelText(
        capital: shift != _Shift.off,
        ctrlArmed: false,
        l10n: l10n,
      ),
    };
  }

  String? namedKey({required bool capital}) {
    final control = this.control;
    if (control != null) {
      return switch (control) {
        _OskControl.space => 'space',
        _OskControl.backspace => 'BackSpace',
        _OskControl.enter => 'Return',
        _OskControl.escape => 'Escape',
        _OskControl.tab => 'Tab',
        _OskControl.deleteKey => 'Delete',
        _OskControl.homeKey => 'Home',
        _OskControl.endKey => 'End',
        _OskControl.pageUpKey => 'PageUp',
        _OskControl.pageDownKey => 'PageDown',
        _OskControl.functionKey => value,
        _OskControl.arrowUp => 'Up',
        _OskControl.arrowDown => 'Down',
        _OskControl.arrowLeft => 'Left',
        _OskControl.arrowRight => 'Right',
        _ => null,
      };
    }

    // A capital is the letter with Shift.
    final text = outputText(capital: capital);
    if (text.isEmpty) return null;
    return switch (text) {
      ',' => 'comma',
      '.' => 'period',
      '/' => 'slash',
      r'\' => 'backslash',
      '-' => 'minus',
      '=' => 'equal',
      "'" => 'apostrophe',
      ';' => 'semicolon',
      ':' => 'colon',
      '[' => 'bracketleft',
      ']' => 'bracketright',
      _ => text,
    };
  }

  bool isSelected({
    required _Shift shift,
    required bool ctrlArmed,
    required bool altArmed,
    required bool superArmed,
    required bool ctrlOnSymbols,
  }) {
    return switch (control) {
      _OskControl.shift => shift != _Shift.off,
      _OskControl.symbols => ctrlArmed && ctrlOnSymbols,
      _OskControl.ctrl => ctrlArmed,
      _OskControl.alt => altArmed,
      _OskControl.superKey => superArmed,
      _ => false,
    };
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is _OskKeySpec &&
          other.value == value &&
          other.control == control &&
          other.icon == icon &&
          other.flex == flex &&
          other.capital == capital &&
          other.part == part;

  @override
  int get hashCode => Object.hash(value, control, icon, flex, capital, part);
}

/// The letters layer: [layout]'s rows, every letter as wide as in
/// its longest row, and the bottom row, with the language key when
/// [languageKey].
List<_OskRowData> _buildLetterRows(
  OskLetterLayout layout, {
  required bool languageKey,
}) {
  final rows = layout.keys;
  final last = rows.length - 1;
  // Shift and Backspace take at least a letter's width each.
  var columns = rows[last].length + 2;
  for (final row in rows) {
    columns = math.max(columns, row.length);
  }
  List<_OskKeySpec> letters(int row) => [
    for (var column = 0; column < rows[row].length; column++)
      _OskKeySpec.text(rows[row][column], capital: layout.shiftOf(row, column)),
  ];
  final edge = (columns - rows[last].length) * 5;
  return [
    for (var row = 0; row < last; row++)
      _OskRowData(
        letters(row),
        sideKeys: (columns - rows[row].length) / 2,
        columns: columns,
      ),
    _OskRowData([
      _OskKeySpec.control(
        _OskControl.shift,
        icon: Icons.keyboard_arrow_up_rounded,
        flex: edge,
      ),
      ...letters(last),
      _OskKeySpec.control(
        _OskControl.backspace,
        icon: Icons.backspace_rounded,
        flex: edge,
      ),
    ]),
    languageKey ? _languageBottomRow : _letterBottomRow,
  ];
}

const _letterBottomRow = _OskRowData([
  _OskKeySpec.control(_OskControl.symbols, flex: 17),
  _OskKeySpec.text(',', flex: 10),
  _OskKeySpec.control(
    _OskControl.space,
    icon: Icons.space_bar_rounded,
    flex: 46,
  ),
  _OskKeySpec.text('.', flex: 10),
  _OskKeySpec.control(
    _OskControl.enter,
    icon: Icons.keyboard_return_rounded,
    flex: 17,
  ),
]);

const _languageBottomRow = _OskRowData([
  _OskKeySpec.control(_OskControl.symbols, flex: 17),
  _OskKeySpec.control(
    _OskControl.language,
    icon: Icons.language_rounded,
    flex: 10,
  ),
  _OskKeySpec.text(',', flex: 10),
  _OskKeySpec.control(
    _OskControl.space,
    icon: Icons.space_bar_rounded,
    flex: 36,
  ),
  _OskKeySpec.text('.', flex: 10),
  _OskKeySpec.control(
    _OskControl.enter,
    icon: Icons.keyboard_return_rounded,
    flex: 17,
  ),
]);

const _numberRows = [
  _OskRowData([
    _OskKeySpec.text('1'),
    _OskKeySpec.text('2'),
    _OskKeySpec.text('3'),
    _OskKeySpec.text('4'),
    _OskKeySpec.text('5'),
    _OskKeySpec.text('6'),
    _OskKeySpec.text('7'),
    _OskKeySpec.text('8'),
    _OskKeySpec.text('9'),
    _OskKeySpec.text('0'),
  ]),
  _OskRowData([
    _OskKeySpec.text('@'),
    _OskKeySpec.text('#'),
    _OskKeySpec.text(r'$'),
    _OskKeySpec.text('_'),
    _OskKeySpec.text('&'),
    _OskKeySpec.text('-'),
    _OskKeySpec.text('+'),
    _OskKeySpec.text('('),
    _OskKeySpec.text(')'),
  ], sideInset: 28),
  _OskRowData([
    _OskKeySpec.control(_OskControl.extraSymbols, flex: 15),
    _OskKeySpec.text('*'),
    _OskKeySpec.text('"'),
    _OskKeySpec.text("'"),
    _OskKeySpec.text(':'),
    _OskKeySpec.text(';'),
    _OskKeySpec.text('/'),
    _OskKeySpec.text(r'\'),
    _OskKeySpec.text('!'),
    _OskKeySpec.text('?'),
    _OskKeySpec.control(
      _OskControl.backspace,
      icon: Icons.backspace_rounded,
      flex: 15,
    ),
  ]),
  _OskRowData([
    _OskKeySpec.control(_OskControl.letters, flex: 17),
    _OskKeySpec.text(',', flex: 10),
    _OskKeySpec.control(
      _OskControl.space,
      icon: Icons.space_bar_rounded,
      flex: 46,
    ),
    _OskKeySpec.text('.', flex: 10),
    _OskKeySpec.control(
      _OskControl.enter,
      icon: Icons.keyboard_return_rounded,
      flex: 17,
    ),
  ]),
];

const _extraSymbolRows = [
  _OskRowData([
    _OskKeySpec.text('~'),
    _OskKeySpec.text('`'),
    _OskKeySpec.text('|'),
    _OskKeySpec.text('^'),
    _OskKeySpec.text('%'),
  ], sideInset: 86),
  _OskRowData([
    _OskKeySpec.text('='),
    _OskKeySpec.text('<'),
    _OskKeySpec.text('>'),
    _OskKeySpec.text('['),
    _OskKeySpec.text(']'),
  ], sideInset: 86),
  _OskRowData([
    _OskKeySpec.control(_OskControl.symbols, flex: 17),
    _OskKeySpec.text('{'),
    _OskKeySpec.text('}'),
    _OskKeySpec.control(
      _OskControl.backspace,
      icon: Icons.backspace_rounded,
      flex: 17,
    ),
  ]),
  _OskRowData([
    _OskKeySpec.control(_OskControl.letters, flex: 17),
    _OskKeySpec.text(',', flex: 10),
    _OskKeySpec.control(
      _OskControl.space,
      icon: Icons.space_bar_rounded,
      flex: 46,
    ),
    _OskKeySpec.text('.', flex: 10),
    _OskKeySpec.control(
      _OskControl.enter,
      icon: Icons.keyboard_return_rounded,
      flex: 17,
    ),
  ]),
];

const _escapeKey = _OskKeySpec.control(_OskControl.escape, flex: 10);
const _tabKey = _OskKeySpec.control(_OskControl.tab, flex: 10);

/// Beside four rows of letters; its width tells it from the one in the rows.
const _sideShiftKey = _OskKeySpec.control(
  _OskControl.shift,
  icon: Icons.keyboard_arrow_up_rounded,
  flex: 11,
);
const _ctrlKey = _OskKeySpec.control(_OskControl.ctrl, flex: 10);
const _altKey = _OskKeySpec.control(_OskControl.alt, flex: 10);
const _superKey = _OskKeySpec.control(
  _OskControl.superKey,
  icon: Icons.apps_rounded,
  flex: 10,
);
const _deleteKey = _OskKeySpec.control(_OskControl.deleteKey, flex: 10);
const _homeKey = _OskKeySpec.control(_OskControl.homeKey, flex: 10);
const _endKey = _OskKeySpec.control(_OskControl.endKey, flex: 10);
const _pageUpKey = _OskKeySpec.control(_OskControl.pageUpKey, flex: 10);
const _pageDownKey = _OskKeySpec.control(_OskControl.pageDownKey, flex: 10);
const _leftKey = _OskKeySpec.control(
  _OskControl.arrowLeft,
  icon: Icons.keyboard_arrow_left_rounded,
  flex: 10,
);
const _upKey = _OskKeySpec.control(
  _OskControl.arrowUp,
  icon: Icons.keyboard_arrow_up_rounded,
  flex: 10,
);
const _downKey = _OskKeySpec.control(
  _OskControl.arrowDown,
  icon: Icons.keyboard_arrow_down_rounded,
  flex: 10,
);
const _rightKey = _OskKeySpec.control(
  _OskControl.arrowRight,
  icon: Icons.keyboard_arrow_right_rounded,
  flex: 10,
);

const _shortcutRow = _OskRowData([
  _escapeKey,
  _tabKey,
  _ctrlKey,
  _altKey,
  _leftKey,
  _upKey,
  _downKey,
  _rightKey,
]);

const _deckCompactShortcutRow = _OskRowData([
  _escapeKey,
  _tabKey,
  _ctrlKey,
  _altKey,
  _superKey,
  _leftKey,
  _upKey,
  _downKey,
  _rightKey,
]);

const _deckNumberRow = _OskRowData([
  _OskKeySpec.text('1'),
  _OskKeySpec.text('2'),
  _OskKeySpec.text('3'),
  _OskKeySpec.text('4'),
  _OskKeySpec.text('5'),
  _OskKeySpec.text('6'),
  _OskKeySpec.text('7'),
  _OskKeySpec.text('8'),
  _OskKeySpec.text('9'),
  _OskKeySpec.text('0'),
]);

const _deckFunctionRow = _OskRowData([
  _OskKeySpec.functionKey('F1'),
  _OskKeySpec.functionKey('F2'),
  _OskKeySpec.functionKey('F3'),
  _OskKeySpec.functionKey('F4'),
  _OskKeySpec.functionKey('F5'),
  _OskKeySpec.functionKey('F6'),
  _OskKeySpec.functionKey('F7'),
  _OskKeySpec.functionKey('F8'),
  _OskKeySpec.functionKey('F9'),
  _OskKeySpec.functionKey('F10'),
  _OskKeySpec.functionKey('F11'),
  _OskKeySpec.functionKey('F12'),
]);
