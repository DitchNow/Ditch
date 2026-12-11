import 'dart:async';
import 'package:flutter_test/flutter_test.dart';
import 'package:the_ditch/application/agent_interactions_controller.dart';
import 'package:the_ditch/data/agent_interaction_models.dart';
import 'package:the_ditch/data/runtime_transport.dart';

Map<String, dynamic> questionRequest({
  String id = 'request',
  String agent = 'agent',
  bool sent = false,
}) => {
  'id': id,
  'project_id': 'project',
  'agent_id': agent,
  'action': 'AnswerQuestion',
  'response_pending': sent,
  'created_at': '2026-01-01T00:00:00Z',
  'questions': [
    {
      'id': 'choice',
      'header': 'Result',
      'question': 'What happens when you submit?',
      'isOther': true,
      'options': [
        {
          'label': 'The form shows an error',
          'description': 'An error appears on screen',
        },
        {
          'label': 'Success, but no email arrives',
          'description': 'Submission appears successful',
        },
        {
          'label': 'The anti-bot check will not complete',
          'description': 'Verification is stuck',
        },
      ],
    },
  ],
};

class InteractionClientFixture implements AgentInteractionClient {
  final answers = <Map<String, List<String>>>[];
  final approvals = <ApprovalChoice>[];
  Object? failure;
  Completer<void>? delivery;
  @override
  Future<void> answerQuestions(
    String requestId,
    Map<String, List<String>> values,
  ) async {
    answers.add(values);
    if (failure != null) throw failure!;
    await delivery?.future;
  }

  @override
  Future<void> respondToApproval(
    String requestId,
    ApprovalChoice choice,
  ) async {
    approvals.add(choice);
  }
}

