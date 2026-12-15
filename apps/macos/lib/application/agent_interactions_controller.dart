import 'dart:async';
import 'package:flutter/foundation.dart';
import '../data/agent_interaction_models.dart';
import '../data/runtime_transport.dart';

/// Window-owned drafts and presentation. The runtime owns request liveness.
class AgentInteraction extends ChangeNotifier {
  AgentInteraction({
    required Map<String, dynamic> request,
    required this.respond,
    required this.refresh,
    this.answer,
    this.isAvailable,
    this.readOnlyMessage,
  }) : _request = AgentInteractionRequest.fromJson(request) {
    _scheduleExpiry();
  }

  AgentInteractionRequest _request;
  AgentInteractionRequest get details => _request;
  Map<String, dynamic> get request => _request.json;
  final Future<void> Function(ApprovalChoice) respond;
  final Future<void> Function(Map<String, List<String>>)? answer;
  final Future<void> Function() refresh;
  final bool Function()? isAvailable;
  final String? readOnlyMessage;
  final Map<String, String> _answers = {};
  final Set<String> _customAnswers = {};
  Timer? _expiry;
  bool _disposed = false;
  int _requestRevision = 0;
  bool submitting = false;
  bool uncertain = false;
  String? resolution;
  String? error;
  ApprovalChoice? submittedChoice;
  Map<String, List<String>>? submittedAnswers;

  String get id => details.id;
  DateTime get createdAt => details.createdAt;
  DateTime? get expiresAt => details.expiresAt;
  bool get expired => expiresAt?.isBefore(DateTime.now()) ?? false;
  bool get available => isAvailable?.call() ?? true;
  bool get awaitingConfirmation => details.responsePending;
  bool get pending => resolution == null && !expired;
  bool get actionable =>
      !_disposed &&
      pending &&
      readOnlyMessage == null &&
      available &&
      !submitting &&
      !uncertain &&
      !awaitingConfirmation;
  bool get isQuestion => details.isQuestion;
  String answerFor(String id) => _answers[id] ?? '';
  bool isCustom(String id) => _customAnswers.contains(id);
  bool get answersComplete =>
      details.questions.isNotEmpty &&
      details.questions.every(
        (q) =>
            answerFor(q.id).trim().isNotEmpty &&
            answerFor(q.id).length <= 20000,
      );

  void _changed() {
    if (!_disposed) notifyListeners();
  }

  void _scheduleExpiry() {
    _expiry?.cancel();
    final at = expiresAt;
    if (at != null && at.isAfter(DateTime.now())) {
      _expiry = Timer(at.difference(DateTime.now()), () {
        _clearSecrets();
        _changed();
      });
    }
  }

  void updateRequest(Map<String, dynamic> value) {
    final next = AgentInteractionRequest.fromJson(value);
    if (next.id != id ||
        next.projectId != details.projectId ||
        next.agentId != details.agentId ||
        next.isQuestion != isQuestion) {
      return;
    }
    _request = next;
    _requestRevision++;
    resolution = null;
    // Do not turn an in-flight local submission into an actionable request.
    if (!submitting) uncertain = awaitingConfirmation;
    if (!uncertain) error = null;
    _scheduleExpiry();
    _changed();
  }

  void availabilityChanged() => _changed();

  void _clearSecrets() {
    for (final q in details.questions.where((q) => q.isSecret)) {
      _answers.remove(q.id);
    }
  }

  void resolve([String label = 'Resolved']) {
    resolution ??= label;
    error = null;
    _clearSecrets();
    _changed();
  }

  void selectOption(String questionId, String label) {
    if (!actionable) return;
    final q = details.questions.where((q) => q.id == questionId).firstOrNull;
    if (q == null || !q.options.any((o) => o.label == label)) return;
    _customAnswers.remove(questionId);
    _answers[questionId] = label;
    _changed();
  }

  void useCustomAnswer(String questionId) {
    if (!actionable) return;
    final q = details.questions.where((q) => q.id == questionId).firstOrNull;
    if (q == null || !q.allowsText) return;
    if (_customAnswers.add(questionId)) _answers.remove(questionId);
    _changed();
  }

  void setAnswer(String questionId, String text) {
    if (!actionable) return;
    final q = details.questions.where((q) => q.id == questionId).firstOrNull;
    if (q == null || !q.allowsText) return;
    _customAnswers.add(questionId);
    _answers[questionId] = text;
    error = null;
    _changed();
  }

  Future<void> choose(ApprovalChoice choice) async {
    if (isQuestion) return;
    await _submit(() async {
      await respond(choice);
      submittedChoice = choice;
    });
  }

  Future<void> submitAnswers() async {
    if (!isQuestion || !answersComplete || answer == null) return;
    final values = {
      for (final q in details.questions) q.id: [answerFor(q.id).trim()],
    };
    await _submit(() async {
      await answer!(values);
      submittedAnswers = {
        for (final q in details.questions)
          q.id: q.isSecret ? ['Hidden answer'] : values[q.id]!,
      };
      _clearSecrets();
    });
  }

  Future<void> _submit(Future<void> Function() send) async {
    if (!actionable) return;
    submitting = true;
    error = null;
    _changed();
    try {
      await send();
      if (resolution == null) {
        _request = AgentInteractionRequest.fromJson({
          ...request,
          'response_pending': true,
        });
        uncertain = true;
      }
    } on DitchRuntimeException catch (caught) {
      if (caught.code == 'permission_not_found') {
        resolve('No longer awaiting a response');
      } else {
        error = caught.message;
        // Only a proven pre-send validation failure permits editing/retry.
        uncertain = caught.code != 'invalid_answers';
      }
    } on Object {
      error = 'Connection interrupted. The result is not known yet.';
      uncertain = true;
    } finally {
      submitting = false;
      _changed();
    }
  }

