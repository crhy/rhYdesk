import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'controller.dart';
import 'native/flows.dart';
import 'theme.dart';

/// "Add computer" (Ctrl+N, design 01/02): paste, scan-from-file or type the
/// invitation; this machine pairs with that one. The handshake's verification
/// phrase is shown here; the host confirms and chooses the permissions.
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
  final TextEditingController _path = TextEditingController();

  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onChange);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onChange);
    _invitation.dispose();
    _words.dispose();
    _path.dispose();
    super.dispose();
  }

  void _onChange() => setState(() {});

  // A camera-free PC can import an invitation file (design 02). The file is
  // bounded to 1 KiB before it is read, the same limit the crates enforce.
  void _loadFile() {
    final path = _path.text.trim();
    if (path.isEmpty) return;
    try {
      final file = File(path);
      if (file.lengthSync() > 1024) {
        widget.controller.notice('The invitation file is too large; the limit is 1 KiB.');
        return;
      }
      // setState: the loaded text enables the Add button, which is only
      // rebuilt when the dialog itself rebuilds.
      setState(() => _invitation.text = file.readAsStringSync().trim());
    } on FileSystemException catch (error) {
      widget.controller
          .notice('Could not read the invitation file: ${error.osError?.message ?? error.message}');
    }
  }

  void _add() {
    final words = _words.text.trim();
    widget.controller.startPairing(
      invitation: _invitation.text.trim(),
      words: words.isEmpty ? null : words,
    );
  }

  void _cancel() {
    final phase = widget.controller.pair?.phase ?? '';
    if (phase.isNotEmpty) widget.controller.cancelPairing();
    Navigator.of(context).pop();
  }

  void _done() {
    widget.controller.cancelPairing();
    Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final phase = widget.controller.pair?.phase ?? '';
    return AlertDialog(
      title: const Text('Add computer'),
      content: _content(phase),
      actions: [
        if (phase == PairPhase.paired)
          FilledButton(onPressed: _done, child: const Text('Done'))
        else ...[
          TextButton(onPressed: _cancel, child: const Text('Cancel')),
          if (phase.isEmpty)
            FilledButton(
              onPressed: _invitation.text.trim().isEmpty ? null : _add,
              child: const Text('Add'),
            ),
        ],
      ],
    );
  }

  Widget _content(String phase) {
    switch (phase) {
      case PairPhase.starting:
        return const SizedBox(
          height: 80,
          child: Center(child: CircularProgressIndicator()),
        );
      case PairPhase.phrase:
        return _phraseContent(widget.controller.pair!);
      case PairPhase.paired:
        return _pairedContent(widget.controller.pair!);
      case PairPhase.failed:
        return _failedContent(widget.controller.pair!);
      default:
        return _formContent();
    }
  }

  Widget _formContent() {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          'Add computer connects this machine to another. Paste the invitation '
          'from the other computer; it never changes trust.',
          style: Theme.of(context).textTheme.bodyMedium,
        ),
        const SizedBox(height: 16),
        TextField(
          controller: _invitation,
          autofocus: true,
          maxLines: 2,
          onChanged: (_) => setState(() {}),
          decoration: const InputDecoration(
            labelText: 'Invitation',
            hintText: 'rhYdesk:...',
          ),
        ),
        const SizedBox(height: 12),
        Row(
          children: [
            Expanded(
              child: TextField(
                controller: _path,
                decoration: const InputDecoration(labelText: 'Invitation file'),
              ),
            ),
            const SizedBox(width: 8),
            OutlinedButton(onPressed: _loadFile, child: const Text('Load file')),
          ],
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _words,
          decoration: const InputDecoration(
            labelText: 'Words (protected invitations only)',
          ),
        ),
      ],
    );
  }

  Widget _phraseContent(PairState pair) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text('Verification phrase'),
        const SizedBox(height: 8),
        SelectableText(
          pair.phrase ?? '',
          style: const TextStyle(
            fontFamily: 'monospace',
            fontSize: 20,
            fontWeight: FontWeight.w600,
          ),
        ),
        const SizedBox(height: 8),
        Text(
          'Both computers show the same phrase. Confirm it matches, then '
          'approve the request on the host computer.',
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }

  Widget _pairedContent(PairState pair) {
    final id = pair.deviceId == null ? '' : ' (${pair.deviceId})';
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text('Paired with ${pair.alias ?? ''}$id.'),
        if (pair.scope.isNotEmpty) ...[
          const SizedBox(height: 8),
          Text(
            'Scope: ${pair.scope.join(', ')}',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ],
        const SizedBox(height: 8),
        Text(
          'It is in your Computers list now.',
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }

  Widget _failedContent(PairState pair) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text('Pairing failed.'),
        const SizedBox(height: 8),
        Text(
          pair.error ?? '',
          style: TextStyle(color: Theme.of(context).colorScheme.error),
        ),
      ],
    );
  }
}