void main() {
  late InteractionClientFixture client;
  late AgentInteractionsController controller;
  late bool online;
  setUp(() {
    client = InteractionClientFixture();
    online = true;
    controller = AgentInteractionsController(
      client: client,
      refresh: () async {},
      isAvailable: (_) => online,
    );
  });
  tearDown(() => controller.dispose());
  AgentInteraction entry() => controller.forAgent('project', 'agent').single;
  void requested(Map<String, dynamic> request, int sequence) =>
      controller.applyEvent(
        {'PermissionRequested': request},
        epoch: 'runtime',
        sequence: sequence,
      );
  void snapshot(
    List requests,
    int sequence, {
    String epoch = 'runtime',
    bool authoritative = true,
  }) => controller.reconcile(
    requests,
    epoch: epoch,
    sequence: sequence,
    authoritative: (_) => authoritative,
  );

  test(
    'drafts survive repeated events, navigation and hydration; requests stay scoped',
    () {
      requested(questionRequest(), 1);
      final original = entry();
      original.selectOption('choice', 'The form shows an error');
      requested(questionRequest(id: 'second', agent: 'other-agent'), 2);
      snapshot([
        questionRequest(),
        questionRequest(id: 'second', agent: 'other-agent'),
      ], 3);
      expect(identical(entry(), original), isTrue);
      expect(entry().answerFor('choice'), 'The form shows an error');
      expect(controller.forAgent('wrong-project', 'agent'), isEmpty);
    },
  );

  test(
    'question answers cannot invoke approval actions and submit only once',
    () async {
      requested(questionRequest(), 1);
      final request = entry();
      request.selectOption('choice', 'The form shows an error');
      await request.choose(ApprovalChoice.session);
      expect(client.approvals, isEmpty);
      client.delivery = Completer<void>();
      final sent = request.submitAnswers();
      await request.submitAnswers();
      expect(client.answers, [
        {
          'choice': ['The form shows an error'],
        },
      ]);
      client.delivery!.complete();
      await sent;
      expect(request.awaitingConfirmation, isTrue);
      expect(request.resolution, isNull);
      await request.submitAnswers();
      expect(client.answers, hasLength(1));
      controller.applyEvent(
        {
          'PermissionResolved': {'request_id': 'request'},
        },
        epoch: 'runtime',
        sequence: 3,
      );
      expect(request.pending, isFalse);
    },
  );

  test(
    'validation is retryable, but unknown delivery requires an authoritative check',
    () async {
      requested(questionRequest(), 1);
      final request = entry();
      request.useCustomAnswer('choice');
      request.setAnswer('choice', '  It spins forever  ');
      client.failure = const DitchRuntimeException(
        'invalid_answers',
        'Invalid answer',
      );
      await request.submitAnswers();
      expect(request.actionable, isTrue);
      client.failure = TimeoutException('lost');
      await request.submitAnswers();
      await request.checkStatus(); // No fresh state: must remain uncertain.
      expect(request.actionable, isFalse);
      await request.submitAnswers();
      expect(client.answers, hasLength(2));
      expect(client.answers.last['choice'], ['It spins forever']);
      snapshot([questionRequest(sent: true)], 2);
      expect(request.actionable, isFalse);
      snapshot([questionRequest()], 1); // Old snapshot cannot undo submission.
      expect(request.awaitingConfirmation, isTrue);
    },
  );

  test(
    'offline snapshot does not resolve a remote request; reconnect restores it',
    () async {
      requested(questionRequest(), 1);
      final request = entry();
      request.selectOption('choice', 'The form shows an error');
      online = false;
      snapshot([], 2, authoritative: false);
      expect(request.pending, isTrue);
      await request.submitAnswers();
      expect(client.answers, isEmpty);
      online = true;
      snapshot([questionRequest()], 3);
      expect(request.actionable, isTrue);
      snapshot([], 4);
      expect(request.pending, isFalse);
    },
  );

  test('explicit resolution survives stale replay and a late rejoin', () {
    requested(questionRequest(), 1);
    controller.applyEvent(
      {
        'PermissionResolved': {'request_id': 'request'},
      },
      epoch: 'runtime',
      sequence: 4,
    );
    snapshot([questionRequest()], 2);
    controller.upsert(questionRequest());
    expect(entry().pending, isFalse);
  });

  test('an old epoch cannot reopen requests after runtime restart', () {
    requested(questionRequest(), 1);
    snapshot([], 0, epoch: 'new-runtime');
    snapshot([questionRequest()], 100);
    expect(entry().pending, isFalse);
  });

  test('authoritative recovery can replace a snapshot-only closure', () {
    requested(questionRequest(), 1);
    snapshot([], 2);
    expect(entry().pending, isFalse);
    snapshot([questionRequest()], 3);
    expect(entry().actionable, isTrue);
  });

  test(
    'secret answers are sent but never retained in the submitted summary',
    () async {
      final value = questionRequest();
      value['questions'] = [
        {
          'id': 'secret',
          'header': 'Token',
          'question': 'Enter the token',
          'isSecret': true,
        },
        {
          'id': 'note',
          'header': 'Note',
          'question': 'Add a note',
          'options': null,
        },
      ];
      requested(value, 1);
      final request = entry();
      request.setAnswer('secret', 'private-value');
      expect(request.answersComplete, isFalse);
      request.setAnswer('note', 'ready');
      await request.submitAnswers();
      expect(client.answers.single['secret'], ['private-value']);
      expect(request.answerFor('secret'), isEmpty);
      expect(request.submittedAnswers!['secret'], ['Hidden answer']);
    },
  );

  test(
    'a second client resolution during submission does not reopen the card',
    () async {
      requested(questionRequest(), 1);
      final request = entry();
      request.selectOption('choice', 'The form shows an error');
      client.delivery = Completer<void>();
      final result = request.submitAnswers();
      controller.applyEvent(
        {
          'PermissionResolved': {'request_id': 'request'},
        },
        epoch: 'runtime',
        sequence: 2,
      );
      client.delivery!.complete();
      await result;
      expect(request.pending, isFalse);
    },
  );
}