  Future<void> checkStatus() async {
    if (_disposed || submitting) return;
    final revision = _requestRevision;
    submitting = true;
    _changed();
    try {
      await refresh();
      if (_requestRevision != revision) uncertain = awaitingConfirmation;
    } on Object {
      error = 'Could not check the request. Reconnect and check again.';
    } finally {
      submitting = false;
      _changed();
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _expiry?.cancel();
    _answers.clear();
    submittedAnswers = null;
    super.dispose();
  }
}

/// Compatibility for existing approval callers; lifecycle lives in one place.
class InlineApproval extends AgentInteraction {
  InlineApproval({
    required super.request,
    required super.respond,
    required super.refresh,
    super.isAvailable,
  });
}

class AgentInteractionsController extends ChangeNotifier {
  AgentInteractionsController({
    required this.client,
    required this.refresh,
    required this.isAvailable,
  });
  final AgentInteractionClient client;
  final Future<void> Function() refresh;
  final bool Function(AgentInteractionRequest) isAvailable;
  final Map<String, AgentInteraction> _entries = {};
  final Map<String, int> _versions = {};
  final Set<String> _resolved = {};
  final Set<String> _retiredEpochs = {};
  String? _epoch;
  int _sequence = 0;

  List<AgentInteraction> forAgent(String projectId, String agentId) => [
    for (final entry in _entries.values)
      if (entry.details.agentId == agentId &&
          entry.details.projectId == projectId)
        entry,
  ]..sort((a, b) => a.createdAt.compareTo(b.createdAt));

  bool _setEpoch(String? epoch) {
    if (epoch == null || epoch == _epoch) return true;
    if (_retiredEpochs.contains(epoch)) return false;
    if (_epoch != null) {
      _retiredEpochs.add(_epoch!);
      for (final entry in _entries.values) {
        entry.resolve('Runtime reconnected');
      }
    }
    _epoch = epoch;
    _sequence = 0;
    _versions.clear();
    _resolved.clear();
    return true;
  }

  void upsert(Map<String, dynamic> request, {int? sequence}) {
    final details = AgentInteractionRequest.fromJson(request);
    final existing = _entries[details.id];
    // Rejoin has no event cursor: it can discover requests but cannot overwrite
    // a newer sequenced update or reopen a resolved request.
    if (sequence == null &&
        (existing != null || _resolved.contains(details.id))) {
      return;
    }
    final version = _versions[details.id] ?? -1;
    if (sequence != null &&
        (sequence < version ||
            (sequence == version &&
                (existing?.resolution != null ||
                    _resolved.contains(details.id) ||
                    (existing?.awaitingConfirmation == true &&
                        !details.responsePending))))) {
      return;
    }
    if (_resolved.contains(details.id)) return;
    if (sequence != null) _versions[details.id] = sequence;
    if (existing != null) {
      existing.updateRequest(request);
    } else {
      final entry = AgentInteraction(
        request: request,
        respond: (choice) => client.respondToApproval(details.id, choice),
        answer: (answers) => client.answerQuestions(details.id, answers),
        refresh: refresh,
        isAvailable: () => isAvailable(details),
      );
      entry.addListener(notifyListeners);
      _entries[details.id] = entry;
    }
    notifyListeners();
  }

  void applyEvent(Map<String, dynamic> event, {String? epoch, int? sequence}) {
    if (!_setEpoch(epoch)) return;
    final revision = sequence ?? _sequence + 1;
    if (revision <= _sequence) return;
    _sequence = revision;
    if (event['PermissionRequested'] case final Map request) {
      upsert(Map<String, dynamic>.from(request), sequence: revision);
    }
    if (event['PermissionResolved'] case final Map resolved) {
      final id = resolved['request_id']?.toString();
      if (id != null) {
        _versions[id] = revision;
        _resolved.add(id);
        _entries[id]?.resolve();
      }
    }
  }

  void reconcile(
    List requests, {
    required String? epoch,
    required int sequence,
    required bool Function(AgentInteractionRequest) authoritative,
  }) {
    if (!_setEpoch(epoch)) return;
    if (sequence < _sequence) return;
    _sequence = sequence;
    final live = <String>{};
    for (final raw in requests.whereType<Map>()) {
      final value = Map<String, dynamic>.from(raw);
      final details = AgentInteractionRequest.fromJson(value);
      live.add(details.id);
      if (authoritative(details)) upsert(value, sequence: sequence);
    }
    for (final entry in _entries.values) {
      if (!live.contains(entry.id) && authoritative(entry.details)) {
        _versions[entry.id] = sequence;
        entry.resolve();
      }
    }
    notifyListeners();
  }

  void availabilityChanged() => notifyListeners();

  void removeAgent(String agentId) {
    final ids = _entries.values
        .where((e) => e.details.agentId == agentId)
        .map((e) => e.id)
        .toList();
    for (final id in ids) {
      final entry = _entries.remove(id)!;
      entry.removeListener(notifyListeners);
      entry.dispose();
    }
  }

  @override
  void dispose() {
    for (final entry in _entries.values) {
      entry.removeListener(notifyListeners);
      entry.dispose();
    }
    super.dispose();
  }
}
