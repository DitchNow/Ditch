import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:the_ditch/main.dart';
import 'package:the_ditch/data/runtime_models.dart';
import 'package:the_ditch/design_system/ditch_theme.dart';
import 'package:xterm/xterm.dart';
import 'package:the_ditch/widgets/inline_question.dart';

import 'agent_interactions_controller_test.dart' show questionRequest;

class _UnavailableRuntime extends DitchRuntimeClient {
  int statusRequests = 0;

  @override
  Future<RuntimeStatusDto> runtimeStatus() async {
    statusRequests++;
    throw StateError('test connection closed after native readiness');
  }
}

class _ConnectedRuntime extends DitchRuntimeClient {
  _ConnectedRuntime({
    this.environment = 'staging',
    this.wrongSocket = false,
    this.holdConfirmation = false,
  }) : super(deploymentEnvironment: 'staging');

  final String environment;
  final bool wrongSocket;
  final bool holdConfirmation;
  final confirmation = Completer<void>();
  int statusRequests = 0;
  int snapshots = 0;
  final streams = <StreamController<Map<String, dynamic>>>[];

  @override
  Future<RuntimeStatusDto> runtimeStatus() async {
    statusRequests++;
    if (holdConfirmation && statusRequests == 2) await confirmation.future;
    return RuntimeStatusDto(
      identity: 'test',
      pid: 123,
      socketPath: wrongSocket ? '/wrong.sock' : socketPath,
      activeSessionCount: 0,
      attentionCount: 0,
      unreadAttentionCount: 0,
      instanceId: 'test-instance',
      deploymentEnvironment: environment,
      capabilities: {
        'app_server_sessions_v2',
        'persistent_sessions_v1',
        'always_on_web_access_v1',
      },
    );
  }

  @override
  Future<Map<String, dynamic>> snapshot() async {
    snapshots++;
    return {
      'Snapshot': {'projects': [], 'agents': [], 'attention': []},
    };
  }

  @override
  Future<Stream<Map<String, dynamic>>> subscribeEvents() async {
    final stream = StreamController<Map<String, dynamic>>();
    streams.add(stream);
    return stream.stream;
  }

  @override
  Future<Map<String, dynamic>> request(Object body) async => {};
}

class _QuestionsRuntime extends _ConnectedRuntime {
  final answers = <Map<String, dynamic>>[];
  final snapshotBody = <String, dynamic>{
    'event_epoch': 'questions',
    'event_sequence': 1,
    'projects': [
      {'id': 'project', 'name': 'Fixture', 'root': '/tmp/fixture'},
    ],
    'agents': [
      {
        'id': 'agent',
        'project_id': 'project',
        'state': 'AwaitingApproval',
        'user_title': 'Question fixture',
        'can_stop': true,
        'started_at': '2026-01-01T00:00:00Z',
        'updated_at': '2026-01-01T00:00:00Z',
      },
    ],
    'attention': [],
    'permissions': [],
  };

  @override
  Future<Map<String, dynamic>> snapshot() async => {'Snapshot': snapshotBody};

  @override
  Future<Map<String, dynamic>> request(Object body) async {
    if (body is Map && body['AnswerAgentQuestions'] is Map) {
      answers.add(Map<String, dynamic>.from(body['AnswerAgentQuestions']));
      return {'Accepted': true};
    }
    if (body is Map && body.containsKey('RejoinAgent')) {
      throw const DitchRuntimeException('history_unavailable', 'History unavailable');
    }
    return {};
  }
}

class _TerminalRuntime extends _ConnectedRuntime {
  int opens = 0;
  int closes = 0;
  String terminalId = 'terminal';
  final snapshotBody = <String, dynamic>{
    'projects': [
      {'id': 'local', 'name': 'Local fixture', 'root': '/tmp/local-fixture'},
      {
        'id': 'remote',
        'name': 'Remote fixture',
        'root': '/tmp/remote-fixture',
        'execution_target': {
          'kind': 'remote',
          'remote_machine_id': 'host',
          'ssh_host_alias': 'fixture',
        },
      },
    ],
    'agents': [],
    'attention': [],
  };

  @override
  Future<Map<String, dynamic>> snapshot() async => {'Snapshot': snapshotBody};
  @override
  Future<Map<String, dynamic>> openProjectTerminal({
    required String projectId,
    required int columns,
    required int rows,
  }) async {
    opens++;
    terminalId = 'terminal-$opens';
    return {
      'ProjectTerminal': {
        'id': terminalId,
        'project_id': projectId,
        'shell': 'sh',
      },
    };
  }

