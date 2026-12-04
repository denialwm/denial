import 'dart:convert';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../window_rules.dart';
import '../platform/denial_bridge_provider.dart';

/// Hands the composition's window rules to the compositor, now and whenever
/// one changes.
class ShellWindowRulesBinding extends ConsumerStatefulWidget {
  const ShellWindowRulesBinding({
    super.key,
    required this.rules,
    required this.child,
  });

  final List<ShellWindowRules> rules;
  final Widget child;

  @override
  ConsumerState<ShellWindowRulesBinding> createState() =>
      _ShellWindowRulesBindingState();
}

class _ShellWindowRulesBindingState
    extends ConsumerState<ShellWindowRulesBinding> {
  String _published = '[]';

  @override
  Widget build(BuildContext context) {
    final rules = jsonEncode([
      for (final rules in widget.rules) ...rules.watch(ref),
    ]);
    if (rules != _published) {
      _published = rules;
      ref.read(denialBridgeProvider).publishWindowRules(rules);
    }
    return widget.child;
  }
}
