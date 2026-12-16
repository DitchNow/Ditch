import 'package:flutter/material.dart';
import 'data/attention_event.dart';

class HostedProjectActions {
  const HostedProjectActions({
    this.rename,
    this.copyPath,
    this.reveal,
    this.reconnect,
    this.setup,
  });
  final Future<void> Function(String)? rename;
  final VoidCallback? copyPath;
  final VoidCallback? reveal;
  final VoidCallback? reconnect;
  final VoidCallback? setup;
}

/// Presentation only. The sidebar can group hosted projects by their scoped ID.
@immutable
class HostedProject {
  const HostedProject({
    required this.hostId,
    required this.id,
    required this.name,
    required this.hostName,
    this.sshHost,
    this.runningCount = 0,
    this.available = false,
  });
  final String hostId, id, name, hostName;
  final String? sshHost;
  final int runningCount;
  final bool available;
  String get key => '$hostId/$id';
}

abstract class HostedProjectsController extends ChangeNotifier {
  List<HostedProject> get projects;
  String? get selectedKey;
  HostedProject? get selectedProject =>
      projects.where((project) => project.key == selectedKey).firstOrNull;
  bool get agentFocused => false;
  bool get showLocalProjects;
  String? get projectListStatus => null;
  List<AttentionEvent> get notifications => const [];
  void markNotificationsRead() {}
  void openNotification(AttentionEvent event) {}
  Future<void> dismissNotification(AttentionEvent event) async {}
  Future<void> dismissAllNotifications() async {}
  HostedProjectActions projectActions(
    BuildContext context,
    HostedProject project,
  ) => const HostedProjectActions();
  Future<void> prepare() async {}
  Future<({bool available, bool verified})> macVerification() async =>
      (available: false, verified: false);
  Future<bool> verifyMac(BuildContext context) async => false;
  Widget? approvalBanner(BuildContext context) => null;
  void runtimeDisconnected() {}
  void runtimeEvent(Map<String, dynamic> event) {}
  Widget selector(BuildContext context);
  Widget? workspace(
    BuildContext context, {
    bool visible = true,
    bool showInspector = true,
    double inspectorWidth = 340,
    Widget? resizeHandle,
  });
  void select(HostedProject project);
  void selectLocal();
  Future<void> addProject(BuildContext context);
}