  @override
  Future<Map<String, dynamic>> projectTerminalStatus(
    String projectId,
  ) async => {
    'ProjectTerminalStatus': {
      'terminal': {'id': terminalId, 'project_id': projectId, 'shell': 'sh'},
      'input_suspended': false,
      'output_available': true,
    },
  };
  @override
  Future<void> resizeProjectTerminal(
    String terminalId,
    int columns,
    int rows,
  ) async {}
  @override
  Future<void> closeProjectTerminal(String id) async {
    closes++;
    streams.single.add({
      'event': {
        'ProjectTerminalExited': {'terminal_id': id},
      },
    });
  }
}

void main() {
  testWidgets(
    'runtime questions stay inline through snapshots and confirmation',
    (tester) async {
      const channel = MethodChannel('the_ditch/application');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        channel,
        (call) async => call.method == 'runtimeAvailable' ? true : null,
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );
      tester.view.physicalSize = const Size(1400, 1000);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final client = _QuestionsRuntime();
      await tester.pumpWidget(
        MaterialApp(
          theme: DitchTheme.dark(),
          home: CommandCenterScreen(
            runtimeClient: client,
            deploymentEnvironment: 'staging',
          ),
        ),
      );
      await tester.pump();
      client.streams.single.add({'event': 'Heartbeat'});
      await tester.pump();
      await tester.pump();
      await tester.tap(find.byKey(const ValueKey('agent-header-agent')));
      await tester.pump(const Duration(milliseconds: 300));
      client.streams.single.add({
        'epoch': 'questions',
        'sequence': 2,
        'event': {'PermissionRequested': questionRequest()},
      });
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));
      expect(find.byType(AlertDialog), findsNothing);
      expect(find.byType(InlineQuestionCard), findsOneWidget);
      expect(find.text('Waiting for your answer'), findsOneWidget);
      await tester.tap(find.text('Success, but no email arrives'));
      await tester.pump();
      expect(client.answers, isEmpty);
      client.snapshotBody['event_sequence'] = 3;
      client.snapshotBody['permissions'] = [questionRequest()];
      client.streams.single.add({
        'event': {'SnapshotReplaced': client.snapshotBody},
      });
      await tester.pump();
      expect(
        tester
            .widget<InlineQuestionCard>(find.byType(InlineQuestionCard))
            .interaction
            .answerFor('choice'),
        'Success, but no email arrives',
      );
      await tester.tap(find.text('Send answer'));
      await tester.pump();
      expect(client.answers, [
        {
          'request_id': 'request',
          'answers': {
            'choice': ['Success, but no email arrives'],
          },
        },
      ]);
      expect(
        find.text('Waiting for Codex to confirm your answer.'),
        findsOneWidget,
      );
      client.streams.single.add({
        'epoch': 'questions',
        'sequence': 4,
        'event': {
          'PermissionResolved': {'request_id': 'request'},
        },
      });
      await tester.pump();
      expect(find.text('Resolved'), findsOneWidget);
      expect(find.text('Send answer'), findsNothing);
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox.shrink());
      unawaited(client.streams.single.close());
    },
  );

  testWidgets(
    'background snapshots preserve the mounted terminal and restart rejects old-session output',
    (tester) async {
      const channel = MethodChannel('the_ditch/application');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        channel,
        (call) async => call.method == 'runtimeAvailable' ? true : null,
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final client = _TerminalRuntime();
      await tester.pumpWidget(
        MaterialApp(
          theme: DitchTheme.dark(),
          home: CommandCenterScreen(
            runtimeClient: client,
            deploymentEnvironment: 'staging',
          ),
        ),
      );
      await tester.pump();
      client.streams.single.add({'event': 'Heartbeat'});
      await tester.pump();
      await tester.pump();
      final view = find.byType(TerminalView);
      expect(view, findsOneWidget);
      final terminal = tester.widget<TerminalView>(view).terminal;
      terminal.write('\x1b[31mred\x1b[0m\r\nnext line');
      final cursor = (terminal.buffer.cursorX, terminal.buffer.cursorY);
      final color = terminal.buffer.lines[0].getForeground(0);
      final rect = tester.getRect(view);
      for (var i = 0; i < 100; i++) {
        client.streams.single.add({
          'event': {'SnapshotReplaced': client.snapshotBody},
        });
        await tester.pump(const Duration(seconds: 3));
      }
      expect(tester.widget<TerminalView>(view).terminal, same(terminal));
      expect((terminal.buffer.cursorX, terminal.buffer.cursorY), cursor);
      expect(terminal.buffer.lines[0].getForeground(0), color);
      expect(terminal.buffer.lines[0].getText(), startsWith('red'));
      expect(terminal.buffer.lines[1].getText(), startsWith('next line'));
      expect(tester.getRect(view), rect);
      expect(client.opens, 1);
      final oldId = client.terminalId;
      await tester.tap(find.byKey(const Key('terminal-restart')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Restart Terminal'));
      await tester.pumpAndSettle();
      expect(client.closes, 1);
      expect(client.opens, 2);
      final fresh = tester.widget<TerminalView>(view).terminal;
      expect(fresh, isNot(same(terminal)));
      client.streams.single.add({
        'event': {
          'ProjectTerminalOutput': {
            'terminal_id': oldId,
            'data': utf8.encode('STALE'),
          },
        },
      });
      client.streams.single.add({
        'event': {
          'ProjectTerminalOutput': {
            'terminal_id': client.terminalId,
            'data': utf8.encode('NEW'),
          },
        },
      });
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 17));
      expect(fresh.buffer.lines[0].getText(), startsWith('NEW'));
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox.shrink());
      unawaited(client.streams.single.close());
    },
  );

  testWidgets('late readiness cannot erase a rejected event subscription', (
    tester,
  ) async {
    var nativeRequests = 0;
    const channel = MethodChannel('the_ditch/application');
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
      call,
    ) async {
      if (call.method == 'runtimeAvailable') {
        nativeRequests++;
        return true;
      }
      return null;
    });
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        channel,
        null,
      ),
    );
    final client = _ConnectedRuntime(holdConfirmation: true);
    await tester.pumpWidget(
      MaterialApp(
        home: CommandCenterScreen(
          runtimeClient: client,
          deploymentEnvironment: 'staging',
        ),
      ),
    );
    await tester.pump();
    expect(client.streams.length, 1);
    client.streams.single.addError(
      const DitchRuntimeException(
        'client_not_authorized',
        'Subscription denied',
      ),
    );
    await tester.pump();
    await tester.pump();
    client.confirmation.complete();
    await tester.pump();
    await tester.pump(const Duration(seconds: 2));
    expect(find.byType(RuntimeRecoveryView), findsOneWidget);
    expect(find.textContaining('Subscription denied'), findsWidgets);
    expect(nativeRequests, 1);
    await tester.pumpWidget(const SizedBox.shrink());
    unawaited(client.streams.single.close());
    expect(tester.takeException(), isNull);
  });

  for (final mismatch in ['environment', 'socket']) {
    testWidgets('rejects wrong $mismatch before reading a snapshot', (
      tester,
    ) async {
      var nativeRequests = 0;
      const channel = MethodChannel('the_ditch/application');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        if (call.method == 'runtimeAvailable') {
          nativeRequests++;
          return true;
        }
        return null;
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );
      final client = _ConnectedRuntime(
        environment: mismatch == 'environment' ? 'production' : 'staging',
        wrongSocket: mismatch == 'socket',
      );
      await tester.pumpWidget(
        MaterialApp(
          home: CommandCenterScreen(
            runtimeClient: client,
            deploymentEnvironment: 'staging',
          ),
        ),
      );
      await tester.pump();
      expect(client.snapshots, 0);
      expect(client.streams, isEmpty);
      expect(find.byType(RuntimeRecoveryView), findsOneWidget);
      expect(find.textContaining('different identity'), findsWidgets);
      await tester.pump(const Duration(seconds: 5));
      expect(nativeRequests, 1);
      await tester.pumpWidget(const SizedBox.shrink());
    });
  }

  testWidgets(
    'short-lived event streams exhaust retries; manual retry recovers',
    (tester) async {
      var nativeRequests = 0;
      const channel = MethodChannel('the_ditch/application');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        if (call.method == 'runtimeAvailable') {
          nativeRequests++;
          return true;
        }
        return null;
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );
      final client = _ConnectedRuntime();
      await tester.pumpWidget(
        MaterialApp(
          home: CommandCenterScreen(
            runtimeClient: client,
            deploymentEnvironment: 'staging',
          ),
        ),
      );
      await tester.pump();
      for (var attempt = 0; attempt < 3; attempt++) {
        expect(client.streams.length, attempt + 1);
        unawaited(client.streams.last.close());
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 500));
        await tester.pump();
      }
      expect(nativeRequests, 3);
      expect(find.byType(RuntimeRecoveryView), findsOneWidget);
      await tester.pump(const Duration(seconds: 5));
      expect(nativeRequests, 3);
      await tester.tap(find.text('Retry Connection'));
      await tester.pump();
      expect(nativeRequests, 4);
      expect(find.byType(RuntimeRecoveryView), findsNothing);
      // A sustained connection replenishes the budget for a later disconnect.
      await tester.pump(const Duration(seconds: 31));
      unawaited(client.streams.last.close());
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 500));
      await tester.pump();
      expect(nativeRequests, 5);
      // Authorization failures are terminal, even with retries remaining.
      client.streams.last.addError(
        const DitchRuntimeException(
          'client_not_authorized',
          'Subscription denied',
        ),
      );
      unawaited(client.streams.last.close());
      await tester.pump();
      await tester.pump();
      expect(find.byType(RuntimeRecoveryView), findsOneWidget);
      expect(find.textContaining('Subscription denied'), findsWidgets);
      await tester.pump(const Duration(seconds: 2));
      expect(nativeRequests, 5);
      await tester.pumpWidget(const SizedBox.shrink());
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'connection races retry twice then allow a fresh manual attempt',
    (tester) async {
      var nativeRequests = 0;
      const channel = MethodChannel('the_ditch/application');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        if (call.method == 'runtimeAvailable') {
          nativeRequests++;
          return true;
        }
        return null;
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );
      final client = _UnavailableRuntime();
      await tester.pumpWidget(
        MaterialApp(home: CommandCenterScreen(runtimeClient: client)),
      );
      await tester.pump();
      expect(nativeRequests, 1);
      expect(find.byType(RuntimeRecoveryView), findsNothing);
      for (var retry = 0; retry < 2; retry++) {
        await tester.pump(const Duration(milliseconds: 500));
        await tester.pump();
      }
      expect(nativeRequests, 3);
      expect(client.statusRequests, 3);
      expect(find.byType(RuntimeRecoveryView), findsOneWidget);
      await tester.pump(const Duration(seconds: 2));
      expect(nativeRequests, 3);
      await tester.tap(find.text('Retry Connection'));
      await tester.pump();
      expect(nativeRequests, 4);
      expect(find.byType(RuntimeRecoveryView), findsNothing);
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump(const Duration(seconds: 1));
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'startup stays pending until native recovery finishes and Retry starts it again',
    (tester) async {
      final attempts = <Completer<bool>>[];
      const channel = MethodChannel('the_ditch/application');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        if (call.method == 'runtimeAvailable') {
          final pending = Completer<bool>();
          attempts.add(pending);
          return pending.future;
        }
        return switch (call.method) {
          'getThemeMode' => 'system',
          'getPaneWidths' => <String, double>{},
          _ => null,
        };
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      await tester.pumpWidget(const TheDitchApp());
      await tester.pump(const Duration(milliseconds: 100));
      expect(attempts, hasLength(1));
      expect(find.text('Starting runtime'), findsOneWidget);
      expect(find.byType(RuntimeRecoveryView), findsNothing);

      attempts.single.completeError(
        PlatformException(
          code: 'runtime_startup_failed',
          message:
              'The previous Ditch Runtime is still shutting down. Click Retry to continue.',
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byType(RuntimeRecoveryView), findsOneWidget);
      expect(find.textContaining('PlatformException'), findsNothing);
      expect(find.textContaining('runtime_startup_failed'), findsNothing);
      expect(find.textContaining('still shutting down'), findsWidgets);

      await tester.tap(find.text('Retry Connection'));
      await tester.pump(const Duration(milliseconds: 100));
      expect(attempts, hasLength(2));
      expect(find.text('Starting runtime'), findsOneWidget);
      expect(find.byType(RuntimeRecoveryView), findsNothing);

      // Disposing the UI during a pending native startup must not update a
      // disposed presentation controller when the result arrives.
      await tester.pumpWidget(const SizedBox.shrink());
      attempts.last.complete(false);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );
}
