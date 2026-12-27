import 'dart:convert';

import 'package:camera/camera.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'qr_plane_decoder.dart';

/// The scanner's camera resolution. Task rq1 step 4: 1920x1080. The read
/// table measured the long mesh code reading at 0.2-0.3 of a 1080p frame and
/// surviving tilt and glare that the old 720p frame could not; `high` (1280x720)
/// was the issue #19 fix, `veryHighResolution` is what the table says the
/// phone actually needs.
const kScannerResolution = ResolutionPreset.veryHigh;

/// The camera scanner (task rd27, issue #3; FOSS rework rd43): point the
/// camera at the computer's QR code. The frames are decoded in pure Dart
/// (zxing2, on the camera's Y plane — see qr_plane_decoder.dart); no Google
/// Play services, nothing proprietary in the chain. The decoded text is
/// handed to [onScan] and never logged or stored here; the bounded,
/// versioned parse and the secret proof happen in the Rust bridge
/// (`resolve_invitation`). A camera error is answered in place by the denial
/// recovery, which offers the way around it.
///
/// The camera permission is requested at scan time (the camera plugin asks
/// when the controller initializes); while the system prompt is up, and
/// whenever the camera is not live, the screen carries the plain explanation
/// of what the camera is for.
class QrScanner extends StatefulWidget {
  const QrScanner({
    super.key,
    required this.onScan,
    required this.onManual,
    this.recipient,
    required this.onOpenSettings,
    required this.onClose,
  });

  /// The decoded QR text, once per detection.
  final void Function(String rawValue) onScan;

  /// Skip the camera and enter the invitation by hand.
  final VoidCallback onManual;
  final String? recipient;

  /// Open this app's system settings page.
  final VoidCallback onOpenSettings;

  /// Leave the scanner and return to the home screen.
  final VoidCallback onClose;

  @override
  State<QrScanner> createState() => _QrScannerState();

  // A scanned code is a rhYdesk code when it carries one of the three text
  // prefixes, or is a raw payload: a version byte followed by at least the
  // canonical fields and the signature (task rn2 item 6). Every version byte
  // up to 20 passes - versions this app cannot read (a newer rhYdesk's code,
  // or the version-4 codes the 24 December test release cannot read) reach the
  // bridge, which answers "This rhYdesk is too old, please update" instead of
  // the scanner's "That is not a rhYdesk code". Printable ASCII (URLs, WiFi
  // codes) starts above 20, so it stays the scanner's denial.
  static bool isRhYdeskCode(String text) {
    if (text.startsWith('RHYD1:') ||
        text.startsWith('RHYD1P:') ||
        text.startsWith('RHYDW1:')) {
      return true;
    }
    if (text.length < 100) return false;
    final first = text.codeUnitAt(0);
    return first >= 1 && first <= 20;
  }

  // The version-4 invite scans as raw bytes; the Rust bridge takes text, so
  // the bytes are wrapped into the RHYD1: text form (unpadded base64, as the
  // encoder writes). Text codes pass through unchanged.
  static String wrapScanned(String text) {
    if (text.startsWith('RHYD1:') ||
        text.startsWith('RHYD1P:') ||
        text.startsWith('RHYDW1:')) {
      return text;
    }
    final encoded = base64Url.encode(text.codeUnits.map((c) => c & 0xff).toList());
    final end = encoded.endsWith('=')
        ? encoded.length - encoded.lastIndexOf('=')
        : 0;
    return 'RHYD1:${encoded.substring(0, encoded.length - end)}';
  }
}

enum _ScannerPhase {
  /// The camera is being set up; the system permission prompt may be up.
  starting,

  /// The preview is live and frames are being decoded.
  live,

  /// The permission was refused.
  denied,

  /// No camera could be started for any other reason.
  noCamera,
}

/// The scanner's duplicate filter, extracted from the frame handler so the
/// rule is testable on its own (issue #21, finding 4): a code that stays in
/// view fires exactly once, then stays quiet until it re-arms. It re-arms
/// after sustained absence (the code left the view), when a different code
/// arrives, or on an explicit [rearm] — the scanner's Retry. The decoded
/// text is only passed through; it is never logged or stored here.
class ScanGate {
  /// Consecutive undecodable frames that count as the code having left the
  /// view: at the scanner's five decodes per second, one second of absence.
  static const int rearmAfterAbsentFrames = 5;

  String? _seen;
  int _absentFrames = 0;

  /// Feed the decode result of one throttled frame — [null] when nothing
  /// was decodable. Returns the text to emit, or null to stay quiet.
  String? feed(String? text) {
    if (text == null) {
      // A missed frame does not re-arm; only sustained absence does, so a
      // code that stays in view stays quiet (issue #21, finding 4).
      if (_seen != null && ++_absentFrames >= rearmAfterAbsentFrames) {
        _seen = null;
        _absentFrames = 0;
      }
      return null;
    }
    _absentFrames = 0;
    if (text == _seen) return null;
    _seen = text;
    return text;
  }

