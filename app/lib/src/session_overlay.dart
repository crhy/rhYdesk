import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'native/flows.dart';
import 'native/session.dart';
import 'session_frame.dart';
import 'session_keyboard.dart';
import 'session_toolbar.dart';

// The session screen's pieces live in their own modules (issue #21): the
// pointer/keyboard mapping, the toolbar, the on-screen keyboard and the frame
// area. They are re-exported here so the widget tests keep importing one file.
export 'session_frame.dart';
export 'session_input.dart';
export 'session_keyboard.dart';
export 'session_toolbar.dart';

/// The in-app session screen (task rd26, extended by rd28, redesigned in
/// rd45): the single flow shared by Linux and Android — Connecting -> Waiting
/// for host approval -> Viewing, plus Reconnecting and `Ended: <reason>` —
/// with the one continuous session bar (brand mark, peer, mode chip, stream
/// dot, segmented control pill, and the single red disconnect at 75% of the
/// width), touch gestures (drag moves the pointer, tap clicks, long-press
/// right-clicks), an on-screen keyboard panel and actionable plain-language
/// errors. It covers the window while a session is live; the CLI viewer stays
/// for the two-VM gate only. Input flows only while the host granted control
/// (design 06).
class SessionOverlay extends StatelessWidget {
  const SessionOverlay({
    super.key,
    required this.controller,
    this.onExchangeQr,
    this.phone = false,
  });

  final Controller controller;

  /// "Exchange fresh QR" (task rd28): the ended-session card's way to pair
  /// again — the phone opens its camera scanner, the desktop its add dialog.
  /// Null hides the action where it does not apply.
  final VoidCallback? onExchangeQr;

  /// Whether the phone mounts this screen (rd45): the session bar then hides
  /// behind a translucent pull tab and slides back after 3 s of idle.
  final bool phone;

  @override
  Widget build(BuildContext context) {
    final session = controller.session;
    if (session == null || session.phase == SessionPhase.idle) {
      return const SizedBox.shrink();
    }
    // Every text on this screen inherits its style from a Material: the screen
    // covers the window outside the app's Scaffold, so without one its texts
    // fall back to Flutter's 48 px monospace fallback - huge, red and double
    // underlined (issue #37's second bug). The Material is transparent and
    // paints nothing; it only carries the theme's text style.
    return Material(
      type: MaterialType.transparency,
      child: switch (session.phase) {
        SessionPhase.failed => _EndedCard(
          controller: controller,
          session: session,
          onExchangeQr: onExchangeQr,
        ),
        SessionPhase.viewing => _ViewingScreen(
          controller: controller,
          session: session,
          phone: phone,
        ),
        _ => _ProgressCard(controller: controller, session: session),
      },
    );
  }
}

/// Connecting, Waiting for host approval and Reconnecting (task rd26, rd28):
/// one card, one word, one Disconnect. The target name is kept by the
/// controller until the peer's alias lands, so the card is labelled from the
/// first moment.
class _ProgressCard extends StatelessWidget {
  const _ProgressCard({required this.controller, required this.session});

  final Controller controller;
  final SessionState session;

