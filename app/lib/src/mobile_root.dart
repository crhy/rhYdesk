import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'native/api.dart';
import 'native/wallet.dart';
import 'scanner_page.dart';
import 'session_overlay.dart';
import 'widgets.dart';

/// The phone app (task rd27, issue #3): one clear screen — scan a computer's
/// QR code, enter 12 words, recent computers below — then the in-app session
/// to view and control the computer (task rd26). No raw device ids, hex keys
/// or protocol words anywhere; every failure names the next action. The
/// session overlay covers the screen while a session is live.
class MobileRoot extends StatefulWidget {
  const MobileRoot({super.key, required this.controller});

  final Controller controller;

  @override
  State<MobileRoot> createState() => _MobileRootState();
}

class _MobileRootState extends State<MobileRoot> {
  // The scanner state lives at the root (task rd28): the ended-session card's
  // "Exchange fresh QR" opens it from the session overlay, so the camera sits
  // above the home screen rather than inside it. The build context is kept so
  // the manual dialog can be opened from either place.
  BuildContext? _context;
  bool _scanning = false;
  String? _handoffTarget;
  bool _sending = false;

  void _handoff() {
    final target = widget.controller.link?.hostDeviceId;
    if (target == null || _sending) return;
    setState(() {
      _handoffTarget = target;
      _scanning = true;
    });
  }

  Future<void> _deliver(String target, String raw) async {
    if (_sending) return;
    final link = widget.controller.link;
    _closeScanner();
    if (link?.phase != LinkPhase.linked || link?.hostDeviceId != target) {
      widget.controller.notice('Link the receiving computer again.');
      return;
    }
    setState(() => _sending = true);
    try {
      await widget.controller.backend.forwardInvitation(target: target, qr: raw);
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(
          'On ${link?.hostName ?? "the receiving computer"}, choose Review invitation. Compare the phrase on both computers before allowing control.',
        )));
      }
    } on FfiError catch (error) {
      if (mounted) widget.controller.notice(error.message);
    } finally {
      if (mounted) setState(() => _sending = false);
    }
  }

  // The phone's bottom nav (rd45, the site sidebar's phone counterpart):
  // Wallet (scan, pair, the link flow) and Computers (the remembered
  // computers). One screen stays one focus; the nav only switches which.
  int _phoneTab = 0;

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

  void _openScanner() => setState(() => _scanning = true);

  void _closeScanner() => setState(() {
    _scanning = false;
    _handoffTarget = null;
  });

  void _onScanned(String raw) {
    if (!_scanning) return;
    final target = _handoffTarget;
    if (target != null) {
      _deliver(target, raw);
      return;
    }
    // Hand the decoded text to the bridge; the bounded, versioned parse and
    // the secret proof happen in Rust. The payload is never logged or stored.
    widget.controller.joinLink(qrText: raw);
    final phase = widget.controller.link?.phase ?? LinkPhase.idle;
    if (phase != LinkPhase.idle && phase != LinkPhase.failed) {
      _joinStarted();
    }
    // Otherwise the bridge's plain-language error is on screen already and the
    // scanner stays so the user can try again or switch to the words.
  }

  // A join has started, whether from the camera or from the words: leave the
  // scanner and bring the link flow into view on the Wallet tab. One shared
  // transition so the progress and the success are shown no matter which tab
  // the pairing was started from (task rd50, issue #21).
  void _joinStarted() {
    setState(() {
      _scanning = false;
      _phoneTab = 0;
    });
  }

  void _manual() {
    final context = _context;
    if (context == null) return;
    showDialog<void>(
      context: context,
      builder: (_) => ManualImportDialog(
        controller: widget.controller,
        onLinked: _joinStarted,
      ),
    );
  }

  void _openSettings() {
    const MethodChannel('rhydesk/permissions')
        .invokeMethod('openSettings')
        .catchError((Object error) {});
  }

  // "Exchange fresh QR" (task rd28): end the failed run, then pair again with
  // a fresh QR — the camera opens over the home screen.
  void _exchangeQr() {
    widget.controller.disconnectSession();
    _openScanner();
  }

  @override
  Widget build(BuildContext context) {
    _context = context;
    final controller = widget.controller;
    final firstRun = controller.firstRunNeeded;
    return Stack(
      children: [
        Scaffold(
          bottomNavigationBar: firstRun || _scanning
              ? null
              : NavigationBar(
                  selectedIndex: _phoneTab,
                  onDestinationSelected: (index) =>
                      setState(() => _phoneTab = index),
                  destinations: const [
                    NavigationDestination(
                      icon: Icon(Icons.qr_code_scanner),
                      label: 'Wallet',
                    ),
                    NavigationDestination(
                      icon: Icon(Icons.computer),
                      label: 'Computers',
                    ),
                  ],
                ),
          body: firstRun
              ? MobileFirstRun(controller: controller)
              : _scanning
                  ? QrScanner(
                      recipient: _handoffTarget == null ? null : (controller.link?.hostName ?? 'the linked computer'),
                      onScan: _onScanned,
                      onManual: _handoffTarget == null ? _manual : _closeScanner,
                      onOpenSettings: _openSettings,
                      onClose: _closeScanner,
                    )
                  : _phoneTab == 0
                      ? MobileHome(
                          onHandoff: _sending ? null : _handoff,
                          controller: controller,
                          onScan: _openScanner,
                          onManual: _manual,
                        )
                      : MobileComputers(
                          controller: controller,
                          onScan: _openScanner,
                        ),
        ),
        // The in-app session screen (task rd26, rd28): it covers the phone
        // while the session is live, with the visible states and the actions
        // the desktop uses.
        if (controller.session != null)
          SessionOverlay(
            controller: controller,
            onExchangeQr: _exchangeQr,
            phone: true,
          ),
      ],
    );
  }
}

