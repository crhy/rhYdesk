import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'dialogs.dart';

/// First run (design 01): create the identity locally, ask the display name,
/// incoming connections start disabled, and offer both directions with the
/// one-sentence direction text.
class FirstRunPage extends StatefulWidget {
  const FirstRunPage({super.key, required this.controller});

  final Controller controller;

  @override
  State<FirstRunPage> createState() => _FirstRunPageState();
}

class _FirstRunPageState extends State<FirstRunPage> {
  final TextEditingController _name = TextEditingController();

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  void _create() => widget.controller.completeFirstRun(_name.text);

  void _add() {
    if (widget.controller.machine == null) {
      widget.controller.notice('Create the identity first.');
      return;
    }
    showAddDialog(context, widget.controller);
  }

  void _share() {
    if (widget.controller.machine == null) {
      widget.controller.notice('Create the identity first.');
      return;
    }
    showShareDialog(context, widget.controller);
  }

  @override
  Widget build(BuildContext context) {
    final error = widget.controller.error;
    return Center(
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
                const Text(
                  'rhYdesk',
                  style: TextStyle(fontSize: 22, fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 8),
                Text(
                  'Your identity is created locally on this machine. Incoming '
                  'connections start disabled. Add computer connects this '
                  'machine to another; Share this computer lets another '
                  'machine connect here.',
                  style: Theme.of(context).textTheme.bodyMedium,
                ),
                const SizedBox(height: 16),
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
                    FilledButton(onPressed: _create, child: const Text('Create identity')),
                    OutlinedButton(onPressed: _add, child: const Text('Add computer')),
                    OutlinedButton(onPressed: _share, child: const Text('Share this computer')),
                  ],
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}