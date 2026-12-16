import 'package:flutter/widgets.dart';

enum AttentionKind { approvalRequired, blocked, completed, failed, needsInput }

enum AttentionAction { installProductUpdate }

class AttentionEvent {
  const AttentionEvent({
    required this.id,
    required this.kind,
    required this.icon,
    required this.title,
    required this.body,
    required this.createdAt,
    this.sessionLocalId,
    this.projectId,
    this.projectName,
    this.agentName,
    this.hostId,
    this.hostName,
    this.action,
    this.isRead = false,
  });

  final String id;
  final AttentionKind kind;
  final IconData icon;
  final String title;
  final String body;
  final DateTime createdAt;
  final String? sessionLocalId;
  final String? projectId;
  final String? projectName;
  final String? agentName;
  final String? hostId;
  final String? hostName;
  final AttentionAction? action;
  final bool isRead;

  bool get canOpen => sessionLocalId != null || action != null;
}