/// "Share this computer" / "Show QR code" (design 01/03): the live share
/// window with its QR, the twelve words of a protected invitation, the expiry
/// countdown, the host's pairing prompt and "Revoke and new QR". Closing the
/// dialog does not stop the window; it expires on its own.
Future<void> showShareDialog(
  BuildContext context,
  Controller controller, {
  String title = 'Share this computer',
  bool protected = false,
}) {
  // Open the window here, in the tap handler, not in the dialog's initState:
  // openShareWindow notifies the controller, and notifying during the dialog's
  // build would setState a widget that is not being built.
  controller.openShareWindow(protected: protected);
  return showDialog<void>(
    context: context,
    builder: (context) =>
        _ShareDialog(controller: controller, title: title, protected: protected),
  );
}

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
  late bool _protected = widget.protected;

  @override
  void initState() {
    super.initState();
    // showShareDialog already opened the window in the tap handler; the dialog
    // only listens and renders. Notifying here would setState during build.
    widget.controller.addListener(_onChange);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onChange);
    super.dispose();
  }

  void _onChange() => setState(() {});

  // Toggling the protection re-issues the window: the QR and the words belong
  // to one invitation, so switching mode regenerates it (design 03).
  void _toggleProtected(bool value) {
    setState(() => _protected = value);
    widget.controller.reissueShare(protected: value);
  }

  void _revokeAndNew() {
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Are you sure?'),
        content: const Text(
          'Every outstanding QR code and 12-word invitation stops working.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () {
              Navigator.of(context).pop();
              widget.controller.reissueShare(protected: _protected);
            },
            child: const Text('Revoke and new QR'),
          ),
        ],
      ),
    );
  }

  void _copy(String text) {
    Clipboard.setData(ClipboardData(text: text));
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(const SnackBar(content: Text('Copied.')));
  }

  @override
  Widget build(BuildContext context) {
    final share = widget.controller.share;
    final phase = share?.phase ?? '';
    final live = phase.isNotEmpty &&
        phase != SharePhase.closed &&
        phase != SharePhase.failed &&
        phase != SharePhase.approved;
    return AlertDialog(
      title: Text(widget.title),
      content: _content(share, phase),
      actions: [
        if (share?.qrText != null)
          TextButton(
            onPressed: () => _copy(share!.qrText!),
            child: const Text('Copy'),
          ),
        if (live)
          TextButton(onPressed: _revokeAndNew, child: const Text('Revoke and new QR')),
        FilledButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Done'),
        ),
      ],
    );
  }

  Widget _content(ShareState? share, String phase) {
    if (share == null || phase.isEmpty || phase == SharePhase.starting) {
      return const SizedBox(
        height: 80,
        child: Center(child: CircularProgressIndicator()),
      );
    }
    switch (phase) {
      case SharePhase.consent:
        return _consentContent(share);
      case SharePhase.approved:
        return _approvedContent(share);
      case SharePhase.closed:
        return const Text('The share window closed.');
      case SharePhase.failed:
        return Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text('The share window failed.'),
            const SizedBox(height: 8),
            Text(
              share.error ?? '',
              style: TextStyle(color: Theme.of(context).colorScheme.error),
            ),
          ],
        );
      default:
        return _windowContent(share);
    }
  }

  // The QR sits beside the host details so the whole window fits a 600 px-tall
  // window even with the twelve words (design asks for condensed rows in small
  // windows); the 8 px base spacing is kept throughout.
  Widget _windowContent(ShareState share) {
    final countdown = widget.controller.shareCountdown;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          'Share this computer lets another computer connect here; the host '
          'approves this peer.',
          style: Theme.of(context).textTheme.bodyMedium,
        ),
        const SizedBox(height: 8),
        Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            RepaintBoundary(
              key: const ValueKey('shareQrBoundary'),
              child: _qr(share.qrText ?? ''),
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (share.hostName != null) Text('Host: ${share.hostName}'),
                  if (share.hostDeviceId != null)
                    Text('Device ID: ${share.hostDeviceId}'),
                  if (countdown != null) ...[
                    const SizedBox(height: 8),
                    Text(countdown,
                        style: Theme.of(context).textTheme.bodySmall),
                  ],
                  if (share.error != null) ...[
                    const SizedBox(height: 8),
                    Text(
                      share.error!,
                      style: TextStyle(
                          color: Theme.of(context).colorScheme.error),
                    ),
                  ],
                ],
              ),
            ),
          ],
        ),
        if (share.words != null) ...[
          const SizedBox(height: 8),
          const Text('Twelve words (protected):'),
          SelectableText(
            share.words!,
            style: const TextStyle(fontFamily: 'monospace', fontSize: 13),
          ),
        ],
        const SizedBox(height: 8),
        Row(
          children: [
            Switch(value: _protected, onChanged: _toggleProtected),
            const SizedBox(width: 8),
            const Text('Protected invitation (twelve words)'),
          ],
        ),
      ],
    );
  }

  // The QR is inverted in dark mode as rhY asked: light modules on the dark
  // surface; in light mode, dark modules on white. The fixed box keeps the
  // AlertDialog's IntrinsicWidth from asking the QR's LayoutBuilder for
  // intrinsic dimensions, which a LayoutBuilder cannot compute.
  Widget _qr(String data) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    final background = dark ? kDarkSurface : Colors.white;
    final modules = dark ? kDarkText : Colors.black;
    return SizedBox(
      width: 200,
      height: 200,
      child: QrImageView(
        data: data,
        size: 200,
        padding: const EdgeInsets.all(10),
        backgroundColor: background,
        eyeStyle: QrEyeStyle(eyeShape: QrEyeShape.square, color: modules),
        dataModuleStyle: QrDataModuleStyle(
            dataModuleShape: QrDataModuleShape.square, color: modules),
        semanticsLabel: 'Share invitation QR code',
      ),
    );
  }

  Widget _consentContent(ShareState share) {
    final claim = share.claim;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          'Allow ${claim?.name ?? 'this computer'} to connect?',
          style: const TextStyle(fontSize: 18, fontWeight: FontWeight.w600),
        ),
        const SizedBox(height: 8),
        if (claim != null && claim.phrase.isNotEmpty) ...[
          const Text('Verification phrase:'),
          SelectableText(
            claim.phrase,
            style: const TextStyle(fontFamily: 'monospace', fontSize: 16),
          ),
          const SizedBox(height: 4),
          Text(
            'Both computers show this phrase. Confirm it matches before allowing.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ],
        const SizedBox(height: 16),
        Row(
          children: [
            OutlinedButton(
              onPressed: () => widget.controller.answerShare(answer: 'n'),
              child: const Text('Deny'),
            ),
            const SizedBox(width: 8),
            OutlinedButton(
              onPressed: () => widget.controller.answerShare(answer: 'view'),
              child: const Text('View only'),
            ),
            const SizedBox(width: 8),
            FilledButton(
              onPressed: () => widget.controller.answerShare(answer: 'y'),
              child: const Text('Allow control'),
            ),
          ],
        ),
      ],
    );
  }

  Widget _approvedContent(ShareState share) {
    final name = share.claim?.name;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(name == null ? 'Approved.' : 'Approved $name.'),
        const SizedBox(height: 8),
        Text(
          'The invitation is spent. The window keeps listening until it '
          'expires; close it or issue a new one.',
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }
}