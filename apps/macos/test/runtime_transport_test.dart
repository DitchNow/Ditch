import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:the_ditch/data/runtime_transport.dart';
import 'package:the_ditch/application/project_terminal_controller.dart';

void main() {
  test(
    'each environment selects its own socket and unknown environments fail',
    () {
      final home = Platform.environment['HOME'] ?? '.';
      for (final entry in {
        'staging': 'The Ditch Staging',
        'production': 'The Ditch',
      }.entries) {
        expect(
          RuntimeTransport(deploymentEnvironment: entry.key).socketPath,
          '$home/Library/Application Support/${entry.value}/ditchd.sock',
        );
      }
      expect(
        RuntimeTransport().socketPath,
        RuntimeTransport.defaultSocketPath(
          deploymentEnvironment: runtimeDeploymentEnvironment,
        ),
      );
      expect(
        () => RuntimeTransport(deploymentEnvironment: 'typo'),
        throwsArgumentError,
      );
      expect(
        RuntimeTransport(socketPath: '/test.sock').socketPath,
        '/test.sock',
      );
    },
  );

  test(
    'a denied subscription surfaces its protocol error and closes the socket',
    () async {
      final directory = await Directory.systemTemp.createTemp('ipc-');
      final server = await ServerSocket.bind(
        InternetAddress('${directory.path}/s', type: InternetAddressType.unix),
        0,
      );
      addTearDown(() async {
        await server.close();
        await directory.delete(recursive: true);
      });
      final disconnected = Completer<void>();
      Socket? peer;
      addTearDown(() => peer?.destroy());
      server.listen((socket) {
        peer = socket;
        socket.listen(
          (_) {
            socket.writeln(
              jsonEncode({
                'body': {
                  'Error': {
                    'code': 'client_not_authorized',
                    'message': 'Subscription denied',
                  },
                },
              }),
            );
          },
          onDone: () {
            if (!disconnected.isCompleted) disconnected.complete();
          },
        );
      });
      final stream = await RuntimeTransport(
        socketPath: '${directory.path}/s',
      ).subscribeEvents();
      await expectLater(
        stream,
        emitsInOrder([
          emitsError(
            isA<DitchRuntimeException>().having(
              (e) => e.code,
              'code',
              'client_not_authorized',
            ),
          ),
          emitsDone,
        ]),
      );
      await disconnected.future.timeout(const Duration(seconds: 2));
    },
  );

  test('cancelling a healthy subscription releases its socket', () async {
    final directory = await Directory.systemTemp.createTemp('ipc-');
    final server = await ServerSocket.bind(
      InternetAddress('${directory.path}/s', type: InternetAddressType.unix),
      0,
    );
    addTearDown(() async {
      await server.close();
      await directory.delete(recursive: true);
    });
    final disconnected = Completer<void>();
    Socket? peer;
    addTearDown(() => peer?.destroy());
    server.listen((socket) {
      peer = socket;
      socket.listen(
        (_) => socket.writeln(
          jsonEncode({
            'body': {'event': 'Heartbeat'},
          }),
        ),
        onDone: () {
          if (!disconnected.isCompleted) disconnected.complete();
        },
      );
    });
    final stream = await RuntimeTransport(
      socketPath: '${directory.path}/s',
    ).subscribeEvents();
    final received = Completer<void>();
    final subscription = stream.listen((event) {
      expect(event['event'], 'Heartbeat');
      if (!received.isCompleted) received.complete();
    });
    await received.future.timeout(const Duration(seconds: 2));
    await subscription.cancel();
    await disconnected.future.timeout(const Duration(seconds: 2));
  });

  test('terminal timeout closes its socket without replaying input', () async {
    final directory = await Directory.systemTemp.createTemp('ipc-');
    final server = await ServerSocket.bind(
      InternetAddress('${directory.path}/s', type: InternetAddressType.unix),
      0,
    );
    final disconnected = Completer<void>();
    var requests = 0;
    server.listen((socket) {
      socket.listen(
        (_) {
          requests++;
        },
        onDone: () {
          socket.destroy();
          disconnected.complete();
        },
      );
    });
    addTearDown(() async {
      await server.close();
      await directory.delete(recursive: true);
    });
    final transport = RuntimeTransport(
      socketPath: '${directory.path}/s',
      terminalTimeout: const Duration(milliseconds: 50),
    );
    await expectLater(
      transport.request({
        'WriteProjectTerminal': {
          'terminal_id': 't',
          'data': [65],
        },
      }),
      throwsA(isA<TimeoutException>()),
    );
    await disconnected.future.timeout(const Duration(seconds: 2));
    expect(requests, 1);
    expect(
      RuntimeTransport.responseTimeout({'GitHub': {}}),
      const Duration(minutes: 12),
    );
    expect(
      RuntimeTransport.responseTimeout({'InstallRemoteRuntime': {}}),
      const Duration(minutes: 5),
    );
  });

  test(
    'event reconnection carries its cursor without treating replayed snapshots as gaps',
    () async {
      final directory = await Directory.systemTemp.createTemp('ipc-');
      final server = await ServerSocket.bind(
        InternetAddress('${directory.path}/s', type: InternetAddressType.unix),
        0,
      );
      final requests = <Map<String, dynamic>>[];
      final peers = <Socket>[];
      server.listen((socket) {
        peers.add(socket);
        utf8.decoder.bind(socket).transform(const LineSplitter()).listen((
          line,
        ) {
          final request = jsonDecode(line) as Map<String, dynamic>;
          requests.add(request['body'] as Map<String, dynamic>);
          void event(int sequence, Object payload) => socket.writeln(
            jsonEncode({
              'body': {
                'epoch': 'epoch',
                'sequence': sequence,
                'event': payload,
              },
            }),
          );
          if (requests.length == 1) {
            event(1, {'SnapshotReplaced': {}});
            event(2, {
              'ProjectTerminalOutput': {
                'terminal_id': 't',
                'data': [65],
              },
            });
          } else {
            event(3, {
              'ProjectTerminalOutput': {
                'terminal_id': 't',
                'data': [66],
              },
            });
            event(4, {'SnapshotReplaced': {}});
          }
        });
      });
      addTearDown(() async {
        for (final peer in peers) {
          peer.destroy();
        }
        await server.close();
        await directory.delete(recursive: true);
      });
      final transport = RuntimeTransport(socketPath: '${directory.path}/s');
      final first = await (await transport.subscribeEvents()).take(2).toList();
      final second = await (await transport.subscribeEvents()).take(2).toList();
      expect(first.first['terminal_output_gap'], isNull);
      expect(requests.last, {
        'SubscribeEventsSince': {'epoch': 'epoch', 'sequence': 2},
      });
      expect(second.first['sequence'], 3);
      expect(second.last['terminal_output_gap'], isNull);
    },
  );
  test(
    '100 ordinary remote snapshots preserve local and remote terminal screens',
    () async {
      final fixture = await _EventFixture.start([
        [
          _event(1, {'SnapshotReplaced': {}}, reset: true),
          for (var seq = 2; seq <= 101; seq++)
            _event(seq, {'SnapshotReplaced': {}}),
        ],
      ]);
      addTearDown(fixture.dispose);
      final terminals = [
        for (final id in ['local', 'remote'])
          ProjectTerminalController(id: id, projectId: id, shell: 'sh'),
      ];
      addTearDown(() {
        for (final terminal in terminals) {
          terminal.dispose();
        }
      });
      for (final terminal in terminals) {
        terminal.terminal.write(
          '\x1b[31mred\x1b[0m\r\nline two\x1b[?1049h\x1b[32mEDITOR',
        );
      }
      final screens = terminals.map((t) => t.terminal).toList();
      final positions = terminals
          .map((t) => (t.terminal.buffer.cursorX, t.terminal.buffer.cursorY))
          .toList();
      final colors = terminals
          .map((t) => t.terminal.buffer.lines[0].getForeground(0))
          .toList();
      final transport = RuntimeTransport(socketPath: fixture.path);
      await for (final frame in (await transport.subscribeEvents()).take(101)) {
        if (frame['terminal_output_gap'] == true) {
          for (final terminal in terminals) {
            terminal.markOutputGap();
          }
        }
      }
      for (var i = 0; i < terminals.length; i++) {
        final terminal = terminals[i];
        expect(terminal.terminal, same(screens[i]));
        expect(terminal.outputGap, isFalse);
        expect(terminal.terminal.isUsingAltBuffer, isTrue);
        expect((
          terminal.terminal.buffer.cursorX,
          terminal.terminal.buffer.cursorY,
        ), positions[i]);
        expect(terminal.terminal.buffer.lines[0].getForeground(0), colors[i]);
        expect(
          terminal.terminal.buffer.lines[0].getText(),
          startsWith('EDITOR'),
        );
      }
    },
  );

  test(
    'duplicate snapshots are suppressed and a discontinuity replays from the accepted cursor',
    () async {
      final fixture = await _EventFixture.start([
        [
          _event(1, {'SnapshotReplaced': {}}, reset: true),
          _event(2, {'SnapshotReplaced': {}}),
          _event(2, {'SnapshotReplaced': {}}),
          _event(4, {'SnapshotReplaced': {}}),
        ],
        [
          _event(3, {'SnapshotReplaced': {}}),
          _event(4, {
            'ProjectTerminalOutput': {
              'terminal_id': 't',
              'data': [65],
            },
          }),
        ],
      ]);
      addTearDown(fixture.dispose);
      final transport = RuntimeTransport(socketPath: fixture.path);
      final accepted = <Map<String, dynamic>>[];
      await expectLater(
        (await transport.subscribeEvents()).forEach(accepted.add),
        throwsA(
          isA<DitchRuntimeException>().having(
            (e) => e.code,
            'code',
            'runtime_event_discontinuity',
          ),
        ),
      );
      expect(accepted.map((e) => e['sequence']), [1, 2]);
      final replay = await (await transport.subscribeEvents()).take(2).toList();
      expect(fixture.requests.last, {
        'SubscribeEventsSince': {'epoch': 'epoch', 'sequence': 2},
      });
      expect(replay.every((e) => e['terminal_output_gap'] != true), isTrue);
    },
  );

  for (final legacy in [false, true]) {
    test('unavailable replay marks one baseline gap, legacy=$legacy', () async {
      final fixture = await _EventFixture.start([
        [
          _event(1, {'SnapshotReplaced': {}}, reset: true),
        ],
        [
          _event(20, {'SnapshotReplaced': {}}, reset: legacy ? null : true),
          _event(21, {'SnapshotReplaced': {}}, reset: legacy ? null : false),
          _event(22, {'SnapshotReplaced': {}}, reset: legacy ? null : false),
        ],
      ]);
      addTearDown(fixture.dispose);
      final transport = RuntimeTransport(socketPath: fixture.path);
      await (await transport.subscribeEvents()).first;
      final frames = await (await transport.subscribeEvents()).take(3).toList();
      expect(frames.where((e) => e['terminal_output_gap'] == true).length, 1);
      expect(frames.first['terminal_output_gap'], isTrue);
    });
  }
}