  /// Re-arm the gate: the next detection fires again, even if it is the
  /// same code. The scanner's Retry calls this.
  void rearm() {
    _seen = null;
    _absentFrames = 0;
  }
}

class _QrScannerState extends State<QrScanner> with WidgetsBindingObserver {
  static const MethodChannel _settings = MethodChannel('rhydesk/permissions');

  CameraController? _camera;
  _ScannerPhase _phase = _ScannerPhase.starting;

  // True while an acquisition is running, so a second start (a fast Retry,
  // or a resume) never races the first into two cameras (issue #21, finding 5).
  bool _starting = false;

  // Decode throttling and duplicate suppression (the old scanner's
  // DetectionSpeed.noDuplicates, in pure Dart): at most one decode every
  // 200 ms (~5/s), and the same code that stays in view fires once.
  final Stopwatch _throttle = Stopwatch()..start();
  final ScanGate _gate = ScanGate();

  // Task rq1 step 5: the scanner says what it is doing. While live and no
  // code has been read, it shows it is looking; after eight seconds without
  // a decode it names the way to fix it. A code that is not a rhYdesk code
  // is named as such. The camera-free way in is always on screen.
  final Stopwatch _liveStarted = Stopwatch();
  bool _everDecoded = false;
  bool _showHint = false;
  bool _wrongCode = false;
  bool _torchOn = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _start();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _throttle.stop();
    final camera = _camera;
    _camera = null;
    if (camera != null) {
      camera.dispose();
    }
    super.dispose();
  }

  // The OS does not share the camera with a backgrounded app: release it
  // while away and take it up again on resume, so the two never fight over
  // it (issue #21, finding 5). A camera that is still coming up, or a
  // recovery card on screen, is left alone — Resume only re-acquires a
  // scanner that was live and has since been released.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.paused) {
      final camera = _camera;
      if (camera == null) return;
      _camera = null;
      camera.dispose();
      if (mounted) setState(() => _phase = _ScannerPhase.starting);
      return;
    }
    if (state == AppLifecycleState.resumed &&
        _camera == null &&
        !_starting &&
        _phase == _ScannerPhase.starting) {
      _start();
    }
  }

  // Try the camera: list the cameras, initialize the back one (the plugin
  // asks for the camera permission here, at scan time) and stream its Y
  // plane through the pure-Dart decoder. Any failure lands on the recovery
  // card, which names the way around it.
  Future<void> _start() async {
    if (_starting) return;
    _starting = true;
    // A controller that initialized but was never claimed — a stream that
    // failed to start, or a widget torn down mid-start — is disposed here,
    // so a failed acquisition never leaks a camera (issue #21, finding 5).
    CameraController? controller;
    try {
      if (mounted) setState(() => _phase = _ScannerPhase.starting);
      final cameras = await availableCameras();
      if (!mounted) return;
      if (cameras.isEmpty) {
        setState(() => _phase = _ScannerPhase.noCamera);
        return;
      }
      final back = cameras.firstWhere(
        (camera) => camera.lensDirection == CameraLensDirection.back,
        orElse: () => cameras.first,
      );
      controller = CameraController(
        back,
        kScannerResolution,
        enableAudio: false,
      );
      await controller.initialize();
      if (!mounted) return;
      // Continuous autofocus (task rq1 step 4): a phone camera at a near
      // screen refocuses as the user moves; a locked focus blurs the code.
      // Best-effort: a camera without autofocus (or no platform at all, as
      // in a widget test) simply keeps its focus.
      try {
        await controller.setFocusMode(FocusMode.auto);
      } catch (_) {
        // Ignore: autofocus is best-effort.
      }
      await controller.startImageStream(_onCameraImage);
      _camera = controller;
      controller = null;
      // A fresh acquisition is a fresh detection: the same code in view
      // fires again rather than staying suppressed by the last session.
      _gate.rearm();
      _throttle
        ..reset()
        ..start();
      _everDecoded = false;
      _showHint = false;
      _wrongCode = false;
      _liveStarted
        ..reset()
        ..start();
      setState(() => _phase = _ScannerPhase.live);
    } on CameraException catch (error) {
      if (!mounted) return;
      setState(() => _phase = error.code == 'CameraAccessDenied'
          ? _ScannerPhase.denied
          : _ScannerPhase.noCamera);
    } catch (_) {
      // No platform (a widget test has none), or any other setup failure:
      // the recovery card answers with the way around it.
      if (mounted) setState(() => _phase = _ScannerPhase.denied);
    } finally {
      _starting = false;
      final unclaimed = controller;
      controller = null;
      if (unclaimed != null) {
        await unclaimed.dispose();
      }
    }
  }

  // One camera frame: throttled, decoded on the Y plane only. Nothing is
  // logged, stored or sent except the decoded text itself, once. A raw
  // version-4 invite (scanned as bytes) is wrapped back into the RHYD1: text
  // form the Rust bridge takes; a code that is not a rhYdesk code is named
  // as such instead of being handed on.
  void _onCameraImage(CameraImage image) {
    if (_phase != _ScannerPhase.live) return;
    if (_throttle.elapsedMilliseconds < 200) return;
    _throttle
      ..reset()
      ..start();
    final plane = image.planes.first;
    final text = decodeQrFromPlane(
      plane.bytes,
      image.width,
      image.height,
      plane.bytesPerRow,
    );
    if (text == null) {
      if (!_everDecoded && !_showHint &&
          _liveStarted.elapsedMilliseconds >= 8000) {
        setState(() => _showHint = true);
      }
      return;
    }
    if (!QrScanner.isRhYdeskCode(text)) {
      if (!_wrongCode) setState(() => _wrongCode = true);
      return;
    }
    _everDecoded = true;
    final emit = _gate.feed(QrScanner.wrapScanned(text));
    if (emit != null) widget.onScan(emit);
  }

  // The torch (task rq1 step 4): the flashlight lights a dim room so the
  // screen code reads without glare. Best-effort: a camera without a torch
  // simply keeps the button dark.
  Future<void> _toggleTorch() async {
    final camera = _camera;
    if (camera == null) return;
    final next = !_torchOn;
    try {
      await camera.setFlashMode(next ? FlashMode.torch : FlashMode.off);
      if (mounted) setState(() => _torchOn = next);
    } on CameraException {
      // Ignore: the torch is best-effort.
    }
  }

  // Try the camera again: tear down whatever is left, then start. A refusal
  // simply answers with the recovery card again; the system prompt appears
  // whenever the permission can still be asked.
  Future<void> _retry() async {
    final camera = _camera;
    _camera = null;
    if (camera != null) {
      await camera.dispose();
    }
    await _start();
  }

  void _openSettings() =>
      _settings.invokeMethod<void>('openSettings').catchError((Object error) {});

  @override
  Widget build(BuildContext context) {
    switch (_phase) {
      case _ScannerPhase.live:
        return ColoredBox(
          color: Colors.black,
          child: Stack(
            children: [
              // The preview keeps its own aspect (the plugin's CameraPreview
              // does that); the black around it is the scanner's backdrop.
              // Pinch to zoom (task rq1 step 4): the gesture drives the
              // camera's zoom level, so a code too small to read can be
              // brought close without moving the phone.
              InteractiveViewer(
                maxScale: 4,
                onInteractionUpdate: (details) {
                  final camera = _camera;
                  if (camera != null) {
                    camera.setZoomLevel(details.scale.clamp(1.0, 4.0));
                  }
                },
                child: Center(child: CameraPreview(_camera!)),
              ),
              // The guidance, the looking indicator and the one way out,
              // above the live preview.
              SafeArea(
                child: Padding(
                  padding: const EdgeInsets.all(16),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Row(
                        children: [
                          Expanded(
                            child: Text(
                              widget.recipient == null ? 'Point the camera at the computer’s QR code'
                                  : 'Scan the host’s Quick Share QR to send it to ${widget.recipient}',

                              style: TextStyle(
                                color: Colors.white,
                                fontSize: 16,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                          ),
                          IconButton(
                            onPressed: _toggleTorch,
                            icon: Icon(
                              _torchOn ? Icons.flashlight_on : Icons.flashlight_off,
                              color: Colors.white,
                            ),
                            tooltip: 'Torch',
                          ),
                          IconButton(
                            onPressed: widget.onClose,
                            icon: const Icon(Icons.close, color: Colors.white),
                            tooltip: 'Close',
                          ),
                        ],
                      ),
                      if (!_everDecoded) ...[
                        const SizedBox(height: 8),
                        Row(
                          children: [
                            // A steady dot, not a spinner: the text carries
                            // the message, and an endlessly animating widget
                            // would keep the frame clock busy for the whole
                            // scan.
                            Container(
                              width: 10,
                              height: 10,
                              decoration: const BoxDecoration(
                                color: Colors.white70,
                                shape: BoxShape.circle,
                              ),
                            ),
                            const SizedBox(width: 8),
                            Text(
                              _showHint
                                  ? 'Move closer. Make the code bigger on the computer.'
                                  : 'Looking for a code…',
                              style: const TextStyle(
                                color: Colors.white70,
                                fontSize: 14,
                              ),
                            ),
                          ],
                        ),
                      ],
                      if (_wrongCode) ...[
                        const SizedBox(height: 8),
                        const Text(
                          'That is not a rhYdesk code.',
                          style: TextStyle(color: Colors.redAccent, fontSize: 14),
                        ),
                      ],
                    ],
                  ),
                ),
              ),
              // The camera-free way in is always on screen (task rq1 step 5):
              // typing the twelve words never depends on the camera.
              SafeArea(
                child: Align(
                  alignment: Alignment.bottomCenter,
                  child: Padding(
                    padding: const EdgeInsets.all(16),
                    child: TextButton(
                      onPressed: widget.onManual,
                      child: const Text(
                        'Enter the twelve words by hand',
                        style: TextStyle(color: Colors.white),
                      ),
                    ),
                  ),
                ),
              ),
            ],
          ),
        );
      case _ScannerPhase.denied:
      case _ScannerPhase.noCamera:
        return ScannerDeniedCard(
          denied: _phase == _ScannerPhase.denied,
          onRetry: _retry,
          onManual: widget.onManual,
          recipient: widget.recipient,
          onOpenSettings: _openSettings,
          onClose: widget.onClose,
        );
      case _ScannerPhase.starting:
        // While the camera comes up — and behind the system permission
        // prompt — the plain explanation is what the user reads.
        return ColoredBox(
          color: Colors.black,
          child: SafeArea(
            child: Center(
              child: Padding(
                padding: EdgeInsets.all(32),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(
                      'Point the camera at the computer’s QR code',
                      style: TextStyle(
                        color: Colors.white,
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                      ),
                      textAlign: TextAlign.center,
                    ),
                    SizedBox(height: 8),
                    Text(
                      widget.recipient == null ? 'rhYdesk uses the camera only to scan the computer’s '
                      'QR code. Nothing is recorded, stored or sent.'
                      : 'Only the Quick Share invitation will be sent to ${widget.recipient}. The host still has to approve.',
                      style: TextStyle(color: Colors.white70, fontSize: 14),
                      textAlign: TextAlign.center,
                    ),
                  ],
                ),
              ),
            ),
          ),
        );
    }
  }
}

