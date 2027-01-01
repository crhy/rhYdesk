import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'controller.dart';
import 'device_art.dart';
import 'native/flows.dart';
import 'native/wallet.dart';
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
          'from the other computer; the host approves it under its display '
          'name.',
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
    // Issue #5: the paired computer is in the list now, and its record says
    // what it runs, so the dialog shows its logo.
    final matching = widget.controller.computers
        .where((computer) => computer.deviceId == pair.deviceId)
        .toList();
    final row = matching.isEmpty ? null : matching.first;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            if (row != null) ...[
              DeviceArtwork(platform: row.platform, system: row.system),
              const SizedBox(width: 10),
            ],
            Expanded(child: Text('Paired with ${pair.alias ?? ''}$id.')),
          ],
        ),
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
  // Task rn2 item 2: the hand-off question is asked once. "Not now" hides it
  // for this window without nagging; "Yes" turns the switch on, which makes
  // the question go away because the window follows the switch (item 3).
  bool _incomingAsked = false;
  // The owner's "Let a phone join my mesh" consent (task rd58c): a toggle like
  // the protection, because turning it on re-issues the window so the QR
  // carries the owner's login server and the single-use preauth key.
  bool _meshInvite = false;
  // Copy and paste in the new QR (issue #39 step 4): on by default, and a
  // switch like the others because turning it off re-issues the window, so the
  // grant the paired computer receives carries view and control only.
  bool _clipboard = true;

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
  // to one invitation, so switching mode regenerates it (design 03). The mesh
  // consent rides along: the re-issued QR carries or drops the phone invite.
  void _toggleProtected(bool value) {
    setState(() => _protected = value);
    widget.controller.reissueShare(
        protected: value, meshInvite: _meshInvite, clipboard: _clipboard);
  }

  // Toggling the mesh consent (task rd58c) re-issues the window too: the QR
  // only carries the owner's login server and preauth key when the owner
  // agreed here, so the toggle decides whether the invite exists at all.
  void _toggleMeshInvite(bool value) {
    setState(() => _meshInvite = value);
    widget.controller.reissueShare(
        protected: _protected, meshInvite: value, clipboard: _clipboard);
  }

  // Turning copy and paste off re-issues the window: the grant written when a
  // phone claims this QR is the invitation's permissions, so the switch
  // decides whether clipboard text is in it at all.
  void _toggleClipboard(bool value) {
    setState(() => _clipboard = value);
    widget.controller.reissueShare(
        protected: _protected, meshInvite: _meshInvite, clipboard: value);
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
              widget.controller.reissueShare(
                  protected: _protected, meshInvite: _meshInvite, clipboard: _clipboard);
            },
            child: const Text('Revoke and new QR'),
          ),
        ],
      ),
    );
  }

  // A failed start (issue #4: the CLI was not found) offers the way back
  // in: the share window is restarted from the dialog's own protection
  // state, so the error and the retry live in one place until the user
  // acts; the error stays on screen, it is not a snackbar that vanishes.
  void _tryAgain() {
    widget.controller.openShareWindow(
        protected: _protected, meshInvite: _meshInvite, clipboard: _clipboard);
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
      // The QR is the window's main element at 420 px beside the host details
      // (task rq1 step 3); the default AlertDialog width would overflow it.
      constraints: const BoxConstraints(maxWidth: 640),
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
        if (phase == SharePhase.failed)
          TextButton(
            onPressed: _tryAgain,
            child: const Text('Try again'),
          ),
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

  // The QR is the window's main element (task rq1 step 3): the 420 px white
  // card sits beside the host name; the scroll view keeps the dialog inside
  // the window once the Expert section adds its rows. Tapping the QR opens
  // it full screen. Everything protocol-shaped - the device ID, the words,
  // the switches, the phone network - sits under the collapsed Expert tile
  // (task rn1), so the plain screen is the QR and one sentence.
  Widget _windowContent(ShareState share) {
    final countdown = widget.controller.shareCountdown;
    return SingleChildScrollView(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            'The other computer connects to this one with this code. You '
            'approve it here.',
            style: Theme.of(context).textTheme.bodyMedium,
          ),
          // Task rn2 item 2: showing the code opens the way by itself (the
          // bridge turns incoming on when the switch was never touched), so
          // the red warning is gone. The one case it stays off is a hand: the
          // user switched incoming off. The window asks once, in friendly
          // words, and "Not now" is an answer, not a failure. One compact row:
          // the question and the two answers, so even a 360 px tall window
          // keeps the whole code on screen (task rn2 item 1).
          if (share.incomingOff && !_incomingAsked) ...[
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: Text(
                    'Can the other computer connect with this code?',
                    style: Theme.of(context).textTheme.bodyMedium,
                  ),
                ),
                const SizedBox(width: 8),
                FilledButton.tonal(
                  key: const ValueKey<String>('share-incoming-yes'),
                  onPressed: () => widget.controller.setIncomingEnabled(true),
                  child: const Text('Yes'),
                ),
                const SizedBox(width: 8),
                TextButton(
                  key: const ValueKey<String>('share-incoming-not-now'),
                  onPressed: () => setState(() => _incomingAsked = true),
                  child: const Text('Not now'),
                ),
              ],
            ),
          ],
          const SizedBox(height: 8),
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              RepaintBoundary(
                key: const ValueKey('shareQrBoundary'),
                // Task rn2 item 1: the whole code with its quiet zone fits
                // without scrolling. The dialog's content area shrinks with
                // the window (measured: about 335 px at 1280x800), so the QR
                // box follows the window height in whole pixels instead of a
                // fixed 420 that ran off the bottom at 720 and 768.
                child: _qr(
                  share.qrText ?? '',
                  box: _shareQrBox(context, share),
                ),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    if (share.hostName != null)
                      Text('Host: ${share.hostName}'),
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
          const SizedBox(height: 12),
          ExpansionTile(
            title: const Text('Expert'),
            tilePadding: EdgeInsets.zero,
            childrenPadding: EdgeInsets.zero,
            children: [
              if (share.hostDeviceId != null)
                Text('Device ID: ${share.hostDeviceId}'),
              // rd57: a host with no mesh address only advertises its LAN
              // route, so a phone off this network can never reach it. Say so
              // while the QR is on screen, not after a failed join.
              if (!widget.controller.backend.deviceOnMesh()) ...[
                const SizedBox(height: 8),
                Text(
                  'This computer works from its own network only; a phone away '
                  'from home will not find it.',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ],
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
              Row(
                key: const ValueKey<String>('share-clipboard'),
                children: [
                  Switch(value: _clipboard, onChanged: _toggleClipboard),
                  const SizedBox(width: 8),
                  const Text('Copy and paste (clipboard)'),
                ],
              ),
              // Task rq1 step 7: the phone-network consent only works on the
              // mesh owner, so it is offered there and nowhere else; a
              // non-owner's copy fails with "this machine is not the mesh
              // owner" and is hidden instead.
              if (widget.controller.isMeshOwner()) ...[
                const SizedBox(height: 4),
                Row(
                  children: [
                    Switch(value: _meshInvite, onChanged: _toggleMeshInvite),
                    const SizedBox(width: 8),
                    const Expanded(
                      child: Text('Phones can reach this computer from anywhere'),
                    ),
                  ],
                ),
              ],
              _meshSection(share),
            ],
          ),
        ],
      ),
    );
  }

  // The mesh section (task rd58c): the pending invite the QR carries, which
  // the owner can cancel now to close its fifteen-minute window early, and
  // the phones already on the owner's mesh, each with a Revoke. A machine
  // that is not the mesh owner shows neither: its phone list reads as empty.
  Widget _meshSection(ShareState share) {
    final pending = share.meshUsername;
    final phones = widget.controller.meshPhones();
    if (pending == null && phones.isEmpty) return const SizedBox.shrink();
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (pending != null) ...[
          const SizedBox(height: 8),
          Row(
            children: [
              Expanded(
                child: Text(
                  'Phone invite pending: $pending (single-use key, 15 minutes).',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ),
              TextButton(
                onPressed: widget.controller.cancelMeshInvite,
                child: const Text('Cancel'),
              ),
            ],
          ),
        ],
        for (final phone in phones)
          Row(
            children: [
              Expanded(
                child: Text(
                  '${phone.username} (${phone.hostname})',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ),
              TextButton(
                onPressed: () =>
                    widget.controller.revokeMeshPhone(phone.nodeId),
                child: const Text('Revoke'),
              ),
            ],
          ),
      ],
    );
  }

  // Task rn2 item 1: the QR box that fits the share window without scrolling.
  // The measured content area of the dialog is about 0.42 of the window height
  // (335 px at 1280x800); the intro sentence, the Expert tile and the spacings
  // take the rest. The hand-off question costs about 64 px more when it is
  // shown. Whole pixels, clamped so the code stays on screen even in a 360 px
  // tall window and the big 420 px card stays on tall windows.
  static double _shareQrBox(BuildContext context, ShareState share) {
    final windowHeight = MediaQuery.sizeOf(context).height;
    final budget = windowHeight * 0.42 - (share.incomingOff ? 64.0 : 0.0);
    return budget.floorToDouble().clamp(96.0, 420.0);
  }

  // Task rq1 step 3: the share QR is the window's main element - an integer
  // number of pixels per module and a 4-module quiet zone. Issue #1 (rhY): in
  // dark mode the QR is inverted - light modules on the dark surface (the
  // kDarkSurface/kDarkText pair theme.dart names for it); the light theme keeps
  // the white card with dark modules. Tapping it opens it full screen. The box
  // is passed in (task rn2 item 1) so the whole card fits the window; the fixed
  // box keeps the AlertDialog's IntrinsicWidth from asking the QR's
  // LayoutBuilder for intrinsic dimensions, which a LayoutBuilder cannot
  // compute.
  Widget _qr(String data, {double box = 420}) {
    final code = _shareQrCode(data);
    if (code == null) {
      return SizedBox(width: box, height: box);
    }
    final dark = Theme.of(context).brightness == Brightness.dark;
    final surface = dark ? kDarkSurface : Colors.white;
    final module = dark ? kDarkText : Colors.black;
    final modulePx = (box / (code.moduleCount + 8)).floor();
    final content = modulePx * code.moduleCount.toDouble();
    final pad = modulePx * 4.0;
    return GestureDetector(
      onTap: () => _showFullScreenQr(data),
      child: Container(
        color: surface,
        padding: EdgeInsets.all(pad),
        child: SizedBox(
          width: content,
          height: content,
          child: QrImageView.withQr(
            qr: code,
            size: content,
            padding: EdgeInsets.zero,
            errorCorrectionLevel: QrErrorCorrectLevel.M,
            backgroundColor: surface,
            eyeStyle: QrEyeStyle(
                eyeShape: QrEyeShape.square, color: module),
            dataModuleStyle: QrDataModuleStyle(
                dataModuleShape: QrDataModuleShape.square,
                color: module),
            semanticsLabel: 'Share invitation QR code',
          ),
        ),
      ),
    );
  }

  // The share QR carries the RHYD1: text form - what the CLI prints and what
  // the phone scans back. The phone's own decoder (zxing2) reads byte-mode high
  // bytes as UTF-8 and turns each into U+FFFD, so the raw-bytes image rq1 drew
  // cannot be read on the phone; the ASCII base64url text form is what zxing2
  // decodes byte-exact, and wrapScanned passes a prefixed text through as-is.
  static QrCode? _shareQrCode(String data) {
    if (data.isEmpty) return null;
    return QrCode.fromData(data: data, errorCorrectLevel: QrErrorCorrectLevel.M);
  }

  // Tapping the QR opens it full screen: the biggest square the window has,
  // integer pixels per module, on the dark surface around the white card.
  void _showFullScreenQr(String data) {
    showDialog<void>(
      context: context,
      builder: (context) => Dialog(
        backgroundColor: kDarkSurface,
        child: LayoutBuilder(
          builder: (context, constraints) {
            final side = constraints.maxWidth < constraints.maxHeight
                ? constraints.maxWidth
                : constraints.maxHeight;
            return SingleChildScrollView(
              child: Center(child: _qr(data, box: (side * 0.92).floorToDouble())),
            );
          },
        ),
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

/// "Add desktop" (design 08): paste the desktop's Show QR, a transfer QR or
/// a protected envelope, or point at an invitation file. The wallet keeps the
/// public card only; a protected invitation takes its twelve words.
Future<void> showWalletAddDialog(BuildContext context, Controller controller) =>
    showDialog<void>(
      context: context,
      builder: (context) => _WalletAddDialog(controller: controller),
    );

class _WalletAddDialog extends StatefulWidget {
  const _WalletAddDialog({required this.controller});

  final Controller controller;

  @override
  State<_WalletAddDialog> createState() => _WalletAddDialogState();
}

class _WalletAddDialogState extends State<_WalletAddDialog> {
  final TextEditingController _qr = TextEditingController();
  final TextEditingController _words = TextEditingController();
  final TextEditingController _path = TextEditingController();

  @override
  void dispose() {
    _qr.dispose();
    _words.dispose();
    _path.dispose();
    super.dispose();
  }

  void _addFromQr() {
    final words = _words.text.trim();
    widget.controller
        .walletAddQr(qrText: _qr.text.trim(), words: words.isEmpty ? null : words);
    Navigator.of(context).pop();
  }

  // The Rust side reads the file with its own size limit before parsing, so
  // the dialog passes the path through instead of reading it here.
  void _addFromFile() {
    final words = _words.text.trim();
    widget.controller
        .walletAddFile(path: _path.text.trim(), words: words.isEmpty ? null : words);
    Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Add desktop'),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            'The wallet keeps the desktop\'s public card only: its name and '
            'how to reach it. It never lets it connect.',
            style: Theme.of(context).textTheme.bodyMedium,
          ),
          const SizedBox(height: 16),
          TextField(
            controller: _qr,
            autofocus: true,
            maxLines: 2,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(
              labelText: 'QR or invitation text',
              hintText: 'rhYdesk:...',
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _path,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(labelText: 'Invitation file'),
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
        TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('Cancel')),
        OutlinedButton(
          onPressed: _path.text.trim().isEmpty ? null : _addFromFile,
          child: const Text('Add from file'),
        ),
        FilledButton(
          onPressed: _qr.text.trim().isEmpty ? null : _addFromQr,
          child: const Text('Add'),
        ),
      ],
    );
  }
}

/// Send the ticked desktops, or all of them, to a QR, a file or the linked
/// computer (design 08). The host still asks on first connect; nothing here
/// grants access.
Future<void> showWalletSendDialog(BuildContext context, Controller controller) =>
    showDialog<void>(
      context: context,
      builder: (context) => _WalletSendDialog(controller: controller),
    );

class _WalletSendDialog extends StatefulWidget {
  const _WalletSendDialog({required this.controller});

  final Controller controller;

  @override
  State<_WalletSendDialog> createState() => _WalletSendDialogState();
}

class _WalletSendDialogState extends State<_WalletSendDialog> {
  String _target = 'qr';
  final TextEditingController _path = TextEditingController();
  SendInfo? _result;

  @override
  void dispose() {
    _path.dispose();
    super.dispose();
  }

  void _send() {
    final info = widget.controller.sendWallet(
      targetKind: _target,
      path: _target == 'file' ? _path.text.trim() : null,
    );
    if (info != null) setState(() => _result = info);
  }

  @override
  Widget build(BuildContext context) {
    final selection = widget.controller.walletSelection.length;
    return AlertDialog(
      title: Text(selection == 0
          ? 'Send all desktops'
          : 'Send $selection desktop${selection == 1 ? '' : 's'}'),
      content: _result == null ? _form() : _done(_result!),
      actions: [
        if (_result == null) ...[
          TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('Cancel')),
          FilledButton(
            onPressed: _target == 'file' && _path.text.trim().isEmpty ? null : _send,
            child: const Text('Send'),
          ),
        ] else
          FilledButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Done'),
          ),
      ],
    );
  }

  Widget _form() {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          'The bundle is signed and expires on its own; the receiving client '
          'adds every desktop as Pending. The host still asks on first '
          'connect.',
          style: Theme.of(context).textTheme.bodyMedium,
        ),
        const SizedBox(height: 16),
        SegmentedButton<String>(
          segments: const [
            ButtonSegment(value: 'qr', label: Text('Show QR')),
            ButtonSegment(value: 'file', label: Text('File')),
            ButtonSegment(value: 'computer', label: Text('Linked computer')),
          ],
          selected: {_target},
          onSelectionChanged: (values) => setState(() => _target = values.first),
        ),
        if (_target == 'file') ...[
          const SizedBox(height: 12),
          TextField(
            controller: _path,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(labelText: 'Write the bundle to'),
          ),
        ],
      ],
    );
  }

  Widget _done(SendInfo result) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text('${result.entryCount} desktop${result.entryCount == BigInt.one ? '' : 's'} '
            'sent, valid for ${result.expiresInSecs}s.'),
        const SizedBox(height: 8),
        switch (result.deliveredTo) {
          'file' => Text('Written to ${_path.text.trim()}.'),
          'computer' => const Text('Delivered to the linked computer; it '
              'imported the desktops as Pending.'),
          _ => result.qrText == null
              ? const Text('The bundle is too large for one QR; send it as a '
                  'file instead.')
              : SizedBox(
                  width: 180,
                  height: 180,
                  child: QrImageView(
                    data: result.qrText!,
                    size: 180,
                    padding: const EdgeInsets.all(8),
                    errorCorrectionLevel: QrErrorCorrectLevel.M,
                    semanticsLabel: 'Wallet bundle QR code',
                  ),
                ),
        },
        // Issue #39 step 1: the ticket carries no mesh block (the host was
        // unreachable when it was signed), so the client works on the same
        // network only.
        if (result.sameNetworkOnly) ...[
          const SizedBox(height: 8),
          const Text('Works on the same network only.'),
        ],
      ],
    );
  }
}