/// First run on the phone: name it, create the identity locally. Nothing
/// protocol-shaped is shown; the identity stays private on the device.
class MobileFirstRun extends StatefulWidget {
  const MobileFirstRun({super.key, required this.controller});

  final Controller controller;

  @override
  State<MobileFirstRun> createState() => _MobileFirstRunState();
}

class _MobileFirstRunState extends State<MobileFirstRun> {
  final TextEditingController _name = TextEditingController();

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  void _create() => widget.controller.completeFirstRun(_name.text);

  @override
  Widget build(BuildContext context) {
    final error = widget.controller.error;
    return SafeArea(
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 480),
          child: Padding(
            padding: const EdgeInsets.all(24),
            child: Card(
              child: Padding(
                padding: const EdgeInsets.all(24),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const BrandWordmark(height: 28),
                    const SizedBox(height: 8),
                    Text(
                      'Name this phone. Its identity is created here and stays '
                      'private; you will connect it to a computer next.',
                      style: Theme.of(context).textTheme.bodyMedium,
                    ),
                    const SizedBox(height: 16),
                    TextField(
                      controller: _name,
                      decoration: const InputDecoration(labelText: 'Phone name'),
                      onSubmitted: (_) => _create(),
                    ),
                    if (error != null) ...[
                      const SizedBox(height: 8),
                      Text(error,
                          style: TextStyle(color: Theme.of(context).colorScheme.error)),
                    ],
                    const SizedBox(height: 16),
                    FilledButton(
                      onPressed: _create,
                      style: FilledButton.styleFrom(
                          minimumSize: const Size.fromHeight(48)),
                      child: const Text('Continue'),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The phone's Wallet tab (rd45's bottom nav): scan and enter 12 words. While
/// a link is live the flow panel replaces the two buttons; while a session is
/// live the overlay covers all. The scanner itself lives at the root
/// (task rd28), so [onScan] and [onManual] come from there. The remembered
/// computers have their own tab (see [MobileComputers]).
///
/// The wallet opens only after the phone's screen lock (issue #39 step 4);
/// a phone without one is told that passing on needs it. A computer has no
/// lock platform and carries no gate.
class MobileHome extends StatefulWidget {
  const MobileHome({
    this.onHandoff,
    super.key,
    required this.controller,
    required this.onScan,
    required this.onManual,
  });

  final Controller controller;
  final VoidCallback? onHandoff;
  final VoidCallback onScan;
  final VoidCallback onManual;

  @override
  State<MobileHome> createState() => _MobileHomeState();
}

class _MobileHomeState extends State<MobileHome> {
  // Whether the phone has a screen lock, resolved once at first build: null
  // while the question is open and when the phone has no lock platform at
  // all (a computer), and false when the phone has no lock set.
  bool? _hasLock;
  bool _unlocked = false;
  bool _rejected = false;

  @override
  void initState() {
    super.initState();
    final lock = widget.controller.screenLock;
    if (lock != null) {
      lock.hasLock().then((hasLock) {
        if (mounted) setState(() => _hasLock = hasLock);
      });
    }
  }

  Future<void> _unlock() async {
    final lock = widget.controller.screenLock;
    if (lock == null) return;
    final accepted = await lock.authenticate();
    if (!mounted) return;
    setState(() {
      _unlocked = accepted;
      _rejected = !accepted;
    });
  }

  @override
  Widget build(BuildContext context) {
    final lock = widget.controller.screenLock;
    // No lock platform (a computer) and the unresolved first frame show the
    // wallet; a phone with no lock is told passing on needs one; a phone with
    // one opens only after it accepts.
    if (lock == null || _hasLock == null) {
      return _wallet();
    }
    if (!_hasLock!) {
      return _gate(
        const Text(
          'Passing on needs a screen lock. Set one in the '
          "phone's settings, then come back.",
          style: TextStyle(fontSize: 16),
        ),
      );
    }
    if (!_unlocked) {
      return _gate(Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            'The wallet opens with the phone\'s screen lock.',
            style: const TextStyle(fontSize: 16),
          ),
          if (_rejected) ...[
            const SizedBox(height: 8),
            Text(
              'The phone did not accept the lock.',
              style: TextStyle(color: Theme.of(context).colorScheme.error),
            ),
          ],
          const SizedBox(height: 16),
          FilledButton.icon(
            onPressed: _unlock,
            icon: const Icon(Icons.lock_outline),
            label: const Text('Unlock with screen lock'),
            style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(56)),
          ),
        ],
      ));
    }
    return _wallet();
  }

  Widget _gate(Widget body) {
    return SafeArea(
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 480),
          child: Padding(
            padding: const EdgeInsets.all(24),
            child: Card(
              child: Padding(
                padding: const EdgeInsets.all(24),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const BrandWordmark(height: 28),
                    const SizedBox(height: 16),
                    body,
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _wallet() {
    final controller = widget.controller;
    final link = controller.link;
    final phase = link?.phase ?? LinkPhase.idle;
    final linkLive = phase == LinkPhase.waiting ||
        phase == LinkPhase.phrase ||
        phase == LinkPhase.linked;
    final linkFailed = phase == LinkPhase.failed;

    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(24),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            const BrandWordmark(height: 28),
            const SizedBox(height: 4),
            Text(
              controller.machine?.displayName ?? 'This phone',
              style: Theme.of(context).textTheme.bodySmall,
            ),
            const SizedBox(height: 4),
            Text(
              meshStatusLabel(controller.backend.meshStatus()),
              style: Theme.of(context).textTheme.bodySmall,
            ),
            const SizedBox(height: 24),
            if (linkLive && link != null)
              LinkFlowPanel(controller: controller, link: link, onHandoff: widget.onHandoff)
            else if (linkFailed && link != null)
              LinkFailedPanel(
                  controller: controller,
                  link: link,
                  onManual: widget.onManual,
                  onScan: widget.onScan)
            else ...[
              if (controller.backend.meshStatus().phase == 'not joined')
                const Text('Using Headscale? First scan a fresh QR from the mesh owner with “Let a phone join my mesh” enabled.'),
              const Text('To connect two computers, open Wallet → Link this computer on the one that will take control. Scan its QR first.'),
              const SizedBox(height: 12),
              FilledButton.icon(
                onPressed: widget.onScan,
                icon: const Icon(Icons.qr_code_scanner),
                label: const Text("Scan a computer's QR code"),
                style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(56)),
              ),
              const SizedBox(height: 12),
              OutlinedButton.icon(
                onPressed: widget.onManual,
                icon: const Icon(Icons.keyboard_alt_outlined),
                label: const Text('Enter 12 words'),
                style: OutlinedButton.styleFrom(minimumSize: const Size.fromHeight(48)),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

/// The phone's Computers tab (rd45): the remembered computers, one tap to
/// view and control; one scan action when the list is empty.
class MobileComputers extends StatelessWidget {
  const MobileComputers({
    super.key,
    required this.controller,
    required this.onScan,
  });

  final Controller controller;
  final VoidCallback onScan;

  @override
  Widget build(BuildContext context) {
    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(16),
        child: RecentComputers(controller: controller, onScan: onScan),
      ),
    );
  }
}

/// The live link flow (task rd27, design 08): connecting, the shared code to
/// compare, and the linked confirmation with the way into the session. The
/// computer approves on its own screen; the phone only compares and waits.
class LinkFlowPanel extends StatelessWidget {
  final VoidCallback? onHandoff;
  const LinkFlowPanel({super.key, this.onHandoff, required this.controller, required this.link});

  final Controller controller;
  final LinkState link;

  @override
  Widget build(BuildContext context) {
    final host = link.hostName ?? 'the computer';
    switch (link.phase) {
      case LinkPhase.waiting:
        return _Panel(
          title: 'Connecting to $host',
          body: 'Waiting for the computer to answer. Keep the screen on.',
          busy: true,
          actions: [
            OutlinedButton(
              onPressed: controller.cancelLink,
              child: const Text('Cancel'),
            ),
          ],
        );
      case LinkPhase.phrase:
        return _Panel(
          title: 'Compare the code with $host',
          body: 'Both screens show the same code. If they match, wait for the '
              'computer to approve the connection.',
          code: link.phrase ?? link.code,
          busy: true,
          actions: [
            OutlinedButton(
              onPressed: controller.cancelLink,
              child: const Text('Cancel'),
            ),
          ],
        );
      case LinkPhase.linked:
        return _Panel(
          title: '$host is connected',
          body: link.hostDeviceId == null ? 'You can view and control it now.' :
            'To let $host control another computer, open Share on that computer and scan its Quick QR here. The host must approve.',
          busy: false,
          actions: [
            if (link.hostDeviceId != null) ...[
              FilledButton.icon(
                onPressed: onHandoff,
                icon: const Icon(Icons.qr_code_scanner),
                label: Text('Send a desktop to $host'),
              ),
              const SizedBox(height: 8),
            ],
            OutlinedButton(
              onPressed: () => controller.connectComputer(host),
              style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)),
              child: Text('View and control $host'),
            ),
            const SizedBox(height: 8),
            OutlinedButton(
              onPressed: controller.cancelLink,
              child: const Text('Done'),
            ),
          ],
        );
      default:
        return const SizedBox.shrink();
    }
  }
}

/// rd57's mesh advice, reworded by rd58b: the app now carries the mesh client
/// itself, so scanning the computer's QR is a real join - the phone joins the
/// owner's Headscale in-process, with no Tailscale app and no VPN permission.
/// The wording lives in this one function and nowhere else.
String meshJoinAdvice() => 'This phone is not on your rhYdesk mesh yet. '
    "For remote access, open Show QR code on the mesh owner, enable Let a phone join my mesh and scan that fresh code here. Then retry the computer link.";

/// The phone's mesh row (task rd58b): the embedded mesh client's own state -
/// "joined" with this phone's 100.64 address, "connecting" while the join
/// runs, "not joined" otherwise. The wording lives here and in the test that
/// names it, nowhere else.
String meshStatusLabel(MeshStatus mesh) => switch (mesh.phase) {
      'joined' => mesh.address == null
          ? 'Mesh: joined'
          : 'Mesh: joined (${mesh.address})',
      'connecting' => 'Mesh: connecting',
      _ => 'Mesh: not joined',
    };

/// The failed link (task rd27): the bridge's plain-language reason and the
/// ways forward — scan again, or enter the invitation by hand. Task rq1 step 7:
/// the headline is one sentence without addresses or "mesh" - the computer is
/// in another network and rhYdesk cannot reach it from there yet - with the
/// raw reason, the dialled addresses and the mesh advice behind a small "More".
class LinkFailedPanel extends StatefulWidget {
  const LinkFailedPanel({
    super.key,
    required this.controller,
    required this.link,
    required this.onManual,
    required this.onScan,
  });

  final Controller controller;
  final LinkState link;
  final VoidCallback onManual;
  final VoidCallback onScan;

  @override
  State<LinkFailedPanel> createState() => _LinkFailedPanelState();
}

class _LinkFailedPanelState extends State<LinkFailedPanel> {
  bool _showMore = false;

  @override
  Widget build(BuildContext context) {
    // rd57: the tried list is the signal that the whole candidate list was
    // dialled and every one failed; the mesh advice is added only when this
    // phone has no mesh address of its own to blame the failure on.
    final tried = widget.link.triedAddresses;
    final summary = 'The computer is in another network and rhYdesk cannot '
        'reach it from there yet.';
    final details = [
      widget.link.error ?? 'The computer did not accept the request.',
      if (tried.isNotEmpty) 'Tried: ${tried.join(', ')}',
      if (tried.isNotEmpty &&
          widget.controller.backend.meshStatus().phase == 'not joined' &&
          !widget.controller.backend.deviceOnMesh())
        meshJoinAdvice(),
    ].join('\n');
    final body = _showMore ? '$summary\n\n$details' : summary;
    return _Panel(
      title: 'The connection did not go through',
      body: body,
      busy: false,
      failed: true,
      actions: [
        FilledButton(
          onPressed: widget.onScan,
          style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)),
          child: const Text('Scan again'),
        ),
        const SizedBox(height: 8),
        OutlinedButton(
          onPressed: widget.onManual,
          child: const Text('Enter 12 words'),
        ),
        const SizedBox(height: 8),
        TextButton(
          onPressed: () => setState(() => _showMore = !_showMore),
          child: Text(_showMore ? 'Less' : 'More'),
        ),
        const SizedBox(height: 8),
        TextButton(
          onPressed: widget.controller.cancelLink,
          child: const Text('Dismiss'),
        ),
      ],
    );
  }
}

/// The shared panel shell: a title, the reason, an optional code to compare,
/// and the actions. Kept in one place so every link state reads the same.
class _Panel extends StatelessWidget {
  const _Panel({
    required this.title,
    required this.body,
    required this.busy,
    required this.actions,
    this.code,
    this.failed = false,
  });

  final String title;
  final String body;
  final bool busy;

  /// A failure shows an error mark, never the green check.
  final bool failed;
  final List<Widget> actions;
  final String? code;

  @override
  Widget build(BuildContext context) {
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                if (busy)
                  const SizedBox(
                    width: 20,
                    height: 20,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                else if (failed)
                  Icon(Icons.error,
                      size: 20, color: Theme.of(context).colorScheme.error)
                else
                  const Icon(Icons.check_circle, size: 20, color: Colors.green),
                const SizedBox(width: 12),
                Expanded(
                  child: Text(
                    title,
                    style: const TextStyle(
                        fontSize: 18, fontWeight: FontWeight.w600),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 8),
            Text(body, style: Theme.of(context).textTheme.bodyMedium),
            if (code != null && code!.isNotEmpty) ...[
              const SizedBox(height: 16),
              Center(
                child: SelectableText(
                  code!,
                  textAlign: TextAlign.center,
                  style: const TextStyle(
                    fontSize: 28,
                    fontWeight: FontWeight.w700,
                    letterSpacing: 4,
                  ),
                ),
              ),
            ],
            const SizedBox(height: 20),
            ...actions,
          ],
        ),
      ),
    );
  }
}

