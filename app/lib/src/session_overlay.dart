import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'native/session.dart';

/// The in-app session screen (task rd26, extended by rd28): the single flow
/// shared by Linux and Android — Connecting -> Waiting for host approval ->
/// Viewing, plus Reconnecting and `Ended: <reason>` — with a toolbar (fit,
/// actual size, fullscreen, keyboard, Disconnect), a view-only banner, touch
/// gestures (drag moves the pointer, tap clicks, long-press right-clicks), an
/// on-screen keyboard panel and actionable plain-language errors. It covers
/// the window while a session is live; the CLI viewer stays for the two-VM
/// gate only. Input flows only while the host granted control (design 06).
class SessionOverlay extends StatelessWidget {
  const SessionOverlay({
    super.key,
    required this.controller,
    this.onExchangeQr,
  });

  final Controller controller;

  /// "Exchange fresh QR" (task rd28): the ended-session card's way to pair
  /// again — the phone opens its camera scanner, the desktop its add dialog.
  /// Null hides the action where it does not apply.
  final VoidCallback? onExchangeQr;

  @override
  Widget build(BuildContext context) {
    final session = controller.session;
    if (session == null || session.phase == SessionPhase.idle) {
      return const SizedBox.shrink();
    }
    if (session.phase == SessionPhase.failed) {
      return _EndedCard(
        controller: controller,
        session: session,
        onExchangeQr: onExchangeQr,
      );
    }
    if (session.phase == SessionPhase.viewing) {
      return _ViewingScreen(controller: controller, session: session);
    }
    return _ProgressCard(controller: controller, session: session);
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

/// The Viewing screen (task rd26, rd28): the frame fills the window, the top
/// bar names the peer and carries the toolbar — fit, actual size, fullscreen,
/// keyboard — and the one Disconnect; a view-only banner sits below the bar
/// when the host granted no control.
class _ViewingScreen extends StatefulWidget {
  const _ViewingScreen({required this.controller, required this.session});

  final Controller controller;
  final SessionState session;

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

/// How long the "how to leave full screen" hint stays up after entering it.
const Duration fullscreenHintDuration = Duration(seconds: 3);

class _ViewingScreenState extends State<_ViewingScreen> {
  bool _actualSize = false;
  bool _fullscreen = false;
  bool _keyboardOpen = false;
  bool _hint = false;
  Timer? _hintTimer;

  void _setFullscreen(bool on) {
    if (on == _fullscreen) return;
    setState(() {
      _fullscreen = on;
      _hint = on;
    });
    _hintTimer?.cancel();
    if (on) {
      _hintTimer = Timer(fullscreenHintDuration, () {
        if (mounted) setState(() => _hint = false);
      });
    }
    setWindowFullscreen(on);
  }

  @override
  void dispose() {
    _hintTimer?.cancel();
    // A session that ends in full screen gives the window back.
    if (_fullscreen) setWindowFullscreen(false);
    super.dispose();
  }

  // F11 toggles full screen here and never reaches the host: the frame area
  // lets it bubble up instead of forwarding it.
  KeyEventResult _shortcut(FocusNode node, KeyEvent event) {
    if (event is KeyDownEvent && event.logicalKey == LogicalKeyboardKey.f11) {
      _setFullscreen(!_fullscreen);
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    final session = widget.session;
    final frame = controller.sessionFrame;
    final name = session.alias ?? controller.sessionTarget ?? 'the computer';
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
              Column(
                children: [
                  if (!_fullscreen)
                    _TopBar(
                      controller: controller,
                      name: name,
                      session: session,
                      actualSize: _actualSize,
                      onToggleFit: () =>
                          setState(() => _actualSize = !_actualSize),
                      onToggleFullscreen: () => _setFullscreen(true),
                      onToggleKeyboard: () =>
                          setState(() => _keyboardOpen = !_keyboardOpen),
                    ),
                  if (!session.control) const _ViewOnlyBanner(),
                  Expanded(
                    child: frame == null
                        ? const Center(
                            child: Text(
                              'Waiting for the first frame…',
                              style: TextStyle(color: Colors.white70),
                            ),
                          )
                        : _FrameArea(
                            controller: controller,
                            frame: frame,
                            control: session.control,
                            actualSize: _actualSize,
                          ),
                  ),
                  if (_keyboardOpen && session.control)
                    _KeyboardPanel(controller: controller),
                ],
              ),
              if (_fullscreen)
                Positioned(
                  top: 8,
                  right: 8,
                  child: IconButton(
                    onPressed: () => _setFullscreen(false),
                    icon: const Icon(
                      Icons.fullscreen_exit,
                      color: Colors.white,
                    ),
                    tooltip: 'Exit full screen',
                  ),
                ),
              if (_fullscreen && _hint)
                const Positioned(
                  top: 16,
                  left: 0,
                  right: 0,
                  child: IgnorePointer(child: Center(child: _FullscreenHint())),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The toast shown for a few seconds on entering full screen.
class _FullscreenHint extends StatelessWidget {
  const _FullscreenHint();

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
          'Full screen - press F11 or the button at the top right to exit',
          style: TextStyle(color: Colors.white),
        ),
      ),
    );
  }
}

class _TopBar extends StatelessWidget {
  const _TopBar({
    required this.controller,
    required this.name,
    required this.session,
    required this.actualSize,
    required this.onToggleFit,
    required this.onToggleFullscreen,
    required this.onToggleKeyboard,
  });

  final Controller controller;
  final String name;
  final SessionState session;
  final bool actualSize;
  final VoidCallback onToggleFit;
  final VoidCallback onToggleFullscreen;
  final VoidCallback onToggleKeyboard;

  @override
  Widget build(BuildContext context) {
    final granted = session.granted.join(', ');
    return Container(
      color: Colors.black87,
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
      child: Row(
        children: [
          const Icon(Icons.visibility, size: 16, color: Colors.white),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              session.control ? 'Viewing $name' : 'Viewing $name (view only)',
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                fontSize: 16,
                fontWeight: FontWeight.w600,
                color: Colors.white,
              ),
            ),
          ),
          if (granted.isNotEmpty) ...[
            // Flexible so a long scope list ellipsizes instead of pushing the
            // toolbar off the bar.
            Flexible(
              child: Text(
                granted,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: Colors.white70),
              ),
            ),
            const SizedBox(width: 8),
          ],
          IconButton(
            onPressed: onToggleFit,
            icon: Icon(
              actualSize ? Icons.fit_screen : Icons.crop_free,
              color: Colors.white,
            ),
            tooltip: actualSize ? 'Fit' : 'Actual size',
          ),
          IconButton(
            onPressed: onToggleFullscreen,
            icon: const Icon(Icons.fullscreen, color: Colors.white),
            tooltip: 'Full screen',
          ),
          IconButton(
            onPressed: onToggleKeyboard,
            icon: const Icon(Icons.keyboard, color: Colors.white),
            tooltip: 'Keyboard',
          ),
          FilledButton(
            onPressed: controller.disconnectSession,
            child: const Text('Disconnect'),
          ),
        ],
      ),
    );
  }
}