/// "Join a computer" (design 08): scan the computer's link QR, prove the
/// invitation secret inside the session and wait for its approval.
Future<void> showWalletJoinDialog(BuildContext context, Controller controller) =>
    showDialog<void>(
      context: context,
      builder: (context) => _WalletJoinDialog(controller: controller),
    );

class _WalletJoinDialog extends StatefulWidget {
  const _WalletJoinDialog({required this.controller});

  final Controller controller;

  @override
  State<_WalletJoinDialog> createState() => _WalletJoinDialogState();
}

class _WalletJoinDialogState extends State<_WalletJoinDialog> {
  final TextEditingController _qr = TextEditingController();
  final TextEditingController _words = TextEditingController();

  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onChange);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onChange);
    _qr.dispose();
    _words.dispose();
    super.dispose();
  }

  void _onChange() => setState(() {});

  void _join() {
    final words = _words.text.trim();
    widget.controller
        .joinLink(qrText: _qr.text.trim(), words: words.isEmpty ? null : words);
  }

  @override
  Widget build(BuildContext context) {
    final phase = widget.controller.link?.phase ?? LinkPhase.idle;
    return AlertDialog(
      title: const Text('Join a computer'),
      content: switch (phase) {
        LinkPhase.waiting => const SizedBox(
            height: 80,
            child: Center(child: CircularProgressIndicator()),
          ),
        LinkPhase.phrase => _phraseContent(widget.controller.link!),
        LinkPhase.linked => _linkedContent(widget.controller.link!),
        LinkPhase.failed => _failedContent(widget.controller.link!),
        _ => _formContent(),
      },
      actions: [
        if (phase == LinkPhase.linked || phase == LinkPhase.failed)
          FilledButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Done'),
          )
        else
          TextButton(
            onPressed: () {
              widget.controller.cancelLink();
              Navigator.of(context).pop();
            },
            child: const Text('Cancel'),
          ),
      ],
    );
  }

  Widget _formContent() {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          'Paste the computer\'s link QR text. The link delivers desktops '
          'only; it never lets either control the other.',
          style: Theme.of(context).textTheme.bodyMedium,
        ),
        const SizedBox(height: 16),
        TextField(
          controller: _qr,
          autofocus: true,
          maxLines: 2,
          onChanged: (_) => setState(() {}),
          decoration: const InputDecoration(
            labelText: 'Link QR text',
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
        const SizedBox(height: 12),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton(
            onPressed: _qr.text.trim().isEmpty ? null : _join,
            child: const Text('Join'),
          ),
        ),
      ],
    );
  }

  Widget _phraseContent(LinkState link) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text('Verification phrase'),
        const SizedBox(height: 8),
        SelectableText(
          link.phrase ?? '',
          style: const TextStyle(
            fontFamily: 'monospace',
            fontSize: 20,
            fontWeight: FontWeight.w600,
          ),
        ),
        const SizedBox(height: 8),
        Text(
          'Confirm it matches on the computer, then wait for its approval.',
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }

  Widget _linkedContent(LinkState link) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text('Linked with ${link.hostName ?? 'the computer'}.'),
        const SizedBox(height: 8),
        Text(
          'You can now send the wallet\'s desktops to it.',
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }

  Widget _failedContent(LinkState link) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text('The link failed.'),
        const SizedBox(height: 8),
        Text(
          link.error ?? '',
          style: TextStyle(color: Theme.of(context).colorScheme.error),
        ),
      ],
    );
  }
}