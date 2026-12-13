// nativ64 launcher — Material 3 front-end over the Python backend.
//
// The window is a single Material 3 scaffold: a NavigationBar on the left (the MD3
// navigation rail/drawer pattern) picks the page, and each page is a dense Surface
// Container surface. Page transitions use a spring curve so the content "settles" like
// Material 3's shared-axis transitions, not a hard cut.

import 'dart:async';

import 'package:flutter/material.dart';

import 'backend.dart';
import 'theme.dart';

class LauncherState {
  LauncherState._();
  static Map<String, dynamic> snapshot = <String, dynamic>{};
  static bool loaded = false;
  static String error = '';
  // The root installs this so pages (stateless) can run a backend action and refresh.
  static Future<void> Function(Future<String> Function() fn) runAction =
      (fn) async {
    await fn();
  };
}

class LauncherApp extends StatefulWidget {
  const LauncherApp({super.key});

  @override
  State<LauncherApp> createState() => _LauncherAppState();
}

class _LauncherAppState extends State<LauncherApp> {
  int _index = 0;
  late final Timer _timer;

  @override
  void initState() {
    super.initState();
    _poll();
    // Poll periodically so the UI reflects the backend's state (runs, prepare, settings)
    // without every action having to trigger a manual refresh.
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => _poll());
  }

  @override
  void dispose() {
    _timer.cancel();
    super.dispose();
  }

  /// Refresh the state and notify the UI. Called after an action and by the timer.
  Future<void> _poll({bool quiet = false}) async {
    try {
      final Map<String, dynamic> s = await Backend.readState();
      if (mounted) {
        setState(() {
          LauncherState.snapshot = s;
          LauncherState.loaded = true;
          LauncherState.error = '';
        });
      }
    } catch (e) {
      if (mounted) {
        setState(() => LauncherState.error = e.toString());
      }
    }
  }

  /// Run a backend action, then refresh the state.
  Future<void> _act(Future<String> Function() fn) async {
    LauncherState.runAction = _act;
    try {
      await fn();
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context)
          .showSnackBar(SnackBar(content: Text(e.toString())));
    }
    await _poll(quiet: true);
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'nativ64 launcher',
      debugShowCheckedModeBanner: false,
      theme: LauncherScheme.dark(),
      home: Scaffold(
        body: Row(
          children: <Widget>[
            NavigationBar(
              selectedIndex: _index,
              onDestinationSelected: (i) => setState(() => _index = i),
              destinations: const <Widget>[
                NavigationDestination(
                  icon: Icon(Icons.play_arrow_rounded),
                  selectedIcon: Icon(Icons.play_arrow_rounded),
                  label: 'Play',
                ),
                NavigationDestination(
                  icon: Icon(Icons.graphic_eq_rounded),
                  selectedIcon: Icon(Icons.graphic_eq_rounded),
                  label: 'Graphics',
                ),
                NavigationDestination(
                  icon: Icon(Icons.terminal_rounded),
                  selectedIcon: Icon(Icons.terminal_rounded),
                  label: 'Wrapper',
                ),
                NavigationDestination(
                  icon: Icon(Icons.tune_rounded),
                  selectedIcon: Icon(Icons.tune_rounded),
                  label: 'Settings',
                ),
                NavigationDestination(
                  icon: Icon(Icons.refresh_rounded),
                  selectedIcon: Icon(Icons.refresh_rounded),
                  label: 'Prepare',
                ),
                NavigationDestination(
                  icon: Icon(Icons.history_rounded),
                  selectedIcon: Icon(Icons.history_rounded),
                  label: 'History',
                ),
              ],
            ),
            Expanded(
              child: AnimatedSwitcher(
                duration: const Duration(milliseconds: 320),
                switchInCurve: Curves.elasticOut,
                switchOutCurve: Curves.easeInOut,
                child: _page(_index),
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _page(int index) {
    switch (index) {
      case 0:
        return const PlayPage();
      case 1:
        return const GraphicsPage();
      case 2:
        return const WrapperPage();
      case 3:
        return const SettingsPage();
      case 4:
        return const PreparePage();
      case 5:
        return const HistoryPage();
      default:
        return const Scaffold(body: Center(child: Text('—')));
    }
  }
}

// ---- shared helpers -------------------------------------------------------------------

Widget _statePill(String text, String state) {
  final Color bg;
  final Color fg;
  switch (state) {
    case 'running':
      bg = LauncherScheme.stateRunning;
      fg = LauncherScheme.onStateRunning;
      break;
    case 'busy':
      bg = LauncherScheme.stateBusy;
      fg = LauncherScheme.onStateBusy;
      break;
    default:
      bg = LauncherScheme.stateStopped;
      fg = LauncherScheme.onStateStopped;
  }
  return Container(
    padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 5),
    constraints: const BoxConstraints(minWidth: 64),
    decoration: BoxDecoration(
      color: bg,
      borderRadius: BorderRadius.circular(LauncherScheme.radiusFull),
    ),
    child: Text(
      text,
      style: const TextStyle(color: fg, fontWeight: w700, fontSize: 12),
    ),
  );
}

Widget _card(Widget child, {double padding = 16}) {
  return Card(
    child: Padding(
      padding: EdgeInsets.all(padding),
      child: child,
    ),
  );
}

Widget _sectionTitle(String text) => Text(
      text,
      style: const TextStyle(
        color: LauncherScheme.onSurfaceVariant,
        fontWeight: w600,
        fontSize: 12,
        letterSpacing: 0.6,
      ),
    );

Widget _headline(String text) => Text(
      text,
      style: const TextStyle(
        color: LauncherScheme.onSurface,
        fontWeight: w800,
        fontSize: 24,
        letterSpacing: -0.3,
      ),
    );

// ---- pages -----------------------------------------------------------------------------

class PlayPage extends StatelessWidget {
  const PlayPage({super.key});

  @override
  Widget build(BuildContext context) {
    final Map<String, dynamic> s = LauncherState.snapshot;
    final Map<String, dynamic> run = s['current_run'] as Map<String, dynamic>?;
    final bool running = run != null && run['running'] == true;

    return Scaffold(
      appBar: AppBar(title: const Text('Play')),
      body: ListView(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 40),
        children: <Widget>[
          Row(
            children: <Widget>[
              _statePill(running ? 'Running' : 'Stopped',
                  running ? 'running' : 'stopped'),
              const SizedBox(width: 12),
              Expanded(
                child: Text(
                  s['engine'] as String? ?? '—',
                  style: const TextStyle(
                      color: LauncherScheme.onSurfaceVariant,
                      fontSize: 13),
                ),
              ),
            ],
          ),
          const SizedBox(height: 16),
          _card(
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                _headline('Ready to play'),
                const SizedBox(height: 8),
                Text(
                  s['card_status'] as String? ?? '',
                  style: const TextStyle(
                      color: LauncherScheme.onSurfaceVariant, fontSize: 13),
                ),
                const SizedBox(height: 20),
                if (running)
                  Row(
                    children: <Widget>[
                      const Icon(Icons.stop_circle_outlined,
                          color: LauncherScheme.error),
                      const SizedBox(width: 8),
                      const Text('A run is in progress.',
                          style: TextStyle(color: LauncherScheme.onSurface)),
                    ],
                  )
                else
                  Row(
                    children: <Widget>[
                      FilledButton.icon(
                        onPressed: () => LauncherState.runAction(Backend.play),
                        icon: const Icon(Icons.play_arrow_rounded),
                        label: const Text('Play'),
                      ),
                      const SizedBox(width: 12),
                      OutlinedButton.icon(
                        onPressed: () => LauncherState.runAction(() => Backend.check()),
                        icon: const Icon(Icons.science_outlined),
                        label: const Text('Check'),
                      ),
                    ],
                  ),
              ],
            ),
          ),
          const SizedBox(height: 12),
          _card(
            const Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text('Game', style: TextStyle(fontWeight: w700)),
                SizedBox(height: 4),
                Text(
                  'Set game_dir in config.toml and reopen the launcher if the '
                  'folder is missing.',
                  style: TextStyle(color: LauncherScheme.onSurfaceVariant),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class GraphicsPage extends StatelessWidget {
  const GraphicsPage({super.key});

  @override
  Widget build(BuildContext context) {
    final Map<String, dynamic> s = LauncherState.snapshot;
    final List<dynamic> switches =
        (s['switches'] as List).where((w) => (w as Map)['page'] == 'graphics').toList();
    final Map<String, dynamic> vram =
        (s['vram'] as Map?) ?? <String, dynamic>{};

    return Scaffold(
      appBar: AppBar(title: const Text('Graphics')),
      body: ListView(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 40),
        children: <Widget>[
          _card(
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                _sectionTitle('VRAM estimate'),
                const SizedBox(height: 8),
                Text(
                  '${vram['estimate'] ?? '—'} GB' +
                      ((vram['available'] as num?) != null
                          ? ' of ${vram['available']} GB'
                          : ''),
                  style: const TextStyle(
                      color: LauncherScheme.onSurface,
                      fontSize: 20,
                      fontWeight: w700),
                ),
                if ((vram['warning'] as String? ?? '').isNotEmpty) ...[
                  const SizedBox(height: 8),
                  Text(
                    vram['warning'] as String,
                    style: const TextStyle(
                        color: LauncherScheme.onErrorContainer),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 12),
          ...switches.map((w) => _switchCard(w as Map<String, dynamic>)),
        ],
      ),
    );
  }

  Widget _switchCard(Map<String, dynamic> sw) {
    final String value = sw['value'] as String;
    final List<dynamic> choices = sw['choices'] as List;
    return _card(
      Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Text(
                  sw['label'] as String,
                  style: const TextStyle(
                      color: LauncherScheme.onSurface, fontWeight: w600),
                ),
              ),
              if (sw['experiment'] == true)
                Container(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                  decoration: BoxDecoration(
                    color: LauncherScheme.stateBusy,
                    borderRadius:
                        BorderRadius.circular(LauncherScheme.radiusFull),
                  ),
                  child: const Text(
                    'experiment',
                    style: TextStyle(
                        color: LauncherScheme.onStateBusy,
                        fontSize: 10,
                        fontWeight: w700),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 4),
          if ((sw['description'] as String).isNotEmpty)
            Text(
              sw['description'] as String,
              style: const TextStyle(
                  color: LauncherScheme.onSurfaceVariant, fontSize: 12),
            ),
          const SizedBox(height: 12),
          if (sw['apply'] == 'card' || choices.length <= 1)
            _segmented(sw, choices, value)
          else
            _combo(sw, choices, value),
        ],
      ),
    );
  }

  Widget _segmented(Map<String, dynamic> sw, List<dynamic> choices, String value) {
    return Wrap(
      spacing: 8,
      runSpacing: 8,
      children: <Widget>[
        for (final dynamic c in choices)
          _segButton((c as Map)['value'] as String,
              (c as Map)['label'] as String,
              (c as Map)['value'] as String == value, sw),
      ],
    );
  }

  Widget _segButton(String v, String label, bool checked, Map<String, dynamic> sw) {
    return ChoiceChip(
      label: Text(label),
      selected: checked,
      onSelected: (_) => _setSwitch(sw, v),
      selectedColor: LauncherScheme.primaryContainer,
      labelStyle: TextStyle(
        color: checked ? LauncherScheme.onPrimaryContainer : LauncherScheme.onSurfaceVariant,
        fontWeight: w700,
      ),
      showCheckmark: false,
      visualDensity: VisualDensity.compact,
    );
  }

  Widget _combo(Map<String, dynamic> sw, List<dynamic> choices, String value) {
    return DropdownButton<String>(
      isExpanded: true,
      value: choices.isNotEmpty ? value : null,
      items: <DropdownMenuItem<String>>[
        for (final dynamic c in choices)
          DropdownMenuItem<String>(
            value: (c as Map)['value'] as String,
            child: Text(
              (c as Map)['label'] as String,
              style: const TextStyle(color: LauncherScheme.onSurface),
            ),
          ),
      ],
      onChanged: (v) => _setSwitch(sw, v ?? ''),
      style: const TextStyle(color: LauncherScheme.onSurface),
    );
  }

  Future<void> _setSwitch(Map<String, dynamic> sw, String v) async {
    try {
      if (sw['id'] == 'card') {
        await Backend.setCard(v);
      }
      // The root's periodic poll picks up the change within ~2s.
    } catch (_) {
      // surfaces on next poll
    }
  }
}

class WrapperPage extends StatelessWidget {
  const WrapperPage({super.key});

  @override
  Widget build(BuildContext context) {
    final Map<String, dynamic> s = LauncherState.snapshot;
    final Map<String, dynamic> run = s['current_run'] as Map<String, dynamic>?;
    final Map<String, dynamic> prep =
        (s['prepare'] as Map?) ?? <String, dynamic>{};

    return Scaffold(
      appBar: AppBar(title: const Text('Wrapper')),
      body: ListView(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 40),
        children: <Widget>[
          _card(
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                _sectionTitle('Translator / runner'),
                const SizedBox(height: 8),
                Text(
                  'Engine: ${s['engine'] ?? '—'}',
                  style: const TextStyle(color: LauncherScheme.onSurface),
                ),
                const SizedBox(height: 4),
                Text(
                  (s['engine_note'] as String?) ?? '',
                  style: const TextStyle(
                      color: LauncherScheme.onSurfaceVariant, fontSize: 12),
                ),
                const SizedBox(height: 12),
                Text(
                  'Prepare: ${prep['running'] == true ? 'running' : 'idle'}',
                  style: const TextStyle(
                      color: LauncherScheme.onSurfaceVariant, fontSize: 12),
                ),
                if (run != null) ...[
                  const SizedBox(height: 8),
                  Text(
                    'Run: ${run['dir'] ?? '—'}',
                    style: const TextStyle(
                        color: LauncherScheme.onSurfaceVariant, fontSize: 12),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 12),
          _card(
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                _sectionTitle('Live log'),
                const SizedBox(height: 8),
                Text(
                  run != null
                      ? 'Title log: ${run['log'] ?? ''}\n\n'
                      'The wrapper and translator versions are shown in the run\'s '
                      'title.log. Tail it while a run is active.',
                  style: const TextStyle(
                      color: LauncherScheme.onSurfaceVariant,
                      fontSize: 12),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class SettingsPage extends StatelessWidget {
  const SettingsPage({super.key});

  @override
  Widget build(BuildContext context) {
    final Map<String, dynamic> s = LauncherState.snapshot;
    final List<dynamic> switches =
        (s['switches'] as List).where((w) => (w as Map)['page'] != 'graphics').toList();

    return Scaffold(
      appBar: AppBar(title: const Text('Settings')),
      body: ListView(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 40),
        children: <Widget>[
          _card(
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                _sectionTitle('Presets'),
                const SizedBox(height: 8),
                ...(s['presets'] as List).map((p) {
                  final pm = p as Map<String, dynamic>;
                  return ListTile(
                    dense: true,
                    title: Text(pm['name'] as String),
                    subtitle: Text(pm['builtin'] == true ? 'built-in' : 'yours'),
                    trailing: pm['played'] == true
                        ? const Icon(Icons.check_circle_outline_rounded,
                            color: LauncherScheme.tertiary)
                        : null,
                  );
                }),
                const SizedBox(height: 8),
                FilledButton.tonalIcon(
                  onPressed: () => _loadPreset(context),
                  icon: const Icon(Icons.bolt_rounded),
                  label: const Text('Load preset'),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
          ...switches.map((w) => _switchCard(w as Map<String, dynamic>)),
        ],
      ),
    );
  }

  Widget _switchCard(Map<String, dynamic> sw) {
    final String value = sw['value'] as String;
    final List<dynamic> choices = sw['choices'] as List;
    return _card(
      Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Text(
                  sw['label'] as String,
                  style: const TextStyle(
                      color: LauncherScheme.onSurface, fontWeight: w600),
                ),
              ),
              if (sw['experiment'] == true)
                Container(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                  decoration: BoxDecoration(
                    color: LauncherScheme.stateBusy,
                    borderRadius:
                        BorderRadius.circular(LauncherScheme.radiusFull),
                  ),
                  child: const Text(
                    'experiment',
                    style: TextStyle(
                        color: LauncherScheme.onStateBusy,
                        fontSize: 10,
                        fontWeight: w700),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 4),
          if ((sw['description'] as String).isNotEmpty)
            Text(
              sw['description'] as String,
              style: const TextStyle(
                  color: LauncherScheme.onSurfaceVariant, fontSize: 12),
            ),
          const SizedBox(height: 12),
          _combo(sw, choices, value),
        ],
      ),
    );
  }

  Widget _combo(Map<String, dynamic> sw, List<dynamic> choices, String value) {
    return DropdownButton<String>(
      isExpanded: true,
      value: choices.isNotEmpty ? value : null,
      items: <DropdownMenuItem<String>>[
        for (final dynamic c in choices)
          DropdownMenuItem<String>(
            value: (c as Map)['value'] as String,
            child: Text(
              (c as Map)['label'] as String,
              style: const TextStyle(color: LauncherScheme.onSurface),
            ),
          ),
      ],
      onChanged: (v) => _setSwitch(sw, v ?? ''),
      style: const TextStyle(color: LauncherScheme.onSurface),
    );
  }

  Future<void> _setSwitch(Map<String, dynamic> sw, String v) async {
    try {
      if (sw['id'] == 'card') await Backend.setCard(v);
      if (sw['id'] == 'controller' || sw['var'] == 'PAD_PREFERENCE') {
        await Backend.setController(v);
      }
      await Future.delayed(const Duration(milliseconds: 120));
      final _ = await Backend.readState();
    } catch (_) {}
  }

  Future<void> _loadPreset(BuildContext context) async {
    final List<String> names =
        (LauncherState.snapshot['presets'] as List).map((p) => (p as Map)['name'] as String).toList();
    if (names.isEmpty) return;
    final String? name = await showDialog<String>(
      context: context,
      builder: (_) => SimpleDialog(
        title: const Text('Load preset'),
        children: <Widget>[
          for (final String n in names)
            SimpleDialogOption(
              onPressed: () => Navigator.of(context).pop(n),
              child: Text(n),
            ),
        ],
      ),
    );
    if (name == null) return;
    try {
      await Backend.loadPreset(name);
      await Future.delayed(const Duration(milliseconds: 120));
      final _ = await Backend.readState();
    } catch (e) {
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(e.toString())));
    }
  }
}

class PreparePage extends StatelessWidget {
  const PreparePage({super.key});

  @override
  Widget build(BuildContext context) {
    final Map<String, dynamic> s = LauncherState.snapshot;
    final Map<String, dynamic> prep =
        (s['prepare'] as Map?) ?? <String, dynamic>{};
    final bool running = prep['running'] == true;

    return Scaffold(
      appBar: AppBar(title: const Text('Prepare')),
      body: ListView(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 40),
        children: <Widget>[
          _card(
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                _sectionTitle('Shader translation'),
                const SizedBox(height: 8),
                Text(
                  running ? 'Preparing…' : 'Idle',
                  style: const TextStyle(
                      color: LauncherScheme.onSurface, fontSize: 18,
                      fontWeight: w700),
                ),
                const SizedBox(height: 12),
                Row(
                  children: <Widget>[
                    if (running)
                      OutlinedButton.icon(
                        onPressed: () => LauncherState.runAction(() => Backend.stop()),
                        icon: const Icon(Icons.stop_rounded),
                        label: const Text('Stop'),
                      )
                    else
                      FilledButton.icon(
                        onPressed: () => LauncherState.runAction(() => Backend.prepare()),
                        icon: const Icon(Icons.refresh_rounded),
                        label: const Text('Prepare'),
                      ),
                  ],
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class HistoryPage extends StatelessWidget {
  const HistoryPage({super.key});

  @override
  Widget build(BuildContext context) {
    final Map<String, dynamic> s = LauncherState.snapshot;
    final List<dynamic> runs = s['history'] as List;

    return Scaffold(
      appBar: AppBar(title: const Text('History')),
      body: ListView(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 40),
        children: <Widget>[
          if (runs.isEmpty)
            const Padding(
              padding: EdgeInsets.all(32),
              child: Center(
                  child: Text('No runs yet',
                      style: TextStyle(color: LauncherScheme.onSurfaceVariant))),
            )
          else
            ...runs.map((r) {
              final rm = r as Map<String, dynamic>;
              return Card(
                child: ListTile(
                  dense: true,
                  title: Text(rm['name'] as String),
                  subtitle: Text(
                      '${rm['running'] == true ? 'running' : 'exit '}${rm['exit'] ?? '-'}'),
                ),
              );
            }),
          const SizedBox(height: 12),
          OutlinedButton.icon(
            onPressed: () => LauncherState.runAction(Backend.zipLogs),
            icon: const Icon(Icons.folder_zip_outlined),
            label: const Text('Zip logs'),
          ),
        ],
      ),
    );
  }
}

void main() {
  runApp(const LauncherApp());
}
