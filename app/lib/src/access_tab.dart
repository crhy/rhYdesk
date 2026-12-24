import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'native/api.dart';
import 'widgets.dart';

/// The Access tab (design 06): "Who can connect here?" — approved
/// controllers with fingerprints, permissions, expiry and instant revoke.
/// Kept independent from the Computers list: sharing never grants access.
class AccessTab extends StatelessWidget {
  const AccessTab({super.key, required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final hasOpen = controller.access.any((row) => !row.revoked);
    return Column(
      children: [
        Padding(
          padding: const EdgeInsets.all(16),
          child: Row(
            children: [
              Expanded(
                child: SectionHeading(
                  text: 'Access',
                  subtitle: 'Who can connect here. Revoke closes sessions '
                      'immediately.',
                ),
              ),
              if (hasOpen) ...[
                const SizedBox(width: 16),
                OutlinedButton(
                  onPressed: () => _confirm(
                    context,
                    message: 'Every approved client will be disconnected and '
                        'can no longer connect.',
                    action: 'Revoke all',
                    onConfirm: controller.revokeAllAccess,
                  ),
                  child: const Text('Revoke all'),
                ),
              ],
            ],
          ),
        ),
        _hostCard(context),
        const Divider(height: 1),
        Expanded(
          child: controller.access.isEmpty
              ? const Center(
                  child: Text('No approved controllers yet. Share this '
                      'computer to ask one.'),
                )
              : ListView.separated(
                  itemCount: controller.access.length,
                  separatorBuilder: (_, _) => const Divider(height: 1),
                  itemBuilder: (context, index) =>
                      _grantRow(context, controller.access[index]),
                ),
        ),
      ],
    );
  }

  /// The host daemon this app supervises (existing code, no new protocol).
  Widget _hostCard(BuildContext context) {
    final daemon = controller.daemon;
    final managed = daemon?.running ?? false;
    final running = managed || (controller.daemonUi?.connected ?? false);
    return Card(
      margin: const EdgeInsets.fromLTRB(16, 0, 16, 16),
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Row(
          children: [
            const DeviceArtwork(platform: 'Linux'),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  const Text(
                    'Host daemon',
                    style: TextStyle(fontSize: 18, fontWeight: FontWeight.w600),
                  ),
                  Text(
                    running
                        ? 'Running — incoming connections are served here.'
                        : 'Stopped — start it to serve incoming connections.',
                    style: Theme.of(context).textTheme.bodySmall,
                  ),
                ],
              ),
            ),
            if (running && !managed)
              const Text('Started outside the app')
            else if (managed)
              OutlinedButton(
                onPressed: controller.stopDaemon,
                child: const Text('Stop'),
              )
            else
              FilledButton(
                onPressed: controller.startDaemon,
                child: const Text('Start'),
              ),
          ],
        ),
      ),
    );
  }

  Widget _grantRow(BuildContext context, AccessRow row) {
    final unattended = controller.describeUnattended(row);
    final via = row.via;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
      child: Row(
        children: [
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  row.subjectName,
                  style: const TextStyle(
                    fontSize: 18,
                    fontWeight: FontWeight.w600,
                ),
              ),
                const SizedBox(height: 2),
                Text(
                  'Fingerprint ${row.fingerprint} · ${row.scopes.join(', ')} · '
                  '${controller.describeExpiry(row)}'
                  '${unattended == null ? '' : ' · $unattended'}'
                  '${via == null ? '' : " · from ${_phoneName(via)}'s wallet"}',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ],
            ),
          ),
          if (!row.revoked) ...[
            if (row.scopes.contains('control')) ...[
              Switch(
                key: ValueKey('clipboard-toggle-${row.subject}'),
                value: row.scopes.contains('clipboard'),
                onChanged: (on) =>
                    controller.setClipboard(row.subject, on == true),
              ),
              const SizedBox(width: 8),
              const Text('Clipboard'),
              const SizedBox(width: 16),
            ],
            Switch(
              key: ValueKey('unattended-toggle-${row.subject}'),
              value: unattended != null,
              onChanged: (_) => _toggleUnattended(context, row),
            ),
            const SizedBox(width: 8),
            const Text('Unattended'),
            const SizedBox(width: 16),
          ],
          FilledButton(
            key: ValueKey('revoke-${row.subject}'),
            onPressed: row.revoked
                ? null
                : via == null
                    ? () => _confirm(
                          context,
                          message: '${row.subjectName} will be disconnected and '
                              'can no longer connect.',
                          action: 'Revoke',
                          onConfirm: () => controller.revokeAccess(row.subject),
                        )
                    : () => _revokeViaDialog(context, row),
            child: const Text('Revoke'),
          ),
        ],
      ),
    );
  }

  // Issue #39 step 5: a grant the phone passed on can be cut at the phone
  // itself. One tap names everyone who would be disconnected and offers the
  // cuts: this client, the phone and everything it passed on, or all.
  void _revokeViaDialog(BuildContext context, AccessRow row) {
    final phone = row.via!;
    final phoneName = _phoneName(phone);
    final passed = controller.access
        .where((r) => r.via == phone && !r.revoked)
        .map((r) => r.subjectName)
        .toList();
    final who = [phoneName, ...passed].join(', ');
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text("Revoke $phoneName's wallet access?"),
        content: Text(
          '$who will be disconnected and can no longer connect.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Cancel'),
          ),
          TextButton(
            onPressed: () {
              Navigator.of(context).pop();
              controller.revokeAccess(row.subject);
            },
            child: Text('Only ${row.subjectName}'),
          ),
          TextButton(
            onPressed: () {
              Navigator.of(context).pop();
              controller.revokeAllAccess();
            },
            child: const Text('Revoke all'),
          ),
          FilledButton(
            onPressed: () {
              Navigator.of(context).pop();
              controller.revokePhoneAccess(phone);
            },
            child: Text("Revoke $phoneName's wallet access"),
          ),
        ],
      ),
    );
  }

  // The phone behind a passed-on grant: its name from the Computers list,
  // falling back to the fingerprint, then the device ID.
  String _phoneName(String deviceId) {
    for (final computer in controller.computers) {
      if (computer.deviceId == deviceId) {
        if (computer.alias.isNotEmpty) return computer.alias;
        if (computer.advertisedName.isNotEmpty) return computer.advertisedName;
        return computer.fingerprint;
      }
    }
    return deviceId.length > 8 ? deviceId.substring(0, 8) : deviceId;
  }

  // Issue #16: the unattended toggle of one grant. With a window open it
  // withdraws it after confirming; without one it asks for the day window
  // (design 06: an explicit expiry choice, never open-ended) and confirms.
  void _toggleUnattended(BuildContext context, AccessRow row) {
    if (controller.describeUnattended(row) != null) {
      _confirm(
        context,
        message: '${row.subjectName} will be asked for every session again.',
        action: 'Turn off',
        onConfirm: () => controller.setUnattended(row.subject, null),
      );
      return;
    }
    _unattendedDialog(context, row);
  }

  void _unattendedDialog(BuildContext context, AccessRow row) {
    final days = TextEditingController(text: '90');
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Allow ${row.subjectName} to connect without asking?'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              'Nobody here will be asked for the window you choose.',
              style: Theme.of(context).textTheme.bodyMedium,
            ),
            const SizedBox(height: 12),
            TextField(
              controller: days,
              keyboardType: TextInputType.number,
              decoration: const InputDecoration(labelText: 'Days (1-366)'),
            ),
            const SizedBox(height: 8),
            Text(
              'A window set during a live session from this device is '
              'withdrawn, so a remote controller can never approve itself.',
              style: Theme.of(context).textTheme.bodySmall,
            ),
          ],
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () {
              final value = int.tryParse(days.text.trim());
              if (value == null || value < 1 || value > 366) {
                controller.notice(
                  'The unattended window must be between 1 and 366 days.',
                );
                return;
              }
              Navigator.of(context).pop();
              controller.setUnattended(row.subject, value);
            },
            child: const Text('Allow unattended'),
          ),
        ],
      ),
    ).then((_) => days.dispose());
  }

  // Design 08: every revoke and new QR asks "Are you sure?" first, naming
  // exactly what changes. Cancel changes nothing.
  void _confirm(
    BuildContext context, {
    required String message,
    required String action,
    required VoidCallback onConfirm,
  }) {
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Are you sure?'),
        content: Text(message),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () {
              Navigator.of(context).pop();
              onConfirm();
            },
            child: Text(action),
          ),
        ],
      ),
    );
  }
}