import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import 'access_tab.dart';
import 'computers_tab.dart';
import 'controller.dart';
import 'dialogs.dart';
import 'first_run_page.dart';
import 'native/api.dart';
import 'session_overlay.dart';
import 'theme.dart';
import 'wallet_tab.dart';
import 'widgets.dart';

/// The window: first run, or the three tabs — Computers, Access and the
/// Wallet (design 08) — with the navigation rail, the details column above
/// 1360 px, and the bottom strip that always identifies this machine
/// (design 01). Two columns above 900 px, one below.
class RootPage extends StatefulWidget {
  const RootPage({super.key, required this.controller});

  final Controller controller;

  @override
  State<RootPage> createState() => _RootPageState();
}

class _RootPageState extends State<RootPage> {
  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onController);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onController);
    super.dispose();
  }

  void _onController() {
    final error = widget.controller.error;
    if (error != null) {
      widget.controller.clearError();
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(SnackBar(content: Text(error)));
    }
    setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    if (controller.firstRunNeeded) {
      return Scaffold(body: FirstRunPage(controller: controller));
    }
    // No autofocus node here: the active tab owns the initial focus, so the
    // tab's own CallbackShortcuts (F2, Ctrl+F) receive bubbled key events.
    // Ctrl+N is bound here and still fires because this Focus is an ancestor.
    return CallbackShortcuts(
      bindings: {
        const SingleActivator(LogicalKeyboardKey.keyN, control: true):
            () => showAddDialog(context, controller),
      },
      child: Stack(
        children: [
          Scaffold(
            bottomNavigationBar: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (controller.daemonUi?.warning != null)
                  _WarningBanner(controller: controller),
                if (controller.daemonUi?.strip != null)
                  _HostStrip(controller: controller),
                _BottomStrip(controller: controller),
              ],
            ),
            body: LayoutBuilder(
          builder: (context, constraints) {
            final width = constraints.maxWidth;
            if (width >= 900) {
              return Row(
                children: [
                  NavigationRail(
                    // The brand mark heads the sidebar (rd45): the rail is
                    // 80 px wide, so the full wordmark lives on the first-run
                    // card and the mark carries the brand here.
                    leading: const Padding(
                      padding: EdgeInsets.only(top: 12),
                      child: BrandMark(size: 24),
                    ),
                    selectedIndex: controller.walletTab
                        ? 2
                        : controller.accessTab
                            ? 1
                            : 0,
                    onDestinationSelected: controller.showTab,
                    destinations: const [
                      NavigationRailDestination(
                        icon: Icon(Icons.computer),
                        label: Text('Computers'),
                      ),
                      NavigationRailDestination(
                        icon: Icon(Icons.people_outline),
                        label: Text('Access'),
                      ),
                      NavigationRailDestination(
                        icon: Icon(Icons.wallet),
                        label: Text('Wallet'),
                      ),
                    ],
                  ),
                  const VerticalDivider(width: 1),
                  Expanded(child: _content(controller)),
                  if (width >= 1360) ...[
                    const VerticalDivider(width: 1),
                    _DetailsColumn(controller: controller),
                  ],
                ],
              );
            }
            return Column(
              children: [
                Padding(
                  padding: const EdgeInsets.all(8),
                  child: SegmentedButton<int>(
                    segments: const [
                      ButtonSegment(value: 0, label: Text('Computers')),
                      ButtonSegment(value: 1, label: Text('Access')),
                      ButtonSegment(value: 2, label: Text('Wallet')),
                    ],
                    selected: {
                      controller.walletTab ? 2 : controller.accessTab ? 1 : 0
                    },
                    onSelectionChanged: (values) => controller.showTab(values.first),
                  ),
                ),
                const Divider(height: 1),
                Expanded(child: _content(controller)),
              ],
            );
          },
            ),
          ),
          if (controller.daemonUi?.consent != null)
            _ConsentOverlay(controller: controller),
          // The in-app session screen (task rd26, rd28): it replaces the
          // external `rhydesk connect` X11 window and covers the window while
          // live; "Exchange fresh QR" ends the run and pairs again with a
          // fresh invitation through the add dialog.
          if (controller.session != null)
            SessionOverlay(
              controller: controller,
              onExchangeQr: () {
                controller.disconnectSession();
                showAddDialog(context, controller);
              },
            ),
        ],
      ),
    );
  }

  Widget _content(Controller controller) {
    if (controller.walletTab) return WalletTab(controller: controller);
    if (controller.accessTab) return AccessTab(controller: controller);
    return ComputersTab(controller: controller);
  }
}

