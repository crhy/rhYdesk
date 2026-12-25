import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import 'controller.dart';
import 'dialogs.dart';
import 'native/api.dart';
import 'widgets.dart';

/// The Computers list (design 01): "What can I connect to?". Pinned first,
/// then alphabetical; status in words; rename, pin, forget, connect. The
/// list order comes from the directory; nothing is re-sorted in Dart.
class ComputersTab extends StatefulWidget {
  const ComputersTab({super.key, required this.controller});

  final Controller controller;

  @override
  State<ComputersTab> createState() => _ComputersTabState();
}

class _ComputersTabState extends State<ComputersTab> {
  late final TextEditingController _search = TextEditingController(
    text: widget.controller.query,
  );
  final FocusNode _searchFocus = FocusNode();
  final FocusNode _tabFocus = FocusNode();
  bool _wasRenaming = false;

  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onController);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onController);
    _search.dispose();
    _searchFocus.dispose();
    _tabFocus.dispose();
    super.dispose();
  }

  // The inline rename editor holds the primary focus while open. When it
  // closes, that focus is released with the editor and lands on the enclosing
  // scope, which sits above this tab's CallbackShortcuts and would strand F2
  // and Ctrl+F. Hand the focus back to the tab so its shortcuts keep working.
  void _onController() {
    final renaming = widget.controller.renamingDeviceId != null;
    if (_wasRenaming && !renaming) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _tabFocus.requestFocus();
      });
    }
    _wasRenaming = renaming;
  }

  void _connect(ComputerRow row) =>
      widget.controller.connectComputer(row.alias);

  void _renameSelected() {
    final selected = widget.controller.selectedDeviceId;
    if (selected == null) {
      widget.controller.notice('Select a computer first.');
      return;
    }
    widget.controller.startRename(selected);
  }

  void _onMenu(String value, ComputerRow row) {
    final controller = widget.controller;
    switch (value) {
      case 'details':
        _showDetails(context, row);
      case 'pin':
        controller.togglePin(row.deviceId, !row.pinned);
      case 'rename':
        controller.startRename(row.deviceId);
      case 'forget':
        controller.forget(row.deviceId);
    }
  }

  void _showDetails(BuildContext context, ComputerRow row) {
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(row.alias),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text('Advertised name: ${row.advertisedName}'),
            Text('Platform: ${row.platform}'),
            Text('Device ID: ${row.deviceId}'),
            Text('Fingerprint: ${row.fingerprint}'),
            if (row.routes.isNotEmpty) Text('Routes: ${row.routes.join(', ')}'),
          ],
        ),
        actions: [
          FilledButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Close'),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    return CallbackShortcuts(
      bindings: {
        const SingleActivator(LogicalKeyboardKey.keyF, control: true): () =>
            _searchFocus.requestFocus(),
        const SingleActivator(LogicalKeyboardKey.f2): _renameSelected,
      },
      child: Focus(
        focusNode: _tabFocus,
        autofocus: true,
        child: Column(
          children: [
            Padding(
              padding: const EdgeInsets.all(16),
              child: Row(
                children: [
                  const Expanded(
                    child: SectionHeading(
                      text: 'Computers',
                      subtitle: 'What can I connect to?',
                    ),
                  ),
                  SizedBox(
                    width: 220,
                    child: TextField(
                      controller: _search,
                      focusNode: _searchFocus,
                      decoration: const InputDecoration(
                        prefixIcon: Icon(Icons.search),
                        hintText: 'Search (Ctrl+F)',
                        isDense: true,
                      ),
                      onChanged: controller.search,
                    ),
                  ),
                  if (controller.computers.isNotEmpty &&
                      MediaQuery.sizeOf(context).width >= 900) ...[
                    const SizedBox(width: 16),
                    FilledButton.icon(
                      onPressed: () => showAddDialog(context, controller),
                      icon: const Icon(Icons.add),
                      label: const Text('Add computer'),
                    ),
                  ],
                ],
              ),
            ),
            const Divider(height: 1),
            Expanded(
              child: controller.computers.isEmpty
                  ? _emptyState(context)
                  : _directory(context),
            ),
          ],
        ),
      ),
    );
  }

  /// The empty state (rd45): the connection art scaled down, the direction
  /// line, and one clear action - Add computer.
  Widget _emptyState(BuildContext context) {
    return Center(
      child: SingleChildScrollView(child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          const BrandConnectionArt(height: 120),
          const SizedBox(height: 16),
          const Text(
            'No computers yet.',
            style: TextStyle(fontSize: 18, fontWeight: FontWeight.w600),
          ),
          const SizedBox(height: 4),
          Text(
            'Add one with Ctrl+N, or scan its QR code.',
            style: Theme.of(context).textTheme.bodyMedium,
          ),
          const SizedBox(height: 16),
          FilledButton.icon(
            onPressed: () => showAddDialog(context, widget.controller),
            icon: const Icon(Icons.add),
            label: const Text('Add computer'),
          ),
        ],
      )),
    );
  }

  Widget _directory(BuildContext context) {
    final width = MediaQuery.sizeOf(context).width;
    final scale = MediaQuery.textScalerOf(context).scale(14) / 14;
    final rows = widget.controller.computers;
    return LayoutBuilder(
      builder: (context, constraints) {
        final available = constraints.maxWidth - 32;
        final columns = width >= 1360 && available >= 920 * scale
            ? 3
            : width >= 900 && available >= 620 * scale
            ? 2
            : 1;
        final compact = columns == 1 && available >= 530 * scale;
        return ListView.separated(
          padding: const EdgeInsets.all(16),
          itemCount: (rows.length + columns - 1) ~/ columns,
          separatorBuilder: (_, _) => const SizedBox(height: 12),
          itemBuilder: (context, line) {
            final start = line * columns;
            return Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                for (var col = 0; col < columns; col++) ...[
                  if (col > 0) const SizedBox(width: 12),
                  Expanded(
                    child: start + col < rows.length
                        ? _row(context, rows[start + col], compact)
                        : const SizedBox.shrink(),
                  ),
                ],
              ],
            );
          },
        );
      },
    );
  }

  Widget _row(BuildContext context, ComputerRow row, bool compact) {
    final controller = widget.controller;
    final renaming = controller.renamingDeviceId == row.deviceId;
    final selected = controller.selectedDeviceId == row.deviceId;
    final accent = Theme.of(context).colorScheme.primary;
    final identity = Row(
      children: [
        DeviceArtwork(
          platform: row.platform,
          system: row.system,
          width: compact ? 48 : 86,
        ),
        const SizedBox(width: 12),
        Expanded(
          child: renaming
              ? _RenameField(
                  initial: row.alias,
                  onCommit: controller.commitRename,
                  onCancel: controller.cancelRename,
                )
              : _nameColumn(row, compact),
        ),
        if (!compact && !renaming)
          IconButton(
            tooltip: 'Rename',
            icon: const Icon(Icons.edit_outlined, size: 18),
            onPressed: () => controller.startRename(row.deviceId),
          ),
      ],
    );
    final actions = Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        FilledButton(
          onPressed: () {
            controller.select(row.deviceId);
            _connect(row);
          },
          child: const Text('Connect'),
        ),
        PopupMenuButton<String>(
          tooltip: 'Menu',
          icon: const Icon(Icons.more_vert),
          onSelected: (value) => _onMenu(value, row),
          itemBuilder: (context) => [
            const PopupMenuItem(value: 'details', child: Text('Details')),
            PopupMenuItem(
              value: 'pin',
              child: Text(row.pinned ? 'Unpin' : 'Pin'),
            ),
            const PopupMenuItem(value: 'rename', child: Text('Rename')),
            const PopupMenuItem(value: 'forget', child: Text('Forget')),
          ],
        ),
      ],
    );
    final status = StatusChip(status: row.status);
    return Container(
      decoration: BoxDecoration(
        color: Theme.of(context).cardColor,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(
          color: selected
              ? accent.withValues(alpha: 0.55)
              : Theme.of(context).dividerColor,
        ),
      ),
      child: InkWell(
        borderRadius: BorderRadius.circular(14),
        onTap: () => controller.select(row.deviceId),
        onDoubleTap: () {
          controller.select(row.deviceId);
          _connect(row);
        },
        child: Padding(
          padding: const EdgeInsets.all(12),
          child: compact
              ? Row(
                  children: [
                    Expanded(child: identity),
                    const SizedBox(width: 8),
                    status,
                    const SizedBox(width: 12),
                    actions,
                  ],
                )
              : Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    identity,
                    const SizedBox(height: 10),
                    Text(
                      controller.describeContact(row),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: Theme.of(context).textTheme.bodySmall,
                    ),
                    const Divider(height: 20),
                    Wrap(
                      alignment: WrapAlignment.spaceBetween,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      runSpacing: 8,
                      children: [status, actions],
                    ),
                  ],
                ),
        ),
      ),
    );
  }

  Widget _nameColumn(ComputerRow row, bool compact) {
    final controller = widget.controller;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Flexible(
              child: Text(
                row.alias,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  fontSize: 18,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            if (compact && row.alias != row.advertisedName) ...[
              const SizedBox(width: 8),
              Flexible(
                child: Text(
                  row.advertisedName,
                  overflow: TextOverflow.ellipsis,
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ),
            ],
            if (row.pinned) ...[
              const SizedBox(width: 8),
              Icon(
                Icons.push_pin,
                size: 14,
                color: Theme.of(context).colorScheme.primary,
              ),
            ],
          ],
        ),
        if (!compact && row.alias != row.advertisedName)
          Text(
            row.advertisedName,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: Theme.of(context).textTheme.bodySmall,
          ),
        const SizedBox(height: 2),
        Text(
          compact
              ? '${row.platform} · ${controller.describeContact(row)}'
              : row.platform,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }
}

/// The inline rename editor (design 01): the existing name is selected,
/// Enter saves locally, Escape cancels.
class _RenameField extends StatefulWidget {
  const _RenameField({
    required this.initial,
    required this.onCommit,
    required this.onCancel,
  });

  final String initial;
  final ValueChanged<String> onCommit;
  final VoidCallback onCancel;

  @override
  State<_RenameField> createState() => _RenameFieldState();
}

class _RenameFieldState extends State<_RenameField> {
  late final TextEditingController _controller =
      TextEditingController(text: widget.initial)
        ..selection = TextSelection(
          baseOffset: 0,
          extentOffset: widget.initial.length,
        );

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Focus(
      onKeyEvent: (node, event) {
        if (event is KeyDownEvent &&
            event.logicalKey == LogicalKeyboardKey.escape) {
          widget.onCancel();
          return KeyEventResult.handled;
        }
        return KeyEventResult.ignored;
      },
      child: TextField(
        controller: _controller,
        autofocus: true,
        decoration: const InputDecoration(isDense: true, labelText: 'Name'),
        onSubmitted: widget.onCommit,
      ),
    );
  }
}
