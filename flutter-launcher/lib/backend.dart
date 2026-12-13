// The bridge to the Python launcher backend.
//
// The backend is the existing nativ64_launcher CLI. This class runs it as a subprocess:
//   - state:  nativ64-launcher --state-json  -> a read-only JSON snapshot
//   - actions: nativ64-launcher --play | --prepare | --stop | --check | ...  (the CLI's own)
//
// It never reimplements the backend's logic; it only reads the JSON state and forwards the
// actions. The launcher process is located through NATIV64_LAUNCHER_SCRIPT (set by run.sh /
// the AppImage) or, by default, the bundled nativ64/launcher/nativ64-launcher next to the
// checkout. Python is found through NATIV64_PYTHON or `python3`.

import 'dart:async';
import 'dart:convert';

class BackendException implements Exception {
  BackendException(this.message, {this.exitCode});
  final String message;
  final int? exitCode;
  @override
  String toString() =>
      'BackendException(${exitCode ?? '?'}): $message';
}

class Backend {
  Backend._();

  static String? _launcherScript() =>
      const String.fromEnvironment('NATIV64_LAUNCHER_SCRIPT',
          defaultValue: null);
  static String? _python() =>
      const String.fromEnvironment('NATIV64_PYTHON', defaultValue: null);

  /// The path to the nativ64-launcher script. Resolved from NATIV64_LAUNCHER_SCRIPT
  /// (set by run.sh / the AppImage) or, in a source build, the script next to the checkout
  /// relative to the app's working directory.
  static String launcherPath() {
    final String? env = _launcherScript();
    if (env != null && env.isNotEmpty) return env;
    // Source build: the launcher sits at nativ64/launcher/nativ64-launcher, relative to the
    // checkout root (the app's working directory when run from the tree).
    return 'nativ64/launcher/nativ64-launcher';
  }

  static String get python => _python() ?? 'python3';

  /// Read the full state snapshot.
  static Future<Map<String, dynamic>> readState({String? gameDir}) async {
    final List<String> args = <String>['--state-json'];
    if (gameDir != null && gameDir.isNotEmpty) {
      args.addAll(['--game-dir', gameDir]);
    }
    final _RunResult r = await _run(args);
    if (r.exitCode != 0) {
      throw BackendException('state failed (${r.exitCode}): ${r.stderr}',
          exitCode: r.exitCode);
    }
    final Map<String, dynamic> decoded =
        jsonDecode(r.stdout) as Map<String, dynamic>;
    return decoded;
  }

  // ---- actions (forwarded to the CLI) ------------------------------------------------

  static Future<String> play() async => (await _run(['--play'])).stdout.trim();

  static Future<String> prepare() async {
    // --prepare streams its output; return the final exit line's tail.
    final _RunResult r = await _run(['--prepare']);
    return r.stdout.trim();
  }

  static Future<String> stop({bool kill = false}) async {
    final _RunResult r = await _run(kill ? ['--stop', '--kill'] : ['--stop']);
    return r.stdout.trim();
  }

  static Future<String> check() async {
    final _RunResult r = await _run(['--check']);
    return r.stdout.trim();
  }

  static Future<String> setCard(String card) async {
    final _RunResult r = await _run(['--card', card]);
    return r.stderr.trim();
  }

  static Future<String> setController(String key) async {
    final _RunResult r = await _run(['--controller', key]);
    return r.stderr.trim();
  }

  static Future<String> loadPreset(String name) async {
    final _RunResult r = await _run(['--load-preset', name]);
    return r.stderr.trim();
  }

  static Future<List<String>> detectControllers() async {
    final _RunResult r = await _run(['--detect-controllers']);
    if (r.exitCode != 0) return <String>[];
    return r.stdout
        .split('\n')
        .where((l) => l.trim().isNotEmpty)
        .map((l) => l.trim())
        .toList();
  }

  static Future<String> zipLogs() async {
    final _RunResult r = await _run(['--zip-logs']);
    return r.stdout.trim();
  }

  static Future<String> importSaves(String? src) async {
    final List<String> args = <String>['--import-saves'];
    if (src != null && src.isNotEmpty) args.add(src);
    final _RunResult r = await _run(args);
    return r.stdout.trim();
  }

  static Future<String> history() async => (await _run(['--history'])).stdout.trim();

  static Future<String> presets() async => (await _run(['--presets'])).stdout.trim();

  static Future<_RunResult> _run(List<String> args) async {
    final String script = launcherPath() ?? 'nativ64-launcher';
    final List<String> cmd = <String>[python, script, ...args];
    final ProcessResult pr = await Process.run(
      cmd[0],
      cmd.sublist(1),
      runSync: false,
    );
    return _RunResult(
      exitCode: pr.exitCode,
      stdout: pr.stdout.toString(),
      stderr: pr.stderr.toString(),
    );
  }
}

class _RunResult {
  _RunResult(
      {required this.exitCode, required this.stdout, required this.stderr});
  final int exitCode;
  final String stdout;
  final String stderr;
}
