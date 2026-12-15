import 'package:flutter/material.dart';
import '../application/agent_interactions_controller.dart';
import '../data/agent_interaction_models.dart';
import '../design_system/ditch_theme.dart';

class InlineQuestionCard extends StatelessWidget {
  const InlineQuestionCard({super.key, required this.interaction});
  final AgentInteraction interaction;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: interaction,
    builder: (context, _) => Card(
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              'Your answer is needed',
              style: Theme.of(context).textTheme.titleSmall,
            ),
            for (final question in interaction.details.questions) ...[
              const SizedBox(height: 16),
              if (question.header.isNotEmpty)
                Text(
                  question.header,
                  style: Theme.of(context).textTheme.labelLarge,
                ),
              SelectableText(question.question),
              const SizedBox(height: 8),
              if (interaction.submittedAnswers?[question.id]
                  case final List<String> answers)
                Text(
                  answers.join(', '),
                  style: TextStyle(color: context.ditch.mutedText),
                )
              else if (interaction.pending &&
                  interaction.readOnlyMessage == null)
                _QuestionInput(
                  key: ValueKey('${interaction.id}:${question.id}'),
                  question: question,
                  interaction: interaction,
                ),
            ],
            const SizedBox(height: 16),
            if (!interaction.pending)
              Text(interaction.resolution ?? 'Expired')
            else if (interaction.readOnlyMessage case final message?)
              Text(message)
            else ...[
              FilledButton(
                onPressed: interaction.actionable && interaction.answersComplete
                    ? interaction.submitAnswers
                    : null,
                child: Text(
                  interaction.details.questions.length == 1
                      ? 'Send answer'
                      : 'Send answers',
                ),
              ),
              if (!interaction.available)
                const Text('Reconnect to answer this question.'),
              if (interaction.submitting)
                const Text('Waiting for the runtime…'),
              if (interaction.error != null) Text(interaction.error!),
              if (interaction.awaitingConfirmation ||
                  interaction.uncertain) ...[
                Text(
                  interaction.awaitingConfirmation
                      ? 'Waiting for Codex to confirm your answer.'
                      : 'Delivery is uncertain. Check status before trying again.',
                ),
                TextButton(
                  onPressed: interaction.submitting
                      ? null
                      : interaction.checkStatus,
                  child: const Text('Check status'),
                ),
              ],
            ],
          ],
        ),
      ),
    ),
  );
}

class _QuestionInput extends StatefulWidget {
  const _QuestionInput({
    super.key,
    required this.question,
    required this.interaction,
  });
  final AgentQuestion question;
  final AgentInteraction interaction;
  @override
  State<_QuestionInput> createState() => _QuestionInputState();
}

class _QuestionInputState extends State<_QuestionInput> {
  late final _text = TextEditingController(
    text: widget.interaction.answerFor(widget.question.id),
  );

  @override
  void didUpdateWidget(_QuestionInput oldWidget) {
    super.didUpdateWidget(oldWidget);
    final value = widget.interaction.answerFor(widget.question.id);
    if (_text.text != value) {
      _text.value = TextEditingValue(
        text: value,
        selection: TextSelection.collapsed(offset: value.length),
      );
    }
  }

  @override
  void dispose() {
    _text.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final question = widget.question;
    final interaction = widget.interaction;
    final custom =
        question.options.isEmpty || interaction.isCustom(question.id);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        for (final option in question.options)
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: Semantics(
              selected:
                  !custom && interaction.answerFor(question.id) == option.label,
              child: OutlinedButton(
                style: OutlinedButton.styleFrom(
                  alignment: Alignment.centerLeft,
                  padding: const EdgeInsets.all(12),
                ),
                onPressed: interaction.actionable
                    ? () => interaction.selectOption(question.id, option.label)
                    : null,
                child: Row(
                  children: [
                    Icon(
                      !custom &&
                              interaction.answerFor(question.id) == option.label
                          ? Icons.radio_button_checked
                          : Icons.radio_button_off,
                      size: 18,
                    ),
                    const SizedBox(width: 10),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(option.label),
                          if (option.description.isNotEmpty)
                            Text(
                              option.description,
                              style: Theme.of(context).textTheme.bodySmall,
                            ),
                        ],
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        if (question.options.isNotEmpty && question.allowsText)
          TextButton(
            onPressed: interaction.actionable
                ? () => interaction.useCustomAnswer(question.id)
                : null,
            child: const Text('Write your own answer'),
          ),
        if (question.allowsText && custom)
          TextField(
            controller: _text,
            enabled: interaction.actionable,
            obscureText: question.isSecret,
            enableSuggestions: !question.isSecret,
            autocorrect: !question.isSecret,
            maxLength: 20000,
            minLines: 1,
            maxLines: question.isSecret ? 1 : 4,
            decoration: const InputDecoration(
              labelText: 'Your answer',
              counterText: '',
            ),
            onChanged: (value) => interaction.setAnswer(question.id, value),
          ),
      ],
    );
  }
}

/// Waiting is presentation only: the composer must still treat the turn as active.
class AgentInteractionStatusStrip extends StatelessWidget {
  const AgentInteractionStatusStrip({
    super.key,
    required this.interactions,
    required this.working,
  });
  final List<AgentInteraction> interactions;
  final Widget working;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge(List.of(interactions)),
    builder: (context, _) {
      final pending = interactions.where((entry) => entry.pending).toList();
      if (pending.isEmpty) return working;
      final unanswered = pending
          .where((entry) => !entry.awaitingConfirmation && !entry.uncertain)
          .toList();
      final label = unanswered.isNotEmpty
          ? (unanswered.any((entry) => entry.isQuestion)
                ? 'Waiting for your answer'
                : 'Approval required')
          : pending.any(
              (entry) => entry.uncertain && !entry.awaitingConfirmation,
            )
          ? 'Response status unknown'
          : 'Waiting for Codex';
      return Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        child: Text(label, style: TextStyle(color: context.ditch.waiting)),
      );
    },
  );
}
