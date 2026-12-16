import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:the_ditch/data/runtime_models.dart';
import 'package:the_ditch/main.dart';

Map<String, dynamic> _agent(String id, String projectId) => {
  'id': id,
  'project_id': projectId,
  'state': 'Completed',
  'started_at': '2026-01-01T00:00:00Z',
  'updated_at': '2026-01-01T00:00:00Z',
};

class _SnapshotClient extends DitchRuntimeClient {
  _SnapshotClient() : super(socketPath: '/test/runtime.sock');
  final events = StreamController<Map<String, dynamic>>();
  final agents = [
    _agent('agent-a', 'project-a'),
    _agent('agent-b', 'project-b'),
  ];

  Map<String, dynamic> get state => {
    'projects': [
      {'id': 'project-a', 'name': 'Project A', 'root': '/test/a'},
      {'id': 'project-b', 'name': 'Project B', 'root': '/test/b'},
    ],
    'agents': List<Map<String, dynamic>>.of(agents),
    'tasks': [],
    'attention': [],
    'permissions': [],
  };

  void emit(Map<String, dynamic> event) => events.add({'event': event});
  void refresh() => emit({'SnapshotReplaced': state});

  @override
  Future<Map<String, dynamic>> snapshot() async => {'Snapshot': state};

  @override
  Future<Stream<Map<String, dynamic>>> subscribeEvents() async => events.stream;

  @override
  Future<RuntimeStatusDto> runtimeStatus() async => const RuntimeStatusDto(
    identity: 'Test Runtime',
    deploymentEnvironment: 'production',
    pid: 1,
    socketPath: '/test/runtime.sock',
    activeSessionCount: 0,
    attentionCount: 0,
    unreadAttentionCount: 0,
    instanceId: 'test-runtime',
    capabilities: {
      'app_server_sessions_v2',
      'persistent_sessions_v1',
      'always_on_web_access_v1',
    },
  );

  @override
  Future<Map<String, dynamic>> request(Object body) async {
    if (body is Map && body.containsKey('ListAgentMessages')) {
      return {
        'AgentMessages': {'messages': [], 'has_more': false},
      };
    }
    throw const DitchRuntimeException(
      'test_unavailable',
      'Unavailable in test',
    );
  }
}

class _HistoryClient extends _SnapshotClient {
  final history = Completer<Map<String, dynamic>>();
  final cursors = <int?>[];

  Map<String, dynamic> row(int sequence, String role) => {
    'sequence': sequence,
    'message': {
      'agent_id': 'agent-a',
      'role': role,
      'text': 'Saved message $sequence',
      'created_at': DateTime.utc(
        2026,
      ).add(Duration(seconds: sequence)).toIso8601String(),
    },
  };

  @override
  Future<Map<String, dynamic>> request(Object body) async {
    if (body is Map && body['ListAgentMessages'] is Map) {
      final cursor = body['ListAgentMessages']['before_sequence'] as int?;
      cursors.add(cursor);
      if (cursor != null) return history.future;
      return {
        'AgentMessages': {
          'messages': [
            row(101, 'Tool'),
            for (var i = 102; i <= 130; i++) row(i, 'Assistant'),
          ],
          'has_more': true,
          'next_before_sequence': 101,
        },
      };
    }
    return super.request(body);
  }
}

class _TimingClient extends _SnapshotClient {
  static const timing = {
    'turn_id': 'turn-a',
    'footer_message_id': 'final-reply',
    'elapsed_ms': 84000,
    'outcome': 'completed',
  };
  final rejoins = <Map>[];

  Map<String, dynamic> row(
    int sequence,
    String role,
    String text, {
    String? id,
  }) => {
    'sequence': sequence,
    'message': {
      'agent_id': 'agent-a',
      'role': role,
      'text': text,
      'created_at': DateTime.utc(2026, 1, 1, 12, sequence).toIso8601String(),
      'id': ?id,
      if (id != null) 'turn_id': 'turn-a',
    },
  };

