import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:the_ditch/main.dart';
import 'package:the_ditch/application/agent_interactions_controller.dart';
import 'package:the_ditch/design_system/ditch_theme.dart';
import 'package:the_ditch/widgets/inline_question.dart';
import 'agent_interactions_controller_test.dart' show questionRequest;

void main() {
  testWidgets(
    'screenshot choices render inline and send the selected answer once',
    (tester) async {
      final answers = <Map<String, List<String>>>[];
      final request = AgentInteraction(
        request: questionRequest(),
        respond: (_) async {},
        answer: (value) async {
          answers.add(value);
        },
        refresh: () async {},
      );
      final viewport = ConversationViewportController();
      await tester.pumpWidget(
        MaterialApp(
          theme: DitchTheme.dark(),
          home: Scaffold(
            body: Column(
              children: [
                Expanded(
                  child: ConversationTranscript(
                    messages: const [],
                    interactions: [request],
                    viewport: viewport,
                    ready: false,
                    historyError: 'History unavailable',
                  ),
                ),
                AgentInteractionStatusStrip(
                  interactions: [request],
                  working: const Text('Thinking'),
                ),
              ],
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byType(AlertDialog), findsNothing);
      expect(find.text('Waiting for your answer'), findsOneWidget);
      expect(find.text('Thinking'), findsNothing);
      expect(find.text('What happens when you submit?'), findsOneWidget);
      expect(
        tester
            .widget<FilledButton>(
              find.widgetWithText(FilledButton, 'Send answer'),
            )
            .onPressed,
        isNull,
      );
      await tester.tap(find.text('Success, but no email arrives'));
      await tester.pump();
      await tester.tap(find.text('Send answer'));
      await tester.pumpAndSettle();
      expect(answers, [
        {
          'choice': ['Success, but no email arrives'],
        },
      ]);
      expect(find.text('Waiting for Codex'), findsOneWidget);
      request.resolve();
      await tester.pumpAndSettle();
      expect(find.text('Resolved'), findsOneWidget);
      expect(find.text('Success, but no email arrives'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
      request.dispose();
      viewport.dispose();
    },
  );

  testWidgets(
    'custom draft survives card remount and all questions must be answered',
    (tester) async {
      final value = questionRequest();
      (value['questions'] as List).add({
        'id': 'note',
        'header': 'Details',
        'question': 'Any details?',
      });
      final request = AgentInteraction(
        request: value,
        respond: (_) async {},
        answer: (_) async {},
        refresh: () async {},
      );
      Widget card() => MaterialApp(
        home: Scaffold(
          body: SingleChildScrollView(
            child: InlineQuestionCard(interaction: request),
          ),
        ),
      );
      await tester.pumpWidget(card());
      await tester.tap(find.text('Write your own answer'));
      await tester.pump();
      await tester.enterText(find.byType(TextField).first, 'It keeps spinning');
      expect(request.answersComplete, isFalse);
      await tester.pumpWidget(const SizedBox());
      await tester.pumpWidget(card());
      expect(find.text('It keeps spinning'), findsOneWidget);
      await tester.enterText(find.byType(TextField).last, 'Only on mobile');
      await tester.pump();
      expect(request.answersComplete, isTrue);
      await tester.pumpWidget(const SizedBox());
      request.dispose();
    },
  );

  testWidgets(
    'secret input is masked and clears when another client resolves the request',
    (tester) async {
      final request = AgentInteraction(
        request: {
          ...questionRequest(),
          'questions': [
            {
              'id': 'secret',
              'header': 'Secret',
              'question': 'Enter value',
              'isSecret': true,
            },
          ],
        },
        respond: (_) async {},
        answer: (_) async {},
        refresh: () async {},
      );
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(body: InlineQuestionCard(interaction: request)),
        ),
      );
      expect(
        tester.widget<TextField>(find.byType(TextField)).obscureText,
        isTrue,
      );
      await tester.enterText(find.byType(TextField), 'private-value');
      request.resolve();
      await tester.pump();
      expect(request.answerFor('secret'), isEmpty);
      expect(find.byType(TextField), findsNothing);
      expect(find.text('private-value'), findsNothing);
      await tester.pumpWidget(const SizedBox());
      request.dispose();
    },
  );
}
