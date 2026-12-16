import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:developer' as developer;

import 'package:flutter/widgets.dart';
import 'package:xterm/xterm.dart';

import '../data/runtime_transport.dart';

abstract interface class ProjectTerminalClient {
  Future<Map<String, dynamic>> openProjectTerminal({
    required String projectId,
    required int columns,
    required int rows,
  });
  Future<Map<String, dynamic>> projectTerminalStatus(String projectId);
  Future<void> writeProjectTerminal(String terminalId, List<int> data);
  Future<void> resizeProjectTerminal(String terminalId, int columns, int rows);
  Future<void> closeProjectTerminal(String terminalId);
  Future<void> resumeProjectTerminalInput(String terminalId);
}

enum ProjectTerminalState { connecting, ready, disconnected, exited, failed }

/// Owns one shell attachment. Disposing this view never closes the daemon PTY.
class ProjectTerminalController extends ChangeNotifier {
  ProjectTerminalController({
    required this.id,
    required this.projectId,
    required this.shell,
    this.client,
    this.reconnectTransport,
    this.onAttached,
    this.batchInterval = const Duration(milliseconds: 5),
    this.inputLimit = 256 * 1024,
    this.chunkSize = 4096,
    this.outputLimit = 512 * 1024,
  }) : state = id.isEmpty
           ? ProjectTerminalState.connecting
           : ProjectTerminalState.ready {
    _createTerminal();
  }

  String id;
  final String projectId;
  String shell;
  final ProjectTerminalClient? client;
  final Future<void> Function()? reconnectTransport;
  final VoidCallback? onAttached;
  final Duration batchInterval;
  final int inputLimit, chunkSize, outputLimit;
  late Terminal terminal;
  final focusNode = FocusNode(debugLabel: 'project-terminal');
  final viewKey = GlobalKey();
  final viewController = TerminalController();
  ProjectTerminalState state;
  String? message;
  bool uncertainDelivery = false;
  bool outputGap = false;
  bool outputPaused = false;
  bool _disposed = false;
  bool _sending = false;
  int _generation = 0;
  int _outputBytes = 0;
  DateTime? _oldestInput;
  DateTime? _lastDiagnostic;
  final Queue<int> _input = Queue<int>();
  final Queue<List<int>> _output = Queue<List<int>>();
  (int, int)? _resize;
  (int, int) _dimensions = (90, 24);
  Timer? _inputTimer, _outputTimer;
  Future<void>? _opening, _writeInFlight, _restarting;
  late ByteConversionSink _decoder;

  int get pendingInputBytes => _input.length;
  bool get isRestarting => _restarting != null;
  bool get acceptsInput =>
      state == ProjectTerminalState.ready && !uncertainDelivery && !outputGap;

  void _createTerminal() {
    terminal = Terminal(
      maxLines: 10000,
      platform: TerminalTargetPlatform.macos,
    );
    terminal.resize(_dimensions.$1, _dimensions.$2);
    terminal.onOutput = sendInput;
    terminal.onResize = (columns, rows, _, _) => resize(columns, rows);
    _decoder = _TerminalTextSink((text) {
      if (!_disposed) terminal.write(text);
    }).asUtf8Sink(true);
  }

  Future<void> open() =>
      _opening ??= _open().whenComplete(() => _opening = null);

  Future<void> _open() async {
    if (_disposed || client == null) return;
    final generation = ++_generation;
    state = ProjectTerminalState.connecting;
    message = null;
    _notify();
    try {
      final response = await client!.openProjectTerminal(
        projectId: projectId,
        columns: _dimensions.$1,
        rows: _dimensions.$2,
      );
      if (!_current(generation)) return;
      _resetPresentation();
      uncertainDelivery = false;
      _attach(response['ProjectTerminal']);
    } catch (error) {
      if (_current(generation)) _fail(error);
    }
  }

  void _attach(dynamic value) {
    if (value is! Map ||
        value['id'] is! String ||
        value['project_id'] != projectId) {
      throw const FormatException(
        'The runtime returned an invalid terminal session.',
      );
    }
    id = value['id'] as String;
    shell = value['shell']?.toString() ?? 'shell';
    state = ProjectTerminalState.ready;
    message = uncertainDelivery
        ? 'Input delivery is uncertain. Check the shell, then resume input.'
        : null;
    _resize = _dimensions;
    _scheduleInput();
    _notify();
    _diagnostic('attached');
    onAttached?.call();
  }

  void sendInput(String text) {
    if (_disposed || client == null || text.isEmpty) return;
    if (!acceptsInput) return;
    // Reject a large paste before encoding it or sending a prefix.
    if (text.length > inputLimit) {
      message = 'Paste is too large. Send at most $inputLimit bytes at a time.';
      _notify();
      return;
    }
    final bytes = utf8.encode(text);
    if (_input.length + bytes.length > inputLimit) {
      message = 'Terminal input queue is full. This input was not sent.';
      _notify();
      return;
    }
    if (_input.isEmpty) _oldestInput = DateTime.now();
    _input.addAll(bytes);
    _scheduleInput();
  }