/// The remembered computers (task rd27, rd45): linked by name, one tap to
/// view and control. The device id is never shown; an identity change names
/// the next action, and an empty list offers exactly one action: scan.
class RecentComputers extends StatelessWidget {
  const RecentComputers({super.key, required this.controller, required this.onScan});

  final Controller controller;
  final VoidCallback onScan;

  @override
  Widget build(BuildContext context) {
    final computers = controller.computers;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const SectionHeading(text: 'Recent computers'),
        const SizedBox(height: 8),
        if (computers.isEmpty)
          Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                'No computers yet. Scan a computer’s QR code to add one.',
                style: Theme.of(context).textTheme.bodySmall,
              ),
              const SizedBox(height: 12),
              OutlinedButton.icon(
                onPressed: onScan,
                icon: const Icon(Icons.qr_code_scanner),
                label: const Text("Scan a computer's QR code"),
              ),
            ],
          )
        else
          ...computers.map(
            (row) => _RecentRow(controller: controller, row: row, onScan: onScan),
          ),
      ],
    );
  }
}

class _RecentRow extends StatelessWidget {
  const _RecentRow({required this.controller, required this.row, required this.onScan});

  final Controller controller;
  final ComputerRow row;
  final VoidCallback onScan;

  // The changed-identity record can no longer be trusted, so Connect stays
  // off and the only way forward is to forget it and scan its QR again (task
  // rd50, issue #21). The forget is confirmed and names the computer; after
  // it the camera opens so the fresh code can be scanned straight away.
  void _confirmForget(BuildContext context) {
    showDialog<void>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text('Forget ${row.alias}?'),
        content: Text(
          'Its identity changed, so this record can no longer be trusted. '
          'Forget it, then scan its QR code again to pair it afresh.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () {
              Navigator.of(dialogContext).pop();
              controller.forget(row.deviceId);
              onScan();
            },
            child: const Text('Forget'),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final changed = row.identityChanged;
    return Card(
      margin: const EdgeInsets.only(bottom: 8),
      color: Theme.of(context).cardColor,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(14),
        side: BorderSide(color: Theme.of(context).dividerColor),
      ),
      child: ListTile(
        contentPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
        horizontalTitleGap: 12,
        leading: changed
            ? const Icon(Icons.warning_amber, color: Colors.amber)
            : DeviceArtwork(platform: row.platform),
        title: Text(
          row.alias,
          style: const TextStyle(fontWeight: FontWeight.w600),
        ),
        subtitle: changed
            ? const Text(
                'This computer’s identity changed. Remove it here and '
                'scan its QR code again.',
              )
            : Text(
                controller.describeContact(row),
                style: Theme.of(context).textTheme.bodySmall,
              ),
        trailing: changed
            ? OutlinedButton(
                onPressed: () => _confirmForget(context),
                child: const Text('Forget'),
              )
            : FilledButton(
                onPressed: () => controller.connectComputer(row.alias),
                child: const Text('Connect'),
              ),
        onTap: changed ? null : () => controller.connectComputer(row.alias),
      ),
    );
  }
}

