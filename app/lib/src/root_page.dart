import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import 'access_tab.dart';
import 'computers_tab.dart';
import 'controller.dart';
import 'dialogs.dart';
import 'first_run_page.dart';
import 'native/api.dart';
import 'theme.dart';

/// The window: first run, or the two independent lists with the navigation
/// rail, the details column above 1360 px, and the bottom strip that always
/// identifies this machine (design 01). Two columns above 900 px, one below.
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
      child: Scaffold(
        bottomNavigationBar: _BottomStrip(controller: controller),
        body: LayoutBuilder(
          builder: (context, constraints) {
            final width = constraints.maxWidth;
            if (width >= 900) {
              return Row(
                children: [
                  NavigationRail(
                    selectedIndex: controller.accessTab ? 1 : 0,
                    onDestinationSelected: (index) =>
                        controller.showAccessTab(index == 1),
                    destinations: const [
                      NavigationRailDestination(
                        icon: Icon(Icons.computer),
                        label: Text('Computers'),
                      ),
                      NavigationRailDestination(
                        icon: Icon(Icons.people_outline),
                        label: Text('Access'),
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
                  child: SegmentedButton<bool>(
                    segments: const [
                      ButtonSegment(value: false, label: Text('Computers')),
                      ButtonSegment(value: true, label: Text('Access')),
                    ],
                    selected: {controller.accessTab},
                    onSelectionChanged: (values) =>
                        controller.showAccessTab(values.first),
                  ),
                ),
                const Divider(height: 1),
                Expanded(child: _content(controller)),
              ],
            );
          },
        ),
      ),
    );
  }

  Widget _content(Controller controller) => controller.accessTab
      ? AccessTab(controller: controller)
      : ComputersTab(controller: controller);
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
        border: Border(top: BorderSide(color: kPrimary.withValues(alpha: 0.35))),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      child: Row(
        children: [
          Flexible(
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Flexible(
                  child: Text(
                    machine.displayName,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                        fontSize: 14, fontWeight: FontWeight.w600),
                  ),
                ),
                const SizedBox(width: 8),
                Flexible(
                  child: Text(
                    machine.fingerprint,
                    overflow: TextOverflow.ellipsis,
                    style: Theme.of(context).textTheme.bodySmall,
                  ),
                ),
                const SizedBox(width: 8),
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
            onPressed: () => showShareDialog(
              context,
              controller,
              title: 'Show QR code',
            ),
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
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Card(
          margin: EdgeInsets.zero,
          child: Padding(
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
    return Column(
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
      ],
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