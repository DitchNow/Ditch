import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:xterm/xterm.dart';
import 'package:the_ditch/application/project_terminal_controller.dart';
import 'package:the_ditch/design_system/ditch_theme.dart';
import 'package:the_ditch/main.dart'
    show ProjectTerminalSession, ProjectTerminalSurface, TerminalPresentation;

class _Client implements ProjectTerminalClient {
  final writes = <List<int>>[];
  final sizes = <(int, int)>[];
  Completer<void>? writeGate;
  Completer<void>? openGate;
  Completer<void>? closeGate;
  Object? closeError;
  void Function()? onClose;
  Object? writeError;
  int opens = 0, resumes = 0, closes = 0;
  bool alive = true;
  bool outputAvailable = true;
  Map<String, dynamic> get descriptor => {
    'id': 'terminal',
    'project_id': 'project',
    'shell': 'sh',
  };

  @override
  Future<Map<String, dynamic>> openProjectTerminal({
    required String projectId,
    required int columns,
    required int rows,
  }) async {
    opens++;
    await openGate?.future;
    return {'ProjectTerminal': descriptor};
  }

  @override
  Future<void> writeProjectTerminal(String terminalId, List<int> data) async {
    writes.add(List.of(data));
    await writeGate?.future;
    if (writeError case final Object error) throw error;
  }

  @override
  Future<void> resizeProjectTerminal(
    String terminalId,
    int columns,
    int rows,
  ) async {
    sizes.add((columns, rows));
  }

  @override
  Future<Map<String, dynamic>> projectTerminalStatus(String projectId) async =>
      {
        'ProjectTerminalStatus': {
          'terminal': alive ? descriptor : null,
          'input_suspended': false,
          'output_available': outputAvailable,
        },
      };
  @override
  Future<void> resumeProjectTerminalInput(String terminalId) async {
    resumes++;
  }

  @override
  Future<void> closeProjectTerminal(String terminalId) async {
    closes++;
    await closeGate?.future;
    if (closeError case final Object error) throw error;
    onClose?.call();
  }
}

ProjectTerminalController _terminal(
  _Client client, {
  int limit = 256 * 1024,
  int chunk = 4096,
}) => ProjectTerminalController(
  id: 'terminal',
  projectId: 'project',
  shell: 'sh',
  client: client,
  inputLimit: limit,
  chunkSize: chunk,
);

String _text(ProjectTerminalController controller) => [
  for (var i = 0; i < controller.terminal.buffer.lines.length; i++)
    controller.terminal.buffer.lines[i].getText(),
].join('\n');