  void resize(int columns, int rows) {
    if (_disposed ||
        columns < 1 ||
        rows < 1 ||
        _dimensions == (columns, rows)) {
      return;
    }
    _dimensions = (columns, rows);
    _resize = _dimensions;
    _scheduleInput();
  }

  void _scheduleInput() {
    if (_disposed || _sending || !acceptsInput || client == null) return;
    _inputTimer ??= Timer(batchInterval, () {
      _inputTimer = null;
      unawaited(_drainInput());
    });
  }

  Future<void> _drainInput() async {
    if (_disposed || _sending || !acceptsInput || client == null) return;
    final generation = _generation;
    if (_oldestInput != null &&
        DateTime.now().difference(_oldestInput!) >
            const Duration(seconds: 10)) {
      _fail(
        const DitchRuntimeException(
          'terminal_queue_expired',
          'Queued input expired and was discarded. Reconnect before typing again.',
        ),
      );
      return;
    }
    _sending = true;
    bool writing = false;
    try {
      // One latest resize between chunks prevents either stream starving.
      final size = _resize;
      _resize = null;
      if (size != null) {
        await client!.resizeProjectTerminal(id, size.$1, size.$2);
      }
      if (!_current(generation) || !acceptsInput) return;
      if (_input.isNotEmpty) {
        final bytes = <int>[];
        while (_input.isNotEmpty && bytes.length < chunkSize) {
          bytes.add(_input.removeFirst());
        }
        if (_input.isEmpty) _oldestInput = null;
        writing = true;
        _writeInFlight = client!.writeProjectTerminal(id, bytes);
        await _writeInFlight;
      }
    } catch (error) {
      if (_current(generation)) {
        final definitelyUnsent =
            error is DitchRuntimeException &&
            const {
              'terminal_not_dispatched',
              'terminal_write_expired',
              'terminal_input_overflow',
              'terminal_not_found',
              'terminal_input_suspended',
              'terminal_upgrade_required',
            }.contains(error.code);
        uncertainDelivery = uncertainDelivery || (writing && !definitelyUnsent);
        _fail(error);
      }
    } finally {
      _writeInFlight = null;
      _sending = false;
      if (!_disposed && (_input.isNotEmpty || _resize != null)) {
        _scheduleInput();
      }
    }
  }

  void addOutput(List<int> bytes) {
    if (_disposed || outputPaused || bytes.isEmpty) return;
    if (_outputBytes + bytes.length > outputLimit || _output.length >= 512) {
      markOutputGap();
      message =
          'Terminal output exceeded its buffer. The screen is preserved; restart the terminal to continue.';
      _notify();
      return;
    }
    _output.add(bytes);
    _outputBytes += bytes.length;
    _scheduleOutput();
  }

  void _scheduleOutput() {
    if (_disposed || _outputTimer != null || _output.isEmpty) return;
    _outputTimer = Timer(const Duration(milliseconds: 16), () {
      _outputTimer = null;
      final elapsed = Stopwatch()..start();
      var bytes = 0;
      while (_output.isNotEmpty &&
          bytes < 16384 &&
          (bytes == 0 || elapsed.elapsedMilliseconds < 4)) {
        final next = _output.removeFirst();
        _outputBytes -= next.length;
        bytes += next.length;
        _decoder.add(next);
      }
      _scheduleOutput();
    });
  }

  void markOutputGap() {
    if (_disposed || outputGap) return;
    outputGap = true;
    outputPaused = true;
    uncertainDelivery = uncertainDelivery || _writeInFlight != null;
    _clearInput();
    _clearOutput();
    // Missing bytes may contain a partial escape sequence. Keep the actual
    // styled screen intact; never replay flattened text or feed an unknown
    // suffix into this parser. Only explicit restart creates a fresh screen.
    _notify();
  }

  void _clearOutput() {
    _output.clear();
    _outputBytes = 0;
    _outputTimer?.cancel();
    _outputTimer = null;
  }

  void _resetPresentation() {
    _clearOutput();
    terminal.onOutput = null;
    terminal.onResize = null;
    _decoder.close();
    viewController.clearSelection();
    outputGap = false;
    outputPaused = false;
    message = null;
    _createTerminal();
  }

  void disconnect({
    String reason =
        'Terminal disconnected. Reconnect to restore the existing shell.',
  }) {
    if (_disposed || state == ProjectTerminalState.exited) return;
    _diagnostic('disconnected');
    uncertainDelivery = uncertainDelivery || _writeInFlight != null;
    _generation++;
    _clearInput();
    state = ProjectTerminalState.disconnected;
    message = reason;
    _notify();
  }

  void outputFailed() {
    if (_disposed || isRestarting) return;
    uncertainDelivery = uncertainDelivery || _writeInFlight != null;
    _generation++;
    _clearInput();
    state = ProjectTerminalState.failed;
    message =
        'The shell output stream ended. Its work may still be running. Use Restart Terminal to replace it.';
    _notify();
  }

