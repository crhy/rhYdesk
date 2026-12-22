import 'package:camera/camera.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'qr_plane_decoder.dart';

/// The scanner's camera resolution. The host's share QR is a dense
/// version-11 grid shown about 200 px tall: at `medium` (720x480 on most
/// phones) it only decoded when it filled 70 % of the frame, i.e. never from
/// a normal distance (issue #19). `high` (1280x720) reads it from 30 %.
const kScannerResolution = ResolutionPreset.high;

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
      await controller.startImageStream(_onCameraImage);
      _camera = controller;
      controller = null;
      // A fresh acquisition is a fresh detection: the same code in view
      // fires again rather than staying suppressed by the last session.
      _gate.rearm();
      _throttle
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
  // logged, stored or sent except the decoded text itself, once.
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
    final emit = _gate.feed(text);
    if (emit != null) widget.onScan(emit);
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
              Center(child: CameraPreview(_camera!)),
              // The guidance and the one way out, above the live preview.
              SafeArea(
                child: Padding(
                  padding: const EdgeInsets.all(16),
                  child: Row(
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
                        onPressed: widget.onClose,
                        icon: const Icon(Icons.close, color: Colors.white),
                        tooltip: 'Close',
                      ),
                    ],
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