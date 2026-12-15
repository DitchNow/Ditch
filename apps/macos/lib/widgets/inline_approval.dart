import 'package:flutter/material.dart';
import '../application/agent_interactions_controller.dart';
import '../data/agent_interaction_models.dart';
export '../application/agent_interactions_controller.dart' show InlineApproval;
export '../data/agent_interaction_models.dart'
    show ApprovalChoice, ApprovalChoiceLabel;

class InlineApprovalCard extends StatelessWidget {
  const InlineApprovalCard({super.key, required this.approval});
  final AgentInteraction approval;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: approval,
    builder: (context, _) {
      return Card(
        child: Padding(
          padding: const EdgeInsets.all(16),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                'Approval required',
                style: Theme.of(context).textTheme.titleSmall,
              ),
              const SizedBox(height: 8),
              Text(
                approval.request['summary']?.toString() ??
                    'The agent is requesting permission.',
              ),
              if (approval.request['command'] case final String command
                  when command.isNotEmpty) ...[
                const SizedBox(height: 8),
                SelectableText(
                  command,
                  style: const TextStyle(fontFamily: 'monospace'),
                ),
              ],
              if (approval.request['target'] case final String target
                  when target.isNotEmpty) ...[
                const SizedBox(height: 8),
                Text('Target: $target'),
              ],
              const SizedBox(height: 12),
              if (approval.resolution != null || approval.expired)
                Text(approval.resolution ?? 'Expired')
              else if (approval.readOnlyMessage case final message?)
                Text(message)
              else ...[
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: [
                    for (final choice in ApprovalChoice.values)
                      OutlinedButton(
                        onPressed: approval.actionable
                            ? () => approval.choose(choice)
                            : null,
                        child: Text(choice.label),
                      ),
                  ],
                ),
                if (!approval.available)
                  const Text('Reconnect to respond to this request.'),
                if (approval.submitting) const Text('Waiting for the runtime…'),
                if (approval.error != null) Text(approval.error!),
                if (approval.uncertain || approval.awaitingConfirmation) ...[
                  Text(
                    approval.awaitingConfirmation
                        ? 'Waiting for the agent to confirm your response. Check status after reconnecting.'
                        : 'Delivery is uncertain. Check status before trying again.',
                  ),
                  TextButton(
                    onPressed: approval.submitting
                        ? null
                        : approval.checkStatus,
                    child: const Text('Check status'),
                  ),
                ],
              ],
            ],
          ),
        ),
      );
    },
  );
}