/// The view-only banner (task rd28): the host granted viewing but not
/// control, so the screen forwards nothing (design 06).
class _ViewOnlyBanner extends StatelessWidget {
  const _ViewOnlyBanner();

  @override
  Widget build(BuildContext context) {
    return Container(
      color: Colors.amber.shade800,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
      child: Row(
        children: [
          const Icon(Icons.info_outline, size: 16, color: Colors.black),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              'View only — the host did not grant control.',
              style: const TextStyle(
                color: Colors.black,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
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
  });

  final Controller controller;
  final FrameInfo frame;
  final bool control;
  final bool actualSize;

  @override
  State<_FrameArea> createState() => _FrameAreaState();
}

class _FrameAreaState extends State<_FrameArea> {
  // The session screen owns the keyboard, so it holds its own focus node and
  // takes focus when it appears: autofocus alone would not steal it from a
  // field focused behind the overlay, and a keystroke must reach the host.
  final FocusNode _focusNode = FocusNode(debugLabel: 'session-frame');

  /// The button bitmask of the last mouse event, to name what changed.
  int _lastButtons = 0;
  // Keys sent down as keysyms, by the key the user pressed, so the release
  // sends the same keysym even if a modifier changed in between.
  final Map<LogicalKeyboardKey, int> _keysDown = <LogicalKeyboardKey, int>{};

  // Touch gesture state (task rd28): a press that does not travel is a tap
  // (a click); a press that travels is a drag (pointer moves); a press held
  // past the delay is a long-press (a right-click).
  static const Duration _longPressDelay = Duration(milliseconds: 500);
  static const double _touchSlop = 18.0;

  Offset? _touchOrigin;
  bool _touchDragged = false;
  bool _longPressFired = false;
  Timer? _longPressTimer;

  @override
  void initState() {
    super.initState();
    _focusNode.requestFocus();
  }

  @override
  void dispose() {
    _longPressTimer?.cancel();
    _focusNode.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final frame = widget.frame;
    return LayoutBuilder(
      builder: (context, constraints) {
        return Listener(
          // Opaque so the whole frame surface captures pointer input even
          // before the first image finishes decoding; the letterbox margins
          // belong to the remote screen too.
          behavior: HitTestBehavior.opaque,
          // A mouse hover moves the pointer.
          onPointerHover: (event) {
            if (widget.control) _move(context, constraints, event.position);
          },
          onPointerMove: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchMove(context, constraints, event);
            } else if (widget.control) {
              _move(context, constraints, event.position);
            }
          },
          onPointerDown: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchDown(context, constraints, event);
            } else {
              _pointer(event);
            }
          },
          onPointerUp: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchUp();
            } else {
              _pointer(event);
            }
          },
          onPointerCancel: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchCancel();
            } else {
              _pointer(event);
            }
          },
          onPointerSignal: (event) {
            if (widget.control && event is PointerScrollEvent) {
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
                  image: widget.controller.sessionPicture,
                  width: frame.width.toDouble(),
                  height: frame.height.toDouble(),
                  fit: widget.actualSize ? BoxFit.none : BoxFit.contain,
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
  void _pointer(PointerEvent event) {
    final previous = _lastButtons;
    _lastButtons = event.buttons;
    if (!widget.control) return;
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
    // F11 belongs to the viewer (full screen), never to the host.
    if (event.logicalKey == LogicalKeyboardKey.f11) {
      return KeyEventResult.ignored;
    }
    final keyboard = HardwareKeyboard.instance;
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
      if (keysym != null) {
        // A named key, a modifier, or a letter under Ctrl/Alt/Super: send the
        // key itself and never its character as well (Backspace's character is
        // 0x08, which the host cannot type).
        _keysDown[event.logicalKey] = keysym;
        widget.controller.sendKey(keysym: keysym, down: true);
        return KeyEventResult.handled;
      }
      final text = printableText(event.character);
      if (text.isNotEmpty) widget.controller.sendText(text: text);
      return KeyEventResult.handled;
    }
    if (event is KeyUpEvent) {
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
    // host pixel under the pointer is the one sent (task rd28).
    final host = hostPoint(
      actualSize: widget.actualSize,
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
  const _KeyboardPanel({required this.controller});

  final Controller controller;

  @override
  State<_KeyboardPanel> createState() => _KeyboardPanelState();
}

class _KeyboardPanelState extends State<_KeyboardPanel> {
  bool _shift = false;

  void _letter(String character) {
    widget.controller.sendText(
      text: _shift ? character.toUpperCase() : character,
    );
    if (_shift) setState(() => _shift = false);
  }

  void _tap(int keysym) {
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
                onPressed: () => widget.controller.sendText(text: ' '),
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
/// screen pixel, centred. Points outside the frame clamp to its edges.
Offset hostPoint({
  required bool actualSize,
  required int frameWidth,
  required int frameHeight,
  required double boxWidth,
  required double boxHeight,
  required Offset local,
}) {
  final scale = actualSize
      ? 1.0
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