  @override
  Future<Map<String, dynamic>> request(Object body) async {
    if (body is Map && body.containsKey('ListAgentMessages')) {
      return {
        'AgentMessages': {
          'messages': [
            for (var i = 1; i <= 25; i++) row(i, 'Assistant', 'Older reply $i'),
            row(26, 'User', 'Recent prompt', id: 'turn-a'),
            row(27, 'Assistant', 'Progress', id: 'progress-reply'),
            row(28, 'Assistant', 'Finished response', id: 'final-reply'),
          ],
          'has_more': false,
        },
      };
    }
    if (body case {'RejoinAgent': final Map request}) {
      rejoins.add(request);
      return {
        'AgentRejoined': {
          'messages': [],
          'next_sequence': 28,
          'has_more': false,
          'permissions': [],
          'turn_timings': [timing],
        },
      };
    }
    return super.request(body);
  }
}

void main() {
  testWidgets('reconnect adds one footer to a loaded reply without scrolling', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(1440, 1000);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    const channel = MethodChannel('the_ditch/application');
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      channel,
      (call) async => switch (call.method) {
        'runtimeAvailable' => true,
        'getPaneWidths' => <String, double>{},
        _ => null,
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        channel,
        null,
      ),
    );
    final client = _TimingClient();
    addTearDown(client.events.close);
    await tester.pumpWidget(
      MaterialApp(home: CommandCenterScreen(runtimeClient: client)),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('agent-header-agent-a')));
    await tester.pumpAndSettle();

    final transcript = find.byType(ConversationTranscript);
    final list = find.descendant(
      of: transcript,
      matching: find.byType(ListView),
    );
    final viewport = tester.widget<ConversationTranscript>(transcript).viewport;
    final footer = find.text('Completed in 1m 24s');
    final reply = find.byKey(const ValueKey('final-reply'));
    expect(footer, findsNothing);
    expect(reply, findsOneWidget);
    for (final (id, minute) in [('turn-a', 26), ('final-reply', 28)]) {
      final row = find.byKey(ValueKey(id));
      final context = tester.element(row);
      final local = DateTime.utc(2026, 1, 1, 12, minute).toLocal();
      final time = MaterialLocalizations.of(context).formatTimeOfDay(
        TimeOfDay.fromDateTime(local),
        alwaysUse24HourFormat: MediaQuery.alwaysUse24HourFormatOf(context),
      );
      expect(
        find.descendant(of: row, matching: find.text(time)),
        findsOneWidget,
      );
    }
    await tester.sendEventToBinding(
      PointerScrollEvent(
        position: tester.getCenter(list),
        scrollDelta: const Offset(0, -180),
      ),
    );
    await tester.pumpAndSettle();
    expect(viewport.isDetached, isTrue);
    final anchor = find.byKey(const ValueKey('persisted:agent-a:24'));
    final anchorY = tester.getTopLeft(anchor).dy;

    // The reply is already behind the cursor. Only its timing arrives.
    client.refresh();
    await tester.pumpAndSettle();
    expect(client.rejoins.single['after_sequence'], 28);
    expect(client.rejoins.single['pending_turn_ids'], ['turn-a']);
    expect(tester.getTopLeft(anchor).dy, closeTo(anchorY, 0.5));
    expect(viewport.unseenCount, 0);
    expect(viewport.isDetached, isTrue);

    viewport.showLatest();
    await tester.pumpAndSettle();
    expect(footer, findsOneWidget);
    expect(find.descendant(of: reply, matching: footer), findsOneWidget);
    expect(find.byKey(const ValueKey('progress-reply')), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pumpAndSettle();
  });

  testWidgets(
    'runtime history and a concurrent live event retain their provenance',
    (tester) async {
      tester.view.physicalSize = const Size(1440, 1000);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      const channel = MethodChannel('the_ditch/application');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        channel,
        (call) async => switch (call.method) {
          'runtimeAvailable' => true,
          'getPaneWidths' => <String, double>{},
          _ => null,
        },
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );
      final client = _HistoryClient();
      addTearDown(client.events.close);
      await tester.pumpWidget(
        MaterialApp(home: CommandCenterScreen(runtimeClient: client)),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('agent-header-agent-a')));
      await tester.pumpAndSettle();
      ConversationTranscript transcript() => tester
          .widget<ConversationTranscript>(find.byType(ConversationTranscript));
      final viewport = transcript().viewport;
      expect(client.cursors, [null]);
      expect(
        transcript().messages.every(
          (m) => m.arrival == ChatMessageArrival.history,
        ),
        isTrue,
      );
      await tester.drag(
        find.descendant(
          of: find.byType(ConversationTranscript),
          matching: find.byType(ListView),
        ),
        const Offset(0, 250),
      );
      await tester.pumpAndSettle();
      for (var i = 0; i < 3; i++) {
        viewport.scrollController.jumpTo(
          viewport.scrollController.position.maxScrollExtent - 30,
        );
        await tester.pumpAndSettle();
      }
      expect(viewport.isNearOldest, isTrue);
      await tester.sendEventToBinding(
        PointerScrollEvent(
          position: tester.getCenter(
            find.descendant(
              of: find.byType(ConversationTranscript),
              matching: find.byType(ListView),
            ),
          ),
          scrollDelta: const Offset(0, -20),
        ),
      );
      await tester.pump();
      expect(client.cursors, [null, 101]);
      client.emit({
        'AgentMessageAppended': {
          'id': 'live-result',
          'agent_id': 'agent-a',
          'role': 'Assistant',
          'text': 'Live result while loading history',
          'created_at': '2026-02-01T00:00:00Z',
        },
      });
      client.history.complete({
        'AgentMessages': {
          'messages': [
            client.row(1, 'User'),
            client.row(2, 'Tool'),
            for (var i = 3; i <= 100; i++) client.row(i, 'Assistant'),
          ],
          'has_more': false,
        },
      });
      await tester.pumpAndSettle();
      expect(viewport.unseenCount, 1);
      expect(client.cursors, [null, 101]);
      expect(
        transcript().messages
            .singleWhere((m) => m.identity == 'live-result')
            .arrival,
        ChatMessageArrival.live,
      );
      expect(
        transcript().messages
            .where((m) => m.identity != 'live-result')
            .every((m) => m.arrival == ChatMessageArrival.history),
        isTrue,
      );
      client.refresh();
      await tester.pumpAndSettle();
      expect(viewport.unseenCount, 1);
      expect(client.cursors, [null, 101]);
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pumpAndSettle();
    },
  );

  testWidgets('background updates preserve explicit agent expansion choices', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(1440, 1000);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    const channel = MethodChannel('the_ditch/application');
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      channel,
      (call) async => switch (call.method) {
        'runtimeAvailable' => true,
        'getPaneWidths' => <String, double>{},
        _ => null,
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        channel,
        null,
      ),
    );
    final client = _SnapshotClient();
    addTearDown(client.events.close);
    await tester.pumpWidget(
      MaterialApp(home: CommandCenterScreen(runtimeClient: client)),
    );
    await tester.pumpAndSettle();

    void expectCollapsed(String id) {
      expect(find.byKey(ValueKey('agent-header-$id')), findsOneWidget);
      expect(find.byType(AgentChatPanel), findsNothing);
    }

    // Initial hydration and repeated background snapshots keep the list closed.
    expectCollapsed('agent-a');
    for (var i = 0; i < 2; i++) {
      client.refresh();
      await tester.pumpAndSettle(const Duration(seconds: 3));
      expectCollapsed('agent-a');
    }

    // An explicit open survives refresh; an explicit collapse does too.
    await tester.tap(find.byKey(const ValueKey('agent-header-agent-a')));
    await tester.pumpAndSettle();
    expect(find.byType(AgentChatPanel), findsOneWidget);
    client.refresh();
    await tester.pumpAndSettle();
    expect(find.byType(AgentChatPanel), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('agent-header-agent-a')));
    await tester.pumpAndSettle();
    for (var i = 0; i < 2; i++) {
      client.refresh();
      await tester.pumpAndSettle(const Duration(seconds: 3));
      expectCollapsed('agent-a');
    }

    // Discovering a new agent must not open it.
    final discovered = _agent('agent-new', 'project-a');
    client.agents.add(discovered);
    client.emit({'AgentChanged': discovered});
    await tester.pumpAndSettle();
    expectCollapsed('agent-new');

    // Removing the open agent must not choose another agent for the user.
    await tester.tap(find.byKey(const ValueKey('agent-header-agent-new')));
    await tester.pumpAndSettle();
    expect(find.byType(AgentChatPanel), findsOneWidget);
    client.agents.remove(discovered);
    client.refresh();
    await tester.pumpAndSettle();
    expectCollapsed('agent-a');

    // Switching projects remains collapsed after later runtime snapshots.
    await tester.tap(find.text('Project B'));
    await tester.pumpAndSettle();
    expectCollapsed('agent-b');
    client.refresh();
    await tester.pumpAndSettle(const Duration(seconds: 3));
    expectCollapsed('agent-b');
    expect(tester.takeException(), isNull);

    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pumpAndSettle();
  });
}