  @override
  Widget build(BuildContext context) {
    final target = controller.sessionTarget ?? 'the computer';
    final waiting = session.phase == SessionPhase.waitingForApproval;
    final title = switch (session.phase) {
      SessionPhase.waitingForApproval => 'Waiting for host approval on $target',
      SessionPhase.reconnecting => 'Reconnecting to $target',
      _ => 'Connecting to $target',
    };
    final hint = switch (session.phase) {
      SessionPhase.waitingForApproval =>
        'Accept the request on the host computer.',
      SessionPhase.reconnecting =>
        'The computer closed the session; trying again.',
      _ => 'Dialling the computer over its direct route.',
    };
    return ColoredBox(
      color: Colors.black87,
      child: Center(
        child: Card(
          margin: const EdgeInsets.all(24),
          child: Padding(
            padding: const EdgeInsets.all(32),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (waiting)
                  const Icon(Icons.hourglass_empty, size: 40)
                else
                  const CircularProgressIndicator(),
                const SizedBox(height: 16),
                Text(
                  title,
                  style: const TextStyle(
                    fontSize: 18,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 8),
                Text(hint, style: Theme.of(context).textTheme.bodySmall),
                const SizedBox(height: 24),
                OutlinedButton(
                  onPressed: controller.disconnectSession,
                  child: const Text('Disconnect'),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// The ended session (task rd28): `Ended: <reason>` in friendly language —
/// never a code or a protocol word — and the actions that fit the reason. A
/// lost route offers "Update address" and, where the platform can, "Exchange
/// fresh QR"; anything else offers one Close that ends the run.
class _EndedCard extends StatelessWidget {
  const _EndedCard({
    required this.controller,
    required this.session,
    this.onExchangeQr,
  });

  final Controller controller;
  final SessionState session;
  final VoidCallback? onExchangeQr;

  @override
  Widget build(BuildContext context) {
    final reason = friendlySessionReason(session.error);
    final routeLost = sessionRouteLost(session.error);
    return ColoredBox(
      color: Colors.black87,
      child: Center(
        child: Card(
          margin: const EdgeInsets.all(24),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 420),
            child: Padding(
              padding: const EdgeInsets.all(32),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    'Ended: $reason',
                    style: const TextStyle(
                      fontSize: 18,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  if (routeLost) ...[
                    const SizedBox(height: 8),
                    Text(
                      'Update the address the session dials, or pair again '
                      'with a fresh QR code.',
                      style: Theme.of(context).textTheme.bodySmall,
                    ),
                  ],
                  const SizedBox(height: 24),
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    children: [
                      if (routeLost)
                        OutlinedButton(
                          onPressed: () => _updateAddress(context),
                          child: const Text('Update address'),
                        ),
                      if (routeLost && onExchangeQr != null)
                        OutlinedButton(
                          onPressed: onExchangeQr,
                          child: const Text('Exchange fresh QR'),
                        ),
                      FilledButton(
                        onPressed: controller.disconnectSession,
                        child: const Text('Close'),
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

  void _updateAddress(BuildContext context) {
    final name = session.alias ?? controller.sessionTarget ?? '';
    showDialog<void>(
      context: context,
      builder: (_) => _UpdateAddressDialog(
        controller: controller,
        name: name,
        current: session.route,
      ),
    );
  }
}

/// "Update address" (task rd28): the reachable address the user supplies
/// after a route loss, as "ip:port". Saving stores the manual route and
/// dials the computer again on it.
class _UpdateAddressDialog extends StatefulWidget {
  const _UpdateAddressDialog({
    required this.controller,
    required this.name,
    this.current,
  });

  final Controller controller;
  final String name;
  final String? current;

  @override
  State<_UpdateAddressDialog> createState() => _UpdateAddressDialogState();
}

class _UpdateAddressDialogState extends State<_UpdateAddressDialog> {
  late final TextEditingController _route = TextEditingController(
    text: widget.current ?? '',
  );

  @override
  void dispose() {
    _route.dispose();
    super.dispose();
  }

  void _save() {
    final route = _route.text.trim();
    if (route.isEmpty) {
      widget.controller.notice(
        'Enter the computer\'s address, like 192.168.1.20:21001.',
      );
      return;
    }
    Navigator.of(context).pop();
    widget.controller.updateRoute(name: widget.name, route: route);
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Update address'),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(
            'Enter a reachable address for ${widget.name}, as ip:port. The '
            'session dials it again right away.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
          const SizedBox(height: 16),
          TextField(
            controller: _route,
            decoration: const InputDecoration(labelText: 'Address'),
            onSubmitted: (_) => _save(),
          ),
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        FilledButton(onPressed: _save, child: const Text('Save')),
      ],
    );
  }
}

/// The viewing screen (rd26, rd28, redesigned in rd45): the frame with the one
/// continuous session bar over it. Windowed, the bar is attached above the
/// frame; in full screen and on the phone it slides over the frame as one
/// piece — full screen reveals it on a top-edge dwell, the phone behind a pull
/// tab — and the red disconnect at 75% of the width is the only way out.
class _ViewingScreen extends StatefulWidget {
  const _ViewingScreen({
    required this.controller,
    required this.session,
    required this.phone,
  });

  final Controller controller;
  final SessionState session;

  /// The phone mounts the same screen; its bar hides behind a pull tab.
  final bool phone;

  @override
  State<_ViewingScreen> createState() => _ViewingScreenState();
}

/// Asks the desktop runner for real OS full screen (no title bar, no panel).
/// Platforms without the channel (Android, widget tests) keep the in-app
/// full screen only.
Future<void> setWindowFullscreen(bool on) async {
  try {
    await const MethodChannel('rhydesk/window')
        .invokeMethod<void>('setFullscreen', on);
  } on MissingPluginException {
    // No desktop window to resize here.
  } on PlatformException {
    // The window manager refused; the in-app full screen still applies.
  }
}

/// How long the full-screen intro stays up (rd45): the bar and its toast slide
/// away together after 3 s unless the bar is pinned.
const Duration fullscreenHintDuration = Duration(seconds: 3);

class _ViewingScreenState extends State<_ViewingScreen> {
  bool _actualSize = false;
  bool _fullscreen = false;
  bool _keyboardOpen = false;
  // The mode chip: "Viewing" until input is sent, then "Controlling".
  bool _controlling = false;
  // Keys released while the user still held them (issue #37): the frame area
  // reads and writes it, and it outlives a full-screen toggle that builds a
  // new one.
  final Map<LogicalKeyboardKey, int> _released = <LogicalKeyboardKey, int>{};
  // The overlay bar's visibility (full screen / phone), its pin, the intro
  // toast, and whether the pointer rests on the bar.
  bool _barShown = false;
  bool _pinned = false;
  bool _toast = false;
  bool _pointerOverBar = false;
  Timer? _introTimer;
  Timer? _dwellTimer;
  Timer? _hideTimer;
  Timer? _phoneTimer;

  @override
  void initState() {
    super.initState();
    // The phone shows the bar for a moment on arrival, then hides it behind
    // the pull tab (rd45).
    if (widget.phone) {
      _barShown = true;
      _armPhoneIdle();
    }
  }

  void _setFullscreen(bool on) {
    if (on == _fullscreen) return;
    _introTimer?.cancel();
    _dwellTimer?.cancel();
    _hideTimer?.cancel();
    setState(() {
      _fullscreen = on;
      // The bar slides down with the intro toast; it slides away after 3 s
      // unless it is pinned. Leaving full screen gives the window back.
      _barShown = on;
      _toast = on;
      if (!on) _pinned = false;
    });
    if (on) {
      _introTimer = Timer(fullscreenHintDuration, () {
        if (!mounted || _pinned) return;
        setState(() {
          _barShown = false;
          _toast = false;
        });
      });
    }
    setWindowFullscreen(on);
  }

  // The pin (full screen only) keeps the overlay bar shown; unpinning it
  // while the pointer is away starts the hide countdown again.
  void _togglePin() {
    setState(() => _pinned = !_pinned);
    if (!_pinned && _barShown && !_pointerOverBar) _armHide();
  }

  // rd45: the top edge of a full-screen session reveals the bar, but only
  // after a 300 ms dwell — a quick pass-through must not steal the remote
  // app's own top menu — and the dwell drops the moment the pointer leaves
  // the edge.
  void _edgeHover(bool atTop) {
    if (!_fullscreen) return;
    if (!atTop) {
      _dwellTimer?.cancel();
      _dwellTimer = null;
      return;
    }
    if (_barShown) {
      _hideTimer?.cancel();
      return;
    }
    _dwellTimer ??= Timer(topEdgeDwell, () {
      _dwellTimer = null;
      if (mounted) setState(() => _barShown = true);
    });
  }

  void _armHide() {
    _hideTimer?.cancel();
    _hideTimer = Timer(barHideDelay, () {
      if (mounted && !_pinned && !_pointerOverBar) {
        setState(() => _barShown = false);
      }
    });
  }

  void _barPointerEnter() {
    _hideTimer?.cancel();
    setState(() => _pointerOverBar = true);
  }

  void _barPointerExit() {
    setState(() => _pointerOverBar = false);
    if (_fullscreen && _barShown && !_pinned) _armHide();
  }

  // The phone: the bar hides again 3 s after the last touch on it.
  void _armPhoneIdle() {
    _phoneTimer?.cancel();
    _phoneTimer = Timer(phoneIdle, () {
      if (mounted && _barShown) setState(() => _barShown = false);
    });
  }

  void _showPhoneBar() {
    setState(() => _barShown = true);
    _armPhoneIdle();
  }

  // Every control on the bar goes through here, so a touch on it resets the
  // phone's idle timer.
  void _barAction(VoidCallback action) {
    if (widget.phone) _armPhoneIdle();
    action();
  }

  void _markInput() {
    if (!_controlling) setState(() => _controlling = true);
  }

  void _selectFit(bool actual) {
    if (actual == _actualSize) return;
    setState(() => _actualSize = actual);
  }

  // Ctrl+Alt+Del through the same authenticated key path as any other key:
  // Ctrl and Alt held, Del tapped, all released in reverse order.
  void _sendCtrlAltDel() {
    const ctrl = 0xffe3;
    const alt = 0xffe9;
    const del = 0xffff;
    final controller = widget.controller;
    controller.sendKey(keysym: ctrl, down: true);
    controller.sendKey(keysym: alt, down: true);
    controller.sendKey(keysym: del, down: true);
    controller.sendKey(keysym: del, down: false);
    controller.sendKey(keysym: alt, down: false);
    controller.sendKey(keysym: ctrl, down: false);
  }

  @override
  void dispose() {
    _introTimer?.cancel();
    _dwellTimer?.cancel();
    _hideTimer?.cancel();
    _phoneTimer?.cancel();
    // A session that ends in full screen gives the window back.
    if (_fullscreen) setWindowFullscreen(false);
    super.dispose();
  }

  // F11 toggles full screen and Ctrl+Alt+Home reveals the bar without the
  // mouse; neither is ever forwarded to the host: the frame area lets them
  // bubble up here.
  KeyEventResult _shortcut(FocusNode node, KeyEvent event) {
    if (event is KeyDownEvent) {
      if (event.logicalKey == LogicalKeyboardKey.f11) {
        _setFullscreen(!_fullscreen);
        return KeyEventResult.handled;
      }
      final keyboard = HardwareKeyboard.instance;
      if (event.logicalKey == LogicalKeyboardKey.home &&
          keyboard.isControlPressed &&
          keyboard.isAltPressed &&
          _fullscreen) {
        _hideTimer?.cancel();
        setState(() => _barShown = true);
        return KeyEventResult.handled;
      }
    }
    return KeyEventResult.ignored;
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    final session = widget.session;
    final frame = controller.sessionFrame;
    final name = session.alias ?? controller.sessionTarget ?? 'the computer';
    // rd45: full screen and the phone draw the bar as an overlay that slides
    // away; windowed mode keeps it attached above the frame.
    final overlay = _fullscreen || widget.phone;
    // The host's red warning for a refused attempt that reached this session
    // (qr4b step 5): one line above the bar, one Dismiss, no focus taken.
    final warning = session.warning;

    final bar = SessionBar(
      name: name,
      session: session,
      clipboardOn: session.clipboard && controller.sessionClipboardOn,
      onToggleClipboard: () => _barAction(() {
        if (session.clipboard) {
          controller.setSessionClipboard(!controller.sessionClipboardOn);
        }
      }),
      live: frame != null,
      actualSize: _actualSize,
      keyboardOpen: _keyboardOpen,
      controlling: _controlling,
      fullscreen: _fullscreen,
      overlay: overlay,
      phone: widget.phone,
      pinned: _pinned,
      onFit: () => _barAction(() => _selectFit(false)),
      onActualSize: () => _barAction(() => _selectFit(true)),
      onKeyboard: () => _barAction(() {
        if (session.control) setState(() => _keyboardOpen = !_keyboardOpen);
      }),
      onCtrlAltDel: () => _barAction(_sendCtrlAltDel),
      onToggleFullscreen: () => _barAction(() => _setFullscreen(!_fullscreen)),
      onTogglePin: () => _barAction(_togglePin),
      onDisconnect: () => _barAction(controller.disconnectSession),
    );

    // The banner is a fixed-height block; in overlay mode the bar sits below
    // it so the warning stays visible while the bar slides away.
    final bannerTop = warning != null ? _SessionWarningBanner.height : 0.0;

    return Focus(
      onKeyEvent: _shortcut,
      child: ColoredBox(
        color: Colors.black,
        // The system bars own their zone's touches, so the toolbar and actions
        // stay out from under them: drawn beneath the status bar they are
        // visible but impossible to press (task rd28, phone viewer).
        child: SafeArea(
          child: Stack(
            children: [
              if (overlay) ...[
                _frameOrWaiting(frame, session),
                if (warning != null)
                  Positioned(
                    top: 0,
                    left: 0,
                    right: 0,
                    child: _SessionWarningBanner(
                      controller: controller,
                      warning: warning,
                    ),
                  ),
                // The bar: one piece, sliding as one. The Stack clips it away
                // when it is hidden; its shadow paints over the frame. While
                // it is hidden its own zone must not take pointers either, or
                // it would sit over the top 48 px of the desktop: the
                // full-screen top-edge dwell could never start, and on the
                // phone the pull tab under it would be unreachable.
                Positioned(
                  top: bannerTop,
                  left: 0,
                  right: 0,
                  child: IgnorePointer(
                    ignoring: !_barShown,
                    child: MouseRegion(
                      onEnter: (_) => _barPointerEnter(),
                      onExit: (_) => _barPointerExit(),
                      child: AnimatedSlide(
                        duration: barSlide,
                        curve: Curves.easeOutCubic,
                        offset: _barShown ? Offset.zero : const Offset(0, -1),
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            bar,
                            if (_toast)
                              const Padding(
                                padding: EdgeInsets.only(top: 8),
                                child: Center(child: FullscreenToast()),
                              ),
                          ],
                        ),
                      ),
                    ),
                  ),
                ),
                // The phone's way back to the bar while it is hidden.
                if (widget.phone && !_barShown)
                  Positioned(
                    top: 0,
                    left: 0,
                    right: 0,
                    child: Center(child: PullTab(onShow: _showPhoneBar)),
                  ),
              ] else ...[
                Column(
                  children: [
                    if (warning != null)
                      _SessionWarningBanner(
                        controller: controller,
                        warning: warning,
                      ),
                    bar,
                    Expanded(child: _frameOrWaiting(frame, session)),
                    if (_keyboardOpen && session.control)
                      KeyboardPanel(
                        controller: controller,
                        onInput: _markInput,
                      ),
                  ],
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }

  Widget _frameOrWaiting(FrameInfo? frame, SessionState session) {
    return frame == null
        ? const Center(
            child: Text(
              'Waiting for the first frame…',
              style: TextStyle(color: Colors.white70, fontSize: 14),
            ),
          )
        : FrameArea(
            controller: widget.controller,
            frame: frame,
            control: session.control,
            actualSize: _actualSize,
            released: _released,
            onTopEdge: _edgeHover,
            onInput: _markInput,
          );
  }
}


/// The session screen's red warning banner (qr4b step 5, restyled in step 7):
/// the host refused a visitor and the refusal reached this session. Big and on
/// top: a bold title over separate lines for who, where, when and why, with
/// the folded attempts counted. One Dismiss; the banner takes no focus, so the
/// session keeps its keys.
class _SessionWarningBanner extends StatelessWidget {
  const _SessionWarningBanner({
    required this.controller,
    required this.warning,
  });

  final Controller controller;
  final WarningInfo warning;

  /// The banner's fixed height: the title row plus five lines of text. The
  /// viewing bar sits below it, so the two must agree.
  static const double height = 176;

  @override
  Widget build(BuildContext context) {
    final place = warning.place.isEmpty ? '' : ', ${warning.place}';
    final style = const TextStyle(color: Colors.white, fontSize: 13);
    return Container(
      height: height,
      color: const Color(0xFFC62828),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              const Icon(Icons.report, size: 20, color: Colors.white),
              const SizedBox(width: 8),
              const Expanded(
                child: Text(
                  'Someone else is trying to connect',
                  style: TextStyle(
                    color: Colors.white,
                    fontSize: 22,
                    fontWeight: FontWeight.bold,
                  ),
                ),
              ),
              TextButton(
                onPressed: controller.dismissSessionWarning,
                style: TextButton.styleFrom(
                  foregroundColor: Colors.white,
                  visualDensity: VisualDensity.compact,
                ),
                child: const Text('Dismiss'),
              ),
            ],
          ),
          const SizedBox(height: 4),
          Text(warning.who, style: style),
          Text(place.isEmpty ? warning.address : '${warning.address}$place', style: style),
          Text(_sessionLocalText(warning.time), style: style),
          Text(warning.reason, style: style),
          if (warning.more > 0)
            Text('and ${warning.more} more attempts', style: style),
        ],
      ),
    );
  }
}

/// The attempt's time as rhY reads it (qr4b step 7): the machine's local time,
/// "today at 5:05 p.m." for today and "Dec 23 at 5:05 p.m." for another day.
String _sessionLocalText(BigInt unixSeconds) {
  final moment = DateTime.fromMillisecondsSinceEpoch(unixSeconds.toInt() * 1000);
  final now = DateTime.now();
  const months = [
    'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
    'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec',
  ];
  final clock = _sessionClock(moment);
  if (moment.year == now.year && moment.month == now.month && moment.day == now.day) {
    return 'today at $clock';
  }
  final day = '${months[moment.month - 1]} ${moment.day}';
  return moment.year == now.year ? '$day at $clock' : '$day, ${moment.year} at $clock';
}

/// A moment as "5:05 p.m.": 12 hours, no leading zero, no seconds.
String _sessionClock(DateTime moment) {
  final hour = moment.hour % 12 == 0 ? 12 : moment.hour % 12;
  final minute = moment.minute.toString().padLeft(2, '0');
  return '$hour:$minute ${moment.hour < 12 ? 'a.m.' : 'p.m.'}';
}