/// The manual import (task rd27): skip the camera and enter the invitation by
/// hand. Paste the text from the computer; if the invitation is protected,
/// also enter its twelve words. The bridge does the bounded parse and the
/// secret proof; this dialog only collects the text. [onLinked] fires once the
/// link is live, so the caller can leave the scanner.
class ManualImportDialog extends StatefulWidget {
  const ManualImportDialog({super.key, required this.controller, this.onLinked});

  final Controller controller;
  final VoidCallback? onLinked;

  @override
  State<ManualImportDialog> createState() => _ManualImportDialogState();
}

class _ManualImportDialogState extends State<ManualImportDialog> {
  final TextEditingController _invitation = TextEditingController();
  final TextEditingController _words = TextEditingController();

  @override
  void dispose() {
    _invitation.dispose();
    _words.dispose();
    super.dispose();
  }

  void _link() {
    final text = _invitation.text.trim();
    if (text.isEmpty) {
      widget.controller.notice('Paste the invitation from the computer first.');
      return;
    }
    final words = _words.text.trim();
    widget.controller.joinLink(qrText: text, words: words.isEmpty ? null : words);
    final phase = widget.controller.link?.phase ?? LinkPhase.idle;
    if (phase != LinkPhase.idle && phase != LinkPhase.failed) {
      Navigator.of(context).pop();
      widget.onLinked?.call();
    }
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Enter 12 words'),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(
            'Paste the invitation from the computer. If it is protected, also '
            'enter its twelve words.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
          const SizedBox(height: 16),
          TextField(
            controller: _invitation,
            minLines: 2,
            maxLines: 4,
            decoration: const InputDecoration(labelText: 'Invitation'),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _words,
            decoration: const InputDecoration(labelText: '12 words (if protected)'),
            onSubmitted: (_) => _link(),
          ),
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        FilledButton(onPressed: _link, child: const Text('Connect')),
      ],
    );
  }
}