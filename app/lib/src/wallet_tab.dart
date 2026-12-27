import 'package:material_ui/material_ui.dart';

import 'package:qr_flutter/qr_flutter.dart';

import 'controller.dart';
import 'dialogs.dart';
import 'native/wallet.dart';
import 'widgets.dart';

/// The Wallet tab (design 08): the desktops this device can reach, their
/// public cards only, the ticked selection for a send, and the one-time link
/// to a phone or a computer. A desktop the phone paired with carries a
/// ticket on send, so its client connects without the host asking (issue
/// #39); an unpaired one still needs the host's approval on first connect.
class WalletTab extends StatefulWidget {
  const WalletTab({super.key, required this.controller});

  final Controller controller;

  @override
  State<WalletTab> createState() => _WalletTabState();
}

class _WalletTabState extends State<WalletTab> {
  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onChange);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onChange);
    super.dispose();
  }

  void _onChange() => setState(() {});

  void _rename(WalletRow row) {
    final name = TextEditingController(text: row.displayName);
    showDialog<void>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text('Rename ${row.displayName}'),
        content: TextField(
          controller: name,
          autofocus: true,
          decoration: const InputDecoration(labelText: 'Name'),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () {
              Navigator.of(dialogContext).pop();
              widget.controller.walletRenameDevice(
                deviceId: row.deviceId,
                name: name.text.trim(),
              );
            },
            child: const Text('Save'),
          ),
        ],
      ),
    );
  }

  void _remove(WalletRow row) {
    showDialog<void>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text('Remove ${row.displayName}?'),
        content: const Text(
          'The desktop leaves the wallet. Its host still asks on first '
          'connect; nothing here lets it connect.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () {
              Navigator.of(dialogContext).pop();
              widget.controller.walletRemoveDevice(row.deviceId);
            },
            child: const Text('Remove'),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    final wallet = controller.wallet;
    return Column(
      children: [
        Padding(
          padding: const EdgeInsets.all(16),
          child: Row(
            children: [
              Expanded(
                child: SectionHeading(
                  text: 'Wallet',
                  subtitle:
                      'Desktops this device can reach — public cards only.',
                ),
              ),
              const SizedBox(width: 8),
              OutlinedButton(
                onPressed: () => showWalletAddDialog(context, controller),
                child: const Text('Add desktop'),
              ),
              const SizedBox(width: 8),
              FilledButton(
                onPressed: wallet.isEmpty
                    ? null
                    : () => showWalletSendDialog(context, controller),
                child: const Text('Send'),
              ),
            ],
          ),
        ),
        const Divider(height: 1),
        Expanded(
          child: wallet.isEmpty
              ? const Center(
                  child: Text(
                    'No desktops yet. Add one from its QR or an '
                    'invitation file.',
                  ),
                )
              : ListView.separated(
                  itemCount: wallet.length,
                  separatorBuilder: (_, _) => const Divider(height: 1),
                  itemBuilder: (context, index) => _row(wallet[index]),
                ),
        ),
        _linkSection(controller),
      ],
    );
  }

  Widget _row(WalletRow row) {
    final controller = widget.controller;
    final ticked = controller.walletSelection.contains(row.deviceId);
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
      child: Row(
        children: [
          Checkbox(
            value: ticked,
            onChanged: (_) => controller.toggleWalletSelection(row.deviceId),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  row.displayName,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                Text(
                  '${row.platform}'
                  '${row.hints.isEmpty ? '' : ' · ${row.hints.join(', ')}'}'
                  '${_claimLine(row)}',
                  overflow: TextOverflow.ellipsis,
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ],
            ),
          ),
          PopupMenuButton<String>(
            tooltip: 'Menu',
            icon: const Icon(Icons.more_vert),
            onSelected: (value) {
              if (value == 'rename') _rename(row);
              if (value == 'remove') _remove(row);
            },
            itemBuilder: (context) => const [
              PopupMenuItem(value: 'rename', child: Text('Rename')),
              PopupMenuItem(value: 'remove', child: Text('Remove')),
            ],
          ),
        ],
      ),
    );
  }

  /// What the row says about its background claim (issue #39 step 2): the add
  /// returns at once, so the row carries the claim's state until the host
  /// answers or the code's window ends.
  String _claimLine(WalletRow row) => switch (row.claim.state) {
        WalletClaimState.ready => ' · Ready',
        WalletClaimState.expired => ' · Scan the code again',
        WalletClaimState.retrying =>
          ' · Not reachable yet. Trying again until ${claimDeadlineText(row.claim.deadlineSecs)}',
        _ => ' · Pairing...',
      };

  // The one-time link strip (design 08): idle offers both directions; the
  // computer side shows its code and QR and answers the prompt; the phone
  // side waits for the computer's approval. Cancelling ends the link.
  Widget _linkSection(Controller controller) {
    final phase = controller.link?.phase ?? LinkPhase.idle;
    return Container(
      decoration: BoxDecoration(
        color: Theme.of(context).cardColor,
        border: Border(
          top: BorderSide(
            color: Theme.of(context).colorScheme.primary
                .withValues(alpha: 0.35),
          ),
        ),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
      child: switch (phase) {
        LinkPhase.waiting => _waiting(controller),
        LinkPhase.phrase => _phrase(controller),
        LinkPhase.linked => _linked(controller),
        LinkPhase.failed => _failed(controller),
        _ => _idle(controller),
      },
    );
  }

  Widget _idle(Controller controller) {
    return Row(
      children: [
        const Icon(Icons.link, size: 16),
        const SizedBox(width: 8),
        Expanded(
          child: Text(
            'Link once to deliver desktops; it never lets either control the '
            'other.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ),
        const SizedBox(width: 8),
        OutlinedButton(
          onPressed: () => showWalletJoinDialog(context, controller),
          child: const Text('Join a computer'),
        ),
        const SizedBox(width: 8),
        FilledButton(
          onPressed: controller.startLink,
          child: const Text('Link this computer'),
        ),
      ],
    );
  }

  Widget _waiting(Controller controller) {
    final link = controller.link!;
    return Row(
      children: [
        if (link.qrText != null)
          QrImageView(
            data: link.qrText!,
            size: 236,
            padding: const EdgeInsets.all(16),
            backgroundColor: Colors.white,
            errorCorrectionLevel: QrErrorCorrectLevel.M,
          ),
        const SizedBox(width: 12),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text('Waiting for the phone to scan the link code.'),
              SelectableText(
                link.code ?? '',
                style: const TextStyle(
                  fontFamily: 'monospace',
                  fontSize: 18,
                  fontWeight: FontWeight.w600,
                  letterSpacing: 2,
                ),
              ),
            ],
          ),
        ),
        const SizedBox(width: 8),
        OutlinedButton(
          onPressed: controller.cancelLink,
          child: const Text('Cancel'),
        ),
      ],
    );
  }

  Widget _phrase(Controller controller) {
    final link = controller.link!;
    return Row(
      children: [
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                'Confirm the phrase matches on both devices'
                '${link.peerName == null ? '' : ' — claimed by ${link.peerName}.'}',
              ),
              SelectableText(
                link.phrase ?? '',
                style: const TextStyle(
                  fontFamily: 'monospace',
                  fontSize: 16,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
        ),
        const SizedBox(width: 8),
        OutlinedButton(
          onPressed: () => controller.approveLink(answer: 'no'),
          child: const Text('Deny'),
        ),
        const SizedBox(width: 8),
        FilledButton(
          onPressed: () => controller.approveLink(answer: 'yes'),
          child: const Text('Allow'),
        ),
        const SizedBox(width: 8),
        OutlinedButton(
          onPressed: controller.cancelLink,
          child: const Text('Cancel'),
        ),
      ],
    );
  }

  Widget _linked(Controller controller) {
    final link = controller.link!;
    final delivery = link.lastDelivery;
    final invitation = link.pendingInvitation;
    if (invitation != null) {
      return Wrap(spacing: 12, runSpacing: 8, children: [
        Text('${link.peerName ?? "Phone"} sent an invitation to ${link.pendingHost ?? "a computer"}.'),
        FilledButton(
          onPressed: () {
            controller.cancelLink();
            controller.startPairing(invitation: invitation);
            showAddDialog(context, controller);
          },
          child: const Text('Review invitation'),
        ),
        OutlinedButton(onPressed: controller.cancelLink, child: const Text('Decline')),
      ]);
    }
    return Row(
      children: [
        Icon(
          Icons.link,
          size: 16,
          color: Theme.of(context).colorScheme.primary,
        ),
        const SizedBox(width: 8),
        Expanded(
          child: Text(
            'Linked'
            '${link.peerName == null ? '' : ' with ${link.peerName}'}'
            '${delivery == null
                ? ''
                : ' · last bundle: ${delivery.added} added'
                      '${delivery.ready > BigInt.zero ? ', ${delivery.ready} ready' : ''}'}',
          ),
        ),
        const SizedBox(width: 8),
        OutlinedButton(
          onPressed: controller.cancelLink,
          child: const Text('Unlink'),
        ),
      ],
    );
  }

  Widget _failed(Controller controller) {
    final link = controller.link!;
    return Row(
      children: [
        Expanded(
          child: Text(
            link.error ?? 'The link failed.',
            style: TextStyle(color: Theme.of(context).colorScheme.error),
          ),
        ),
        const SizedBox(width: 8),
        OutlinedButton(
          onPressed: () => showWalletJoinDialog(context, controller),
          child: const Text('Join a computer'),
        ),
        const SizedBox(width: 8),
        FilledButton(
          onPressed: controller.startLink,
          child: const Text('Try again'),
        ),
      ],
    );
  }
}

/// The claim deadline as the row shows it: a 12-hour clock, never military
/// time (issue #39 step 2). `deadlineSecs` is the unix second the code stops
/// being good, which is when the row asks for a new one.
String claimDeadlineText(BigInt deadlineSecs) {
  final when = DateTime.fromMillisecondsSinceEpoch(deadlineSecs.toInt() * 1000);
  final hour = when.hour % 12 == 0 ? 12 : when.hour % 12;
  return '$hour:${when.minute.toString().padLeft(2, '0')} '
      '${when.hour < 12 ? 'a.m.' : 'p.m.'}';
}
