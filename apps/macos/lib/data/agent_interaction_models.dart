enum ApprovalChoice { session, cancel, once }

extension ApprovalChoiceLabel on ApprovalChoice {
  String get label => switch (this) {
    ApprovalChoice.session => 'Approve in this session',
    ApprovalChoice.cancel => 'Cancel',
    ApprovalChoice.once => 'Approve once',
  };
  String get result => switch (this) {
    ApprovalChoice.session => 'Approved in this session',
    ApprovalChoice.cancel => 'Cancelled',
    ApprovalChoice.once => 'Approved once',
  };
}

class AgentQuestionOption {
  const AgentQuestionOption(this.label, this.description);
  final String label;
  final String description;
}

class AgentQuestion {
  AgentQuestion.fromJson(Map value)
    : id = value['id'] as String,
      header = value['header'] as String? ?? '',
      question = value['question'] as String,
      isSecret = value['isSecret'] == true,
      isOther = value['isOther'] == true,
      options = List.unmodifiable([
        for (final option
            in (value['options'] as List? ?? const []).whereType<Map>())
          AgentQuestionOption(
            option['label'] as String,
            option['description'] as String? ?? '',
          ),
      ]);

  final String id;
  final String header;
  final String question;
  final bool isSecret;
  final bool isOther;
  final List<AgentQuestionOption> options;
  bool get allowsText => options.isEmpty || isOther;
}

/// A typed view of the existing PermissionRequest wire contract.
class AgentInteractionRequest {
  AgentInteractionRequest.fromJson(Map<String, dynamic> value)
    : json = Map.unmodifiable(value),
      id = value['id'] as String,
      projectId = value['project_id'] as String? ?? '',
      agentId = value['agent_id']?.toString() ?? '',
      questions = List.unmodifiable([
        for (final question
            in (value['questions'] as List? ?? const []).whereType<Map>())
          AgentQuestion.fromJson(question),
      ]);

  final Map<String, dynamic> json;
  final String id;
  final String projectId;
  final String agentId;
  final List<AgentQuestion> questions;
  bool get isQuestion =>
      questions.isNotEmpty || json['action'] == 'AnswerQuestion';
  bool get responsePending => json['response_pending'] == true;
  DateTime get createdAt =>
      DateTime.tryParse(json['created_at']?.toString() ?? '') ??
      DateTime.fromMillisecondsSinceEpoch(0);
  DateTime? get expiresAt =>
      DateTime.tryParse(json['expires_at']?.toString() ?? '');
}

abstract interface class AgentInteractionClient {
  Future<void> answerQuestions(
    String requestId,
    Map<String, List<String>> answers,
  );
  Future<void> respondToApproval(String requestId, ApprovalChoice choice);
}