void main() {
  testWidgets('typing is batched, ordered, and has only one write in flight', (
    tester,
  ) async {
    final client = _Client()..writeGate = Completer<void>();
    final terminal = _terminal(client);
    addTearDown(terminal.dispose);
    terminal.sendInput('a');
    terminal.sendInput('b');
    await tester.pump(const Duration(milliseconds: 6));
    expect(client.writes.map(utf8.decode), ['ab']);
    terminal.sendInput('c');
    await tester.pump(const Duration(seconds: 1));
    expect(client.writes.length, 1);
    client.writeGate!.complete();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 6));
    expect(client.writes.map(utf8.decode), ['ab', 'c']);
  });

  testWidgets(
    'paste is chunked and oversized input is rejected before sending',
    (tester) async {
      final client = _Client();
      final terminal = _terminal(client, limit: 12, chunk: 4);
      addTearDown(terminal.dispose);
      terminal.sendInput('0123456789012');
      await tester.pump(const Duration(milliseconds: 6));
      expect(client.writes, isEmpty);
      expect(terminal.message, contains('too large'));
      terminal.sendInput('abcdefghij');
      for (var i = 0; i < 4; i++) {
        await tester.pump(const Duration(milliseconds: 6));
      }
      expect(client.writes.map(utf8.decode), ['abcd', 'efgh', 'ij']);
      expect(terminal.pendingInputBytes, 0);
    },
  );

  testWidgets('resizes coalesce while a write is pending', (tester) async {
    final client = _Client()..writeGate = Completer<void>();
    final terminal = _terminal(client);
    addTearDown(terminal.dispose);
    terminal.sendInput('x');
    await tester.pump(const Duration(milliseconds: 6));
    terminal.resize(100, 30);
    terminal.resize(120, 40);
    terminal.resize(130, 50);
    expect(client.sizes, isEmpty);
    client.writeGate!.complete();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 6));
    expect(client.sizes, [(130, 50)]);
  });

  testWidgets(
    'lost acknowledgement stops queued input and reconnect never replays it',
    (tester) async {
      final client = _Client()
        ..writeGate = Completer<void>()
        ..writeError = StateError('lost acknowledgement');
      final terminal = _terminal(client);
      addTearDown(terminal.dispose);
      terminal.sendInput('command\r');
      await tester.pump(const Duration(milliseconds: 6));
      terminal.sendInput('must not run\r');
      client.writeGate!.complete();
      await tester.pump();
      expect(terminal.state, ProjectTerminalState.failed);
      expect(terminal.uncertainDelivery, isTrue);
      expect(terminal.pendingInputBytes, 0);
      client.writeError = null;
      await terminal.reconnect();
      terminal.sendInput('blocked');
      await tester.pump(const Duration(milliseconds: 6));
      expect(client.writes.length, 1);
      await terminal.reconnect(resumeInput: true);
      terminal.sendInput('new');
      await tester.pump(const Duration(milliseconds: 6));
      expect(client.resumes, 1);
      expect(client.writes.map(utf8.decode), ['command\r', 'new']);
      expect(client.opens, 0);
    },
  );

  testWidgets(
    'concurrent opens share one operation and disposal ignores its completion',
    (tester) async {
      final client = _Client()..openGate = Completer<void>();
      final terminal = ProjectTerminalController(
        id: '',
        projectId: 'project',
        shell: 'sh',
        client: client,
      );
      final first = terminal.open();
      final second = terminal.open();
      expect(identical(first, second), isTrue);
      expect(client.opens, 1);
      terminal.dispose();
      client.openGate!.complete();
      await first;
      expect(terminal.id, isEmpty);
    },
  );

  testWidgets(
    'disposing pending input never closes the surviving shell or sends more bytes',
    (tester) async {
      final client = _Client()..writeGate = Completer<void>();
      final terminal = _terminal(client);
      terminal.sendInput('first');
      await tester.pump(const Duration(milliseconds: 6));
      terminal.sendInput('second');
      terminal.dispose();
      client.writeGate!.complete();
      await tester.pump(const Duration(seconds: 1));
      expect(client.writes.map(utf8.decode), ['first']);
      expect(client.closes, 0);
    },
  );

  testWidgets(
    'output preserves split UTF-8 and ANSI across bounded frame batches',
    (tester) async {
      final terminal = _terminal(_Client());
      addTearDown(terminal.dispose);
      final bytes = utf8.encode('€');
      terminal.addOutput(bytes.sublist(0, 1));
      await tester.pump(const Duration(milliseconds: 17));
      terminal.addOutput(bytes.sublist(1));
      terminal.addOutput(utf8.encode('\x1b[3'));
      await tester.pump(const Duration(milliseconds: 17));
      terminal.addOutput(utf8.encode('1mred\x1b[0m'));
      for (var frame = 0; frame < 5; frame++) {
        await tester.pump(const Duration(milliseconds: 17));
      }
      expect(_text(terminal), contains('€red'));
      expect(_text(terminal), isNot(contains('�')));
    },
  );

  testWidgets('output overflow is visible and does not reconnect in a loop', (
    tester,
  ) async {
    final client = _Client();
    final terminal = ProjectTerminalController(
      id: 'terminal',
      projectId: 'project',
      shell: 'sh',
      client: client,
      outputLimit: 16,
    );
    addTearDown(terminal.dispose);
    terminal.addOutput(List.filled(17, 65));
    expect(terminal.outputPaused, isTrue);
    expect(terminal.outputGap, isTrue);
    terminal.addOutput(utf8.encode('discarded'));
    expect(terminal.acceptsInput, isFalse);
    await terminal.restart();
    terminal.addOutput(utf8.encode('fresh'));
    await tester.pump(const Duration(milliseconds: 17));
    expect(_text(terminal), contains('fresh'));
    expect(_text(terminal), isNot(contains('discarded')));
    expect(client.opens, 1);
  });

  testWidgets(
    'a real gap preserves styled screen and repeated gaps are inert',
    (tester) async {
      final terminal = _terminal(_Client());
      addTearDown(terminal.dispose);
      terminal.terminal.write(
        '\x1b[31mred\x1b[0m\r\nsecond\x1b[?1049h\x1b[32mEDITOR',
      );
      final screen = terminal.terminal;
      final before = _screen(terminal);
      terminal.addOutput(utf8.encode('pending'));
      for (var i = 0; i < 100; i++) {
        terminal.markOutputGap();
        terminal.addOutput(utf8.encode('must not interpret'));
      }
      await tester.pump(const Duration(seconds: 1));
      expect(terminal.terminal, same(screen));
      expect(_screen(terminal), before);
      expect(screen.isUsingAltBuffer, isTrue);
      expect(terminal.acceptsInput, isFalse);
    },
  );

  testWidgets(
    'reconnect preserves screen, cursor, modes and partial decoder state',
    (tester) async {
      final terminal = _terminal(_Client());
      addTearDown(terminal.dispose);
      terminal.terminal.write('\x1b[?1049h\x1b[31mEDITOR');
      final screen = terminal.terminal;
      terminal.addOutput([0xe2]);
      await tester.pump(const Duration(milliseconds: 17));
      final before = _screen(terminal);
      terminal.disconnect();
      await terminal.reconnect();
      expect(terminal.terminal, same(screen));
      expect(_screen(terminal), before);
      terminal.addOutput([0x82, 0xac]);
      await tester.pump(const Duration(milliseconds: 17));
      expect(_text(terminal), contains('EDITOR€'));
      expect(screen.isUsingAltBuffer, isTrue);
    },
  );

  testWidgets(
    'restart is serialized, clears broken state and ignores the closing shell exit',
    (tester) async {
      final client = _Client()..closeGate = Completer<void>();
      final terminal = _terminal(client);
      addTearDown(terminal.dispose);
      terminal.resize(110, 31);
      terminal.terminal.write('\x1b[?1049h\x1b[31mOLD');
      terminal.addOutput(utf8.encode('old pending'));
      terminal.markOutputGap();
      final old = terminal.terminal;
      client.onClose = terminal.exited;
      final first = terminal.restart();
      final second = terminal.restart();
      expect(first, same(second));
      await tester.pump();
      expect(client.closes, 1);
      expect(terminal.isRestarting, isTrue);
      client.closeGate!.complete();
      await first;
      expect(client.opens, 1);
      expect(terminal.state, ProjectTerminalState.ready);
      expect(terminal.terminal, isNot(same(old)));
      expect(terminal.outputGap, isFalse);
      expect(terminal.outputPaused, isFalse);
      expect(terminal.uncertainDelivery, isFalse);
      expect(terminal.terminal.isUsingAltBuffer, isFalse);
      expect(
        (terminal.terminal.viewWidth, terminal.terminal.viewHeight),
        (110, 31),
      );
      terminal.addOutput(utf8.encode('new\r\nprompt'));
      await tester.pump(const Duration(milliseconds: 17));
      expect(_text(terminal), contains('new\nprompt'));
      expect(_text(terminal), isNot(contains('OLD')));
      expect(_text(terminal), isNot(contains('old pending')));
    },
  );

  testWidgets(
    'failed close preserves the existing terminal and never opens a replacement',
    (tester) async {
      final client = _Client()..closeError = StateError('close failed');
      final terminal = _terminal(client);
      addTearDown(terminal.dispose);
      terminal.terminal.write('\x1b[32mKEEP');
      final screen = terminal.terminal;
      final before = _screen(terminal);
      await terminal.restart();
      expect(terminal.terminal, same(screen));
      expect(_screen(terminal), before);
      expect(terminal.state, ProjectTerminalState.failed);
      expect(client.opens, 0);
    },
  );

  testWidgets(
    'header status never changes the terminal viewport or adds body controls',
    (tester) async {
      final terminal = ProjectTerminalSession(
        id: 'terminal',
        projectId: 'project',
        shell: 'sh',
        client: _Client(),
      );
      addTearDown(terminal.dispose);
      await tester.pumpWidget(
        MaterialApp(
          theme: DitchTheme.dark(),
          home: Center(
            child: SizedBox(
              width: 330,
              height: 700,
              child: ProjectTerminalSurface(
                terminal: terminal,
                presentation: TerminalPresentation.docked,
                onTitleTap: () {},
                onPresentationChanged: (_) {},
              ),
            ),
          ),
        ),
      );
      final before = tester.getRect(find.byType(TerminalView));
      terminal.markOutputGap();
      await tester.pump();
      expect(tester.getRect(find.byType(TerminalView)), before);
      expect(find.text('Some terminal output is missing.'), findsNothing);
      expect(find.text('Restart Terminal'), findsNothing);
      expect(find.byKey(const Key('terminal-status')), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'missing terminal after daemon restart stays exited until explicitly opened',
    (tester) async {
      final client = _Client()..alive = false;
      final terminal = _terminal(client);
      addTearDown(terminal.dispose);
      terminal.disconnect();
      await terminal.reconnect();
      expect(terminal.state, ProjectTerminalState.exited);
      expect(client.opens, 0);
    },
  );

  testWidgets(
    'reconnect restores event transport before declaring the shell ready',
    (tester) async {
      final eventsReady = Completer<void>();
      final terminal = ProjectTerminalController(
        id: 'terminal',
        projectId: 'project',
        shell: 'sh',
        client: _Client(),
        reconnectTransport: () => eventsReady.future,
      );
      addTearDown(terminal.dispose);
      terminal.disconnect();
      final reconnect = terminal.reconnect();
      await tester.pump();
      expect(terminal.state, ProjectTerminalState.connecting);
      eventsReady.complete();
      await reconnect;
      expect(terminal.state, ProjectTerminalState.ready);
    },
  );

  testWidgets(
    'a failed output reader never silently terminates or resumes the shell',
    (tester) async {
      final client = _Client()..outputAvailable = false;
      final terminal = _terminal(client);
      addTearDown(terminal.dispose);
      terminal.outputFailed();
      await terminal.reconnect(resumeInput: true);
      expect(terminal.state, ProjectTerminalState.failed);
      expect(terminal.acceptsInput, isFalse);
      expect(client.closes, 0);
      expect(client.resumes, 0);
      expect(client.opens, 0);
    },
  );

  testWidgets(
    'recovery fits a small pane and restart requires explicit confirmation',
    (tester) async {
      final client = _Client();
      final terminal = ProjectTerminalSession(
        id: 'terminal',
        projectId: 'project',
        shell: 'sh',
        client: client,
      );
      addTearDown(terminal.dispose);
      terminal.outputFailed();
      await tester.pumpWidget(
        MaterialApp(
          theme: DitchTheme.light(),
          home: Center(
            child: SizedBox(
              width: 280,
              height: 150,
              child: ProjectTerminalSurface(
                terminal: terminal,
                presentation: TerminalPresentation.docked,
                onTitleTap: () {},
                onPresentationChanged: (_) {},
              ),
            ),
          ),
        ),
      );
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.byKey(const Key('terminal-recovery-menu')), findsNothing);
      final restart = find.byKey(const Key('terminal-restart'));
      final horizontal = find.byKey(const Key('terminal-expand-horizontal'));
      expect(tester.getRect(restart).right, tester.getRect(horizontal).left);
      expect(find.text('Restart Terminal'), findsNothing);
      await tester.tap(restart);
      await tester.pumpAndSettle();
      expect(find.text('Restart terminal?'), findsOneWidget);
      expect(client.closes, 0);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(client.closes, 0);
      expect(tester.takeException(), isNull);
    },
  );
}

List<Object> _screen(ProjectTerminalController controller) {
  final terminal = controller.terminal;
  return [
    terminal.viewWidth,
    terminal.viewHeight,
    terminal.buffer.cursorX,
    terminal.buffer.cursorY,
    terminal.isUsingAltBuffer,
    ...List.generate(terminal.buffer.lines.length, (index) {
      final line = terminal.buffer.lines[index];
      return [
        line.isWrapped,
        for (var x = 0; x < terminal.viewWidth; x++)
          [
            line.getContent(x),
            line.getForeground(x),
            line.getBackground(x),
            line.getAttributes(x),
          ],
      ];
    }),
  ];
}