/// The daemon's consent prompt over the whole window (design 06): the
/// requesting computer's name, identity suffix and requested actions, the
/// 30-second countdown, and Deny / View only / Allow control. Asking every
/// time is the default; no answer within the window denies the request.
class _ConsentOverlay extends StatelessWidget {
  const _ConsentOverlay({required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final consent = controller.daemonUi?.consent;
    if (consent == null) return const SizedBox.shrink();
    final countdown = controller.consentCountdown;
    return ColoredBox(
      color: Colors.black54,
      child: Center(
        child: Card(
          margin: const EdgeInsets.all(24),
          child: Padding(
            padding: const EdgeInsets.all(24),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 420),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    'Allow ${consent.name} to connect?',
                    style: const TextStyle(
                        fontSize: 20, fontWeight: FontWeight.w600),
                  ),
                  const SizedBox(height: 8),
                  Text('Fingerprint ${consent.fingerprint}'),
                  Text('Requested: ${consent.requested.join(', ')}'),
                  if (countdown != null) ...[
                    const SizedBox(height: 8),
                    Text(countdown,
                        style: Theme.of(context).textTheme.bodySmall),
                  ],
                  const SizedBox(height: 8),
                  Text(
                    'Asking every time is the default. No answer within the '
                    'window denies the request.',
                    style: Theme.of(context).textTheme.bodySmall,
                  ),
                  const SizedBox(height: 16),
                  // The three answers wrap instead of overflowing the card on
                  // narrow windows (design 06 keeps the labels).
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      OutlinedButton(
                        onPressed: () => controller.answerDaemonConsent(
                            id: consent.id, answer: 'deny'),
                        child: const Text('Deny'),
                      ),
                      OutlinedButton(
                        onPressed: () => controller.answerDaemonConsent(
                            id: consent.id, answer: 'view'),
                        child: const Text('View only'),
                      ),
                      FilledButton(
                        onPressed: () => controller.answerDaemonConsent(
                            id: consent.id, answer: 'control'),
                        child: const Text('Allow control'),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The host's red warning (issue #40): somebody else tried to connect while a
/// session runs, so their attempt was refused. It names who tried, from where
/// and from what place, when and why, and offers the owner's answers -
/// "Revoke this device" for a known device, "Block this address" for a
/// stranger, "Block this device" for a mesh visitor - beside "Dismiss".
class _WarningBanner extends StatelessWidget {
  const _WarningBanner({required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final warning = controller.daemonUi?.warning;
    if (warning == null) return const SizedBox.shrink();
    final place =
        warning.place.isEmpty ? '' : ', ${warning.place}';
    final folded = warning.more > 0 ? ' and ${warning.more} more' : '';
    // The warning sits above the host strip, so it stays one tight row: the
    // body below keeps its own height (design 06).
    // A mesh visitor's address is the loopback sentinel every mesh device
    // shares, so the warning blocks the proven device instead; without a
    // proven device ID there is nothing to block on (qr4b step 1), leaving
    // only Dismiss.
    final Widget? action = warning.mesh
        ? (warning.device != null
            ? TextButton(
                onPressed: () => controller.blockDaemonDevice(warning.device!),
                style: _bannerButton,
                child: const Text('Block this device'),
              )
            : null)
        : warning.known && warning.device != null
            ? TextButton(
                onPressed: () =>
                    controller.revokeDaemonDevice(warning.device!),
                style: _bannerButton,
                child: const Text('Revoke this device'),
              )
            : TextButton(
                onPressed: () => controller.blockDaemonAddress(warning.address),
                style: _bannerButton,
                child: const Text('Block this address'),
              );
    return Container(
      color: const Color(0xFFC62828),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 4),
      child: Row(
        children: [
          const Icon(Icons.report, size: 16, color: Colors.white),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              '${warning.who} tried from ${warning.address}$place'
              ' at ${_localText(warning.time)} - ${warning.reason}$folded.',
              style: const TextStyle(color: Colors.white),
            ),
          ),
          const SizedBox(width: 8),
          ?action,
          TextButton(
            onPressed: controller.dismissDaemonWarning,
            style: _bannerButton,
            child: const Text('Dismiss'),
          ),
        ],
      ),
    );
  }
}

/// The warning's own buttons: white on red, tight enough that the banner stays
/// one row above the host strip.
final ButtonStyle _bannerButton = TextButton.styleFrom(
  foregroundColor: Colors.white,
  minimumSize: const Size(0, 32),
  padding: const EdgeInsets.symmetric(horizontal: 12),
  visualDensity: VisualDensity.compact,
);

/// The attempt's time as rhY reads it (qr4b step 7): the machine's local time,
/// "today at 5:05 p.m." for today and "Dec 23 at 5:05 p.m." for another day.
String _localText(BigInt unixSeconds) {
  final moment = DateTime.fromMillisecondsSinceEpoch(unixSeconds.toInt() * 1000);
  final now = DateTime.now();
  const months = [
    'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
    'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec',
  ];
  final hour = moment.hour % 12 == 0 ? 12 : moment.hour % 12;
  final clock = '$hour:${moment.minute.toString().padLeft(2, '0')}'
      '${moment.hour < 12 ? ' a.m.' : ' p.m.'}';
  if (moment.year == now.year && moment.month == now.month && moment.day == now.day) {
    return 'today at $clock';
  }
  final day = '${months[moment.month - 1]} ${moment.day}';
  return moment.year == now.year ? '$day at $clock' : '$day, ${moment.year} at $clock';
}

/// The persistent host strip (design 06): who is viewing this computer now,
/// and "Stop sharing" to close the session at once.
class _HostStrip extends StatelessWidget {
  const _HostStrip({required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final strip = controller.daemonUi?.strip;
    if (strip == null) return const SizedBox.shrink();
    return Container(
      color: Theme.of(context).colorScheme.primary.withValues(alpha: 0.12),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
      child: Row(
        children: [
          const Icon(Icons.visibility, size: 16),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              'Being viewed by ${strip.name} (${strip.scope.join(', ')})',
              overflow: TextOverflow.ellipsis,
            ),
          ),
          const SizedBox(width: 8),
          OutlinedButton(
            onPressed: controller.stopDaemonSession,
            child: const Text('Stop sharing'),
          ),
        ],
      ),
    );
  }
}

/// The bottom strip: this machine, its incoming policy and Show QR code
/// (design 01). "Custom access" counts and the live probe arrive in rd15.
class _BottomStrip extends StatelessWidget {
  const _BottomStrip({required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final machine = controller.machine;
    if (machine == null) return const SizedBox.shrink();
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
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      child: Row(
        children: [
          Expanded(
            child: Row(
              children: [
                Flexible(
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        machine.displayName,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          fontSize: 14,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      Text(
                        machine.fingerprint,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: Theme.of(context).textTheme.bodySmall,
                      ),
                    ],
                  ),
                ),
                const SizedBox(width: 12),
                const Text('Incoming'),
                const SizedBox(width: 8),
                Switch(
                  value: machine.incomingEnabled,
                  onChanged: controller.setIncomingEnabled,
                ),
              ],
            ),
          ),
          const SizedBox(width: 16),
          if (MediaQuery.sizeOf(context).width <
              780 * MediaQuery.textScalerOf(context).scale(14) / 14)
            PopupMenuButton<String>(
              tooltip: 'Theme',
              icon: const Icon(Icons.brightness_6_outlined),
              initialValue: machine.theme,
              onSelected: controller.setTheme,
              itemBuilder: (_) => const [
                PopupMenuItem(value: ThemeWords.system, child: Text('System')),
                PopupMenuItem(value: ThemeWords.light, child: Text('Light')),
                PopupMenuItem(value: ThemeWords.dark, child: Text('Dark')),
              ],
            )
          else
            SegmentedButton<String>(
              showSelectedIcon: false,
              segments: const [
                ButtonSegment(value: ThemeWords.system, label: Text('System')),
                ButtonSegment(value: ThemeWords.light, label: Text('Light')),
                ButtonSegment(value: ThemeWords.dark, label: Text('Dark')),
              ],
              selected: {machine.theme},
              onSelectionChanged: (values) => controller.setTheme(values.first),
            ),
          const SizedBox(width: 8),
          OutlinedButton(
            onPressed: () =>
                showShareDialog(context, controller, title: 'Show QR code'),
            child: const Text('Show QR code'),
          ),
        ],
      ),
    );
  }
}

/// The third column above 1360 px: the original host name and the full
/// identity of the selected computer (design 01: Details).
class _DetailsColumn extends StatelessWidget {
  const _DetailsColumn({required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final selected = controller.selectedDeviceId;
    ComputerRow? row;
    for (final candidate in controller.computers) {
      if (candidate.deviceId == selected) {
        row = candidate;
        break;
      }
    }
    return SizedBox(
      width: 300,
      height: double.infinity,
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Card(
          margin: EdgeInsets.zero,
          color: Theme.of(context).cardColor,
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(14),
            side: BorderSide(color: Theme.of(context).dividerColor),
          ),
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(16),
            child: row == null
                ? _machineDetails(context)
                : _computerDetails(context, row),
          ),
        ),
      ),
    );
  }

  Widget _machineDetails(BuildContext context) {
    final machine = controller.machine;
    if (machine == null) return const SizedBox.shrink();
    final startup = controller.startup;
    // The startup helper lines can outgrow an 800 px-tall window, so the
    // machine-details column scrolls instead of overflowing.
    return SingleChildScrollView(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            machine.displayName,
            style: const TextStyle(fontSize: 18, fontWeight: FontWeight.w600),
          ),
          const SizedBox(height: 8),
          Text('Fingerprint: ${machine.fingerprint}'),
          Text('Device ID: ${machine.deviceId}'),
          Text('Incoming: ${machine.incomingEnabled ? 'on' : 'off'}'),
          if (startup != null) ...[
            const SizedBox(height: 8),
            Row(
              children: [
                Switch(
                  value: startup.enabled,
                  onChanged: controller.setStartupEnabled,
                ),
                const SizedBox(width: 8),
                const Flexible(
                  child: Text(
                    'Start at sign-in',
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ],
            ),
            Text(
              'Run the host in the background after you sign in. Your '
              'incoming-connection and approval settings still apply.',
              style: Theme.of(context).textTheme.bodySmall,
            ),
            Text(
              'Turning this off does not end the current session; Stop '
              'sharing in the host strip ends it now.',
              style: Theme.of(context).textTheme.bodySmall,
            ),
            Text(
              startup.registered
                  ? 'Registered: ${startup.mechanism}.'
                  : 'Not registered yet.',
              style: Theme.of(context).textTheme.bodySmall,
            ),
            if (startup.note != null)
              Text(startup.note!, style: Theme.of(context).textTheme.bodySmall),
            Text(
              'Requires you to sign in; access before sign-in is not included.',
              style: Theme.of(context).textTheme.bodySmall,
            ),
          ],
          const SizedBox(height: 8),
          Row(
            children: [
              Switch(
                value: machine.notifyConnected,
                onChanged: controller.setNotifyConnected,
              ),
              const SizedBox(width: 8),
              const Flexible(
                child: Text(
                  'Show when someone is connected',
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
          Text(
            'Announces every session on the desktop; the indicator never turns off.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
          const SizedBox(height: 8),
          // The warning's place comes from this database, on this computer
          // only (issue #40 step 3); the credit belongs where the owner looks.
          Text(
            'Place data: DB-IP Country Lite, © DB-IP.com, CC BY 4.0. It ships '
            'with the package and is never fetched at run time.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ],
      ),
    );
  }

  Widget _computerDetails(BuildContext context, ComputerRow row) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          row.alias,
          style: const TextStyle(fontSize: 18, fontWeight: FontWeight.w600),
        ),
        const SizedBox(height: 8),
        Text('Advertised name: ${row.advertisedName}'),
        Text('Platform: ${row.platform}'),
        Text('Device ID: ${row.deviceId}'),
        Text('Fingerprint: ${row.fingerprint}'),
        if (row.routes.isNotEmpty) Text('Routes: ${row.routes.join(', ')}'),
      ],
    );
  }
}