/// The camera denial recovery (task rd27): what the camera is for, how to
/// enable it, and the way around it. Returned in place of the preview when the
/// permission is refused or no camera is usable; every button names the next
/// action. Extracted so the recovery is testable without a camera.
class ScannerDeniedCard extends StatelessWidget {
  const ScannerDeniedCard({
    super.key,
    required this.onRetry,
    required this.onManual,
    this.recipient,
    required this.onOpenSettings,
    required this.onClose,
    this.denied = true,
  });

  /// Try the camera again (the system prompt appears when it can).
  final VoidCallback onRetry;

  /// Skip the camera and enter the invitation by hand.
  final VoidCallback onManual;
  final String? recipient;

  /// Open this app's system settings page.
  final VoidCallback onOpenSettings;

  /// Return to the home screen.
  final VoidCallback onClose;

  /// True when the permission was refused, false when no camera exists.
  final bool denied;

  @override
  Widget build(BuildContext context) {
    return ColoredBox(
      color: Theme.of(context).scaffoldBackgroundColor,
      child: SafeArea(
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
                      Text(
                        denied
                            ? 'The camera is turned off'
                            : 'No camera is available',
                        style: const TextStyle(
                            fontSize: 20, fontWeight: FontWeight.w600),
                      ),
                      const SizedBox(height: 8),
                      Text(
                        recipient == null ? 'rhYdesk uses the camera only to scan the computer’s '
                        'QR code. Nothing is recorded, stored or sent.'
                        : 'Enable the camera to send a Quick Share invitation to $recipient.',
                        style: Theme.of(context).textTheme.bodyMedium,
                      ),
                      if (denied) ...[
                        const SizedBox(height: 8),
                        Text(
                          recipient != null ? 'Turn the camera on in Settings and try again.' : 'Turn the camera on for rhYdesk in Settings, then '
                          'try again. Or skip the camera and enter the '
                          'invitation by hand.',
                          style: Theme.of(context).textTheme.bodySmall,
                        ),
                      ],
                      const SizedBox(height: 20),
                      Wrap(
                        spacing: 8,
                        runSpacing: 8,
                        children: [
                          FilledButton(
                            onPressed: onRetry,
                            child: const Text('Try again'),
                          ),
                          if (recipient == null) OutlinedButton(
                            onPressed: onManual,
                            child: const Text('Enter 12 words'),
                          ),
                          if (denied)
                            OutlinedButton(
                              onPressed: onOpenSettings,
                              child: const Text('Open settings'),
                            ),
                          TextButton(
                            onPressed: onClose,
                            child: const Text('Back'),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}