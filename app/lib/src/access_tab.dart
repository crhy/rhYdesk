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
    final running = daemon?.running ?? false;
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
            if (running)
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
                  '${controller.describeExpiry(row)}',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ],
            ),
          ),
          FilledButton(
            onPressed: row.revoked
                ? null
                : () => _confirm(
                      context,
                      message: '${row.subjectName} will be disconnected and '
                          'can no longer connect.',
                      action: 'Revoke',
                      onConfirm: () => controller.revokeAccess(row.subject),
                    ),
            child: const Text('Revoke'),
          ),
        ],
      ),
    );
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