  void exited() {
    if (_disposed || isRestarting) return;
    _generation++;
    _clearInput();
    state = ProjectTerminalState.exited;
    message = 'This shell has exited. Its scrollback is still available.';
    _notify();
  }

  Future<void> reconnect({bool resumeInput = false}) async {
    if (_disposed ||
        client == null ||
        state == ProjectTerminalState.connecting) {
      return;
    }
    final generation = ++_generation;
    _clearInput();
    state = ProjectTerminalState.connecting;
    _notify();
    try {
      // A transport timeout is bounded; do not overlap its replacement.
      try {
        await _writeInFlight;
      } catch (_) {
        /* Already surfaced above. */
      }
      if (!_current(generation)) return;
      await reconnectTransport?.call();
      if (!_current(generation)) return;
      final response = await client!.projectTerminalStatus(projectId);
      if (!_current(generation)) return;
      final status = response['ProjectTerminalStatus'];
      if (status is! Map) {
        throw const FormatException(
          'Upgrade the runtime to reconnect terminals safely.',
        );
      }
      final descriptor = status['terminal'];
      if (descriptor == null) {
        exited();
        return;
      }
      if (id.isNotEmpty && descriptor is Map && descriptor['id'] != id) {
        exited();
        message =
            'The previous shell ended. Open terminal to attach to the current project shell.';
        _notify();
        return;
      }
      uncertainDelivery =
          uncertainDelivery || status['input_suspended'] == true;
      _attach(descriptor);
      if (!_current(generation)) return;
      if (status['output_available'] == false) {
        outputFailed();
        return;
      }
      if (resumeInput && uncertainDelivery && !outputGap) {
        await client!.resumeProjectTerminalInput(id);
        if (!_current(generation)) return;
        uncertainDelivery = false;
        message = null;
        _scheduleInput();
        _notify();
      }
    } catch (error) {
      if (_current(generation)) _fail(error);
    }
  }

  Future<void> restart() => _restarting ??= _restart().whenComplete(() {
    _restarting = null;
    _notify();
  });

  Future<void> _restart() async {
    if (_disposed || client == null) return;
    final generation = ++_generation;
    uncertainDelivery = uncertainDelivery || _writeInFlight != null;
    _clearInput();
    state = ProjectTerminalState.connecting;
    message = 'Restarting terminal…';
    _notify();
    try {
      // Fence any prior open or write before replacing its shell.
      await _opening;
      try {
        await _writeInFlight;
      } catch (_) {
        /* Never replay input. */
      }
      if (!_current(generation)) return;
      if (id.isEmpty) {
        final response = await client!.projectTerminalStatus(projectId);
        if (!_current(generation)) return;
        final status = response['ProjectTerminalStatus'];
        if (status is Map && status['terminal'] is Map) {
          id = status['terminal']['id']?.toString() ?? '';
        }
      }
      if (id.isNotEmpty) await client!.closeProjectTerminal(id);
      if (!_current(generation)) return;
      id = '';
      _resetPresentation();
      uncertainDelivery = false;
      await open();
    } catch (error) {
      if (_current(generation)) _fail(error);
    }
  }

  void _fail(Object error) {
    _diagnostic(uncertainDelivery ? 'delivery_unknown' : 'request_failed');
    _clearInput();
    state = ProjectTerminalState.failed;
    message = uncertainDelivery
        ? 'Input may have reached the shell. Queued input was discarded. Reconnect and inspect before resuming.'
        : '$error Queued input was discarded.';
    _notify();
  }

  void _clearInput() {
    _inputTimer?.cancel();
    _inputTimer = null;
    _input.clear();
    _oldestInput = null;
  }

  void _diagnostic(String event) {
    final now = DateTime.now();
    if (_lastDiagnostic != null &&
        now.difference(_lastDiagnostic!) < const Duration(seconds: 1)) {
      return;
    }
    _lastDiagnostic = now;
    developer.log(
      'event=$event terminal=$id project=$projectId pending_bytes=${_input.length} oldest_ms=${_oldestInput == null ? 0 : now.difference(_oldestInput!).inMilliseconds}',
      name: 'ditch.terminal',
    );
  }

  bool _current(int generation) => !_disposed && _generation == generation;
  void _notify() {
    if (!_disposed) notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    _generation++;
    _clearInput();
    _outputTimer?.cancel();
    _output.clear();
    _decoder.close();
    terminal.onOutput = null;
    terminal.onResize = null;
    focusNode.dispose();
    viewController.dispose();
    super.dispose();
  }
}

class _TerminalTextSink extends StringConversionSinkBase {
  _TerminalTextSink(this.write);
  final void Function(String) write;
  @override
  void add(String str) => write(str);
  @override
  void addSlice(String str, int start, int end, bool isLast) {
    write(str.substring(start, end));
    if (isLast) close();
  }

  @override
  void close() {}
}
