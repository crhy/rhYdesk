import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'device_name.dart';
import 'dialogs.dart';
import 'widgets.dart';

/// First run (design 01): create the identity locally, ask the display name,
/// incoming connections start disabled, the sign-in startup switch is on by
/// default (issue #7), and offer both directions with the one-sentence
/// direction text.
class FirstRunPage extends StatefulWidget {
  const FirstRunPage({super.key, required this.controller});

  final Controller controller;

  /// The name the first run offers pre-filled, overriding the machine's own
  /// name. Tests set it so the golden screenshots do not depend on the host's
  /// hostname (task rz2b step 9).
  @visibleForTesting
  static String? computerName;

  @override
  State<FirstRunPage> createState() => _FirstRunPageState();
}

class _FirstRunPageState extends State<FirstRunPage> {
  // The computer's own name (task rq1 step 6): the start screen offers a name
  // already filled in, so the first run needs no typing to begin. A test sets
  // [FirstRunPage.computerName] for a fixed picture; a phone refills with the
  // name its owner gave it once the platform answers (task rz2b step 8).
  final TextEditingController _name =
      TextEditingController(text: FirstRunPage.computerName ?? _platformName());

  static String _platformName() {
    try {
      return Platform.localHostname;
    } on Object {
      return '';
    }
  }

  /// The sign-in startup preference (issue #7): on by default, applied once
  /// the identity exists.
  bool _startup = true;

  @override
  void initState() {
    super.initState();
    if (FirstRunPage.computerName == null &&
        defaultTargetPlatform == TargetPlatform.android) {
      unawaited(DeviceName().machineName().then((name) {
        if (mounted && _name.text.isEmpty) {
          _name.text = name;
        }
      }));
    }
  }

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  void _create() {
    widget.controller.completeFirstRun(_name.text);
    if (widget.controller.error == null && widget.controller.machine != null) {
      widget.controller.setStartupEnabled(_startup);
    }
  }

  void _add() {
    if (widget.controller.machine == null) {
      widget.controller.notice('Set up this computer first.');
      return;
    }
    showAddDialog(context, widget.controller);
  }

  void _share() {
    if (widget.controller.machine == null) {
      widget.controller.notice('Set up this computer first.');
      return;
    }
    showShareDialog(context, widget.controller);
  }

  @override
  Widget build(BuildContext context) {
    final error = widget.controller.error;
    // The card carries more than a short window can show (rd45), so it
    // scrolls; centered whenever it does fit.
    return LayoutBuilder(
      builder: (context, constraints) => SingleChildScrollView(
        child: ConstrainedBox(
          constraints: BoxConstraints(minHeight: constraints.maxHeight),
          child: Center(
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 520),
              child: Card(
                margin: const EdgeInsets.all(24),
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      // The brand wordmark of the current theme (rd45): Dark
                      // lettering on the dark theme, Light on the light theme.
                      const BrandWordmark(height: 32),
                      const SizedBox(height: 12),
                      Text(
                        'This computer is set up on its own. Incoming '
                        'connections start off. Add computer connects this '
                        'machine to another; Share this computer lets another '
                        'machine connect here.',
                        style: Theme.of(context).textTheme.bodyMedium,
                      ),
                      const SizedBox(height: 16),
                      Row(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Switch(
                            value: _startup,
                            onChanged: (value) => setState(() => _startup = value),
                          ),
                          const SizedBox(width: 8),
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                const Text('Start at sign-in'),
                                Text(
                                  'Starts rhYdesk after you sign in; access '
                                  'before sign-in is not included.',
                                  style: Theme.of(context).textTheme.bodySmall,
                                ),
                              ],
                            ),
                          ),
                        ],
                      ),
                      TextField(
                        controller: _name,
                        autofocus: true,
                        decoration: const InputDecoration(labelText: 'Display name'),
                        onSubmitted: (_) => _create(),
                      ),
                      if (error != null) ...[
                        const SizedBox(height: 8),
                        Text(error, style: TextStyle(color: Theme.of(context).colorScheme.error)),
                      ],
                      const SizedBox(height: 16),
                      Wrap(
                        spacing: 8,
                        runSpacing: 8,
                        children: [
                          FilledButton(onPressed: _create, child: const Text('Start')),
                          OutlinedButton(onPressed: _add, child: const Text('Add computer')),
                          OutlinedButton(onPressed: _share, child: const Text('Share this computer')),
                        ],
                      ),
                      // The connection artwork, scaled down so it decorates rather
                      // than dominates (rd45).
                      const Padding(
                        padding: EdgeInsets.only(top: 16),
                        child: Center(child: BrandConnectionArt(height: 88)),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}