import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import 'controller.dart';
import 'native/api.dart';

/// "Add computer" (Ctrl+N, design 01/02): paste the invitation from the
/// other computer. This machine connects to that one.
Future<void> showAddDialog(BuildContext context, Controller controller) =>
    showDialog<void>(
      context: context,
      builder: (context) => _AddDialog(controller: controller),
    );

class _AddDialog extends StatefulWidget {
  const _AddDialog({required this.controller});

  final Controller controller;

  @override
  State<_AddDialog> createState() => _AddDialogState();
}

class _AddDialogState extends State<_AddDialog> {
  final TextEditingController _invitation = TextEditingController();
  final TextEditingController _words = TextEditingController();

  @override
  void dispose() {
    _invitation.dispose();
    _words.dispose();
    super.dispose();
  }

  void _add() {
    final words = _words.text.trim();
    widget.controller.addComputer(_invitation.text.trim(), words.isEmpty ? null : words);
    Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Add computer'),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            'Add computer connects this machine to another. Paste the '
            'invitation from the other computer; it never changes trust.',
            style: Theme.of(context).textTheme.bodyMedium,
          ),
          const SizedBox(height: 16),
          TextField(
            controller: _invitation,
            autofocus: true,
            maxLines: 2,
            decoration: const InputDecoration(
              labelText: 'Invitation',
              hintText: 'rhYdesk:...',
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _words,
            decoration: const InputDecoration(
              labelText: 'Words (protected invitations only)',
            ),
          ),
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: _invitation.text.trim().isEmpty ? null : _add,
          child: const Text('Add'),
        ),
      ],
    );
  }
}

/// "Share this computer" / "Show QR code" (design 01/03): the fresh
/// invitation with its direction sentence. The QR image rendering and the
/// live probe arrive in rd15; the payload text and the twelve words work now.
Future<void> showShareDialog(
  BuildContext context,
  Controller controller, {
  String title = 'Share this computer',
  bool protected = false,
}) =>
    showDialog<void>(
      context: context,
      builder: (context) =>
          _ShareDialog(controller: controller, title: title, protected: protected),
    );

class _ShareDialog extends StatefulWidget {
  const _ShareDialog({
    required this.controller,
    required this.title,
    required this.protected,
  });

  final Controller controller;
  final String title;
  final bool protected;

  @override
  State<_ShareDialog> createState() => _ShareDialogState();
}

class _ShareDialogState extends State<_ShareDialog> {
  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onChange);
    if (widget.controller.invitation == null) {
      widget.controller.shareComputer(protected: widget.protected);
    }
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onChange);
    super.dispose();
  }

  void _onChange() => setState(() {});

  void _close() {
    widget.controller.clearInvitation();
    Navigator.of(context).pop();
  }

  void _copy(String text) {
    Clipboard.setData(ClipboardData(text: text));
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(const SnackBar(content: Text('Copied.')));
  }

  @override
  Widget build(BuildContext context) {
    final invitation = widget.controller.invitation;
    return AlertDialog(
      title: Text(widget.title),
      content: invitation == null
          ? const SizedBox(
              height: 40,
              child: Center(child: CircularProgressIndicator()),
            )
          : _invitationContent(invitation),
      actions: [
        TextButton(
          onPressed: () => _copy(invitation?.qrText ?? ''),
          child: const Text('Copy'),
        ),
        TextButton(
          onPressed: widget.controller.newQrCode,
          child: const Text('New QR code'),
        ),
        FilledButton(onPressed: _close, child: const Text('Done')),
      ],
    );
  }

  Widget _invitationContent(InvitationInfo invitation) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          'Share this computer lets another computer connect here. The host '
          'approves this peer; incoming connections stay under your control.',
          style: Theme.of(context).textTheme.bodyMedium,
        ),
        const SizedBox(height: 12),
        Text('Host: ${invitation.displayName}'),
        const SizedBox(height: 8),
        SelectableText(
          invitation.qrText,
          style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
        ),
        if (invitation.words != null) ...[
          const SizedBox(height: 8),
          Text('Twelve words (protected):'),
          SelectableText(
            invitation.words!,
            style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
          ),
        ],
        const SizedBox(height: 8),
        Text(
          'Expires in ${invitation.expiresInSecs ~/ 60} minutes.',
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }
}