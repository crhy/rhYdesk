import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'native/session.dart';
import 'widgets.dart';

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

// The bar's timings (rd45): the top-edge dwell keeps a remote app's own top
// menu usable on a quick pass, the bar slides down in 200 ms, hides 1 s after
// the pointer leaves it, and the phone's bar hides after 3 s without a touch
// on it.
const Duration _topEdgeDwell = Duration(milliseconds: 300);
const Duration _barSlide = Duration(milliseconds: 200);
const Duration _barHideDelay = Duration(seconds: 1);
const Duration _phoneIdle = Duration(seconds: 3);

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
    _dwellTimer ??= Timer(_topEdgeDwell, () {
      _dwellTimer = null;
      if (mounted) setState(() => _barShown = true);
    });
  }

  void _armHide() {
    _hideTimer?.cancel();
    _hideTimer = Timer(_barHideDelay, () {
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
    _phoneTimer = Timer(_phoneIdle, () {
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

    final bar = _SessionBar(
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
                // The bar: one piece, sliding as one. The Stack clips it away
                // when it is hidden; its shadow paints over the frame. While
                // it is hidden its own zone must not take pointers either, or
                // it would sit over the top 48 px of the desktop: the
                // full-screen top-edge dwell could never start, and on the
                // phone the pull tab under it would be unreachable.
                Positioned(
                  top: 0,
                  left: 0,
                  right: 0,
                  child: IgnorePointer(
                    ignoring: !_barShown,
                    child: MouseRegion(
                      onEnter: (_) => _barPointerEnter(),
                      onExit: (_) => _barPointerExit(),
                      child: AnimatedSlide(
                        duration: _barSlide,
                        curve: Curves.easeOutCubic,
                        offset: _barShown ? Offset.zero : const Offset(0, -1),
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            bar,
                            if (_toast)
                              const Padding(
                                padding: EdgeInsets.only(top: 8),
                                child: Center(child: _FullscreenToast()),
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
                    child: Center(child: _PullTab(onShow: _showPhoneBar)),
                  ),
              ] else ...[
                Column(
                  children: [
                    bar,
                    Expanded(child: _frameOrWaiting(frame, session)),
                    if (_keyboardOpen && session.control)
                      _KeyboardPanel(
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
        : _FrameArea(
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

/// The toast shown for a few seconds on entering full screen (rd45): where the
/// controls went and how to leave.
class _FullscreenToast extends StatelessWidget {
  const _FullscreenToast();

  @override
  Widget build(BuildContext context) {
    return DecoratedBox(
      decoration: BoxDecoration(
        color: Colors.black.withValues(alpha: 0.75),
        borderRadius: BorderRadius.circular(8),
      ),
      child: const Padding(
        padding: EdgeInsets.symmetric(horizontal: 16, vertical: 10),
        child: Text(
          'Move to the top edge for controls - F11 leaves full screen',
          style: TextStyle(color: Colors.white, fontSize: 14),
        ),
      ),
    );
  }
}

/// The one continuous session bar (rd45): the site's navy glass, full window
/// width, 48 px (52 px in full screen). Everything lives on one surface — the
/// brand mark, the peer and its mode chip on the left, the segmented control
/// pill in the middle, and the single red disconnect at 75% of the width.
/// Nothing floats on its own; the pill folds into a More menu on narrow
/// widths and the bar never wraps to two rows.
class _SessionBar extends StatelessWidget {
  const _SessionBar({
    required this.name,
    required this.session,
    required this.clipboardOn,
    required this.onToggleClipboard,
    required this.live,
    required this.actualSize,
    required this.keyboardOpen,
    required this.controlling,
    required this.fullscreen,
    required this.overlay,
    required this.phone,
    required this.pinned,
    required this.onFit,
    required this.onActualSize,
    required this.onKeyboard,
    required this.onCtrlAltDel,
    required this.onToggleFullscreen,
    required this.onTogglePin,
    required this.onDisconnect,
  });

  final String name;
  final SessionState session;
  final bool clipboardOn;
  final VoidCallback onToggleClipboard;
  final bool live;
  final bool actualSize;
  final bool keyboardOpen;
  final bool controlling;
  final bool fullscreen;
  final bool overlay;
  final bool phone;
  final bool pinned;
  final VoidCallback onFit;
  final VoidCallback onActualSize;
  final VoidCallback onKeyboard;
  final VoidCallback onCtrlAltDel;
  final VoidCallback onToggleFullscreen;
  final VoidCallback onTogglePin;
  final VoidCallback onDisconnect;

  // The bar's geometry (rd45): an 8 px grid, one 20 px icon family. The pill
  // folds into a More menu below 700 px, the mode chip shortens below 480 px,
  // and the brand mark and stream dot give way below 320 px, so the bar never
  // wraps and the red disconnect never overlaps.
  static const double _segmentWidth = 36;
  static const double _segmentGap = 4;
  static const double _pillPadding = 2;
  static const double _disconnectDiameter = 44;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, box) {
        final width = box.maxWidth;
        final height = fullscreen ? 52.0 : 48.0;
        final folded = width < 700;
        final compactChip = width < 480;
        final narrow = width < 320;
        final segments = (folded ? 2 : 5) + (fullscreen ? 1 : 0);
        // The pill's exact width: its padding, one 36 px segment per control
        // and the 4 px gaps between them.
        final pillWidth =
            2 * _pillPadding +
            segments * _segmentWidth +
            (segments - 1) * _segmentGap;
        final groupHalf = pillWidth / 2;
        // The disconnect sits at 75% of the width. When the centred pill
        // would collide with it, the button is nudged right to the nearest
        // free slot (rd45), so it never overlaps another control.
        var disconnectCenter = 0.75 * width;
        final nearestFree = width / 2 + groupHalf + 8 + _disconnectDiameter / 2;
        if (disconnectCenter < nearestFree) disconnectCenter = nearestFree;
        final rightMost = width - _disconnectDiameter / 2;
        if (disconnectCenter > rightMost) disconnectCenter = rightMost;
        final leftMax = math.max(0.0, width / 2 - groupHalf - 8 - 12);

        // The folded pill's More menu is an InkWell, which needs a Material
        // to draw its splash on; the bar is its own glass surface, so the
        // Material is transparent and paints nothing.
        return Material(
          type: MaterialType.transparency,
          child: SizedBox(
            key: const Key('session-bar'),
            height: height,
            child: Stack(
              children: [
                // The frosted navy glass: one continuous surface, a titanium
                // hairline along the bottom edge and a soft shadow; rounded
                // bottom corners where it overlays the frame.
                Positioned.fill(
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      gradient: const LinearGradient(
                        begin: Alignment.topCenter,
                        end: Alignment.bottomCenter,
                        colors: [Color(0xD90c1626), Color(0xD9060c18)],
                      ),
                      borderRadius: overlay
                          ? const BorderRadius.vertical(
                              bottom: Radius.circular(14),
                            )
                          : null,
                      border: Border(
                        bottom: BorderSide(
                          color: overlay
                              ? const Color(0x1FFFFFFF)
                              : Theme.of(context).dividerColor,
                          width: 1,
                        ),
                      ),
                      boxShadow: const [
                        BoxShadow(
                          color: Color(0x59000000),
                          blurRadius: 12,
                          offset: Offset(0, 2),
                        ),
                      ],
                    ),
                  ),
                ),
                // LEFT: the brand, the peer, the mode chip and the stream dot.
                Positioned(
                  left: 12,
                  top: 0,
                  bottom: 0,
                  child: Center(
                    child: ConstrainedBox(
                      constraints: BoxConstraints(maxWidth: leftMax),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          if (!compactChip) ...[
                            const BrandMark(size: 20),
                            const SizedBox(width: 8),
                          ],
                          Flexible(
                            child: Text(
                              name,
                              overflow: TextOverflow.ellipsis,
                              style: const TextStyle(
                                fontSize: 14,
                                fontWeight: FontWeight.w600,
                                color: Colors.white,
                              ),
                            ),
                          ),
                          const SizedBox(width: 8),
                          _ModeChip(
                            session: session,
                            controlling: controlling,
                            compact: compactChip,
                          ),
                          if (!narrow) ...[
                            const SizedBox(width: 6),
                            _ClipboardChip(
                              on: clipboardOn,
                              controlling: controlling,
                              onTap: onToggleClipboard,
                            ),
                            if (session.clipboardNote != null) ...[
                              const SizedBox(width: 6),
                              _ClipboardNote(note: session.clipboardNote!),
                            ],
                            const SizedBox(width: 6),
                            _StreamDot(live: live),
                          ],
                        ],
                      ),
                    ),
                  ),
                ),
                // CENTRE: the segmented pill, or its folded More menu with the
                // full-screen toggle, which stays visible longest.
                Positioned(
                  left: width / 2 - groupHalf,
                  top: 0,
                  bottom: 0,
                  child: _SessionPill(
                    folded: folded,
                    actualSize: actualSize,
                    keyboardOpen: keyboardOpen,
                    fullscreen: fullscreen,
                    pinned: pinned,
                    onFit: onFit,
                    onActualSize: onActualSize,
                    onKeyboard: onKeyboard,
                    onCtrlAltDel: onCtrlAltDel,
                    onToggleFullscreen: onToggleFullscreen,
                    onTogglePin: onTogglePin,
                  ),
                ),
                // AT 75%: the one disconnect — a red circle with a bold white
                // X, joined to the bar, the only way out of the session.
                Positioned(
                  left: disconnectCenter - _disconnectDiameter / 2,
                  top: (height - _disconnectDiameter) / 2,
                  child: _DisconnectButton(onPressed: onDisconnect),
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}

/// The segmented control pill (rd45): neutral glass segments, one 20 px icon
/// family, each with a tooltip — clearly not the red disconnect. On narrow
/// widths it folds into a More menu; the full-screen toggle stays visible
/// longest, and the pin (full screen only) sits at its end.
class _SessionPill extends StatelessWidget {
  const _SessionPill({
    required this.folded,
    required this.actualSize,
    required this.keyboardOpen,
    required this.fullscreen,
    required this.pinned,
    required this.onFit,
    required this.onActualSize,
    required this.onKeyboard,
    required this.onCtrlAltDel,
    required this.onToggleFullscreen,
    required this.onTogglePin,
  });

  final bool folded;
  final bool actualSize;
  final bool keyboardOpen;
  final bool fullscreen;
  final bool pinned;
  final VoidCallback onFit;
  final VoidCallback onActualSize;
  final VoidCallback onKeyboard;
  final VoidCallback onCtrlAltDel;
  final VoidCallback onToggleFullscreen;
  final VoidCallback onTogglePin;

  @override
  Widget build(BuildContext context) {
    return Container(
      key: const Key('session-pill'),
      padding: const EdgeInsets.all(2),
      decoration: BoxDecoration(
        color: Colors.white.withValues(alpha: 0.08),
        borderRadius: BorderRadius.circular(18),
        border: Border.all(color: const Color(0x1FFFFFFF)),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (folded) ...[
            PopupMenuButton<String>(
              tooltip: 'More',
              onSelected: (value) {
                switch (value) {
                  case 'fit':
                    onFit();
                  case 'actual':
                    onActualSize();
                  case 'keyboard':
                    onKeyboard();
                  case 'cad':
                    onCtrlAltDel();
                }
              },
              itemBuilder: (context) => const [
                PopupMenuItem(value: 'fit', child: Text('Fit')),
                PopupMenuItem(
                  value: 'actual',
                  child: Text('Actual size (1:1)'),
                ),
                PopupMenuItem(value: 'keyboard', child: Text('Keyboard')),
                PopupMenuItem(value: 'cad', child: Text('Ctrl+Alt+Del')),
              ],
              child: const SizedBox(
                width: 36,
                height: 32,
                child: Center(
                  child: Icon(
                    Icons.more_horiz,
                    size: 20,
                    color: Colors.white70,
                  ),
                ),
              ),
            ),
            _PillSegment(
              icon: fullscreen ? Icons.fullscreen_exit : Icons.fullscreen,
              tooltip: fullscreen
                  ? 'Exit full screen (F11)'
                  : 'Enter full screen (F11)',
              selected: fullscreen,
              onPressed: onToggleFullscreen,
            ),
          ] else ...[
            _PillSegment(
              icon: Icons.fit_screen,
              tooltip: 'Fit to window',
              selected: !actualSize,
              onPressed: onFit,
            ),
            _PillSegment(
              icon: Icons.aspect_ratio,
              tooltip: 'Actual size (1:1)',
              selected: actualSize,
              onPressed: onActualSize,
            ),
            _PillSegment(
              icon: Icons.keyboard,
              tooltip: 'Keyboard',
              selected: keyboardOpen,
              onPressed: onKeyboard,
            ),
            _PillSegment(
              icon: Icons.delete_outline,
              tooltip: 'Ctrl+Alt+Del',
              onPressed: onCtrlAltDel,
            ),
            _PillSegment(
              icon: fullscreen ? Icons.fullscreen_exit : Icons.fullscreen,
              tooltip: fullscreen
                  ? 'Exit full screen (F11)'
                  : 'Enter full screen (F11)',
              selected: fullscreen,
              onPressed: onToggleFullscreen,
            ),
          ],
          if (fullscreen)
            _PillSegment(
              icon: Icons.push_pin,
              tooltip: pinned ? 'Unpin controls' : 'Keep controls shown',
              selected: pinned,
              onPressed: onTogglePin,
            ),
        ],
      ),
    );
  }
}

/// One segment of the control pill: a 36x32 glass tile with a 20 px icon.
class _PillSegment extends StatelessWidget {
  const _PillSegment({
    required this.icon,
    required this.tooltip,
    required this.onPressed,
    this.selected = false,
  });

  final IconData icon;
  final String tooltip;
  final VoidCallback onPressed;
  final bool selected;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: Semantics(
        button: true,
        selected: selected,
        label: tooltip,
        child: GestureDetector(
          onTap: onPressed,
          child: MouseRegion(
            cursor: SystemMouseCursors.click,
            child: AnimatedContainer(
              duration: const Duration(milliseconds: 120),
              width: 36,
              height: 32,
              decoration: BoxDecoration(
                color: selected
                    ? Colors.white.withValues(alpha: 0.18)
                    : Colors.transparent,
                borderRadius: BorderRadius.circular(10),
              ),
              child: Icon(
                icon,
                size: 20,
                color: selected ? Colors.white : Colors.white70,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The mode chip (rd45): what this session is, colour-coded — it replaces the
/// old view-only banner. Below 480 px its text shortens so the bar never
/// wraps.
class _ModeChip extends StatelessWidget {
  const _ModeChip({
    required this.session,
    required this.controlling,
    required this.compact,
  });

  final SessionState session;
  final bool controlling;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final (label, background, foreground) = switch ((
      session.control,
      controlling,
      compact,
    )) {
      (false, _, _) => ('View only', const Color(0xFFFFA000), Colors.black),
      (true, false, true) => ('View', const Color(0x24FFFFFF), Colors.white),
      (true, false, false) => (
        'Viewing',
        const Color(0x24FFFFFF),
        Colors.white,
      ),
      (true, true, true) => (
        'Ctrl',
        const Color(0xFF79c4ff),
        const Color(0xFF06121f),
      ),
      (true, true, false) => (
        'Controlling',
        const Color(0xFF79c4ff),
        const Color(0xFF06121f),
      ),
    };
    return Semantics(
      label: 'Mode: $label',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
        decoration: BoxDecoration(
          color: background,
          borderRadius: BorderRadius.circular(8),
        ),
        child: Text(
          label,
          style: TextStyle(
            fontSize: 11,
            fontWeight: FontWeight.w600,
            color: foreground,
            height: 1.2,
          ),
        ),
      ),
    );
  }
}

/// The clipboard chip (issue #20): shows whether clipboard text sharing is on
/// for this session. A controller with control can switch it on or off once;
/// a view-only session sees it but cannot change it.
class _ClipboardChip extends StatelessWidget {
  const _ClipboardChip({
    required this.on,
    required this.controlling,
    required this.onTap,
  });

  final bool on;
  final bool controlling;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final background =
        on ? const Color(0xFF79c4ff) : const Color(0x24FFFFFF);
    final foreground = on ? const Color(0xFF06121f) : Colors.white;
    final chip = Container(
      padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 3),
      decoration: BoxDecoration(
        color: background,
        borderRadius: BorderRadius.circular(8),
      ),
      child: Icon(
        on ? Icons.content_paste : Icons.content_paste_go,
        size: 16,
        color: foreground,
      ),
    );
    if (!controlling) {
      return Semantics(label: 'Clipboard: ${on ? 'on' : 'off'}', child: chip);
    }
    return Semantics(
      label: 'Clipboard ${on ? 'on' : 'off'}, tap to switch',
      button: true,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(8),
        child: chip,
      ),
    );
  }
}

/// A short note beside the clipboard chip: why the last clipboard move did not
/// happen (the text was too large for the wire, or the phone's clipboard was
/// marked sensitive). It is transient state from the session, not a setting.
class _ClipboardNote extends StatelessWidget {
  const _ClipboardNote({required this.note});

  final String note;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      label: 'Clipboard: $note',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
        decoration: BoxDecoration(
          color: const Color(0x24FFFFFF),
          borderRadius: BorderRadius.circular(8),
        ),
        child: Text(
          note,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: const TextStyle(color: Colors.white, fontSize: 11),
        ),
      ),
    );
  }
}

/// The stream dot (rd45): the latency/quality indicator beside the mode chip.
/// The wire carries no latency metric yet, so it honestly reports whether the
/// stream is live: electric blue while frames flow, dim while waiting.
class _StreamDot extends StatelessWidget {
  const _StreamDot({required this.live});

  final bool live;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: live ? 'Stream live' : 'Waiting for the first frame…',
      child: Container(
        width: 8,
        height: 8,
        decoration: BoxDecoration(
          color: live ? const Color(0xFF79c4ff) : Colors.white38,
          shape: BoxShape.circle,
        ),
      ),
    );
  }
}

/// The one disconnect control (rd45): a red circle with a bold white X at 75%
/// of the bar's width, joined to the bar, the only way out of the session.
/// Hover grows and brightens it, press darkens it.
class _DisconnectButton extends StatefulWidget {
  const _DisconnectButton({required this.onPressed});

  final VoidCallback onPressed;

  @override
  State<_DisconnectButton> createState() => _DisconnectButtonState();
}

class _DisconnectButtonState extends State<_DisconnectButton> {
  bool _hover = false;
  bool _pressed = false;

  @override
  Widget build(BuildContext context) {
    const base = Color(0xFFE53935);
    final color = _pressed
        ? const Color(0xFFC62828)
        : _hover
        ? const Color(0xFFEF5350)
        : base;
    return Semantics(
      button: true,
      label: 'Disconnect',
      child: Tooltip(
        message: 'Disconnect',
        child: MouseRegion(
          cursor: SystemMouseCursors.click,
          onEnter: (_) => setState(() => _hover = true),
          onExit: (_) => setState(() {
            _hover = false;
            _pressed = false;
          }),
          child: GestureDetector(
            onTap: widget.onPressed,
            onTapDown: (_) => setState(() => _pressed = true),
            onTapUp: (_) => setState(() => _pressed = false),
            onTapCancel: () => setState(() => _pressed = false),
            child: AnimatedScale(
              duration: const Duration(milliseconds: 120),
              scale: _hover ? 1.06 : 1.0,
              child: Container(
                width: 44,
                height: 44,
                decoration: BoxDecoration(
                  color: color,
                  shape: BoxShape.circle,
                  border: Border.all(
                    // A 1 px lighter rim so the button reads against the bar.
                    color: Colors.white.withValues(alpha: 0.35),
                    width: 1,
                  ),
                  boxShadow: const [
                    BoxShadow(
                      color: Color(0x66000000),
                      blurRadius: 8,
                      offset: Offset(0, 2),
                    ),
                  ],
                ),
                child: const Icon(Icons.close, size: 20, color: Colors.white),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The phone's pull tab (rd45): a small translucent grip at the top centre.
/// Tapping it — or dragging down on it — reveals the session bar; it is never
/// a system-gesture swipe.
class _PullTab extends StatelessWidget {
  const _PullTab({required this.onShow});

  final VoidCallback onShow;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      button: true,
      label: 'Show session controls',
      child: Tooltip(
        message: 'Show session controls',
        child: GestureDetector(
          key: const Key('session-pull-tab'),
          onTap: onShow,
          onVerticalDragUpdate: (details) {
            final dy = details.primaryDelta;
            if (dy != null && dy > 8) onShow();
          },
          child: Padding(
            padding: const EdgeInsets.only(top: 4),
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 4),
              decoration: BoxDecoration(
                color: Colors.white.withValues(alpha: 0.16),
                borderRadius: const BorderRadius.vertical(
                  bottom: Radius.circular(10),
                ),
                border: Border.all(color: const Color(0x1FFFFFFF)),
              ),
              child: const Icon(
                Icons.keyboard_arrow_down,
                size: 20,
                color: Colors.white70,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The frame area: the controller's uploaded picture, scaled to fit or shown at
/// actual size, with the input forwarding. Touch: drag moves the pointer, tap
/// clicks, long-press right-clicks (task rd28). Mouse: hover and drag move the
/// pointer and the button bitmask names press and release. Everything is
/// dropped when the host granted no control (design 06), so the wire never
/// sees a refusal.
class _FrameArea extends StatefulWidget {
  const _FrameArea({
    required this.controller,
    required this.frame,
    required this.control,
    required this.actualSize,
    required this.released,
    required this.onTopEdge,
    required this.onInput,
  });

  final Controller controller;
  final FrameInfo frame;
  final bool control;
  final bool actualSize;

  /// Keys the session released while the user still held them (issue #37), by
  /// the key and the keysym they went down with. The screen owns it and hands
  /// it down: a full-screen toggle builds a new frame area, and the KeyUp that
  /// follows must not release the same key twice.
  final Map<LogicalKeyboardKey, int> released;

  /// Whether the pointer rests in the top 2 px of the frame (rd45): the
  /// session screen turns that into the full-screen bar's top-edge dwell.
  final ValueChanged<bool> onTopEdge;

  /// Called once input is forwarded to the host (rd45): the bar's mode chip
  /// turns from "Viewing" into "Controlling".
  final VoidCallback onInput;

  @override
  State<_FrameArea> createState() => _FrameAreaState();
}

class _FrameAreaState extends State<_FrameArea> with WidgetsBindingObserver {
  // The session screen owns the keyboard, so it holds its own focus node and
  // takes focus when it appears: autofocus alone would not steal it from a
  // field focused behind the overlay, and a keystroke must reach the host.
  final FocusNode _focusNode = FocusNode(debugLabel: 'session-frame');

  /// The button bitmask of the last mouse event, to name what changed.
  int _lastButtons = 0;
  // Keys sent down as keysyms, by the key the user pressed, so the release
  // sends the same keysym even if a modifier changed in between.
  final Map<LogicalKeyboardKey, int> _keysDown = <LogicalKeyboardKey, int>{};

  // Keys [_releaseAll] released while the user still holds them, with the
  // keysym they went down with: the KeyUp that follows must not release them
  // again (issue #37). The screen owns the map, so a frame area rebuilt by a
  // full-screen toggle remembers what it released too.
  Map<LogicalKeyboardKey, int> get _released => widget.released;

  // Touch gesture state (task rd28): a press that does not travel is a tap
  // (a click); a press that travels is a drag (pointer moves); a press held
  // past the delay is a long-press (a right-click).
  static const Duration _longPressDelay = Duration(milliseconds: 500);
  static const double _touchSlop = 18.0;

  // The strip at the very top of the frame the bar's dwell watches (rd45).
  static const double _topEdgeSlack = 2;

  Offset? _touchOrigin;
  bool _touchDragged = false;
  bool _longPressFired = false;
  Timer? _longPressTimer;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _focusNode.addListener(_onFocusChanged);
    _focusNode.requestFocus();
  }

  @override
  void dispose() {
    _longPressTimer?.cancel();
    _focusNode.removeListener(_onFocusChanged);
    WidgetsBinding.instance.removeObserver(this);
    // Issue #37: whatever the host still holds goes down as released when the
    // frame goes away, so no key or button is left pressed behind it.
    _releaseAll();
    _focusNode.dispose();
    super.dispose();
  }

  // The frame loses the keyboard when focus moves away - a shortcut on the
  // viewer's own desktop, a dialog, another window - and everything sent down
  // is released at once (issue #37).
  void _onFocusChanged() {
    if (!_focusNode.hasFocus) _releaseAll();
  }

  // The app going to the background ends control the same way: the host keeps
  // whatever was pressed until it is told to let go.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state != AppLifecycleState.resumed) _releaseAll();
  }

  // Control withdrawn while the frame stays (the host took Control away): the
  // keys and buttons already sent down are released, not left pressed.
  @override
  void didUpdateWidget(_FrameArea oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!widget.control && oldWidget.control) _releaseAll();
  }

  /// Release everything the host still holds: every key sent down, newest
  /// first as the host's own release-all does, and every mouse button pressed.
  /// One method for every way control ends (issue #37), so a key can never
  /// stay stuck on the host when the frame, the window or the session goes.
  void _releaseAll() {
    if (_keysDown.isNotEmpty) {
      for (final entry in _keysDown.entries.toList().reversed) {
        widget.controller.sendKey(keysym: entry.value, down: false);
        _released[entry.key] = entry.value;
      }
      _keysDown.clear();
    }
    if (_lastButtons != 0) {
      final held = _lastButtons;
      _lastButtons = 0;
      void check(int mask, String name) {
        if (held & mask != 0) {
          widget.controller.sendButton(button: name, down: false);
        }
      }
      check(kPrimaryButton, 'left');
      check(kSecondaryButton, 'right');
      check(kTertiaryButton, 'middle');
    }
  }

  @override
  Widget build(BuildContext context) {
    final frame = widget.frame;
    return LayoutBuilder(
      builder: (context, constraints) {
        // Actual size is one host pixel per physical screen pixel (issue
        // #38): the frame is painted at frameWidth/devicePixelRatio logical
        // pixels, so the renderer's devicePixelRatio scale lands it 1:1 on the
        // physical screen instead of upscaling it by the ratio.
        final devicePixelRatio = MediaQuery.devicePixelRatioOf(context);
        return Listener(
          // Opaque so the whole frame surface captures pointer input even
          // before the first image finishes decoding; the letterbox margins
          // belong to the remote screen too.
          behavior: HitTestBehavior.opaque,
          // A mouse hover moves the pointer, and the top edge of the frame is
          // where the full-screen bar's dwell starts (rd45).
          onPointerHover: (event) {
            widget.onTopEdge(event.position.dy <= _topEdgeSlack);
            if (widget.control) _move(context, constraints, event.position);
          },
          onPointerMove: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchMove(context, constraints, event);
            } else {
              widget.onTopEdge(event.position.dy <= _topEdgeSlack);
              if (widget.control) _move(context, constraints, event.position);
            }
          },
          onPointerDown: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchDown(context, constraints, event);
            } else {
              _pointer(context, constraints, event);
            }
          },
          onPointerUp: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchUp();
            } else {
              _pointer(context, constraints, event);
            }
          },
          onPointerCancel: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchCancel();
            } else {
              _pointer(context, constraints, event);
            }
          },
          onPointerSignal: (event) {
            if (widget.control && event is PointerScrollEvent) {
              // The wheel carries no coordinates either: the host scrolls
              // wherever its pointer already is, so the mapped position goes
              // first and the wheel lands under the cursor (issue #21).
              _move(context, constraints, event.position);
              widget.onInput();
              widget.controller.sendScroll(
                delta: _scrollClicks(event.scrollDelta.dy),
              );
            }
          },
          child: Focus(
            focusNode: _focusNode,
            onKeyEvent: (node, event) =>
                widget.control ? _key(event) : KeyEventResult.ignored,
            child: Center(
              child: ClipRect(
                // The controller uploads each frame as it arrives and swaps
                // the picture only once the next is ready, so the view never
                // blanks between frames (30+ flashes a second otherwise).
                child: RawImage(
                  key: const Key('session-frame'),
                  image: widget.controller.sessionPicture,
                  width: widget.actualSize
                      ? frame.width / devicePixelRatio
                      : frame.width.toDouble(),
                  height: widget.actualSize
                      ? frame.height / devicePixelRatio
                      : frame.height.toDouble(),
                  fit: widget.actualSize ? BoxFit.fill : BoxFit.contain,
                ),
              ),
            ),
          ),
        );
      },
    );
  }

  // A touch press: move the pointer to the spot, arm the long-press.
  void _touchDown(
    BuildContext context,
    BoxConstraints constraints,
    PointerEvent event,
  ) {
    _touchOrigin = event.position;
    _touchDragged = false;
    _longPressFired = false;
    _longPressTimer?.cancel();
    if (widget.control) _move(context, constraints, event.position);
    _longPressTimer = Timer(_longPressDelay, () {
      if (_touchOrigin == null || _touchDragged || !widget.control) return;
      _longPressFired = true;
      // The held press is real control input, so the mode chip turns too
      // (issue #21): the right-click goes through the same callback a tap's
      // click does.
      widget.onInput();
      widget.controller.sendButton(button: 'right', down: true);
      widget.controller.sendButton(button: 'right', down: false);
    });
  }

  // A touch drag: past the slop the press becomes a move and the long-press
  // is off; the pointer follows the finger.
  void _touchMove(
    BuildContext context,
    BoxConstraints constraints,
    PointerEvent event,
  ) {
    final origin = _touchOrigin;
    if (origin != null && !_touchDragged) {
      if ((event.position - origin).distance > _touchSlop) {
        _touchDragged = true;
        _longPressTimer?.cancel();
      }
    }
    if (widget.control) _move(context, constraints, event.position);
  }

  // A touch release: a press that never travelled and never long-pressed is
  // a tap — a click at the tapped pixel.
  void _touchUp() {
    _longPressTimer?.cancel();
    _longPressTimer = null;
    final origin = _touchOrigin;
    _touchOrigin = null;
    final tapped = !_touchDragged && !_longPressFired;
    _touchDragged = false;
    if (origin == null || !widget.control || !tapped) return;
    widget.onInput();
    widget.controller.sendButton(button: 'left', down: true);
    widget.controller.sendButton(button: 'left', down: false);
  }

  void _touchCancel() {
    _longPressTimer?.cancel();
    _longPressTimer = null;
    _touchOrigin = null;
    _touchDragged = false;
  }

  // Name the buttons that changed between the last mouse event and this one
  // and forward each press or release; the bitmask is tracked even without
  // control so a later grant starts from the right state.
  void _pointer(
    BuildContext context,
    BoxConstraints constraints,
    PointerEvent event,
  ) {
    final previous = _lastButtons;
    _lastButtons = event.buttons;
    if (!widget.control) return;
    // A button event carries no coordinates, so a freshly pressed button —
    // the first click of a session, or any click after a resize — sends the
    // mapped position under the pointer first: without it the host would
    // click wherever its pointer was last positioned (issue #21). The press
    // is real control input, so the mode chip turns too; hover alone does not
    // count (a cursor resting over the window acts on nothing).
    if ((event.buttons & ~previous) != 0) {
      _move(context, constraints, event.position);
      widget.onInput();
    }
    void check(int mask, String name) {
      final pressed = event.buttons & mask != 0;
      final wasPressed = previous & mask != 0;
      if (pressed && !wasPressed) {
        widget.controller.sendButton(button: name, down: true);
      } else if (!pressed && wasPressed) {
        widget.controller.sendButton(button: name, down: false);
      }
    }

    check(kPrimaryButton, 'left');
    check(kSecondaryButton, 'right');
    check(kTertiaryButton, 'middle');
  }

  KeyEventResult _key(KeyEvent event) {
    // F11 belongs to the viewer (full screen), never to the host, and neither
    // does Ctrl+Alt+Home (rd45): both bubble up to the session screen. What
    // the frame sent down is released first, so a shortcut taken while a key
    // is held never leaves it pressed on the host (issue #37).
    if (event.logicalKey == LogicalKeyboardKey.f11) {
      _releaseAll();
      return KeyEventResult.ignored;
    }
    final keyboard = HardwareKeyboard.instance;
    if (event.logicalKey == LogicalKeyboardKey.home &&
        keyboard.isControlPressed &&
        keyboard.isAltPressed) {
      _releaseAll();
      return KeyEventResult.ignored;
    }
    final shortcut =
        keyboard.isControlPressed ||
        keyboard.isAltPressed ||
        keyboard.isMetaPressed;
    final keysym = keysymForKey(
      event.logicalKey,
      shortcut: shortcut,
      shift: keyboard.isShiftPressed,
    );
    if (event is KeyDownEvent || event is KeyRepeatEvent) {
      // Pressed anew after a release-all: it travels again and its own KeyUp
      // releases it once (issue #37).
      _released.remove(event.logicalKey);
      if (keysym != null) {
        // A named key, a modifier, or a letter under Ctrl/Alt/Super: send the
        // key itself and never its character as well (Backspace's character is
        // 0x08, which the host cannot type).
        _keysDown[event.logicalKey] = keysym;
        widget.onInput();
        widget.controller.sendKey(keysym: keysym, down: true);
        return KeyEventResult.handled;
      }
      final text = printableText(event.character);
      if (text.isNotEmpty) {
        widget.onInput();
        widget.controller.sendText(text: text);
      }
      return KeyEventResult.handled;
    }
    if (event is KeyUpEvent) {
      // A key the release-all already released: the user letting go is not a
      // second release (issue #37).
      if (_released.remove(event.logicalKey) != null) {
        return KeyEventResult.handled;
      }
      final pressed = _keysDown.remove(event.logicalKey) ?? keysym;
      if (pressed != null) {
        widget.controller.sendKey(keysym: pressed, down: false);
      }
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  void _move(
    BuildContext context,
    BoxConstraints constraints,
    Offset position,
  ) {
    final box = context.findRenderObject();
    final frame = widget.frame;
    if (box is! RenderBox || frame.width <= 0 || frame.height <= 0) return;
    final local = box.globalToLocal(position);
    // The same transform the fit and actual-size modes paint with, so the
    // host pixel under the pointer is the one sent (task rd28). Actual size
    // maps through the device pixel ratio the frame is painted at (issue
    // #38), so a click lands on the physical pixel under the pointer.
    final host = hostPoint(
      actualSize: widget.actualSize,
      devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
      frameWidth: frame.width,
      frameHeight: frame.height,
      boxWidth: constraints.maxWidth,
      boxHeight: constraints.maxHeight,
      local: local,
    );
    widget.controller.sendPointerMove(
      x: host.dx.round().clamp(0, 65535),
      y: host.dy.round().clamp(0, 65535),
    );
  }

  // Wheel clicks: the wire carries wheel clicks (one per notch, positive
  // down, as the CLI viewer sends them) while Flutter reports pixel deltas,
  // so scale by a notch and keep every nudge at least one click.
  int _scrollClicks(double dy) {
    var clicks = (dy / 100).round();
    if (clicks == 0 && dy != 0) clicks = dy.isNegative ? -1 : 1;
    return clicks;
  }
}

/// The on-screen keyboard panel (task rd28): on touch there is no hardware
/// keyboard, so letters, space, backspace and enter travel through the same
/// authenticated input path. Shift is sticky: the next letter is upper case.
class _KeyboardPanel extends StatefulWidget {
  const _KeyboardPanel({required this.controller, required this.onInput});

  final Controller controller;

  /// A key pressed on the panel counts as control input (rd45).
  final VoidCallback onInput;

  @override
  State<_KeyboardPanel> createState() => _KeyboardPanelState();
}

class _KeyboardPanelState extends State<_KeyboardPanel> {
  bool _shift = false;

  void _letter(String character) {
    widget.onInput();
    widget.controller.sendText(
      text: _shift ? character.toUpperCase() : character,
    );
    if (_shift) setState(() => _shift = false);
  }

  void _tap(int keysym) {
    widget.onInput();
    widget.controller.sendKey(keysym: keysym, down: true);
    widget.controller.sendKey(keysym: keysym, down: false);
  }

  @override
  Widget build(BuildContext context) {
    return Container(
      color: Colors.black87,
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Wrap(
            spacing: 4,
            runSpacing: 4,
            children: [
              for (var code = 97; code <= 122; code++)
                _PanelKey(
                  label: String.fromCharCode(code),
                  onPressed: () => _letter(String.fromCharCode(code)),
                ),
            ],
          ),
          const SizedBox(height: 4),
          Row(
            children: [
              _PanelKey(
                label: 'Shift',
                wide: true,
                selected: _shift,
                onPressed: () => setState(() => _shift = !_shift),
              ),
              _PanelKey(
                label: 'Space',
                wide: true,
                onPressed: () {
                  widget.onInput();
                  widget.controller.sendText(text: ' ');
                },
              ),
              _PanelKey(label: 'Backspace', onPressed: () => _tap(0xff08)),
              _PanelKey(label: 'Enter', onPressed: () => _tap(0xff0d)),
            ],
          ),
        ],
      ),
    );
  }
}

class _PanelKey extends StatelessWidget {
  const _PanelKey({
    required this.label,
    required this.onPressed,
    this.wide = false,
    this.selected = false,
  });

  final String label;
  final VoidCallback onPressed;
  final bool wide;
  final bool selected;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: 40,
      width: wide ? 72 : 34,
      child: OutlinedButton(
        onPressed: onPressed,
        style: OutlinedButton.styleFrom(
          backgroundColor: selected ? Colors.white24 : null,
          foregroundColor: Colors.white,
          padding: const EdgeInsets.symmetric(horizontal: 6),
          minimumSize: const Size(0, 36),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
        child: Text(label, style: const TextStyle(fontSize: 13)),
      ),
    );
  }
}

/// The host pixel under a local point (task rd28): pure, so the transform is
/// unit-tested for portrait and landscape boxes. Fit scales the frame to the
/// box and centres it (the contain fit); actual size shows one host pixel per
/// physical screen pixel (issue #38): a host pixel is 1/devicePixelRatio
/// logical pixels wide, so the frame is painted at frameWidth/devicePixelRatio
/// logical and the pointer maps through the same scale. Points outside the
/// frame clamp to its edges.
Offset hostPoint({
  required bool actualSize,
  required double devicePixelRatio,
  required int frameWidth,
  required int frameHeight,
  required double boxWidth,
  required double boxHeight,
  required Offset local,
}) {
  final scale = actualSize
      ? 1.0 / devicePixelRatio
      : math.min(boxWidth / frameWidth, boxHeight / frameHeight);
  if (scale <= 0) return Offset.zero;
  final offsetX = (boxWidth - frameWidth * scale) / 2;
  final offsetY = (boxHeight - frameHeight * scale) / 2;
  double clampAxis(double value, double max) =>
      value < 0 ? 0 : (value > max ? max : value);
  return Offset(
    clampAxis((local.dx - offsetX) / scale, (frameWidth - 1).toDouble()),
    clampAxis((local.dy - offsetY) / scale, (frameHeight - 1).toDouble()),
  );
}

// X11 keysym codes for the keys the wire carries beyond printable text
// (XK_* values); text itself travels through the Text event instead.
final Map<LogicalKeyboardKey, int> _keysyms = <LogicalKeyboardKey, int>{
  LogicalKeyboardKey.enter: 0xff0d,
  LogicalKeyboardKey.numpadEnter: 0xff8d,
  LogicalKeyboardKey.escape: 0xff1b,
  LogicalKeyboardKey.backspace: 0xff08,
  LogicalKeyboardKey.tab: 0xff09,
  LogicalKeyboardKey.delete: 0xffff,
  LogicalKeyboardKey.insert: 0xff63,
  LogicalKeyboardKey.home: 0xff50,
  LogicalKeyboardKey.end: 0xff57,
  LogicalKeyboardKey.pageUp: 0xff55,
  LogicalKeyboardKey.pageDown: 0xff56,
  LogicalKeyboardKey.arrowLeft: 0xff51,
  LogicalKeyboardKey.arrowUp: 0xff52,
  LogicalKeyboardKey.arrowRight: 0xff53,
  LogicalKeyboardKey.arrowDown: 0xff54,
  LogicalKeyboardKey.f1: 0xffbe,
  LogicalKeyboardKey.f2: 0xffbf,
  LogicalKeyboardKey.f3: 0xffc0,
  LogicalKeyboardKey.f4: 0xffc1,
  LogicalKeyboardKey.f5: 0xffc2,
  LogicalKeyboardKey.f6: 0xffc3,
  LogicalKeyboardKey.f7: 0xffc4,
  LogicalKeyboardKey.f8: 0xffc5,
  LogicalKeyboardKey.f9: 0xffc6,
  LogicalKeyboardKey.f10: 0xffc7,
  LogicalKeyboardKey.f11: 0xffc8,
  LogicalKeyboardKey.f12: 0xffc9,
  // Ctrl, Alt and Super are forwarded so shortcuts work on the host. Shift is
  // not: the text it produces already carries the case.
  LogicalKeyboardKey.controlLeft: 0xffe3,
  LogicalKeyboardKey.controlRight: 0xffe4,
  LogicalKeyboardKey.altLeft: 0xffe9,
  LogicalKeyboardKey.altRight: 0xffea,
  LogicalKeyboardKey.metaLeft: 0xffeb,
  LogicalKeyboardKey.metaRight: 0xffec,
};

/// The keysym to send for [key], or null when the key travels as text. Named
/// keys and modifiers always map; while Ctrl, Alt or Super is held
/// ([shortcut]), a letter or digit is sent as its key too (Ctrl+C is the C key
/// under Control, not text), upper case when Shift is also held.
int? keysymForKey(
  LogicalKeyboardKey key, {
  required bool shortcut,
  required bool shift,
}) {
  final named = _keysyms[key];
  if (named != null) return named;
  if (!shortcut) return null;
  final label = key.keyLabel;
  if (label.length != 1) return null;
  final unit = label.toLowerCase().codeUnitAt(0);
  final isLetter = unit >= 0x61 && unit <= 0x7a;
  final isDigit = unit >= 0x30 && unit <= 0x39;
  if (!isLetter && !isDigit) return null;
  return isLetter && shift ? unit - 0x20 : unit;
}

/// [character] with every control character removed: those are keys, not
/// text, and the host has no keysym for them.
String printableText(String? character) {
  if (character == null || character.isEmpty) return '';
  return String.fromCharCodes(
    character.runes.where((rune) => rune >= 0x20 && rune != 0x7f),
  );
}