Map<String, dynamic> _event(
  int sequence,
  Object event, {
  bool? reset = false,
}) => {
  'epoch': 'epoch',
  'sequence': sequence,
  'event': event,
  if (reset != null) 'subscription_reset': reset,
};

class _EventFixture {
  _EventFixture(this.directory, this.server, this.connections);
  final Directory directory;
  final ServerSocket server;
  final List<List<Map<String, dynamic>>> connections;
  final requests = <Map<String, dynamic>>[];
  final peers = <Socket>[];
  String get path => '${directory.path}/s';

  static Future<_EventFixture> start(
    List<List<Map<String, dynamic>>> connections,
  ) async {
    final directory = await Directory.systemTemp.createTemp('events-');
    final server = await ServerSocket.bind(
      InternetAddress('${directory.path}/s', type: InternetAddressType.unix),
      0,
    );
    final fixture = _EventFixture(directory, server, connections);
    server.listen((socket) {
      fixture.peers.add(socket);
      utf8.decoder.bind(socket).transform(const LineSplitter()).listen((line) {
        fixture.requests.add(
          (jsonDecode(line) as Map)['body'] as Map<String, dynamic>,
        );
        final frames = connections[fixture.requests.length - 1];
        for (final frame in frames) {
          socket.writeln(jsonEncode({'body': frame}));
        }
      });
    });
    return fixture;
  }

  Future<void> dispose() async {
    for (final socket in peers) {
      socket.destroy();
    }
    await server.close();
    await directory.delete(recursive: true);
  }
}
