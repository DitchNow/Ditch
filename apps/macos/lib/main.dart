import 'hosted_projects.dart';
export 'hosted_projects.dart';
import 'github_inbox.dart';
import 'data/project_clone_models.dart';
import 'data/project_setup_client.dart';
export 'data/project_setup_client.dart';
import 'widgets/clone_project_dialog.dart';
import 'widgets/github_mark.dart';
import 'widgets/assistant_message_content.dart';
import 'widgets/chat_link_scope.dart';
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' show Random;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:xterm/xterm.dart';

import 'application/command_center_controller.dart';
import 'application/project_terminal_controller.dart';
import 'application/agent_prompt_drafts.dart';
import 'data/prompt_attachment.dart';
import 'widgets/native_file_drop_region.dart';
import 'widgets/prompt_attachments.dart';
import 'application/project_sidebar_controller.dart';
import 'application/product_update_controller.dart';
import 'widgets/update_available_dot.dart';
import 'data/project_models.dart';
import 'data/session_title.dart';
import 'widgets/project_sidebar.dart';

import 'application/task_board_controller.dart';
import 'data/task_models.dart';
import 'task_board.dart';
import 'skills_directory.dart';
import 'release_ui_visibility.dart';
import 'application/skills_controller.dart';
import 'data/commercial_models.dart';
import 'data/runtime_models.dart';
import 'data/attention_event.dart';
import 'data/runtime_transport.dart';
import 'design_system/ditch_theme.dart';
import 'widgets/inline_approval.dart';
import 'widgets/inline_question.dart';
import 'application/agent_interactions_controller.dart';
import 'data/agent_interaction_models.dart';

export 'data/runtime_transport.dart'
    show DitchRuntimeException, parseRuntimeResponseLine;
export 'data/attention_event.dart';
export 'data/commercial_models.dart';
export 'data/project_models.dart';
export 'widgets/project_sidebar.dart';

part 'ollama_ui.dart';
part 'agent_model_picker.dart';
part 'model_defaults.dart';
part 'agent_composer.dart';
part 'tool_integration_ui.dart';
part 'conversation_scroll.dart';

const ditchDeploymentEnvironment = runtimeDeploymentEnvironment;
const ditchRelayOrigin = String.fromEnvironment(
  'DITCH_RELAY_ORIGIN',
  defaultValue: 'https://relay.ditchnow.nl',
);
const _ditchApplicationChannel = MethodChannel('the_ditch/application');

class StagingEnvironmentBanner extends StatelessWidget {
  const StagingEnvironmentBanner({
    required this.relayOrigin,
    this.onOpenRelay,
    this.relayLinkKey,
    super.key,
  });

  final String relayOrigin;
  final VoidCallback? onOpenRelay;
  final Key? relayLinkKey;

  @override
  Widget build(BuildContext context) {
    final relay = Text(relayOrigin, overflow: TextOverflow.ellipsis);
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: Theme.of(context).colorScheme.tertiaryContainer,
        borderRadius: BorderRadius.circular(10),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 5),
            decoration: BoxDecoration(
              color: Theme.of(context).colorScheme.tertiary,
              borderRadius: BorderRadius.circular(999),
            ),
            child: Text(
              'TEST MODE',
              style: TextStyle(
                color: Theme.of(context).colorScheme.onTertiary,
                fontWeight: FontWeight.w700,
                fontSize: 12,
              ),
            ),
          ),
          const SizedBox(width: 12),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text(
                  'Relay',
                  style: TextStyle(fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 2),
                const Text(
                  'Purchases, licenses, pairing, and updates do not affect production.',
                ),
                const SizedBox(height: 4),
                if (onOpenRelay == null)
                  relay
                else
                  Semantics(
                    link: true,
                    child: TextButton(
                      key: relayLinkKey,
                      onPressed: onOpenRelay,
                      style: TextButton.styleFrom(
                        alignment: Alignment.centerLeft,
                        padding: EdgeInsets.zero,
                        minimumSize: Size.zero,
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      ),
                      child: relay,
                    ),
                  ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

Map<String, Object> authorizedCommercialUpdateArguments(
  Map<String, dynamic> release,
) {
  final manifest = (release['manifest'] as Map?)?.cast<String, dynamic>();
  final edition = manifest?['edition']?.toString();
  final releaseId = manifest?['release_id']?.toString();
  final appcastUrl = manifest?['appcast_url']?.toString();
  final artifactUrl = manifest?['artifact_url']?.toString();
  final artifactSize = (manifest?['artifact_size'] as num?)?.toInt();
  final version = manifest?['version']?.toString();
  final build = manifest?['build']?.toString();
  final channel = manifest?['channel']?.toString();
  if ((edition != 'commercial' && edition != 'community') ||
      releaseId == null ||
      releaseId.isEmpty ||
      appcastUrl == null ||
      appcastUrl.isEmpty ||
      artifactUrl == null ||
      artifactUrl.isEmpty ||
      artifactSize == null ||
      artifactSize <= 0 ||
      version == null ||
      version.isEmpty ||
      build == null ||
      build.isEmpty ||
      (channel != 'stable' && channel != 'beta')) {
    throw const FormatException('Authorized release metadata is incomplete.');
  }
  final updateSession = (release['update_session'] as Map?)
      ?.cast<String, dynamic>();
  final bearer = updateSession?['bearer']?.toString();
  final expiresAt = updateSession?['expires_at']?.toString();
  if (bearer == null ||
      bearer.isEmpty ||
      expiresAt == null ||
      expiresAt.isEmpty) {
    throw const FormatException(
      'Relay did not authorize an authenticated update session.',
    );
  }
  return {
    'edition': edition!,
    'release_id': releaseId,
    'appcast_url': appcastUrl,
    'artifact_url': artifactUrl,
    'artifact_size': artifactSize,
    'version': version,
    'build': build,
    'channel': channel!,
    'authorization_bearer': bearer,
    'expires_at': expiresAt,
  };
}

Future<void> startAuthorizedCommercialUpdate(
  Map<String, dynamic> release,
) async {
  final started = await _ditchApplicationChannel.invokeMethod<bool>(
    'installCommercialUpdate',
    authorizedCommercialUpdateArguments(release),
  );
  if (started != true) {
    throw const FormatException('The secure updater could not be started.');
  }
}

void main() {
  runApp(const TheDitchApp());
}

@immutable
class EditionSettingsSection {
  const EditionSettingsSection({
    required this.id,
    required this.icon,
    required this.title,
    required this.subtitle,
    required this.dialogBuilder,
  });

  final String id;
  final IconData icon;
  final String title;
  final String subtitle;
  final Widget Function(DitchRuntimeClient client) dialogBuilder;
}

/// Edition-owned workspace content and navigation, using shared task/agent links.
@immutable
class EditionWorkspace {
  const EditionWorkspace({
    this.projectBuilder,
    this.projectActionBuilder,
    required this.id,
    required this.navigationBuilder,
    required this.builder,
  });
  final String id;
  final Widget Function(DitchRuntimeClient client, DitchProject project)?
  projectBuilder;

  /// Optional Agents header shortcut. Return null for unsupported projects.
  final Widget? Function(DitchProject project, VoidCallback open)?
  projectActionBuilder;
  final Widget Function(
    DitchRuntimeClient client,
    bool selected,
    VoidCallback open,
  )
  navigationBuilder;
  final Widget Function(
    DitchRuntimeClient client,
    void Function(String projectId) openBoard,
    void Function(String agentId) openAgent,
  )
  builder;
}

abstract interface class EditionWorkspaceProvider {
  List<EditionWorkspace> workspaces();
}

abstract interface class EditionHostedProjectsProvider {
  HostedProjectsController hostedProjects(DitchRuntimeClient client);
}

abstract interface class EditionBoardProvider {
  Future<void> runBoardTasks(
    DitchRuntimeClient client,
    String requestId,
    List<Map<String, dynamic>> tasks,
  );
  Future<void> pauseBoardWork(DitchRuntimeClient client);
}

EditionSettingsSection githubIntegrationSettingsSection() =>
    EditionSettingsSection(
      id: 'github',
      icon: Icons.code,
      title: 'GitHub',
      subtitle: 'Repository issues and task imports',
      dialogBuilder: (client) => GitHubSettingsDialog(request: client.request),
    );

abstract interface class EditionSurface {
  const EditionSurface();

  List<EditionSettingsSection> settingsSections(DitchRuntimeClient client);
}

class CommunityEditionSurface implements EditionSurface {
  const CommunityEditionSurface();

  @override
  List<EditionSettingsSection> settingsSections(DitchRuntimeClient client) => [
    githubIntegrationSettingsSection(),
    EditionSettingsSection(
      id: 'remote-mobile',
      icon: Icons.phone_iphone,
      title: 'Remote Control',
      subtitle: 'Optional Commercial upgrade',
      dialogBuilder: (client) => CommercialUpgradeDialog(client: client),
    ),
  ];
}

final ditchThemeMode = ValueNotifier<ThemeMode>(ThemeMode.system);

class TheDitchApp extends StatefulWidget {
  const TheDitchApp({
    this.connectRuntimeOnStart = true,
    this.initialProjects = const [],
    this.editionSurface = const CommunityEditionSurface(),
    this.deploymentEnvironment = ditchDeploymentEnvironment,
    this.relayOrigin = ditchRelayOrigin,
    super.key,
  });

  final bool connectRuntimeOnStart;
  final List<DitchProject> initialProjects;
  final EditionSurface editionSurface;
  final String deploymentEnvironment;
  final String relayOrigin;

  @override
  State<TheDitchApp> createState() => _TheDitchAppState();
}

class _TheDitchAppState extends State<TheDitchApp> {
  static const _applicationChannel = MethodChannel('the_ditch/application');

  @override
  void initState() {
    super.initState();
    unawaited(_loadThemeMode());
  }

  Future<void> _loadThemeMode() async {
    try {
      final stored = await _applicationChannel.invokeMethod<String>(
        'getThemeMode',
      );
      ditchThemeMode.value = switch (stored) {
        'light' => ThemeMode.light,
        'dark' => ThemeMode.dark,
        _ => ThemeMode.system,
      };
    } on MissingPluginException {
      // Widget tests and non-macOS hosts use the system default.
    }
  }

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<ThemeMode>(
      valueListenable: ditchThemeMode,
      builder: (context, themeMode, _) => MaterialApp(
        title: widget.deploymentEnvironment == 'staging'
            ? 'Ditch Staging'
            : 'Ditch',
        debugShowCheckedModeBanner: false,
        theme: DitchTheme.light(),
        darkTheme: DitchTheme.dark(),
        themeMode: themeMode,
        home: CommandCenterScreen(
          connectRuntimeOnStart: widget.connectRuntimeOnStart,
          initialProjects: widget.initialProjects,
          editionSurface: widget.editionSurface,
          deploymentEnvironment: widget.deploymentEnvironment,
          relayOrigin: widget.relayOrigin,
        ),
      ),
    );
  }
}

Future<void> setDitchThemeMode(ThemeMode mode) async {
  ditchThemeMode.value = mode;
  try {
    await const MethodChannel('the_ditch/application').invokeMethod<void>(
      'setThemeMode',
      switch (mode) {
        ThemeMode.light => 'light',
        ThemeMode.dark => 'dark',
        ThemeMode.system => 'system',
      },
    );
  } on MissingPluginException {
    // Tests and non-macOS hosts have no persistence channel.
  }
}

bool isInsideGitWorkTree(String path) {
  var directory = Directory(path).absolute;
  while (true) {
    if (FileSystemEntity.typeSync('${directory.path}/.git') !=
        FileSystemEntityType.notFound) {
      return true;
    }
    final parent = directory.parent;
    if (parent.path == directory.path) {
      return false;
    }
    directory = parent;
  }
}

void upsertProject(List<DitchProject> projects, DitchProject incoming) {
  final incomingPath = incoming.isRemote
      ? incoming.path
      : canonicalProjectPath(incoming.path);
  final index = projects.indexWhere(
    (existing) =>
        (incoming.id != null && existing.id == incoming.id) ||
        (existing.isRemote == incoming.isRemote &&
            existing.sshHostAlias == incoming.sshHostAlias &&
            (existing.isRemote
                    ? existing.path
                    : canonicalProjectPath(existing.path)) ==
                incomingPath),
  );
  if (index >= 0) {
    projects[index] = incoming;
  } else {
    projects.add(incoming);
  }
}

enum AgentProvider { codex }

enum TerminalPresentation { docked, horizontal, vertical, maximized }

enum WorkspaceToolKind { terminal, editor }

enum ProjectFileEntryKind { directory, file, symlink }

class ProjectFileEntry {
  const ProjectFileEntry({
    required this.name,
    required this.relativePath,
    required this.kind,
    required this.size,
  });

  final String name;
  final String relativePath;
  final ProjectFileEntryKind kind;
  final int size;

  bool get isDirectory => kind == ProjectFileEntryKind.directory;
  bool get isFile => kind == ProjectFileEntryKind.file;
}

class ProjectEditorDocument {
  ProjectEditorDocument({
    required this.relativePath,
    required String content,
    required this.revision,
    this.readOnly = false,
  }) : originalContent = content,
       controller = TextEditingController(text: content);

  final String relativePath;
  final TextEditingController controller;
  String originalContent;
  String revision;
  final bool readOnly;
  bool saving = false;
  bool conflict = false;
  String? error;

  bool get dirty => controller.text != originalContent;

  void dispose() => controller.dispose();
}

class ProjectFilesState {
  final Map<String, List<ProjectFileEntry>> directories = {};
  final Set<String> expandedDirectories = {};
  final Set<String> loadingDirectories = {};
  String? error;
  ProjectEditorDocument? document;

  void dispose() => document?.dispose();
}

enum AgentApprovalPreset { ask, approveForMe, fullAccess }

class AgentModelOption {
  const AgentModelOption({
    required this.id,
    required this.displayName,
    this.isDefault = false,
    this.contextWindowTokens,
    this.endpointId,
    this.endpointName,
    this.availabilityError,
    this.toolsDeclared,
  });
  final String id;
  final String displayName;
  final bool isDefault;
  final int? contextWindowTokens;
  final String? endpointId;
  final String? endpointName;
  final String? availabilityError;
  final bool? toolsDeclared;
  String get selectionKey =>
      endpointId == null ? 'openai:$id' : 'oss:$endpointId:$id';
  String get selectionLabel =>
      endpointName == null ? displayName : '$displayName · $endpointName';
}

class CodexInstallationOption {
  const CodexInstallationOption({
    required this.path,
    required this.version,
    required this.selected,
  });

  final String path;
  final String version;
  final bool selected;
}

class CodexReadinessReport {
  const CodexReadinessReport({
    required this.path,
    required this.version,
    required this.compatible,
    required this.authenticated,
    required this.updateSupported,
    required this.doctorSupported,
    required this.issues,
    required this.diagnostics,
  });

  factory CodexReadinessReport.fromResponse(Map<String, dynamic> response) {
    final value = response['CodexReadiness'];
    if (value is! Map) {
      throw const FormatException('Runtime returned invalid Codex readiness.');
    }
    final rawIssues = value['issues'];
    return CodexReadinessReport(
      path: value['path']?.toString(),
      version: value['version']?.toString(),
      compatible: value['compatible'] == true,
      authenticated: value['authenticated'] == true,
      updateSupported: value['update_supported'] == true,
      doctorSupported: value['doctor_supported'] == true,
      issues: rawIssues is List
          ? rawIssues.map((item) => item.toString()).toList()
          : const [],
      diagnostics: value['diagnostics']?.toString(),
    );
  }

  final String? path;
  final String? version;
  final bool compatible;
  final bool authenticated;
  final bool updateSupported;
  final bool doctorSupported;
  final List<String> issues;
  final String? diagnostics;

  bool get ready => path != null && compatible && authenticated;
  bool get readyWithoutOpenAIAuth => path != null && compatible;
}

enum NotificationAuthorizationState {
  notDetermined,
  denied,
  authorized,
  provisional,
  ephemeral,
  unknown,
}

class NotificationReadiness {
  const NotificationReadiness({
    required this.authorization,
    required this.alertsEnabled,
    required this.notificationCenterEnabled,
    required this.soundsEnabled,
  });

  factory NotificationReadiness.fromMap(Map<Object?, Object?> value) {
    final authorization = switch (value['authorizationStatus']?.toString()) {
      'notDetermined' => NotificationAuthorizationState.notDetermined,
      'denied' => NotificationAuthorizationState.denied,
      'authorized' => NotificationAuthorizationState.authorized,
      'provisional' => NotificationAuthorizationState.provisional,
      'ephemeral' => NotificationAuthorizationState.ephemeral,
      _ => NotificationAuthorizationState.unknown,
    };
    return NotificationReadiness(
      authorization: authorization,
      alertsEnabled: value['alertsEnabled'] == true,
      notificationCenterEnabled: value['notificationCenterEnabled'] == true,
      soundsEnabled: value['soundsEnabled'] == true,
    );
  }

  final NotificationAuthorizationState authorization;
  final bool alertsEnabled;
  final bool notificationCenterEnabled;
  final bool soundsEnabled;

  bool get authorized => switch (authorization) {
    NotificationAuthorizationState.authorized ||
    NotificationAuthorizationState.provisional ||
    NotificationAuthorizationState.ephemeral => true,
    _ => false,
  };

  bool get ready => authorized && (alertsEnabled || notificationCenterEnabled);
}

class AgentExecutionSettings extends ChangeNotifier {
  bool _disposed = false;
  AgentExecutionSettings({Map? profile, this.allowsFullAccess = true}) {
    syncProfile(profile);
  }
  final bool allowsFullAccess;
  bool edited = false;
  bool loadingModels = false;
  String? modelError;
  String? ossError;
  bool loadingOssModels = false;
  String? inferenceEndpointId;
  String? boundEndpointId;
  bool providerBound = false;
  bool modelSelected = false;
  int _modelLoad = 0;
  Future<void> inheritModel(DitchRuntimeClient client, String id) async {
    if (providerBound || modelSelected) return;
    final token = ++_modelLoad;
    final defaults = await readModelDefaults(client, id);
    if (_disposed || modelSelected || providerBound || token != _modelLoad) return;
    final choice = defaults['project'] ?? defaults['global'];
    inferenceEndpointId = choice['endpoint'];
    model = choice['model'];
    notifyListeners();
  }
  List<AgentModelOption> ossModels = const [];
  Iterable<AgentModelOption> get allModels => [...models, ...ossModels];
  String? get selectionKey => model == null
      ? null
      : inferenceEndpointId == null
      ? 'openai:$model'
      : 'oss:$inferenceEndpointId:$model';
  List<Map<String, dynamic>> launchSkills = [];
  AgentApprovalPreset approval = AgentApprovalPreset.approveForMe;

  void syncProfile(Map? profile) {
    if (profile == null || edited) return;
    model = profile['model']?.toString();
    inferenceEndpointId = profile['inference_endpoint_id']?.toString();
    boundEndpointId = inferenceEndpointId;
    providerBound = true;
    reasoningEffort = profile['reasoning_effort']?.toString();
    launchSkills = ((profile['skills'] as List?) ?? [])
        .map((s) => Map<String, dynamic>.from(s as Map))
        .toList();
    approval = switch (profile['approval']) {
      'Ask' => AgentApprovalPreset.ask,
      'FullAccess' when allowsFullAccess => AgentApprovalPreset.fullAccess,
      'FullAccess' => AgentApprovalPreset.ask,
      _ => AgentApprovalPreset.approveForMe,
    };
  }

  Future<void> loadModels(
    Future<List<AgentModelOption>> Function() load,
  ) async {
    if (_disposed || loadingModels) return;
    loadingModels = true;
    modelError = null;
    notifyListeners();
    try {
      final result = await load();
      if (!_disposed) setModels(result);
    } on Object catch (error) {
      if (!_disposed) {
        modelError = error is DitchRuntimeException
            ? error.message
            : 'Models unavailable. Retry';
      }
    } finally {
      loadingModels = false;
      if (!_disposed) notifyListeners();
    }
  }

  @override
  void dispose() {
    _disposed = true;
    super.dispose();
  }

  String? model;
  String? reasoningEffort;
  List<AgentModelOption> models = const [];

  Map<String, dynamic> get protocolValue => {
    if (inferenceEndpointId != null)
      'inference_endpoint_id': inferenceEndpointId,
    'transport': 'AppServer',
    'skills': launchSkills,
    'model': model,
    'reasoning_effort': reasoningEffort,
    'approval': switch (approval) {
      AgentApprovalPreset.ask => 'Ask',
      AgentApprovalPreset.approveForMe => 'ApproveForMe',
      AgentApprovalPreset.fullAccess => 'FullAccess',
    },
  };

  void setApproval(AgentApprovalPreset value) {
    if (value == AgentApprovalPreset.fullAccess && !allowsFullAccess) return;
    edited = true;
    approval = value;
    notifyListeners();
  }

  void setModel(String? value) {
    edited = true;
    model = value;
    notifyListeners();
  }

  bool canSelect(AgentModelOption option) =>
      !providerBound || option.endpointId == boundEndpointId;

  void selectOption(AgentModelOption? option) {
    if (providerBound && option?.endpointId != boundEndpointId) return;
    modelSelected = true;
    inferenceEndpointId = option?.endpointId;
    setModel(option?.id);
  }

  Future<void> loadOssModels(
    DitchRuntimeClient client,
    String projectId,
  ) async {
    if (loadingOssModels) return;
    loadingOssModels = true;
    ossError = null;
    notifyListeners();
    try {
      final response = await client.ollamaRequest(projectId, 'List');
      final endpoints = (response['Endpoints'] as List?) ?? const [];
      ossModels = [
        for (final endpoint in endpoints.whereType<Map>())
          if (endpoint['enabled'] == true)
            for (final id in (endpoint['models'] as List? ?? const []))
              AgentModelOption(
                id: id.toString(),
                displayName: id.toString(),
                endpointId: endpoint['id'].toString(),
                endpointName: endpoint['display_name'].toString(),
                availabilityError: endpoint['error']?.toString(),
                toolsDeclared:
                    (endpoint['model_status'] as Map?)?[id]?['tools_declared']
                        as bool?,
              ),
      ];
    } on Object catch (error) {
      ossError = 'OSS models unavailable: $error';
    } finally {
      loadingOssModels = false;
      if (!_disposed) notifyListeners();
    }
  }

  AgentModelOption? get selectedModel =>
      allModels.where((item) => item.selectionKey == selectionKey).firstOrNull;

  void setModels(List<AgentModelOption> value) {
    models = value;
    notifyListeners();
  }
}

// Fallback for standalone widgets; application composers always receive a scope.
final agentExecutionSettings = AgentExecutionSettings();

class AgentSettingsScope extends InheritedWidget {
  const AgentSettingsScope({
    super.key,
    required this.settings,
    required this.loadModels,
    this.runtimeClient,
    this.projectId,
    this.composerProvider,
    required super.child,
  });
  final EditionComposerProvider? composerProvider;
  final AgentExecutionSettings settings;
  final Future<List<AgentModelOption>> Function()? loadModels;
  final DitchRuntimeClient? runtimeClient;
  final String? projectId;
  static AgentSettingsScope? of(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<AgentSettingsScope>();
  @override
  bool updateShouldNotify(AgentSettingsScope oldWidget) =>
      settings != oldWidget.settings ||
      composerProvider != oldWidget.composerProvider ||
      projectId != oldWidget.projectId ||
      runtimeClient != oldWidget.runtimeClient ||
      (loadModels == null) != (oldWidget.loadModels == null);
}

class ProjectTerminalSession extends ProjectTerminalController {
  ProjectTerminalSession({
    required super.id,
    required super.projectId,
    required super.shell,
    super.client,
    super.reconnectTransport,
    super.onAttached,
  });
}

class AgentSession {
  AgentSession({
    required this.localId,
    required this.provider,
    required this.status,
    required this.messages,
    this.projectId,
    this.coordinatorGroup,
    AgentExecutionSettings? executionSettings,
    this.codexThreadId,
    this.codexTitle,
    this.provisionalTitle,
    this.namingFailed = false,
    this.userTitle,
    this.originCodexHome,
    this.currentPrompt,
    this.lastVisibleAction,
    this.resumeBlockReason,
    this.exitCode,
    this.finishedAt,
    this.canStop = false,
    this.messagesLoaded = true,
    this.messagesLoading = false,
    this.hasOlderMessages = false,
    this.allowPrompts = true,
    this.nextBeforeSequence,
    this.historyError,
    this.attachedSkills = const [],
    DateTime? createdAt,
    DateTime? updatedAt,
  }) : executionSettings = executionSettings ?? AgentExecutionSettings(),
       createdAt = createdAt ?? DateTime.now(),
       updatedAt = updatedAt ?? DateTime.now();

  final String localId;
  AgentExecutionSettings executionSettings;
  final String? projectId;
  String? coordinatorGroup;
  final AgentProvider provider;
  final DateTime createdAt;
  AgentStatus status;
  String? codexThreadId;
  String? codexTitle;
  String? provisionalTitle;
  bool namingFailed;
  String? userTitle;
  final String? originCodexHome;
  String? currentPrompt;
  String? lastVisibleAction;
  final String? resumeBlockReason;
  final int? exitCode;
  final DateTime? finishedAt;
  bool canStop;
  DateTime updatedAt;
  final List<AgentChatMessage> messages;
  List<AgentInteraction> interactions = const [];
  bool messagesLoaded;
  bool messagesLoading;
  bool hasOlderMessages;
  bool allowPrompts;
  int? nextBeforeSequence;
  int latestMessageSequence = 0;
  String? historyError;
  String streamingText = '';
  DateTime? streamingCreatedAt;
  final Map<String, AgentTurnTiming> turnTimings = {};
  List<Map<String, dynamic>> attachedSkills;

  Set<String> get pendingTurnIds => {
    for (final message in messages)
      if (message.turnId case final id? when !turnTimings.containsKey(id)) id,
  };

  void mergeTurnTimings(Object? values) {
    if (values is! List) return;
    for (final value in values) {
      if (AgentTurnTiming.fromRuntime(value) case final timing?) {
        turnTimings[timing.turnId] = timing;
      }
    }
  }

  String get displayName => sessionDisplayName(
    userTitle,
    status == AgentStatus.failed && codexTitle == sessionTitlePending
        ? null
        : codexTitle,
    namingFailed: namingFailed || status == AgentStatus.failed,
    provisionalTitle: provisionalTitle,
  );

  bool get hasCodexThread => codexThreadId != null;

  bool get isTerminal =>
      status == AgentStatus.failed || status == AgentStatus.stopped;

  bool get cannotResumeWithoutThread => isTerminal && !hasCodexThread;

  bool get isWorking {
    return status == AgentStatus.starting || status == AgentStatus.working;
  }

  bool get isActive => isWorking || status == AgentStatus.stopping || canStop;
}

void reconcileAgentSession(List<AgentSession> sessions, AgentSession incoming) {
  final matches = sessions
      .where((session) => session.localId == incoming.localId)
      .toList();
  if (matches.isEmpty) {
    sessions.insert(0, incoming);
    return;
  }

  final existing = matches.first;
  existing.executionSettings.syncProfile(
    incoming.executionSettings.protocolValue,
  );
  existing.coordinatorGroup = incoming.coordinatorGroup;
  existing.status = incoming.status;
  existing.attachedSkills = incoming.attachedSkills;
  existing.codexThreadId = incoming.codexThreadId;
  existing.codexTitle = incoming.codexTitle;
  existing.namingFailed = incoming.namingFailed;
  existing.provisionalTitle = incoming.provisionalTitle;
  existing.userTitle = incoming.userTitle;
  existing.currentPrompt = incoming.currentPrompt;
  existing.lastVisibleAction = incoming.lastVisibleAction;
  existing.canStop = incoming.canStop;
  existing.updatedAt = incoming.updatedAt;
  existing.turnTimings.addAll(incoming.turnTimings);
  sessions.removeWhere(
    (session) =>
        session.localId == incoming.localId && !identical(session, existing),
  );
}

List<AgentChatMessage> uniqueRuntimeMessages(
  Iterable<AgentChatMessage> existing,
  Iterable<AgentChatMessage> incoming,
) {
  final identities = existing.map((message) => message.identity).toSet();
  final content = existing.map(agentMessageContentKey).toSet();
  return incoming
      .where(
        (message) =>
            !identities.contains(message.identity) &&
            !content.contains(agentMessageContentKey(message)),
      )
      .toList();
}

String agentMessageContentKey(AgentChatMessage message) =>
    '${message.role.name}\u0000${message.createdAt.toUtc().microsecondsSinceEpoch}\u0000${message.text}';

/// The provider sometimes returns its full HTTP error JSON as a system message.
String? codexModelUnavailableMessage(String text) {
  try {
    final value = jsonDecode(text);
    if (value is! Map || value['error'] is! Map) return null;
    final error = value['error'] as Map;
    if (error['code'] != 'model_not_found' &&
        error['subreason'] != 'model_not_in_accessible_catalog')
      return null;
    final message = error['message']?.toString() ?? '';
    final model = RegExp(r"'([^']{1,100})'").firstMatch(message)?.group(1);
    final selection = model == null ? 'The selected model' : model;
    return '$selection is unavailable for this Mac’s Codex account. Choose another model to continue.';
  } on FormatException {
    return null;
  }
}

class AgentNotificationTarget {
  const AgentNotificationTarget({
    required this.projectId,
    required this.agentId,
    this.attentionId,
  });

  final String projectId;
  final String agentId;
  final String? attentionId;

  static AgentNotificationTarget? fromArguments(Object? arguments) {
    if (arguments is! Map) return null;
    final projectId = arguments['projectId']?.toString();
    final agentId = arguments['agentId']?.toString();
    if (projectId == null ||
        projectId.isEmpty ||
        agentId == null ||
        agentId.isEmpty) {
      return null;
    }
    return AgentNotificationTarget(
      projectId: projectId,
      agentId: agentId,
      attentionId: arguments['attentionId']?.toString(),
    );
  }
}

enum AgentStatus {
  idle,
  starting,
  working,
  stopping,
  completed,
  failed,
  stopped,
}

ProjectAgentSummary summarizeProjectAgents({
  required Iterable<AgentSession> sessions,
  required Iterable<AttentionEvent> attention,
  required String? projectId,
  Set<String> readAttentionIds = const {},
}) {
  final projectSessions = sessions.where(
    (session) => session.projectId == projectId,
  );
  return ProjectAgentSummary(
    runningCount: projectSessions.where((session) => session.isActive).length,
    stoppedCount: projectSessions.where((session) {
      return session.status == AgentStatus.completed ||
          session.status == AgentStatus.failed ||
          session.status == AgentStatus.stopped;
    }).length,
    hasUnreadResult: attention.any(
      (event) =>
          event.projectId == projectId &&
          !event.isRead &&
          !readAttentionIds.contains(event.id) &&
          (event.kind == AttentionKind.completed ||
              event.kind == AttentionKind.failed),
    ),
  );
}

Set<String> unreadResultAttentionIdsForAgent({
  required Iterable<AttentionEvent> attention,
  required String agentId,
  Set<String> readAttentionIds = const {},
}) {
  return attention
      .where(
        (event) =>
            event.sessionLocalId == agentId &&
            !event.isRead &&
            !readAttentionIds.contains(event.id) &&
            (event.kind == AttentionKind.completed ||
                event.kind == AttentionKind.failed),
      )
      .map((event) => event.id)
      .toSet();
}

enum ChatMessageRole { user, assistant, system, tool }

enum ChatMessageArrival { history, live }

enum AgentTurnOutcome { completed, interrupted, failed }

class AgentTurnTiming {
  const AgentTurnTiming({
    required this.turnId,
    required this.footerMessageId,
    required this.elapsed,
    required this.outcome,
  });

  final String turnId;
  final String footerMessageId;
  final Duration elapsed;
  final AgentTurnOutcome outcome;

  static AgentTurnTiming? fromRuntime(Object? value) {
    if (value is! Map) return null;
    final turnId = value['turn_id'];
    final footerMessageId = value['footer_message_id'];
    final milliseconds = value['elapsed_ms'];
    final outcome = switch (value['outcome']) {
      'completed' => AgentTurnOutcome.completed,
      'interrupted' => AgentTurnOutcome.interrupted,
      'failed' => AgentTurnOutcome.failed,
      _ => null,
    };
    if (turnId is! String ||
        footerMessageId is! String ||
        milliseconds is! int ||
        milliseconds < 0 ||
        outcome == null) {
      return null;
    }
    return AgentTurnTiming(
      turnId: turnId,
      footerMessageId: footerMessageId,
      elapsed: Duration(milliseconds: milliseconds),
      outcome: outcome,
    );
  }
}

class AgentChatMessage {
  AgentChatMessage({
    required this.role,
    required this.text,
    required this.createdAt,
    this.turnId,
    this.arrival = ChatMessageArrival.live,
    String? identity,
  }) : identity = identity ?? 'local-message-${_nextChatMessageIdentity++}';

  final String identity;
  final ChatMessageRole role;
  final String text;
  final DateTime createdAt;
  final String? turnId;
  // UI provenance, independent of the persisted identity/content used to dedupe.
  final ChatMessageArrival arrival;
}

int _nextChatMessageIdentity = 1;

class ConversationItem {
  ConversationItem.interaction(AgentInteraction interaction)
    : this._(
        identity: 'interaction:${interaction.id}',
        message: null,
        interaction: interaction,
        toolMessages: const [],
        isActiveToolGroup: false,
      );
  DateTime get createdAt =>
      interaction?.createdAt ??
      message?.createdAt ??
      toolMessages.first.createdAt;

  ConversationItem.message(AgentChatMessage message)
    : this._(
        identity: message.identity,
        message: message,
        toolMessages: const [],
        isActiveToolGroup: false,
      );

  const ConversationItem.toolGroup({
    required String identity,
    required List<AgentChatMessage> toolMessages,
    required bool isActiveToolGroup,
  }) : this._(
         identity: identity,
         message: null,
         toolMessages: toolMessages,
         isActiveToolGroup: isActiveToolGroup,
       );

  const ConversationItem._({
    required this.identity,
    required this.message,
    this.interaction,
    required this.toolMessages,
    required this.isActiveToolGroup,
  });

  final String identity;
  final AgentChatMessage? message;
  final AgentInteraction? interaction;
  final List<AgentChatMessage> toolMessages;
  final bool isActiveToolGroup;

  bool get isToolGroup => toolMessages.isNotEmpty;
}

List<ConversationItem> buildConversationItems(
  List<AgentChatMessage> messages, {
  required bool isWorking,
  List<ConversationItem> previousItems = const [],
}) {
  final previousGroups = <String, String>{
    for (final item in previousItems)
      for (final tool in item.toolMessages) tool.identity: item.identity,
  };
  final items = <ConversationItem>[];
  var segmentStart = 0;
  while (segmentStart < messages.length) {
    var segmentEnd = segmentStart + 1;
    while (segmentEnd < messages.length &&
        messages[segmentEnd].role != ChatMessageRole.user) {
      segmentEnd += 1;
    }
    final tools = messages
        .sublist(segmentStart, segmentEnd)
        .where((message) => message.role == ChatMessageRole.tool)
        .toList(growable: false);
    var emittedTools = false;
    for (var index = segmentStart; index < segmentEnd; index++) {
      final message = messages[index];
      if (message.role == ChatMessageRole.tool) {
        if (!emittedTools) {
          items.add(
            ConversationItem.toolGroup(
              identity:
                  tools
                      .map((tool) => previousGroups[tool.identity])
                      .nonNulls
                      .firstOrNull ??
                  'tool-activity:${tools.first.identity}',
              toolMessages: tools,
              isActiveToolGroup: isWorking && segmentEnd == messages.length,
            ),
          );
          emittedTools = true;
        }
      } else {
        items.add(ConversationItem.message(message));
      }
    }
    segmentStart = segmentEnd;
  }
  return items;
}

List<AgentSession> sessionsForProject(
  Iterable<AgentSession> sessions,
  String? projectId,
) {
  return sessions.where((session) => session.projectId == projectId).toList();
}

void _ignoreAgentSession(AgentSession _) {}
void _ignoreCallback() {}
bool _neverUnreadAgentResult(AgentSession _) => false;

List<AttentionEvent> attentionForProject(
  Iterable<AttentionEvent> events,
  String? projectId,
) {
  return events
      .where((event) => event.projectId == null || event.projectId == projectId)
      .toList();
}

class DitchRuntimeClient
    implements
        ProjectCloneClient,
        RemoteProjectSetupClient,
        ProjectTerminalClient,
        AgentInteractionClient {
  DitchRuntimeClient({
    String? socketPath,
    String deploymentEnvironment = ditchDeploymentEnvironment,
  }) : _transport = RuntimeTransport(
         socketPath: socketPath,
         deploymentEnvironment: deploymentEnvironment,
       );

  final RuntimeTransport _transport;
  final commercialActivationChanges = ValueNotifier<int>(0);
  final installationChanges = ValueNotifier<int>(0);
  bool? _supportsTerminalIo;

  String get socketPath => _transport.socketPath;

  Future<Map<String, dynamic>> request(Object body) async {
    if (_supportsTerminalIo == false &&
        body is Map &&
        body.keys.any((key) => key.toString().contains('ProjectTerminal'))) {
      throw const DitchRuntimeException(
        'terminal_upgrade_required',
        'Update the Ditch runtime before opening or reconnecting terminals.',
      );
    }

    bool usesOss(Object? value) => value is Map
        ? value.containsKey('Ollama') ||
              value['inference_endpoint_id'] != null ||
              value.values.any(usesOss)
        : value is List && value.any(usesOss);
    if (usesOss(body)) {
      final response = await _transport.request('RuntimeStatus');
      final status = response['RuntimeStatus'];
      if (status is! Map ||
          !(status['capabilities'] as List? ?? const []).contains(
            'ollama_inference_v2',
          )) {
        throw const FormatException(
          'Upgrade the Ditch runtime before using OSS models.',
        );
      }
    }
    return _transport.request(body);
  }

  Future<Stream<Map<String, dynamic>>> subscribeEvents() =>
      _transport.subscribeEvents();

  Stream<Map<String, dynamic>> subscribeToolEvents() =>
      _transport.subscribeToolEvents();

  Future<RuntimeStatusDto> runtimeStatus() async {
    final status = RuntimeStatusDto.fromResponse(
      await request('RuntimeStatus'),
    );
    _supportsTerminalIo = status.capabilities.contains(
      'project_terminal_io_v1',
    );
    return status;
  }

  Future<Map<String, dynamic>> shutdownRuntime() {
    return request('Shutdown');
  }

  Future<Map<String, dynamic>> snapshot() {
    return request('Snapshot');
  }

  Future<Map<String, dynamic>> listAgentMessages({
    required String agentId,
    int? beforeSequence,
    int limit = 100,
  }) {
    return request({
      'ListAgentMessages': {
        'agent_id': agentId,
        'before_sequence': beforeSequence,
        'limit': limit,
      },
    });
  }

  Future<Map<String, dynamic>> renameProject({
    required String projectId,
    required String name,
  }) => request({
    'RenameProject': {'project_id': projectId, 'name': name},
  });

  Future<Map<String, dynamic>> createProject({
    required String name,
    required String root,
    required ProjectGitPolicy gitPolicy,
  }) {
    return request({
      'CreateProject': {
        'name': name,
        'root': root,
        'git_policy': switch (gitPolicy) {
          ProjectGitPolicy.requireRepository => 'RequireRepository',
          ProjectGitPolicy.initializeRepository => 'InitializeRepository',
          ProjectGitPolicy.allowOutsideGit => 'AllowOutsideGit',
        },
      },
    });
  }

  @override
  Future<ProjectCloneStatus> startProjectClone({
    required String operationId,
    required String url,
    required String parent,
    required String folder,
    required String name,
  }) async {
    final runtime = await runtimeStatus();
    if (!runtime.capabilities.contains('project_clone_v1')) {
      throw const DitchRuntimeException(
        'clone_unavailable',
        'Update and restart the Ditch runtime to clone projects.',
      );
    }
    return ProjectCloneStatus.fromResponse(
      await request({
        'StartProjectClone': {
          'operation_id': operationId,
          'url': url,
          'parent': parent,
          'folder': folder,
          'name': name,
        },
      }),
    );
  }

  @override
  Future<ProjectCloneStatus> projectCloneStatus(String operationId) async =>
      ProjectCloneStatus.fromResponse(
        await request({
          'ProjectCloneStatus': {'operation_id': operationId},
        }),
      );

  @override
  Future<ProjectCloneStatus> cancelProjectClone(String operationId) async =>
      ProjectCloneStatus.fromResponse(
        await request({
          'CancelProjectClone': {'operation_id': operationId},
        }),
      );

  @override
  Future<ProjectCloneStatus> retryProjectCloneRegistration(
    String operationId,
  ) async => ProjectCloneStatus.fromResponse(
    await request({
      'RetryProjectCloneRegistration': {'operation_id': operationId},
    }),
  );

  Future<List<Map<String, dynamic>>> discoverSshHosts() async {
    final response = await request('DiscoverSshHosts');
    final values = response['SshHosts'];
    return values is List
        ? values
              .whereType<Map>()
              .map((item) => Map<String, dynamic>.from(item))
              .toList()
        : const [];
  }

  Future<String> previewSshHost(Map<String, dynamic> host) async {
    final response = await request({
      'PreviewSshHost': {'host': host},
    });
    return response['SshConfigPreview']?.toString() ?? '';
  }

  Future<void> addSshHost(Map<String, dynamic> host) async {
    await request({
      'AddSshHost': {'host': host},
    });
  }

  Future<Map<String, dynamic>> checkRemoteSetup({
    required String alias,
    String? password,
    bool rememberPassword = false,
    bool trustUnknownHost = false,
  }) async {
    final response = await request({
      'CheckRemoteSetup': {
        'alias': alias,
        'password': password,
        'remember_password': rememberPassword,
        'trust_unknown_host': trustUnknownHost,
      },
    });
    return Map<String, dynamic>.from(response['RemoteSetup'] as Map);
  }

  Future<Map<String, dynamic>> installRemoteRuntime(String alias) async {
    final response = await request({
      'InstallRemoteRuntime': {'alias': alias},
    });
    return Map<String, dynamic>.from(response['RemoteSetup'] as Map);
  }

  Future<Map<String, dynamic>> remoteRuntimeUpdateStatus(String alias) async {
    final response = await request({
      'RemoteRuntimeUpdateStatus': {'alias': alias},
    });
    return Map<String, dynamic>.from(response['RemoteSetup'] as Map);
  }

  Future<Map<String, dynamic>> installRemoteCodex(String alias) async {
    final response = await request({
      'InstallRemoteCodex': {'alias': alias},
    });
    return Map<String, dynamic>.from(response['RemoteSetup'] as Map);
  }

  Future<Map<String, dynamic>> installRemoteGit(String alias) async {
    final response = await request({
      'InstallRemoteGit': {'alias': alias},
    });
    return Map<String, dynamic>.from(response['RemoteSetup'] as Map);
  }

  Future<String> openRemoteCodexAuthentication(String alias) async {
    final response = await request({
      'OpenRemoteCodexAuthentication': {
        'alias': alias,
        'columns': 90,
        'rows': 24,
      },
    });
    return (response['SetupTerminal'] as Map)['id'].toString();
  }

  Future<String> openRemoteCodexSandboxSetup(String alias) async {
    final response = await request({
      'OpenRemoteCodexSandboxSetup': {
        'alias': alias,
        'columns': 90,
        'rows': 24,
      },
    });
    return (response['SetupTerminal'] as Map)['id'].toString();
  }

  Future<void> writeSetupTerminal(String terminalId, List<int> data) async {
    await request({
      'WriteSetupTerminal': {'terminal_id': terminalId, 'data': data},
    });
  }

  Future<Map<String, dynamic>> takeSetupTerminalOutput(
    String terminalId,
  ) async {
    final response = await request({
      'TakeSetupTerminalOutput': {'terminal_id': terminalId},
    });
    return Map<String, dynamic>.from(response['SetupTerminalOutput'] as Map);
  }

  Future<void> resizeSetupTerminal(
    String terminalId,
    int columns,
    int rows,
  ) async {
    await request({
      'ResizeSetupTerminal': {
        'terminal_id': terminalId,
        'columns': columns,
        'rows': rows,
      },
    });
  }

  Future<void> closeSetupTerminal(String terminalId) async {
    await request({
      'CloseSetupTerminal': {'terminal_id': terminalId},
    });
  }

  Future<Map<String, dynamic>> listRemoteDirectory(
    String alias,
    String absolutePath,
  ) async {
    final response = await request({
      'ListRemoteDirectory': {'alias': alias, 'absolute_path': absolutePath},
    });
    return Map<String, dynamic>.from(response['RemoteDirectory'] as Map);
  }

  Future<Map<String, dynamic>> createRemoteProject({
    required String alias,
    required String name,
    required String root,
    required ProjectGitPolicy gitPolicy,
  }) => request({
    'CreateRemoteProject': {
      'ssh_host_alias': alias,
      'name': name,
      'remote_root': root,
      'git_policy': switch (gitPolicy) {
        ProjectGitPolicy.requireRepository => 'RequireRepository',
        ProjectGitPolicy.initializeRepository => 'InitializeRepository',
        ProjectGitPolicy.allowOutsideGit => 'AllowOutsideGit',
      },
    },
  });

  Future<Map<String, dynamic>> deleteProject(String projectId) {
    return request({
      'DeleteProject': {'project_id': projectId},
    });
  }

  Future<Map<String, dynamic>> discoverProjects(String searchRoot) {
    return request({
      'DiscoverProjects': {'search_root': searchRoot},
    });
  }

  Future<Map<String, dynamic>> startCodexSession({
    String? projectId,
    required String projectName,
    required String projectRoot,
    required String prompt,
    Map<String, dynamic>? executionProfile,
    Map<String, dynamic>? turnOptions,
  }) {
    return request({
      'StartCodexSession': {
        'project_id': projectId,
        'project_name': projectName,
        'project_root': projectRoot,
        'prompt': prompt,
        'turn_options': ?turnOptions,
        'mode': 'Exec',
        'execution_profile':
            executionProfile ?? AgentExecutionSettings().protocolValue,
      },
    });
  }

  Future<Map<String, dynamic>> resumeCodexSession({
    required String projectName,
    required String projectRoot,
    required String threadId,
    required String prompt,
    Map<String, dynamic>? executionProfile,
    Map<String, dynamic>? turnOptions,
  }) {
    return request({
      'ResumeCodexSession': {
        'project_name': projectName,
        'project_root': projectRoot,
        'thread_id': threadId,
        'prompt': prompt,
        'turn_options': ?turnOptions,
        'execution_profile':
            executionProfile ?? AgentExecutionSettings().protocolValue,
      },
    });
  }

  Future<Map<String, dynamic>> promptAgent({
    required String agentId,
    required String prompt,
    Map<String, dynamic>? executionProfile,
    Map<String, dynamic>? turnOptions,
  }) {
    return request({
      'PromptAgent': {
        'agent_id': agentId,
        'prompt': prompt,
        'turn_options': ?turnOptions,
        'execution_profile':
            executionProfile ?? AgentExecutionSettings().protocolValue,
      },
    });
  }

  Future<List<AgentModelOption>> listCodexModels({String? projectId}) async {
    final response = await request({
      'ListAgentModels': {'provider': 'Codex', 'project_id': projectId},
    });
    final values = response['AgentModels'];
    if (values is! List) return const [];
    return values.whereType<Map>().map((value) {
      return AgentModelOption(
        id: value['id'].toString(),
        displayName:
            value['display_name']?.toString() ?? value['id'].toString(),
        isDefault: value['is_default'] == true,
        contextWindowTokens: value['context_window_tokens'] is int
            ? value['context_window_tokens'] as int
            : int.tryParse(value['context_window_tokens']?.toString() ?? ''),
      );
    }).toList();
  }

  Future<Map<String, dynamic>> ollamaRequest(
    String projectId,
    Object operation,
  ) async {
    final response = await request({
      'Ollama': {'project_id': projectId, 'operation': operation},
    });
    final value = response['Ollama'];
    if (value is! Map) {
      throw const FormatException('Unexpected OSS endpoint response');
    }
    return Map<String, dynamic>.from(value);
  }

  Future<List<CodexInstallationOption>> discoverCodexInstallations() async {
    final response = await request('DiscoverCodexInstallations');
    final values = response['CodexInstallations'];
    if (values is! List) return const [];
    return values
        .whereType<Map>()
        .map((value) {
          return CodexInstallationOption(
            path: value['path']?.toString() ?? '',
            version: value['version']?.toString() ?? 'Unknown version',
            selected: value['selected'] == true,
          );
        })
        .where((installation) => installation.path.isNotEmpty)
        .toList();
  }

  Future<CodexReadinessReport> checkCodexReadiness() async {
    return CodexReadinessReport.fromResponse(
      await request('CheckCodexReadiness'),
    );
  }

  Future<CodexReadinessReport> updateSelectedCodex() async {
    return CodexReadinessReport.fromResponse(
      await request('UpdateSelectedCodex'),
    );
  }

  Future<Map<String, dynamic>> selectCodexBinary(String path) {
    return request({
      'SelectCodexBinary': {'path': path},
    });
  }

  @override
  Future<Map<String, dynamic>> openProjectTerminal({
    required String projectId,
    required int columns,
    required int rows,
  }) => request({
    'OpenProjectTerminal': {
      'project_id': projectId,
      'columns': columns,
      'rows': rows,
    },
  });

  @override
  Future<void> writeProjectTerminal(String terminalId, List<int> data) async {
    await request({
      'WriteProjectTerminal': {
        'terminal_id': terminalId,
        'data': data,
        'expires_at_ms': DateTime.now().millisecondsSinceEpoch + 5000,
      },
    });
  }

  @override
  Future<Map<String, dynamic>> projectTerminalStatus(String projectId) =>
      request({
        'GetProjectTerminalStatus': {'project_id': projectId},
      });

  @override
  Future<void> resumeProjectTerminalInput(String terminalId) async {
    await request({
      'ResumeProjectTerminalInput': {'terminal_id': terminalId},
    });
  }

  @override
  Future<void> resizeProjectTerminal(
    String terminalId,
    int columns,
    int rows,
  ) async {
    await request({
      'ResizeProjectTerminal': {
        'terminal_id': terminalId,
        'columns': columns,
        'rows': rows,
      },
    });
  }

  @override
  Future<void> closeProjectTerminal(String terminalId) async {
    await request({
      'CloseProjectTerminal': {'terminal_id': terminalId},
    });
  }

  Future<Map<String, dynamic>> listProjectDirectory({
    required String projectId,
    required String relativePath,
  }) => request({
    'ListProjectDirectory': {
      'project_id': projectId,
      'relative_path': relativePath,
    },
  });

  Future<Map<String, dynamic>> readProjectFile({
    required String projectId,
    required String relativePath,
  }) => request({
    'ReadProjectFile': {'project_id': projectId, 'relative_path': relativePath},
  });

  Future<Map<String, dynamic>> writeProjectFile({
    required String projectId,
    required String relativePath,
    required String? expectedRevision,
    required String content,
  }) => request({
    'WriteProjectFile': {
      'project_id': projectId,
      'relative_path': relativePath,
      'expected_revision': expectedRevision,
      'content': content,
    },
  });

  Future<Map<String, dynamic>> stopAgent(String agentId) {
    return request({
      'StopAgent': {'agent_id': agentId},
    });
  }

  Future<Map<String, dynamic>> deleteAgent(String agentId) {
    return request({
      'DeleteAgent': {'agent_id': agentId},
    });
  }

  Future<Map<String, dynamic>> renameAgent(String agentId, String? title) {
    return request({
      'RenameAgent': {'agent_id': agentId, 'title': title},
    });
  }

  Future<Map<String, dynamic>> approvePermission(
    String requestId, {
    bool forSession = false,
  }) {
    return request({
      forSession ? 'ApprovePermissionForSession' : 'ApprovePermission': {
        'request_id': requestId,
      },
    });
  }

  Future<Map<String, dynamic>> denyPermission(String requestId) {
    return request({
      'DenyPermission': {'request_id': requestId, 'reason': 'Denied by user'},
    });
  }

  @override
  Future<void> answerQuestions(
    String requestId,
    Map<String, List<String>> answers,
  ) async {
    final response = await request({
      'AnswerAgentQuestions': {'request_id': requestId, 'answers': answers},
    });
    if (response['Accepted'] != true) {
      throw const FormatException('Missing answer acknowledgement');
    }
  }

  @override
  Future<void> respondToApproval(
    String requestId,
    ApprovalChoice choice,
  ) async {
    final response = choice == ApprovalChoice.cancel
        ? await denyPermission(requestId)
        : await approvePermission(
            requestId,
            forSession: choice == ApprovalChoice.session,
          );
    if (response['Accepted'] != true) {
      throw const FormatException('Missing approval acknowledgement');
    }
  }

  Future<Map<String, dynamic>> dismissAttention(String attentionId) {
    return request({
      'DismissAttention': {'attention_id': attentionId},
    });
  }

  Future<Map<String, dynamic>> markAllAttentionRead() {
    return request('MarkAllAttentionRead');
  }

  Future<Map<String, dynamic>> markAttentionRead(List<String> attentionIds) {
    return request({
      'MarkAttentionRead': {'attention_ids': attentionIds},
    });
  }

  Future<CommercialOfferCatalog> commercialOffers() async {
    final response = await request('CommercialOffers');
    return CommercialOfferCatalog.fromJson(
      (response['CommercialOffers'] as Map).cast<String, dynamic>(),
    );
  }

  Future<Map<String, dynamic>> createCommercialCheckout(String offerId) async {
    final response = await request({
      'CreateCommercialCheckout': {'offer_id': offerId},
    });
    return (response['CommercialCheckout'] as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> commercialEntitlement() async {
    final response = await request('CommercialEntitlement');
    return (response['CommercialEntitlement'] as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> redeemCommercialLicense(
    String licenseKey,
  ) async {
    return submitLicense(licenseKey, null, false);
  }

  Future<Map<String, dynamic>> reenrollRemovedMac(String licenseKey) async {
    final response = await request({
      'ReenrollRemovedMac': {'license_key': licenseKey},
    });
    final result = (response['CommercialEntitlement'] as Map)
        .cast<String, dynamic>();
    installationChanges.value++;
    commercialActivationChanges.value++;
    return result;
  }

  Future<Map<String, dynamic>> submitLicense(
    String licenseKey,
    int? generation,
    bool recover,
  ) async {
    final random = Random.secure();
    final bytes = List.generate(16, (_) => random.nextInt(256));
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    final hex = bytes.map((b) => b.toRadixString(16).padLeft(2, '0')).join();
    final response = await request({
      'RedeemCommercialLicense': {
        'license_key': licenseKey,
        'operation_id': '${hex.substring(0, 8)}-${hex.substring(8, 12)}-${hex.substring(12, 16)}-${hex.substring(16, 20)}-${hex.substring(20)}',
        if (generation != null) 'expected_authority_generation': generation,
        if (recover) 'enable_disabled': true,
      },
    });
    commercialActivationChanges.value++;
    return (response['CommercialEntitlement'] as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> commercialBillingManagement() async {
    final response = await request('CommercialBillingManagement');
    return (response['CommercialBillingManagement'] as Map)
        .cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> activateCommercialDevice() async {
    final response = await request('ActivateCommercialDevice');
    commercialActivationChanges.value++;
    return (response['CommercialEntitlement'] as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> currentCommunityRelease() async {
    final response = await request('CurrentCommunityRelease');
    return (response['CommercialRelease'] as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> releaseForLicense(
    DitchCurrentLicense license, {
    bool forInstallation = false,
  }) => license.hasCommercialAccess
      ? forInstallation
            ? currentCommercialRelease()
            : checkCommercialRelease()
      : forInstallation
      ? currentCommunityRelease()
      : checkCommunityRelease();

  Future<Map<String, dynamic>> currentCommercialRelease() async {
    final response = await request('CurrentCommercialRelease');
    return (response['CommercialRelease'] as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> checkCommunityRelease() async {
    final response = await request('CheckCommunityRelease');
    return (response['CommercialRelease'] as Map).cast<String, dynamic>();
  }

  Future<Map<String, dynamic>> checkCommercialRelease() async {
    final response = await request('CheckCommercialRelease');
    return (response['CommercialRelease'] as Map).cast<String, dynamic>();
  }
}

DitchProject? parseRuntimeProject(Object? value) {
  if (value is! Map<String, dynamic>) {
    return null;
  }
  final name = value['name']?.toString();
  final root = value['root']?.toString();
  if (name == null || name.isEmpty || root == null || root.isEmpty) {
    return null;
  }
  final gitPolicy = switch (value['git_policy']?.toString()) {
    'AllowOutsideGit' => ProjectGitPolicy.allowOutsideGit,
    'InitializeRepository' => ProjectGitPolicy.initializeRepository,
    _ => ProjectGitPolicy.requireRepository,
  };
  final target = value['execution_target'];
  final remote = target is Map && target['kind']?.toString() == 'remote';
  return DitchProject(
    id: value['id']?.toString(),
    name: name,
    path: root,
    gitPolicy: gitPolicy,
    remoteMachineId: remote ? target['remote_machine_id']?.toString() : null,
    sshHostAlias: remote ? target['ssh_host_alias']?.toString() : null,
  );
}

ProductUpdateController productUpdateController(DitchRuntimeClient client) =>
    ProductUpdateController(
      loadContext: () async => (
        runtime: await client.runtimeStatus(),
        license: DitchCurrentLicense.fromEntitlement(
          await client.commercialEntitlement(),
        ),
      ),
      fetchRelease: (license, {required forInstallation}) =>
          client.releaseForLicense(license, forInstallation: forInstallation),
    );

class CommandCenterScreen extends StatefulWidget {
  const CommandCenterScreen({
    this.connectRuntimeOnStart = true,
    this.runtimeClient,
    this.updates,
    this.initialProjects = const [],
    this.editionSurface = const CommunityEditionSurface(),
    this.deploymentEnvironment = ditchDeploymentEnvironment,
    this.relayOrigin = ditchRelayOrigin,
    super.key,
  });

  final bool connectRuntimeOnStart;
  final DitchRuntimeClient? runtimeClient;
  final ProductUpdateController? updates;
  final List<DitchProject> initialProjects;
  final EditionSurface editionSurface;
  final String deploymentEnvironment;
  final String relayOrigin;

  @override
  State<CommandCenterScreen> createState() => _CommandCenterScreenState();
}

class _CommandCenterScreenState extends State<CommandCenterScreen>
    with WidgetsBindingObserver {
  static const _defaultProjectSidebarWidth = 240.0;
  static const _defaultInspectorWidth = 320.0;
  static const _minimumProjectSidebarWidth = 160.0;
  static const _minimumInspectorWidth = 220.0;
  static const _minimumAgentsWidth = 320.0;
  static const _splitterExtent = 9.0;
  static const _defaultStartPrompt = '';
  static const _applicationChannel = MethodChannel('the_ditch/application');

  late final _projectSidebar = ProjectSidebarController(
    initialScope: widget.initialProjects.firstOrNull?.isRemote == true
        ? ProjectScope.remote
        : ProjectScope.local,
  );

  Future<void> _loadProjectSidebar() async {
    await _projectSidebar.load();
    if (mounted) _projectSidebar.reconcileProjects(_projects);
  }

  final _idleChatViewport = ConversationViewportController();
  final _chatViewports = <String, ConversationViewportController>{};
  final _agentListController = ScrollController();
  final _idleComposerKey = GlobalKey<AgentComposerState>();
  final _composerKeys = <String, GlobalKey<AgentComposerState>>{};
  final _promptDrafts = AgentPromptDrafts();
  int _composerFocusGeneration = 0;
  late final _runtimeClient =
      widget.runtimeClient ??
      DitchRuntimeClient(deploymentEnvironment: widget.deploymentEnvironment);
  late final _tasks = TaskBoardController(request: _runtimeClient.request);
  late final HostedProjectsController? _hostedProjects =
      widget.editionSurface is EditionHostedProjectsProvider
      ? (widget.editionSurface as EditionHostedProjectsProvider).hostedProjects(
          _runtimeClient,
        )
      : null;
  void _hostedChanged() {
    if (mounted) setState(() {});
  }

  EditionWorkspace? _editionWorkspace;
  void _openEditionWorkspace(EditionWorkspace workspace) {
    setState(() {
      _editionWorkspace = workspace;
      _showBoard = false;
      _showSkills = false;
      _focusedAgentLocalId = null;
    });
  }

  bool _showBoard = false;
  bool _showSkills = false;
  String? _boardProjectId;
  List<TaskProjectOption> get _taskProjects => [
    for (final p in _projects)
      if (p.id != null) TaskProjectOption(p.id!, p.name, remote: p.isRemote),
  ];
  void _openBoard([String? projectId]) {
    setState(() {
      _editionWorkspace = null;
      _showSkills = false;
      _showBoard = true;
      _boardProjectId = projectId;
      _focusedAgentLocalId = null;
    });
    unawaited(_tasks.refresh());
  }

  void _openTaskAgent(String id) {
    _hostedProjects?.selectLocal();
    final session = _agentSessionByLocalId(id);
    if (session == null) {
      unawaited(_tasks.refresh());
      return;
    }
    setState(() {
      _editionWorkspace = null;
      _showSkills = false;
      _showBoard = false;
      final project = _projects
          .where((p) => p.id == session.projectId)
          .firstOrNull;
      if (project != null) {
        _selectedProjectKey = _projectKey(project);
        _projectSidebar.revealProject(project);
      }
      _expandedAgentLocalId = id;
      _focusedAgentLocalId = null;
    });
    unawaited(_loadAgentMessages(session));
  }

  Future<void> _chooseTaskForAgent() async {
    _openBoard(_selectedProject.id);
    final tasks = _tasks.tasks
        .where(
          (t) =>
              t.projectId == _selectedProject.id &&
              !t.archived &&
              !t.running &&
              t.column != TaskColumn.done &&
              t.column != TaskColumn.inReview,
        )
        .toList();
    final selected = await showDialog<String>(
      context: context,
      builder: (context) => SimpleDialog(
        title: const Text('Choose a task'),
        children: [
          SimpleDialogOption(
            onPressed: () => Navigator.pop(context, 'create'),
            child: const Text('Create a new task…'),
          ),
          for (final task in tasks)
            SimpleDialogOption(
              onPressed: () => Navigator.pop(context, task.id),
              child: Text(task.title),
            ),
        ],
      ),
    );
    if (!mounted || selected == null) return;
    final task = selected == 'create'
        ? await showTaskEditor(
            context,
            _tasks,
            _taskProjects,
            projectId: _selectedProject.id,
          )
        : _tasks.task(selected);
    if (mounted && task != null) {
      await showTaskInspector(
        context,
        _tasks,
        task,
        _taskProjects,
        () => _settingsForProject(_selectedProject.id).protocolValue,
        _openTaskAgent,
      );
    }
  }

  final _presentation = CommandCenterController();
  int _nextAgentSessionId = 1;
  int _nextAttentionId = 1;
  late final List<DitchProject> _projects;
  final _attention = <AttentionEvent>[];
  final _readAttentionIds = <String>{};
  final Map<String, ProjectTerminalSession> _projectTerminals = {};
  bool _runtimeSubscriptionReady = false;
  final Map<String, ProjectFilesState> _projectFiles = {};
  final Map<String, String> _remoteHostStatus = {};
  late final _interactions = AgentInteractionsController(
    client: _runtimeClient,
    refresh: () async {
      final snapshot = await _runtimeClient.snapshot();
      if (mounted) _hydrateRuntimeSnapshot(snapshot);
    },
    isAvailable: (request) =>
        _presentation.value.connection == RuntimeConnectionPhase.connected &&
        _interactionHostOnline(request),
  );
  final Set<String> _pendingMessageRefresh = {};
  final Map<String, AgentExecutionSettings> _projectExecutionSettings = {};
  bool get _hasModelDefaults =>
      _runtimeStatus?.capabilities.contains('model_defaults_v1') == true;

  void _refreshModels() {
    for (final entry in _projectExecutionSettings.entries) {
      _loadDefault(entry.key, entry.value);
    }
  }

  void _loadDefault(String? id, AgentExecutionSettings settings) {
    if (!_hasModelDefaults ||
        id == null ||
        !_projects.any((p) => p.id == id && !p.isRemote)) {
      return;
    }
    // Submit reads again and reports errors before launching a turn.
    unawaited(settings.inheritModel(_runtimeClient, id).catchError((Object _) {}));
  }

  AgentExecutionSettings _settingsForProject(String? id) =>
      _projectExecutionSettings.putIfAbsent(id ?? _selectedProject.path, () {
        final settings = AgentExecutionSettings();
        _loadDefault(id, settings);
        return settings;
      });

  StreamSubscription<Map<String, dynamic>>? _runtimeEvents;
  late final _productUpdates =
      widget.updates ?? productUpdateController(_runtimeClient);
  final _announcedProductReleases = <String>{};
  RuntimeStatusDto? _runtimeStatus;
  String? _runtimeInstanceId;
  Timer? _runtimeReconnectTimer;
  Timer? _runtimeStableTimer;
  int _runtimeConnectionAttempt = 0;
  bool _runtimeConnecting = false;
  int _runtimeConnectionRetries = 0;
  bool _runtimeHomeMismatchReported = false;
  bool _runtimeCodexHomeMatches = true;
  bool _runtimeSupportsAppServerSessions = true;
  bool _runtimeSupportsOllama = false;
  bool _runtimeSupportsPersistence = true;
  bool _runtimeSupportsAlwaysOnWebAccess = true;
  bool _runtimeCompatibilityReported = false;
  String? _effectiveRuntimeCodexHome;
  String? _codexBinary;
  CodexReadinessReport? _codexReadiness;
  bool _codexSetupChecking = false;
  bool _codexSetupUpdating = false;
  bool _onboardingIntroduced = false;
  String? _codexSetupError;
  NotificationReadiness? _notificationReadiness;
  bool _notificationSetupChecking = false;
  String? _notificationSetupError;
  TerminalPresentation _terminalPresentation = TerminalPresentation.docked;
  TerminalPresentation _terminalRestorePresentation =
      TerminalPresentation.docked;
  WorkspaceToolKind _presentedTool = WorkspaceToolKind.terminal;
  bool _dockedTerminalExpanded = true;
  bool _dockedFilesExpanded = true;
  double _projectSidebarWidth = _defaultProjectSidebarWidth;
  double _inspectorWidth = _defaultInspectorWidth;
  String? _selectedProjectKey;
  String? _expandedAgentLocalId;
  String? _focusedAgentLocalId;
  AgentNotificationTarget? _pendingNotificationTarget;
  BuildContext? _projectSetupProgressContext;
  bool _runtimeSnapshotHydrated = false;
  final List<AgentSession> _agentSessions = [];

  ConversationViewportController get _chatViewport {
    final agentId = _focusedAgentLocalId ?? _expandedAgentLocalId;
    if (agentId == null) return _idleChatViewport;
    return _chatViewports.putIfAbsent(
      agentId,
      () => ConversationViewportController()..beginOpening(),
    );
  }

  String _projectKey(DitchProject project) => projectKey(project);

  int get _selectedProjectIndex {
    if (_projects.isEmpty) return -1;
    final index = _projects.indexWhere(
      (project) => _projectKey(project) == _selectedProjectKey,
    );
    return index < 0 ? 0 : index;
  }

  DitchProject? get _selectedProjectOrNull =>
      _projects.isEmpty ? null : _projects[_selectedProjectIndex];

  DitchProject get _selectedProject => _selectedProjectOrNull!;

  List<AgentSession> get _visibleSessions {
    return sessionsForProject(_agentSessions, _selectedProjectOrNull?.id);
  }

  int get _unreadNotificationCount =>
      _attention.where((event) => !_readAttentionIds.contains(event.id)).length;

  Key _agentHeaderKey(String agentId) => ValueKey('agent-header-$agentId');

  GlobalKey<AgentComposerState> _composerKeyForAgent(String agentId) =>
      _composerKeys.putIfAbsent(
        agentId,
        () => GlobalKey<AgentComposerState>(
          debugLabel: 'agent-composer-$agentId',
        ),
      );

  GlobalKey<AgentComposerState> get _activeComposerKey {
    final agentId = _focusedAgentLocalId ?? _expandedAgentLocalId;
    return agentId == null ? _idleComposerKey : _composerKeyForAgent(agentId);
  }

  Future<void> _selectProject(DitchProject project) async {
    _hostedProjects?.selectLocal();
    final key = _projectKey(project);
    final currentProjectId = _selectedProjectOrNull?.id;
    final currentFiles = currentProjectId == null
        ? null
        : _projectFiles[currentProjectId];
    if (currentFiles != null && !await _confirmDiscardEditor(currentFiles)) {
      return;
    }
    if (currentFiles?.document?.dirty == true) {
      currentFiles!.document!.dispose();
      currentFiles.document = null;
    }
    if (!mounted || !_projects.any((p) => _projectKey(p) == key)) return;
    setState(() {
      _selectedProjectKey = key;
      _expandedAgentLocalId = null;
      _focusedAgentLocalId = null;
      _terminalPresentation = TerminalPresentation.docked;
      _presentedTool = WorkspaceToolKind.terminal;
      _dockedTerminalExpanded = true;
    });
    unawaited(_ensureSelectedProjectTerminal());
  }

  Future<void> _revealProjectInFinder(DitchProject project) async {
    if (project.isRemote) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              '${project.path} lives on ${project.sshHostAlias}. Source files remain remote.',
            ),
          ),
        );
      }
      return;
    }
    try {
      final revealed =
          await _applicationChannel.invokeMethod<bool>(
            'revealInFinder',
            project.path,
          ) ??
          false;
      if (!revealed && mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text('Could not reveal ${project.name} in Finder.'),
          ),
        );
      }
    } on MissingPluginException {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(content: Text('Finder integration is unavailable.')),
        );
      }
    } on PlatformException {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text('Could not reveal ${project.name} in Finder.'),
          ),
        );
      }
    }
  }

  Future<void> _revealProjectEntry(ProjectFileEntry entry) async {
    if (_selectedProject.isRemote) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              '${entry.relativePath} lives on ${_selectedProject.sshHostAlias}.',
            ),
          ),
        );
      }
      return;
    }
    final path = '${_selectedProject.path}/${entry.relativePath}';
    try {
      await _applicationChannel.invokeMethod<bool>('revealInFinder', path);
    } on Object {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Could not reveal ${entry.name} in Finder.')),
        );
      }
    }
  }

  void _setTerminalPresentation(TerminalPresentation presentation) {
    _setToolPresentation(WorkspaceToolKind.terminal, presentation);
  }

  void _setToolPresentation(
    WorkspaceToolKind tool,
    TerminalPresentation presentation,
  ) {
    setState(() {
      if (presentation == TerminalPresentation.maximized) {
        _terminalRestorePresentation =
            _terminalPresentation == TerminalPresentation.maximized
            ? TerminalPresentation.docked
            : _terminalPresentation;
      }
      _presentedTool = tool;
      _terminalPresentation = presentation;
      if (presentation != TerminalPresentation.docked) {
        if (tool == WorkspaceToolKind.terminal) {
          _dockedTerminalExpanded = true;
        } else {
          _dockedFilesExpanded = true;
        }
      }
    });
  }

  void _restoreMaximizedTerminal() {
    _setToolPresentation(_presentedTool, _terminalRestorePresentation);
  }

  Future<void> _loadPaneWidths() async {
    try {
      final stored = await _applicationChannel.invokeMapMethod<String, dynamic>(
        'getPaneWidths',
      );
      final projects = (stored?['projects'] as num?)?.toDouble() ?? 0;
      final inspector = (stored?['inspector'] as num?)?.toDouble() ?? 0;
      if (!mounted) return;
      setState(() {
        if (projects >= _minimumProjectSidebarWidth) {
          _projectSidebarWidth = projects;
        }
        if (inspector >= _minimumInspectorWidth) {
          _inspectorWidth = inspector;
        }
      });
    } on MissingPluginException {
      // Widget tests and non-macOS hosts keep the defaults.
    }
  }

  Future<void> _persistPaneWidths() async {
    try {
      await _applicationChannel.invokeMethod<void>('setPaneWidths', {
        'projects': _projectSidebarWidth,
        'inspector': _inspectorWidth,
      });
    } on MissingPluginException {
      // Persistence is native-only.
    }
  }

  double _maximumProjectSidebarWidth(
    double workspaceWidth,
    bool showInspector,
  ) {
    final reservedInspector = showInspector
        ? _inspectorWidth + _splitterExtent
        : 0.0;
    return (workspaceWidth -
            reservedInspector -
            _minimumAgentsWidth -
            _splitterExtent)
        .clamp(_minimumProjectSidebarWidth, 520.0);
  }

  double _maximumInspectorWidth(double workspaceWidth, bool showSidebar) {
    final reservedProjects = showSidebar
        ? _projectSidebarWidth + _splitterExtent
        : 0.0;
    return (workspaceWidth -
            reservedProjects -
            _minimumAgentsWidth -
            _splitterExtent)
        .clamp(_minimumInspectorWidth, 620.0);
  }

  final Set<String> _remoteTerminalAutoOpenSuppressed = {};

  final Map<String, List<Map<String, dynamic>>> _earlyTerminalEvents = {};
  int _earlyTerminalBytes = 0;
  bool _earlyTerminalGap = false;

  Future<void> _ensureSelectedProjectTerminal({
    bool userRequested = false,
  }) async {
    final project = _selectedProjectOrNull;
    if (project == null || project.id == null || !_runtimeSubscriptionReady)
      return;
    if (!userRequested &&
        _remoteTerminalAutoOpenSuppressed.contains(project.sshHostAlias))
      return;
    final projectId = project.id!;
    if (_projectTerminals.containsKey(projectId)) return;
    late final ProjectTerminalSession terminal;
    terminal = ProjectTerminalSession(
      id: '',
      projectId: projectId,
      shell: 'shell',
      client: _runtimeClient,
      onAttached: () {
        if (mounted) _flushEarlyTerminalEvents(terminal);
      },
      reconnectTransport: () async {
        if (_runtimeEvents == null || !_runtimeSnapshotHydrated)
          await _connectRuntime();
        if (_runtimeEvents == null ||
            !_runtimeSnapshotHydrated ||
            !_runtimeSubscriptionReady ||
            _runtimeConnecting) {
          throw const DitchRuntimeException(
            'runtime_disconnected',
            'Runtime reconnect is still pending. Retry shortly.',
          );
        }
      },
    );
    setState(() => _projectTerminals[projectId] = terminal);
    await terminal.open();
    if (!mounted || !identical(_projectTerminals[projectId], terminal)) return;
    _flushEarlyTerminalEvents(terminal);
  }

  void _flushEarlyTerminalEvents(ProjectTerminalSession terminal) {
    final events = _earlyTerminalEvents.remove(terminal.id) ?? const [];
    if (_earlyTerminalGap) terminal.markOutputGap();
    for (final event in events) {
      _deliverTerminalEvent(terminal, event);
    }
    if (!_projectTerminals.values.any(
      (t) => t.state == ProjectTerminalState.connecting,
    )) {
      _earlyTerminalEvents.clear();
      _earlyTerminalBytes = 0;
      _earlyTerminalGap = false;
    }
  }

  void _deliverTerminalEvent(
    ProjectTerminalSession terminal,
    Map<String, dynamic> event,
  ) {
    if (event['ProjectTerminalOutput'] case final Map output) {
      final raw = output['data'];
      if (raw is List)
        terminal.addOutput(raw.whereType<num>().map((b) => b.toInt()).toList());
    } else if (event.containsKey('ProjectTerminalOutputGap')) {
      terminal.markOutputGap();
    } else if (event.containsKey('ProjectTerminalFailed')) {
      terminal.outputFailed();
    } else if (event.containsKey('ProjectTerminalExited')) {
      terminal.exited();
      final project = _projects
          .where((p) => p.id == terminal.projectId)
          .firstOrNull;
      if (project?.sshHostAlias case final String alias)
        _remoteTerminalAutoOpenSuppressed.add(alias);
    }
  }

  Future<void> _reconcileTerminals() async {
    for (final terminal in _projectTerminals.values.toList()) {
      if (!mounted) return;
      if (terminal.state == ProjectTerminalState.exited ||
          terminal.state == ProjectTerminalState.connecting)
        continue;
      await terminal.reconnect();
      if (mounted) _flushEarlyTerminalEvents(terminal);
    }
  }

  void _scheduleStatusBarUpdate() {
    // The integrated ditchd process owns both authoritative runtime state and
    // the menu-bar item. The foreground UI never pushes lifecycle state.
  }

  AgentSession? _agentSessionByLocalId(String localId) {
    for (final session in _agentSessions) {
      if (session.localId == localId) {
        return session;
      }
    }
    return null;
  }

  Future<void> _checkForProductUpdate() async {
    if (_runtimeStatus == null) return;
    await _productUpdates.check();
  }

  void _productUpdateChanged() {
    if (!mounted) return;
    final manifest = _productUpdates.manifest;
    final releaseId = _productUpdates.releaseId;
    setState(() {
      _attention.removeWhere(
        (event) =>
            event.action == AttentionAction.installProductUpdate &&
            event.id != 'attention-product-update-$releaseId',
      );
      if (manifest != null &&
          releaseId != null &&
          _announcedProductReleases.add(releaseId)) {
        final version = manifest['version']?.toString() ?? 'new';
        final build = manifest['build']?.toString();
        _attention.insert(
          0,
          AttentionEvent(
            id: 'attention-product-update-$releaseId',
            kind: AttentionKind.completed,
            icon: Icons.system_update_alt,
            title: 'Ditch $version is available',
            body:
                'A verified ${manifest['edition'] ?? 'Ditch'} update${build == null ? '' : ' (build $build)'} is ready. Click Install to update without changing projects, sessions, or SSH configuration.',
            createdAt: DateTime.now(),
            action: AttentionAction.installProductUpdate,
          ),
        );
      }
    });
    _scheduleStatusBarUpdate();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      unawaited(_checkForProductUpdate());
    }
  }

  Future<void> _installProductUpdate(AttentionEvent event) async {
    try {
      final release = await _productUpdates.prepareInstallation();
      if (release == null) {
        throw const FormatException(
          'No compatible update is currently available.',
        );
      }
      final releaseId = (release['manifest'] as Map?)?['release_id'];
      if (event.id != 'attention-product-update-$releaseId') {
        _markAttentionIdsRead({event.id});
        throw const FormatException(
          'The available update changed. Open App Updates to review it.',
        );
      }
      await startAuthorizedCommercialUpdate(release);
      _markAttentionIdsRead({event.id});
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(
            content: Text(
              'Verified update ready. Follow the Sparkle window to install and restart Ditch.',
            ),
          ),
        );
      }
    } on Object catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            'Ditch could not start the verified update. Nothing was replaced. $error',
          ),
        ),
      );
    }
  }

  AgentSession _createAgentSession({required bool expand}) {
    final session = AgentSession(
      localId: 'agent-${_nextAgentSessionId++}',
      projectId: _selectedProjectOrNull?.id,
      provider: AgentProvider.codex,
      status: AgentStatus.idle,
      messages: [
        AgentChatMessage(
          role: ChatMessageRole.system,
          text:
              'Ready. Start Codex to attach an agent to the selected project.',
          createdAt: DateTime.now(),
        ),
      ],
    );
    _agentSessions.insert(0, session);
    if (expand) {
      _expandedAgentLocalId = session.localId;
    }
    return session;
  }

  void _validateRuntimeIdentity(RuntimeStatusDto status) {
    if (status.deploymentEnvironment != widget.deploymentEnvironment ||
        status.socketPath != _runtimeClient.socketPath) {
      throw DitchRuntimeException(
        'runtime_identity_mismatch',
        'Ditch ${widget.deploymentEnvironment} connected to a runtime with a '
            'different identity. The connection was stopped. Restart the matching app.',
      );
    }
  }

  bool _isCurrentRuntimeAttempt(int attempt) =>
      mounted && attempt == _runtimeConnectionAttempt;

  Future<void> _connectRuntime({bool retrying = false}) async {
    if (_runtimeConnecting || !mounted) return;
    if (!retrying) _runtimeConnectionRetries = 0;
    _runtimeReconnectTimer?.cancel();
    _runtimeStableTimer?.cancel();
    final attempt = ++_runtimeConnectionAttempt;
    _runtimeConnecting = true;
    _runtimeSubscriptionReady = false;
    _presentation.connecting(reconnecting: _runtimeInstanceId != null);
    try {
      final previousEvents = _runtimeEvents;
      _runtimeEvents = null;
      await previousEvents?.cancel();
      await _ensureRuntimeStarted();
      if (!_isCurrentRuntimeAttempt(attempt)) return;
      final status = await _runtimeClient.runtimeStatus();
      if (!_isCurrentRuntimeAttempt(attempt)) return;
      // Reject the wrong environment before reading any workspace state.
      _validateRuntimeIdentity(status);
      _codexBinary = status.codexBinary;
      final instanceId = status.instanceId;
      final snapshot = await _runtimeClient.snapshot();
      if (!_isCurrentRuntimeAttempt(attempt)) return;
      _hydrateRuntimeSnapshot(snapshot);
      _checkRuntimeCapabilities(status);
      _checkRuntimeCodexHome(status);
      final events = await _runtimeClient.subscribeEvents();
      if (!_isCurrentRuntimeAttempt(attempt)) {
        await events.listen(null).cancel();
        return;
      }
      _runtimeInstanceId = instanceId;
      _runtimeEvents = events.listen(
        (event) {
          if (_isCurrentRuntimeAttempt(attempt)) _handleRuntimeEvent(event);
        },
        onError: (Object error) => _runtimeConnectionFailed(error, attempt),
        onDone: () => _runtimeConnectionFailed(
          const DitchRuntimeException(
            'runtime_disconnected',
            'The runtime event connection closed. Click Retry to reconnect.',
          ),
          attempt,
        ),
        cancelOnError: true,
      );
      final confirmed = await _runtimeClient.runtimeStatus();
      if (!_isCurrentRuntimeAttempt(attempt)) return;
      _validateRuntimeIdentity(confirmed);
      if (instanceId != confirmed.instanceId) {
        throw const DitchRuntimeException(
          'runtime_changed',
          'The runtime changed while connecting. Click Retry to reconnect.',
        );
      }
      final previousRuntime = _runtimeStatus;
      _runtimeStatus = confirmed;
      _refreshModels();
      // Briefly connected subscriptions must not replenish their retry budget.
      _runtimeStableTimer = Timer(const Duration(seconds: 30), () {
        if (_isCurrentRuntimeAttempt(attempt)) _runtimeConnectionRetries = 0;
      });
      _presentation.connected();
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (_isCurrentRuntimeAttempt(attempt)) {
          final hosted = _hostedProjects;
          if (hosted != null) unawaited(hosted.prepare());
        }
      });
      final updateRuntime = previousRuntime ?? _productUpdates.context?.runtime;
      if (updateRuntime != null &&
          (updateRuntime.instanceId != confirmed.instanceId ||
              updateRuntime.deploymentEnvironment !=
                  confirmed.deploymentEnvironment ||
              updateRuntime.releaseSequence != confirmed.releaseSequence)) {
        _productUpdates.invalidate();
      }
      _productUpdates.startPolling();
      unawaited(_checkForProductUpdate());
      unawaited(_ensureSelectedProjectTerminal());
      unawaited(_refreshNotificationReadiness());
      await _refreshCodexReadiness();
    } on Object catch (error) {
      _runtimeConnectionFailed(error, attempt);
    } finally {
      _runtimeConnecting = false;
      if (_isCurrentRuntimeAttempt(attempt) &&
          _runtimeEvents != null &&
          _runtimeSnapshotHydrated) {
        unawaited(_reconcileTerminals());
      }
    }
  }

  void _runtimeConnectionFailed(Object error, int attempt) {
    if (!_isCurrentRuntimeAttempt(attempt)) return;
    // Error/done callbacks and late status replies belong to one attempt.
    final failedAttempt = ++_runtimeConnectionAttempt;
    _hostedProjects?.runtimeDisconnected();
    _runtimeSubscriptionReady = false;
    for (final terminal in _projectTerminals.values) {
      terminal.disconnect();
    }
    _runtimeStableTimer?.cancel();
    _runtimeReconnectTimer?.cancel();
    final events = _runtimeEvents;
    _runtimeEvents = null;
    if (events != null) unawaited(events.cancel());
    _runtimeSnapshotHydrated = false;
    final terminal =
        error is DitchRuntimeException &&
        const {
          'runtime_startup_failed',
          'runtime_identity_mismatch',
          'client_not_authorized',
        }.contains(error.code);
    if (!terminal && _runtimeConnectionRetries < 2) {
      _runtimeConnectionRetries++;
      _presentation.connecting(reconnecting: _runtimeInstanceId != null);
      _scheduleRuntimeReconnect(failedAttempt);
      return;
    }
    final message = error is DitchRuntimeException
        ? error.message
        : 'Ditch could not connect to its runtime. Click Retry to try again.';
    _presentation.unavailable(message);
    _addAttentionRequired(
      kind: AttentionKind.failed,
      icon: Icons.cloud_off_outlined,
      title: 'Runtime not connected',
      body: message,
      global: true,
    );
  }

  Future<void> _refreshCodexReadiness() async {
    if (_codexSetupChecking) return;
    if (mounted) {
      setState(() {
        _codexSetupChecking = true;
        _codexSetupError = null;
      });
    }
    try {
      final report = await _runtimeClient.checkCodexReadiness();
      if (!mounted) return;
      setState(() {
        _codexReadiness = report;
        _codexBinary = report.path;
        _codexSetupChecking = false;
      });
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        _codexSetupChecking = false;
        _codexSetupError = '$error';
      });
    }
  }

  Future<void> _refreshNotificationReadiness({bool request = false}) async {
    if (_notificationSetupChecking || !mounted) return;
    setState(() {
      _notificationSetupChecking = true;
      _notificationSetupError = null;
    });
    try {
      final values = await _applicationChannel
          .invokeMapMethod<Object?, Object?>(
            request
                ? 'requestNotificationAuthorization'
                : 'notificationAuthorizationStatus',
          );
      if (!mounted) return;
      if (values == null) {
        throw const FormatException(
          'Ditch Runtime returned no notification status.',
        );
      }
      setState(() {
        _notificationReadiness = NotificationReadiness.fromMap(values);
        _notificationSetupChecking = false;
      });
    } on MissingPluginException {
      if (mounted) setState(() => _notificationSetupChecking = false);
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        _notificationSetupChecking = false;
        _notificationSetupError = '$error';
      });
    }
  }

  Future<void> _manageNotificationSetup() async {
    final state = _notificationReadiness?.authorization;
    if (state == NotificationAuthorizationState.denied ||
        (_notificationReadiness?.authorized == true &&
            _notificationReadiness?.ready == false)) {
      try {
        await _applicationChannel.invokeMethod<bool>(
          'openNotificationSettings',
        );
      } on Object catch (error) {
        if (mounted) setState(() => _notificationSetupError = '$error');
      }
      return;
    }
    await _refreshNotificationReadiness(request: true);
  }

  Future<void> _updateCodex() async {
    final report = _codexReadiness;
    if (report == null || !report.updateSupported || !mounted) return;
    final approved = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        icon: const Icon(Icons.system_update_alt),
        title: const Text('Update Codex?'),
        content: Text(
          'Ditch will run `codex update` using your selected installation.\n\n${report.path}\n${report.version ?? "Unknown version"}\n\nIt will not modify PATH, Homebrew, npm, or another installation.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('Update Codex'),
          ),
        ],
      ),
    );
    if (approved != true || !mounted) return;
    setState(() {
      _codexSetupUpdating = true;
      _codexSetupError = null;
    });
    try {
      final updated = await _runtimeClient.updateSelectedCodex();
      if (!mounted) return;
      setState(() {
        _codexReadiness = updated;
        _codexBinary = updated.path;
        _codexSetupUpdating = false;
      });
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        _codexSetupUpdating = false;
        _codexSetupError = '$error';
      });
    }
  }

  Future<void> _startCodexLogin() async {
    final binary = _codexReadiness?.path;
    if (binary == null) return;
    try {
      final opened =
          await _applicationChannel.invokeMethod<bool>(
            'openCodexLogin',
            binary,
          ) ??
          false;
      if (!opened && mounted) {
        setState(() => _codexSetupError = 'Could not open Codex sign-in.');
        return;
      }
      for (var attempt = 0; attempt < 60 && mounted; attempt += 1) {
        await Future<void>.delayed(const Duration(seconds: 2));
        if (!mounted) return;
        await _refreshCodexReadiness();
        if (_codexReadiness?.authenticated == true) return;
      }
    } on Object catch (error) {
      if (mounted) setState(() => _codexSetupError = '$error');
    }
  }

  Future<void> _openCodexInstallInstructions() async {
    try {
      await _applicationChannel.invokeMethod<bool>(
        'openURL',
        'https://learn.chatgpt.com/docs/codex/cli',
      );
    } on Object catch (error) {
      if (mounted) setState(() => _codexSetupError = '$error');
    }
  }

  void _repairCodexSetup() {
    final report = _codexReadiness;
    if (report != null && !report.compatible && report.updateSupported) {
      unawaited(_updateCodex());
    } else if (report != null && report.compatible && !report.authenticated) {
      unawaited(_startCodexLogin());
    } else {
      unawaited(_openCodexSettings());
    }
  }

  void _checkRuntimeCodexHome(RuntimeStatusDto status) {
    final requested = Platform.environment['CODEX_HOME'];
    final effective = status.codexHome;
    _effectiveRuntimeCodexHome = effective;
    if (requested == null || requested.isEmpty || effective == requested) {
      _runtimeHomeMismatchReported = false;
      _runtimeCodexHomeMatches = true;
      return;
    }
    _runtimeCodexHomeMatches = false;
    if (_runtimeHomeMismatchReported) {
      return;
    }
    _runtimeHomeMismatchReported = true;
    _addAttentionRequired(
      kind: AttentionKind.failed,
      icon: Icons.sync_problem_outlined,
      title: 'Codex home mismatch',
      body:
          'The running Ditch Runtime uses ${effective ?? "an unknown/default Codex home"}, but this app was launched with $requested. Stop and restart the runtime before starting Codex.',
      global: true,
    );
  }

  Future<void> _openCodexSettings() async {
    try {
      final installations = await _runtimeClient.discoverCodexInstallations();
      if (!mounted) return;
      final selected = await showDialog<String>(
        context: context,
        builder: (context) => AlertDialog(
          icon: const Icon(Icons.terminal),
          title: const Text('Codex installation'),
          content: SizedBox(
            width: 560,
            child: installations.isEmpty
                ? const Text(
                    'No working Codex CLI installation was found. Install Codex for your user account, then reopen this window.',
                  )
                : ConstrainedBox(
                    constraints: const BoxConstraints(maxHeight: 420),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        const Text(
                          'Ditch uses one of your existing Codex installations. It never creates a private toolchain or changes your shell PATH.',
                        ),
                        const SizedBox(height: 12),
                        Flexible(
                          child: ListView(
                            shrinkWrap: true,
                            children: installations.map((installation) {
                              return ListTile(
                                contentPadding: EdgeInsets.zero,
                                leading: Icon(
                                  installation.path == _codexBinary ||
                                          installation.selected
                                      ? Icons.check_circle
                                      : Icons.circle_outlined,
                                ),
                                title: Text(installation.version),
                                subtitle: SelectableText(installation.path),
                                onTap: () => Navigator.of(
                                  context,
                                ).pop(installation.path),
                              );
                            }).toList(),
                          ),
                        ),
                      ],
                    ),
                  ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('Close'),
            ),
          ],
        ),
      );
      if (selected == null || selected == _codexBinary) return;
      await _runtimeClient.selectCodexBinary(selected);
      if (!mounted) return;
      setState(() => _codexBinary = selected);
      await _refreshCodexReadiness();
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Codex installation updated.')),
      );
    } on Object catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Could not load Codex installations: $error')),
      );
    }
  }

  Future<void> _openAppSettings() async {
    unawaited(_checkForProductUpdate());
    final appVersion = await _installedAppVersionLabel();
    if (!mounted) return;
    final editionSections = widget.editionSurface.settingsSections(
      _runtimeClient,
    );
    final settingsSections = [
      if (_hasModelDefaults)
        EditionSettingsSection(
          id: 'model-defaults',
          icon: Icons.tune,
          title: 'Default model',
          subtitle: 'Ditch default and project overrides',
          dialogBuilder: (client) => ModelDefaultsDialog(
            client: client,
            project: _selectedProjectOrNull?.isRemote == false
                ? _selectedProjectOrNull
                : null,
          ),
        ),
      ...editionSections.where(
        (section) =>
            showUnfinishedFeatureControls ||
            showGitHubBoardControls ||
            section.id != 'github',
      ),
      EditionSettingsSection(
        id: 'desktop-open-source',
        icon: Icons.description_outlined,
        title: 'Computer Use Licenses',
        subtitle: 'Peekaboo and its bundled dependencies',
        dialogBuilder: (_) => const DesktopLicensesDialog(),
      ),
      EditionSettingsSection(
        id: 'license-plans',
        icon: Icons.verified_outlined,
        title: 'License & Plans',
        subtitle: 'Commercial plans, license activation, and billing',
        dialogBuilder: (client) => CommercialUpgradeDialog(
          client: client,
          deploymentEnvironment: widget.deploymentEnvironment,
          relayOrigin: widget.relayOrigin,
          hostedProjects: _hostedProjects,
        ),
      ),
      EditionSettingsSection(
        id: 'upgrade-ditch',
        icon: Icons.system_update_alt,
        title: 'App Updates',
        subtitle: 'Check for updates for your current license',
        dialogBuilder: (client) => DitchUpdateDialog(
          client: client,
          updates: _productUpdates,
          deploymentEnvironment: widget.deploymentEnvironment,
          relayOrigin: widget.relayOrigin,
        ),
      ),
    ];
    final section = await showDialog<String>(
      context: context,
      builder: (context) => ListenableBuilder(
        listenable: _productUpdates,
        builder: (context, _) => SimpleDialog(
          title: const Text('Settings'),
          children: [
            if (widget.deploymentEnvironment == 'staging')
              Padding(
                padding: const EdgeInsets.fromLTRB(24, 0, 24, 12),
                child: StagingEnvironmentBanner(
                  key: const Key('settings-staging-environment'),
                  relayOrigin: widget.relayOrigin,
                ),
              ),
            SimpleDialogOption(
              onPressed: () => Navigator.pop(context, 'codex'),
              child: const ListTile(
                leading: Icon(Icons.terminal),
                title: Text('Codex'),
                subtitle: Text('Installation and runtime setup'),
              ),
            ),
            ...settingsSections.map(
              (entry) => SimpleDialogOption(
                key: Key('settings-${entry.id}'),
                onPressed: () => Navigator.pop(context, entry.id),
                child: ListTile(
                  leading: Icon(entry.icon),
                  title: Text(entry.title),
                  subtitle: Text(entry.subtitle),
                  trailing:
                      entry.id == 'upgrade-ditch' && _productUpdates.available
                      ? const UpdateAvailableDot(
                          key: Key('settings-update-dot'),
                        )
                      : null,
                ),
              ),
            ),
            if (appVersion != null) ...[
              const Divider(height: 1),
              Padding(
                padding: const EdgeInsets.fromLTRB(24, 12, 24, 4),
                child: Text(
                  appVersion,
                  key: const Key('settings-version'),
                  textAlign: TextAlign.center,
                  style: Theme.of(context).textTheme.labelSmall?.copyWith(
                    color: context.ditch.mutedText,
                  ),
                ),
              ),
            ],
          ],
        ),
      ),
    );
    if (!mounted) return;
    if (section == 'codex') {
      await _openCodexSettings();
    } else {
      EditionSettingsSection? selected;
      for (final entry in settingsSections) {
        if (entry.id == section) {
          selected = entry;
          break;
        }
      }
      if (selected == null) return;
      await showDialog<void>(
        context: context,
        builder: (context) => selected!.dialogBuilder(_runtimeClient),
      );
      if (mounted && section != 'upgrade-ditch') {
        _productUpdates.invalidate();
        unawaited(_checkForProductUpdate());
      }
    }
  }

  Future<String?> _installedAppVersionLabel() async {
    try {
      final metadata = await _applicationChannel
          .invokeMapMethod<String, dynamic>('appVersion');
      final version = metadata?['version']?.trim();
      final build = metadata?['build']?.trim();
      if (version == null || version.isEmpty) return null;
      return build == null || build.isEmpty ? 'v$version' : 'v$version.$build';
    } on MissingPluginException {
      return null;
    }
  }

  void _checkRuntimeCapabilities(RuntimeStatusDto status) {
    _runtimeSupportsOllama = status.capabilities.contains(
      'ollama_inference_v2',
    );
    _runtimeSupportsAppServerSessions = status.capabilities.contains(
      'app_server_sessions_v2',
    );
    _runtimeSupportsPersistence = status.supportsPersistentSessions;
    _runtimeSupportsAlwaysOnWebAccess = status.supportsAlwaysOnWebAccess;
    if (_runtimeSupportsAppServerSessions &&
        _runtimeSupportsPersistence &&
        _runtimeSupportsAlwaysOnWebAccess) {
      _runtimeCompatibilityReported = false;
      return;
    }
    if (_runtimeCompatibilityReported) {
      return;
    }
    _runtimeCompatibilityReported = true;
    _addAttentionRequired(
      kind: AttentionKind.failed,
      icon: Icons.system_update_alt_outlined,
      title: 'Outdated Ditch Runtime',
      body:
          'This runtime does not support the current agent execution profile. Rebuild and restart Ditch before starting Codex.',
      global: true,
    );
  }

  void _scheduleRuntimeReconnect(int failedAttempt) {
    _runtimeReconnectTimer = Timer(const Duration(milliseconds: 500), () {
      if (!_isCurrentRuntimeAttempt(failedAttempt)) return;
      if (_runtimeConnecting) {
        _scheduleRuntimeReconnect(failedAttempt);
        return;
      }
      unawaited(_connectRuntime(retrying: true));
    });
  }

  Future<void> _ensureRuntimeStarted() async {
    try {
      final ready = await _applicationChannel.invokeMethod<bool>(
        'runtimeAvailable',
      );
      if (ready != true) {
        throw const DitchRuntimeException(
          'runtime_startup_failed',
          'Ditch Runtime did not become ready. Click Retry to start it again.',
        );
      }
    } on PlatformException catch (error) {
      throw DitchRuntimeException(
        'runtime_startup_failed',
        error.message ??
            'Ditch Runtime could not start. Click Retry to try again.',
      );
    }
  }

  void _hydrateRuntimeSnapshot(Map<String, dynamic> responseBody) {
    final snapshot = responseBody['Snapshot'];
    if (snapshot is! Map<String, dynamic>) {
      return;
    }
    _tasks.replaceSnapshot(snapshot);
    final agentsJson = snapshot['agents'];
    final messagesJson = snapshot['messages'];
    if (agentsJson is! List) {
      return;
    }

    final messagesByAgent = <String, List<AgentChatMessage>>{};
    final messageOrdinals = <String, int>{};
    if (messagesJson is List) {
      for (final messageJson in messagesJson) {
        final agentId = _agentIdFromRuntimeMessage(messageJson);
        final ordinal = agentId == null ? null : messageOrdinals[agentId] ?? 0;
        final message = _agentChatMessageFromRuntime(
          messageJson,
          identity: agentId == null ? null : 'persisted:$agentId:$ordinal',
          arrival: ChatMessageArrival.history,
        );
        if (message != null && agentId != null) {
          messagesByAgent.putIfAbsent(agentId, () => []).add(message);
          messageOrdinals[agentId] = ordinal! + 1;
        }
      }
    }

    final existingSessions = {
      for (final session in _agentSessions) session.localId: session,
    };
    final sessionsById = <String, AgentSession>{};
    final refreshLatestAgentIds = <String>{};
    for (final agentJson in agentsJson) {
      final session = _agentSessionFromRuntime(
        agentJson,
        messagesByAgent[_agentIdFromRuntimeAgent(agentJson)] ?? const [],
      );
      if (session != null) {
        final existing = existingSessions[session.localId];
        if (existing != null) {
          existing.executionSettings.syncProfile(
            session.executionSettings.protocolValue,
          );
          session.executionSettings = existing.executionSettings;
          final remote = _projects.any(
            (project) => project.id == session.projectId && project.isRemote,
          );
          if ((existing.messagesLoaded && existing.pendingTurnIds.isNotEmpty) ||
              (remote &&
                  (session.updatedAt.isAfter(existing.updatedAt) ||
                      session.isActive ||
                      session.localId == _expandedAgentLocalId ||
                      existing.historyError != null))) {
            refreshLatestAgentIds.add(session.localId);
          }
          session.messages
            ..clear()
            ..addAll(existing.messages);
          session.interactions = existing.interactions;
          if (session.isActive) {
            session.streamingText = existing.streamingText;
            session.streamingCreatedAt = existing.streamingCreatedAt;
          }
          session.turnTimings.addAll(existing.turnTimings);
          session.messagesLoaded = existing.messagesLoaded;
          session.messagesLoading = existing.messagesLoading;
          session.hasOlderMessages = existing.hasOlderMessages;
          session.nextBeforeSequence = existing.nextBeforeSequence;
          session.latestMessageSequence = existing.latestMessageSequence;
          session.historyError = existing.historyError;
        }
        sessionsById[session.localId] = session;
      }
    }
    final sessions = sessionsById.values.toList();
    sessions.sort((a, b) => b.updatedAt.compareTo(a.updatedAt));
    final removedViewportIds = _chatViewports.keys
        .where((agentId) => !sessionsById.containsKey(agentId))
        .toList();
    final removedViewports = removedViewportIds
        .map(_chatViewports.remove)
        .whereType<ConversationViewportController>()
        .toList();
    final removedComposerKeyIds = _composerKeys.keys
        .where((agentId) => !sessionsById.containsKey(agentId))
        .toList();
    final attentionJson = snapshot['attention'];
    final attention = <AttentionEvent>[];
    if (attentionJson is List) {
      for (final item in attentionJson) {
        final event = _attentionFromRuntime(item);
        if (event != null) {
          attention.add(event);
        }
      }
    }
    final projectsJson = snapshot['projects'];
    final projects = <DitchProject>[];
    if (projectsJson is List) {
      for (final item in projectsJson) {
        final project = _projectFromRuntime(item);
        if (project != null) {
          projects.add(project);
        }
      }
    }
    setState(() {
      final selectedKey = _selectedProjectKey;
      projects.sort((a, b) => a.name.compareTo(b.name));
      _projects
        ..clear()
        ..addAll(projects);
      _promptDrafts.retainProjects(_projects.map(_projectKey).toSet());
      if (_projects.isEmpty) {
        _selectedProjectKey = null;
      } else {
        final restoredIndex = selectedKey == null
            ? -1
            : _projects.indexWhere(
                (project) => _projectKey(project) == selectedKey,
              );
        _selectedProjectKey = _projectKey(
          _projects[restoredIndex >= 0 ? restoredIndex : 0],
        );
      }
      _agentSessions
        ..clear()
        ..addAll(sessions);
      _promptDrafts.retainAgents(sessionsById.keys.toSet());
      for (final agentId in removedComposerKeyIds) {
        _composerKeys.remove(agentId);
      }
      _attention
        ..clear()
        ..addAll(attention);
      _readAttentionIds
        ..clear()
        ..addAll(
          attention.where((event) => event.isRead).map((event) => event.id),
        );
      final visibleSessions = _visibleSessions;
      // A collapsed list is an intentional UI state, including after refresh.
      if (_expandedAgentLocalId != null &&
          !visibleSessions.any(
            (session) => session.localId == _expandedAgentLocalId,
          )) {
        _expandedAgentLocalId = null;
      }
      _runtimeSnapshotHydrated = true;
    });
    _projectSidebar.reconcileProjects(_projects);
    if (removedViewports.isNotEmpty) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        for (final viewport in removedViewports) {
          viewport.dispose();
        }
      });
    }
    final expanded = _expandedAgentLocalId == null
        ? null
        : sessionsById[_expandedAgentLocalId];
    if (expanded != null) unawaited(_loadAgentMessages(expanded));
    for (final agentId in refreshLatestAgentIds) {
      final session = sessionsById[agentId];
      if (session != null) {
        unawaited(_loadAgentMessages(session, refreshLatest: true));
      }
    }
    final hosts = snapshot['remote_hosts'];
    if (hosts is List) {
      for (final host in hosts.whereType<Map>()) {
        final alias = host['ssh_host_alias']?.toString();
        if (alias != null) {
          _remoteHostStatus[alias] = host['state']?.toString() ?? 'offline';
        }
      }
    }
    final permissionsJson = snapshot['permissions'];
    if (permissionsJson is List) {
      _interactions.reconcile(
        permissionsJson,
        epoch: snapshot['event_epoch']?.toString(),
        sequence: (snapshot['event_sequence'] as num?)?.toInt() ?? 0,
        authoritative: _interactionHostOnline,
      );
    }
    _syncInteractions();
    _scheduleStatusBarUpdate();
    final pendingTarget = _pendingNotificationTarget;
    if (pendingTarget != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _openNotificationTarget(pendingTarget);
      });
    }
  }

  DitchProject? _projectFromRuntime(Object? value) {
    return parseRuntimeProject(value);
  }

  Future<DitchProject> _renameProject(DitchProject project, String name) async {
    final id = project.id;
    if (id == null || !_projects.any((candidate) => candidate.id == id)) {
      throw StateError('Project is no longer registered');
    }
    final response = await _runtimeClient.renameProject(
      projectId: id,
      name: name,
    );
    final renamed = _projectFromRuntime(response['ProjectRenamed']);
    if (renamed == null || renamed.id != id) {
      throw StateError('Runtime returned an invalid project rename response');
    }
    if (!mounted || !_projects.any((candidate) => candidate.id == id)) {
      throw StateError('Project is no longer available');
    }
    setState(() => upsertProject(_projects, renamed));
    return renamed;
  }

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _modelChanges.addListener(_refreshModels);
    _productUpdates.addListener(_productUpdateChanged);
    _hostedProjects?.addListener(_hostedChanged);
    _projects = List<DitchProject>.of(widget.initialProjects);
    _selectedProjectKey = _projects.isEmpty
        ? null
        : _projectKey(_projects.first);
    _interactions.addListener(_syncInteractions);
    _presentation.addListener(_interactions.availabilityChanged);
    _configureNativeNavigation();
    _scheduleStatusBarUpdate();
    unawaited(_loadPaneWidths());
    unawaited(_loadProjectSidebar());
    if (widget.connectRuntimeOnStart) {
      unawaited(_connectRuntime());
    }
  }

  @override
  void dispose() {
    _modelChanges.removeListener(_refreshModels);
    _applicationChannel.setMethodCallHandler(null);
    _hostedProjects?.removeListener(_hostedChanged);
    _hostedProjects?.dispose();
    _tasks.dispose();
    _projectSidebar.dispose();
    _presentation.removeListener(_interactions.availabilityChanged);
    _interactions.removeListener(_syncInteractions);
    _interactions.dispose();
    _presentation.dispose();
    _runtimeConnectionAttempt++;
    _runtimeReconnectTimer?.cancel();
    _runtimeStableTimer?.cancel();
    _runtimeEvents?.cancel();
    for (final terminal in _projectTerminals.values) {
      terminal.dispose();
    }
    WidgetsBinding.instance.removeObserver(this);
    _productUpdates.removeListener(_productUpdateChanged);
    if (widget.updates == null) _productUpdates.dispose();
    _idleChatViewport.dispose();
    for (final viewport in _chatViewports.values) {
      viewport.dispose();
    }
    for (final files in _projectFiles.values) {
      files.dispose();
    }
    _agentListController.dispose();
    super.dispose();
  }

  void _configureNativeNavigation() {
    _applicationChannel.setMethodCallHandler((call) async {
      if (call.method != 'openAgent') return false;
      final target = AgentNotificationTarget.fromArguments(call.arguments);
      if (target == null) return false;
      _receiveNotificationTarget(target);
      return true;
    });
    unawaited(
      _applicationChannel
          .invokeMapMethod<String, dynamic>('consumePendingNavigation')
          .then((arguments) {
            final target = AgentNotificationTarget.fromArguments(arguments);
            if (target != null) _receiveNotificationTarget(target);
          })
          .onError((_, _) {}),
    );
  }

  void _receiveNotificationTarget(AgentNotificationTarget target) {
    _pendingNotificationTarget = target;
    if (_runtimeSnapshotHydrated) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _openNotificationTarget(target);
      });
    }
  }

  void _openNotificationTarget(AgentNotificationTarget target) {
    _hostedProjects?.selectLocal();
    if (_pendingNotificationTarget != target) return;
    final projectIndex = _projects.indexWhere(
      (project) => project.id == target.projectId,
    );
    final session = _agentSessions
        .where(
          (candidate) =>
              candidate.localId == target.agentId &&
              candidate.projectId == target.projectId,
        )
        .firstOrNull;
    if (projectIndex < 0 || session == null) {
      _pendingNotificationTarget = null;
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(
          content: Text(
            'This notification refers to an agent session that is no longer available.',
          ),
        ),
      );
      return;
    }

    setState(() {
      _showSkills = false;
      _showBoard = false;
      _selectedProjectKey = _projectKey(_projects[projectIndex]);
      _projectSidebar.revealProject(_projects[projectIndex]);
      _expandedAgentLocalId = session.localId;
      _focusedAgentLocalId = null;
      _pendingNotificationTarget = null;
      if (target.attentionId != null) {
        _attention.removeWhere((event) => event.id == target.attentionId);
        _readAttentionIds.remove(target.attentionId);
      }
    });
    _chatViewports
        .putIfAbsent(session.localId, ConversationViewportController.new)
        .beginOpening();
    _focusAgentComposerAfterLayout(session.localId);
    unawaited(_loadAgentMessages(session));
    _scheduleStatusBarUpdate();
    unawaited(_ensureSelectedProjectTerminal());
    final attentionId = target.attentionId;
    if (attentionId != null) {
      unawaited(_runtimeClient.dismissAttention(attentionId));
    }
  }

  Future<void> _addProject() async {
    if (_hostedProjects != null &&
        (_hostedProjects.selectedKey != null ||
            !_hostedProjects.showLocalProjects)) {
      await _hostedProjects.addProject(context);
      return;
    }
    if (!mounted) {
      return;
    }
    final kind = await showDialog<AddProjectKind>(
      context: context,
      builder: (context) => const AddProjectKindDialog(),
    );
    if (kind == null) return;
    if (kind == AddProjectKind.github) {
      await _cloneGitHubProject();
      return;
    }
    if (kind == AddProjectKind.remote) {
      await _addRemoteProject();
      return;
    }
    if (!mounted) return;
    final project = await showDialog<DitchProject>(
      context: context,
      builder: (context) => const AddProjectDialog(),
    );
    if (project == null) {
      return;
    }

    final normalizedPath = canonicalProjectPath(project.path);
    if (_projects.any(
      (existing) => canonicalProjectPath(existing.path) == normalizedPath,
    )) {
      _showProjectSetupResult(
        title: 'Project already added',
        message: normalizedPath,
        isError: true,
      );
      return;
    }

    _showProjectSetupProgress();
    try {
      await _ensureRuntimeStarted();
      final response = await _runtimeClient.createProject(
        name: project.name,
        root: normalizedPath,
        gitPolicy: project.gitPolicy,
      );
      if (!mounted) {
        return;
      }
      _dismissProjectSetupProgress();
      final configuredProject =
          _projectFromRuntime(response['ProjectCreated']) ??
          DitchProject(
            name: project.name,
            path: normalizedPath,
            gitPolicy:
                project.gitPolicy == ProjectGitPolicy.initializeRepository
                ? ProjectGitPolicy.requireRepository
                : project.gitPolicy,
          );
      late final AgentSession projectSession;
      setState(() {
        upsertProject(_projects, configuredProject);
        _selectedProjectKey = _projectKey(configuredProject);
        _projectSidebar.revealProject(configuredProject);
        projectSession = _createAgentSession(expand: true);
      });
      _addChatMessage(
        projectSession,
        ChatMessageRole.system,
        'Project ready: ${project.name}. Verified .ditch/agents, .ditch/hooks, and .ditch/mcp.',
      );
      _showProjectSetupResult(
        title: 'Project ready',
        message:
            'Ditch verified agents, hooks, and MCP directories in ${configuredProject.path}/.ditch.',
      );
    } on Object catch (error) {
      if (!mounted) {
        return;
      }
      _dismissProjectSetupProgress();
      _showProjectSetupResult(
        title: 'Setup incomplete',
        message: '$error',
        isError: true,
      );
    }
  }

  Future<void> _cloneGitHubProject() async {
    try {
      await _ensureRuntimeStarted();
      if (!mounted) return;
      final result = await showDialog<Map<String, dynamic>>(
        context: context,
        barrierDismissible: false,
        builder: (context) => CloneProjectDialog(client: _runtimeClient),
      );
      if (result == null || !mounted) return;
      final project = _projectFromRuntime(result);
      if (project == null) {
        throw const FormatException(
          'The runtime did not return a registered project.',
        );
      }
      setState(() {
        // ProjectChanged may already have inserted this project.
        upsertProject(_projects, project);
        _selectedProjectKey = _projectKey(project);
        _projectSidebar.revealProject(project);
        _createAgentSession(expand: true);
      });
      unawaited(_ensureSelectedProjectTerminal());
    } on Object catch (error) {
      if (mounted) {
        _showProjectSetupResult(
          title: 'Setup incomplete',
          message: '$error',
          isError: true,
        );
      }
    }
  }

  Future<void> _addRemoteProject() async {
    await _ensureRuntimeStarted();
    if (!mounted) return;
    final created = await showDialog<DitchProject>(
      context: context,
      barrierDismissible: true,
      builder: (context) => AddRemoteProjectDialog(client: _runtimeClient),
    );
    if (created == null || !mounted) return;
    setState(() {
      upsertProject(_projects, created);
      _selectedProjectKey = _projectKey(created);
      _projectSidebar.revealProject(created);
      _createAgentSession(expand: true);
    });
    unawaited(_ensureSelectedProjectTerminal());
  }

  Future<void> _copyProjectPath(DitchProject project) async {
    await Clipboard.setData(ClipboardData(text: project.path));
    if (!mounted) return;
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(const SnackBar(content: Text('Project path copied.')));
  }

  Future<void> _copyFilePath(
    DitchProject project,
    ProjectFileEntry entry,
  ) async {
    // Join lexically: remote paths and symlinks must not resolve locally.
    final root = project.path.replaceFirst(RegExp(r'/+$'), '');
    final path = '$root/${entry.relativePath}';
    try {
      await Clipboard.setData(ClipboardData(text: path));
    } on Object catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text('Could not copy path: $error')));
      return;
    }
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      const SnackBar(
        content: Text('Path copied.'),
        duration: Duration(seconds: 2),
      ),
    );
  }

  Future<void> _setupRemoteProject(DitchProject project) async {
    final alias = project.sshHostAlias;
    if (alias == null) return;
    await showDialog<bool>(
      context: context,
      builder: (context) => AddRemoteProjectDialog(
        client: _runtimeClient,
        initialAlias: alias,
        repairOnly: true,
      ),
    );
  }

  Future<void> _reconnectRemoteProject(DitchProject project) async {
    final alias = project.sshHostAlias;
    if (alias == null) return;
    setState(() => _remoteHostStatus[alias] = 'reconnecting');
    try {
      await _runtimeClient.request({
        'ReconnectRemoteHost': {'alias': alias},
      });
    } on Object catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text('Reconnect failed: $error')));
    }
  }

  Future<void> _deleteProject(DitchProject project) async {
    final projectId = project.id;
    if (projectId == null || !mounted) return;
    final hasActiveAgent = _agentSessions.any(
      (session) => session.projectId == projectId && session.isActive,
    );
    if (hasActiveAgent) {
      _showProjectSetupResult(
        title: 'Project has active agents',
        message: 'Stop this project\'s active agents before deleting it.',
        isError: true,
      );
      return;
    }
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Delete ${project.name}?'),
        content: const Text(
          'This removes the project, its agents, chat history, and alerts from Ditch. The project folder and its files will not be deleted.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('Delete Project'),
          ),
        ],
      ),
    );
    if (confirmed != true) return;
    try {
      await _runtimeClient.deleteProject(projectId);
      _removeProjectFromUi(projectId);
    } on Object catch (error) {
      if (!mounted) return;
      _showProjectSetupResult(
        title: 'Project deletion failed',
        message: '$error',
        isError: true,
      );
    }
  }

  void _removeProjectFromUi(String projectId) {
    final removedProject = _projects
        .where((project) => project.id == projectId)
        .firstOrNull;
    if (removedProject == null) return;
    if (_projectSidebar.groupFor(removedProject) != null) {
      _projectSidebar.moveProject(removedProject, null);
    }
    final removedSessionIds = _agentSessions
        .where((session) => session.projectId == projectId)
        .map((session) => session.localId)
        .toSet();
    final removedViewports = removedSessionIds
        .map(_chatViewports.remove)
        .whereType<ConversationViewportController>()
        .toList();
    final removedFiles = _projectFiles.remove(projectId);
    _promptDrafts.removeProject(_projectKey(removedProject));
    setState(() {
      _projects.removeWhere((project) => project.id == projectId);
      _projectTerminals.remove(projectId)?.dispose();
      _agentSessions.removeWhere((session) => session.projectId == projectId);
      _attention.removeWhere((event) => event.projectId == projectId);
      for (final id in removedSessionIds) {
        _composerKeys.remove(id);
        _promptDrafts.removeAgent(id);
        _interactions.removeAgent(id);
      }
      if (removedSessionIds.contains(_expandedAgentLocalId)) {
        _expandedAgentLocalId = null;
      }
      if (removedSessionIds.contains(_focusedAgentLocalId)) {
        _focusedAgentLocalId = null;
      }
      if (_projects.isEmpty) {
        _selectedProjectKey = null;
      } else if (!_projects.any(
        (project) => _projectKey(project) == _selectedProjectKey,
      )) {
        _selectedProjectKey = _projectKey(_projects.first);
      }
    });
    removedFiles?.dispose();
    if (removedViewports.isNotEmpty) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        for (final viewport in removedViewports) {
          viewport.dispose();
        }
      });
    }
    _scheduleStatusBarUpdate();
    if (_projects.isNotEmpty) {
      unawaited(_ensureSelectedProjectTerminal());
    }
  }

  void _showProjectSetupProgress() {
    unawaited(
      showDialog<void>(
        context: context,
        barrierDismissible: true,
        builder: (dialogContext) {
          _projectSetupProgressContext = dialogContext;
          return const AlertDialog(
            content: Row(
              children: [
                CircularProgressIndicator(),
                SizedBox(width: 20),
                Text('Configuring project…'),
              ],
            ),
          );
        },
      ).whenComplete(() => _projectSetupProgressContext = null),
    );
  }

  void _dismissProjectSetupProgress() {
    final dialogContext = _projectSetupProgressContext;
    _projectSetupProgressContext = null;
    if (dialogContext != null && dialogContext.mounted) {
      Navigator.of(dialogContext).pop();
    }
  }

  void _showProjectSetupResult({
    required String title,
    required String message,
    bool isError = false,
  }) {
    if (!mounted) {
      return;
    }
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        icon: Icon(isError ? Icons.error_outline : Icons.check_circle_outline),
        title: Text(title),
        content: Text(message),
        actions: [
          FilledButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Done'),
          ),
        ],
      ),
    );
  }

  EditionComposerProvider? get _composerProvider {
    final edition = widget.editionSurface;
    return edition is EditionComposerProvider ? edition as EditionComposerProvider : null;
  }

  bool _newAgentDialogOpen = false;

  Future<void> _startCodex() async {
    if (_newAgentDialogOpen) return;
    _newAgentDialogOpen = true;
    try {
      FocusManager.instance.primaryFocus?.unfocus();
      await _activeComposerKey.currentState?.blur();
      if (!mounted) return;
      final project = _selectedProject;
      final draft = _promptDrafts.forNewAgent(
        _projectKey(project),
        _defaultStartPrompt,
      );
      await showDialog<String>(
        context: context,
        barrierDismissible: false,
        builder: (context) => StartCodexSessionDialog(
          runtimeClient: _runtimeClient,
          initialPrompt: _defaultStartPrompt,
          settings: _settingsForProject(project.id),
          loadModels:
              _presentation.value.connection == RuntimeConnectionPhase.connected
              ? () => _runtimeClient.listCodexModels(projectId: project.id)
              : null,
          skillsController: _tasks.skills,
          projectId: project.id,
          promptDraft: draft,
          composerProvider: _composerProvider,
          isRemote: project.isRemote,
          onSubmit: (prompt) {
            if (_selectedProject.id != project.id ||
                !identical(draft, _promptDrafts.forNewAgent(_projectKey(project), ''))) {
              return Future.value(false);
            }
            return _startCodexRuntime(prompt, visualizer: draft.submittedVisualizer);
          },
          onTask: () {
            Navigator.pop(context);
            unawaited(_chooseTaskForAgent());
          },
        ),
      );
    } finally {
      _newAgentDialogOpen = false;
    }
  }

  Future<bool> _startCodexRuntime(String prompt, {bool? visualizer}) async {
    final project = _selectedProject;
    final draft = _promptDrafts.forNewAgent(_projectKey(project), '');
    final turnOptions = draft.submittedTurnOptions;
    if (visualizer != null) turnOptions['computer_use_visualizer'] = visualizer;
    final settings = _settingsForProject(project.id);
    try {
      if (_hasModelDefaults && project.id != null && !project.isRemote) {
        await settings.inheritModel(_runtimeClient, project.id!);
        if (!mounted || _selectedProject.id != project.id) return false;
      }
      final profile = settings.protocolValue;
      if (!await _prepareProjectForCodex(
            project,
            oss: profile['inference_endpoint_id'] != null,
          ) ||
          !mounted ||
          _selectedProject.id != project.id) {
        return false;
      }
      final response = await _runtimeClient.startCodexSession(
        projectId: project.id,
        projectName: project.name,
        projectRoot: project.path,
        prompt: prompt,
        executionProfile: profile,
        turnOptions:
            profile['inference_endpoint_id'] != null ||
                turnOptions.containsKey('required_context')
            ? turnOptions
            : null,
      );
      final run = response['AgentStarted'];
      final session = _agentSessionFromRuntime(run, const []);
      if (session != null) {
        if (!mounted) return true;
        final existing = _agentSessionByLocalId(session.localId);
        final target = existing ?? session;
        _promptDrafts.forAgent(session.localId, '').visualizer =
            draft.visualizer;
        setState(() {
          if (existing == null) {
            _agentSessions.insert(0, session);
          }
          if (_selectedProject.id == project.id) {
            _expandedAgentLocalId = session.localId;
          }
        });
        if (_selectedProject.id == project.id) {
          _focusAgentComposerAfterLayout(session.localId);
        }
        if (target.messages.isEmpty) {
          unawaited(_loadAgentMessages(target));
        }
        _scheduleStatusBarUpdate();
      }
      if (session == null) {
        throw const FormatException(
          'Runtime did not acknowledge the new agent.',
        );
      }
      if (_hasModelDefaults && !project.isRemote) {
        settings.modelSelected = false;
        settings.reasoningEffort = null;
        _loadDefault(project.id, settings);
      }
      return true;
    } on Object catch (error) {
      if (!mounted) return false;
      _showProjectSetupResult(
        title: 'Codex failed to start',
        message: '$error',
        isError: true,
      );
      return false;
    }
  }

  Future<bool> _prepareProjectForCodex(
    DitchProject project, {
    bool oss = false,
  }) async {
    if (oss && !_runtimeSupportsOllama) {
      _showProjectSetupResult(
        title: 'Runtime update required',
        message:
            'Restart Ditch with an OSS-capable runtime before using this inference server.',
        isError: true,
      );
      return false;
    }
    if (!_runtimeSupportsAppServerSessions) {
      _showProjectSetupResult(
        title: 'Runtime update required',
        message:
            'Restart Ditch with the updated runtime before starting a new turn. Existing sessions can still be stopped or approved.',
        isError: true,
      );
      return false;
    }
    if (project.isRemote) {
      try {
        final alias = project.sshHostAlias;
        if (alias == null) {
          throw const FormatException(
            'Remote project does not have an SSH host alias.',
          );
        }
        final setup = await _runtimeClient.checkRemoteSetup(alias: alias);
        if (!remoteSetupReadyForExecution(
          setup,
          requireCodexSandbox: false,
          requireOpenAIAuth: !oss,
        )) {
          if (!mounted) return false;
          final repaired = await showDialog<bool>(
            context: context,
            barrierDismissible: true,
            builder: (context) => AddRemoteProjectDialog(
              client: _runtimeClient,
              initialAlias: alias,
              initialSetup: setup,
              repairOnly: true,
              requireCodexSandbox: false,
              requireOpenAIAuth: !oss,
            ),
          );
          if (repaired != true) return false;
        }
        await _runtimeClient.request({
          'CheckRemoteProject': {'project_id': project.id},
        });
        return true;
      } on Object catch (error) {
        _showProjectSetupResult(
          title: 'Remote project unavailable',
          message: '$error',
          isError: true,
        );
        return false;
      }
    }
    bool ready() => oss
        ? _codexReadiness?.readyWithoutOpenAIAuth == true
        : _codexReadiness?.ready == true;
    if (!ready()) {
      await _refreshCodexReadiness();
      if (!ready()) {
        _showProjectSetupResult(
          title: 'Codex setup required',
          message:
              _codexReadiness?.issues.join('\n') ??
              _codexSetupError ??
              'Complete Codex setup before starting an agent.',
          isError: true,
        );
        return false;
      }
    }
    if (!mounted) return false;
    if (!_runtimeSupportsPersistence || !_runtimeSupportsAlwaysOnWebAccess) {
      _showProjectSetupResult(
        title: 'Outdated Ditch Runtime',
        message:
            'This runtime does not support the current agent launch policy. Rebuild and restart Ditch, then try again.',
        isError: true,
      );
      return false;
    }
    if (!_runtimeCodexHomeMatches) {
      _showProjectSetupResult(
        title: 'Codex home mismatch',
        message:
            'The app and runtime use different CODEX_HOME values. Restart the runtime from this app before starting Codex.',
        isError: true,
      );
      return false;
    }
    if (project.gitPolicy != ProjectGitPolicy.requireRepository ||
        isInsideGitWorkTree(project.path)) {
      return true;
    }
    final policy = await showDialog<ProjectGitPolicy>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Choose how Codex should run'),
        content: Text(
          '${project.name} is not inside a Git repository. You can initialize Git or explicitly allow Codex to run outside Git for this project.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('Cancel'),
          ),
          OutlinedButton(
            onPressed: () => Navigator.of(
              context,
            ).pop(ProjectGitPolicy.initializeRepository),
            child: const Text('Initialize Git Repository'),
          ),
          FilledButton(
            onPressed: () =>
                Navigator.of(context).pop(ProjectGitPolicy.allowOutsideGit),
            child: const Text('Allow Codex Outside Git'),
          ),
        ],
      ),
    );
    if (policy == null) {
      return false;
    }
    final response = await _runtimeClient.createProject(
      name: project.name,
      root: project.path,
      gitPolicy: policy,
    );
    final created = _projectFromRuntime(response['ProjectCreated']);
    if (created != null && mounted) {
      setState(() {
        final index = _projects.indexWhere((p) => p.id == project.id);
        if (index < 0) return;
        _projects[index] = created;
        if (_selectedProject.id == project.id) {
          _selectedProjectKey = _projectKey(created);
        }
      });
    }
    return true;
  }

  Future<bool> _submitComposer(AgentSession session, String prompt) async {
    if (session.isActive) {
      return false;
    }

    final cleanPrompt = prompt.trim();
    if (cleanPrompt.isEmpty) {
      return false;
    }

    if (session.codexThreadId == null && !session.isTerminal) {
      if (_promptDrafts.forAgent(session.localId, '').requiredContext != null) {
        return false;
      }
      return _startCodexRuntime(cleanPrompt);
    }

    if (session.cannotResumeWithoutThread) {
      _addAttentionRequired(
        kind: AttentionKind.failed,
        sessionLocalId: session.localId,
        icon: Icons.block_outlined,
        title: 'Session cannot be resumed',
        body:
            'Codex never created a thread for this session. Its failure details remain available, but you must start a new agent to continue.',
      );
      return false;
    }

    final remoteSession = _projects.any(
      (p) => p.id == session.projectId && p.isRemote,
    );
    if (!remoteSession &&
        session.originCodexHome != null &&
        _effectiveRuntimeCodexHome != null &&
        session.originCodexHome != _effectiveRuntimeCodexHome) {
      _addAttentionRequired(
        kind: AttentionKind.failed,
        sessionLocalId: session.localId,
        icon: Icons.account_circle_outlined,
        title: 'Resume requires the original Codex home',
        body:
            'This session used ${session.originCodexHome}, while the runtime currently uses $_effectiveRuntimeCodexHome. Its history remains available; start a new agent to use the current Codex account.',
      );
      return false;
    }

    final turnOptions = _promptDrafts
        .forAgent(session.localId, '')
        .submittedTurnOptions;
    final submittedProfile = session.executionSettings.protocolValue;
    try {
      final response = await _runtimeClient.promptAgent(
        agentId: session.localId,
        prompt: cleanPrompt,
        executionProfile: submittedProfile,
        turnOptions:
            submittedProfile['inference_endpoint_id'] != null ||
                turnOptions.containsKey('required_context')
            ? turnOptions
            : null,
      );
      if (response['Accepted'] != true) {
        throw const FormatException('Runtime did not acknowledge the prompt.');
      }
      if (!mounted) return true;
      if (mapEquals(
        session.executionSettings.protocolValue,
        submittedProfile,
      )) {
        session.executionSettings.edited = false;
      }
      _resolveAttentionForSession(session);
      return true;
    } on Object catch (error) {
      if (!mounted) return false;
      _addChatMessage(
        session,
        ChatMessageRole.system,
        'Failed to send prompt through Ditch Runtime: $error',
      );
      _addAttentionRequired(
        kind: AttentionKind.failed,
        sessionLocalId: session.localId,
        icon: Icons.error_outline,
        title: 'Codex prompt failed',
        body: '$error',
      );
      return false;
    }
  }

  Future<void> _stopCodex(AgentSession session) async {
    _addChatMessage(session, ChatMessageRole.system, 'Stopping Codex...');
    setState(() {
      session.status = AgentStatus.stopping;
      session.canStop = false;
      session.updatedAt = DateTime.now();
    });
    try {
      await _runtimeClient.stopAgent(session.localId);
      setState(() {
        session.status = AgentStatus.stopped;
        session.canStop = false;
        session.updatedAt = DateTime.now();
      });
      _scheduleStatusBarUpdate();
    } on Object catch (error) {
      _addChatMessage(
        session,
        ChatMessageRole.system,
        'Failed to stop Codex through Ditch Runtime: $error',
      );
    }
  }

  Future<void> _deleteAgent(AgentSession session) async {
    if (session.isActive || !mounted) return;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Delete this agent?'),
        content: const Text(
          'This permanently removes the agent, its chat history, and its alerts from Ditch. Project files are not deleted.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('Delete Agent'),
          ),
        ],
      ),
    );
    if (confirmed != true) return;
    try {
      await _runtimeClient.deleteAgent(session.localId);
    } on Object catch (error) {
      _addAttentionRequired(
        kind: AttentionKind.failed,
        sessionLocalId: session.localId,
        icon: Icons.delete_forever_outlined,
        title: 'Agent deletion failed',
        body: '$error',
      );
    }
  }

  Future<void> _renameAgent(AgentSession session, String? title) async {
    final cleanTitle = normalizeSessionTitle(title);
    final previous = session.userTitle;
    setState(() {
      session.userTitle = cleanTitle == null || cleanTitle.isEmpty
          ? null
          : cleanTitle;
    });
    try {
      await _runtimeClient.renameAgent(session.localId, session.userTitle);
    } on Object catch (error) {
      if (!mounted) return;
      setState(() => session.userTitle = previous);
      _addAttentionRequired(
        kind: AttentionKind.failed,
        sessionLocalId: session.localId,
        icon: Icons.drive_file_rename_outline,
        title: 'Agent rename failed',
        body: '$error',
      );
    }
  }

  void _addAttentionRequired({
    required AttentionKind kind,
    required IconData icon,
    required String title,
    required String body,
    String? sessionLocalId,
    String? projectId,
    bool global = false,
  }) {
    if (!mounted) {
      return;
    }
    final session = sessionLocalId == null
        ? null
        : _agentSessionByLocalId(sessionLocalId);
    final eventProjectId = global
        ? null
        : (projectId ?? session?.projectId ?? _selectedProjectOrNull?.id);
    final project = _projects
        .where((candidate) => candidate.id == eventProjectId)
        .firstOrNull;
    setState(() {
      _attention.insert(
        0,
        AttentionEvent(
          id: 'attention-${_nextAttentionId++}',
          kind: kind,
          icon: icon,
          title: title,
          body: body,
          sessionLocalId: sessionLocalId,
          projectId: eventProjectId,
          projectName: project?.name,
          agentName: session?.displayName,
          createdAt: DateTime.now(),
        ),
      );
    });
    _scheduleStatusBarUpdate();
  }

  void _openAttentionSession(AttentionEvent event) {
    if (event.hostId != null) {
      setState(() {
        _editionWorkspace = null;
        _showBoard = false;
        _showSkills = false;
      });
      _hostedProjects?.openNotification(event);
      return;
    }
    _hostedProjects?.selectLocal();
    if (event.action == AttentionAction.installProductUpdate) {
      unawaited(_installProductUpdate(event));
      return;
    }
    final sessionLocalId = event.sessionLocalId;
    if (sessionLocalId == null ||
        _agentSessionByLocalId(sessionLocalId) == null) {
      return;
    }

    final project = _projects
        .where((candidate) => candidate.id == event.projectId)
        .firstOrNull;
    setState(() {
      if (project != null) _selectedProjectKey = _projectKey(project);
      _expandedAgentLocalId = sessionLocalId;
      _focusedAgentLocalId = null;
    });
    _chatViewports
        .putIfAbsent(sessionLocalId, ConversationViewportController.new)
        .beginOpening();
    _focusAgentComposerAfterLayout(sessionLocalId);
    final session = _agentSessionByLocalId(sessionLocalId);
    if (session != null) unawaited(_loadAgentMessages(session));
    _markAttentionIdsRead({event.id});
    _scheduleStatusBarUpdate();
  }

  void _dismissAttention(AttentionEvent event) {
    if (event.hostId != null) {
      unawaited(
        _dismissHostedAttention(
          () async => _hostedProjects?.dismissNotification(event),
        ),
      );
      return;
    }
    setState(() {
      _attention.removeWhere((candidate) => candidate.id == event.id);
      _readAttentionIds.remove(event.id);
    });
    _scheduleStatusBarUpdate();
    if (!event.id.startsWith('attention-')) {
      unawaited(_runtimeClient.dismissAttention(event.id));
    }
  }

  void _markNotificationsRead() {
    _hostedProjects?.markNotificationsRead();
    final newlyRead = _attention
        .where((event) => !_readAttentionIds.contains(event.id))
        .map((event) => event.id)
        .toSet();
    if (newlyRead.isEmpty) return;
    setState(() => _readAttentionIds.addAll(newlyRead));
    unawaited(
      _runtimeClient.markAllAttentionRead().catchError((Object error) {
        if (!mounted) return <String, dynamic>{};
        setState(() => _readAttentionIds.removeAll(newlyRead));
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Could not mark notifications read: $error')),
        );
        return <String, dynamic>{};
      }),
    );
  }

  void _markAttentionIdsRead(Set<String> attentionIds) {
    final newlyRead = attentionIds
        .where(
          (id) =>
              _attention.any((event) => event.id == id && !event.isRead) &&
              !_readAttentionIds.contains(id),
        )
        .toSet();
    if (newlyRead.isEmpty) return;
    setState(() => _readAttentionIds.addAll(newlyRead));
    final persistedIds = newlyRead
        .where((id) => !id.startsWith('attention-'))
        .toList();
    if (persistedIds.isEmpty) return;
    unawaited(
      _runtimeClient.markAttentionRead(persistedIds).catchError((Object error) {
        if (!mounted) return <String, dynamic>{};
        setState(() => _readAttentionIds.removeAll(persistedIds));
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Could not mark agent result read: $error')),
        );
        return <String, dynamic>{};
      }),
    );
  }

  void _markAgentResultsRead(AgentSession session) {
    _markAttentionIdsRead(
      unreadResultAttentionIdsForAgent(
        attention: _attention,
        agentId: session.localId,
        readAttentionIds: _readAttentionIds,
      ),
    );
  }

  void _dismissAllNotifications() {
    unawaited(
      _dismissHostedAttention(
        () async => _hostedProjects?.dismissAllNotifications(),
      ),
    );
    final events = List<AttentionEvent>.from(_attention);
    setState(() {
      _attention.clear();
      _readAttentionIds.clear();
    });
    for (final event in events) {
      if (!event.id.startsWith('attention-')) {
        unawaited(_runtimeClient.dismissAttention(event.id));
      }
    }
    _scheduleStatusBarUpdate();
  }

  Future<void> _dismissHostedAttention(Future<void> Function() dismiss) async {
    try {
      await dismiss();
    } on Object {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(
          content: Text('Couldn’t dismiss a notification on the other Mac.'),
        ),
      );
    }
  }

  void _resolveAttentionForSession(AgentSession resumedSession) {
    final relatedSessionIds = _agentSessions
        .where(
          (session) =>
              session.localId == resumedSession.localId ||
              (resumedSession.codexThreadId != null &&
                  session.codexThreadId == resumedSession.codexThreadId),
        )
        .map((session) => session.localId)
        .toSet();
    final resolved = _attention
        .where((event) => relatedSessionIds.contains(event.sessionLocalId))
        .toList();
    if (resolved.isEmpty) {
      return;
    }
    setState(() {
      _attention.removeWhere(
        (event) => relatedSessionIds.contains(event.sessionLocalId),
      );
      _readAttentionIds.removeAll(resolved.map((event) => event.id));
    });
    for (final event in resolved) {
      if (!event.id.startsWith('attention-')) {
        unawaited(_runtimeClient.dismissAttention(event.id));
      }
    }
    _scheduleStatusBarUpdate();
  }

  void _handleRuntimeEvent(Map<String, dynamic> envelopeBody) {
    if (!_runtimeSubscriptionReady) {
      _runtimeSubscriptionReady = true;
      unawaited(_ensureSelectedProjectTerminal());
    }
    final eventBody = envelopeBody['event'];
    if (eventBody is! Map<String, dynamic>) {
      return;
    }
    _hostedProjects?.runtimeEvent(eventBody);

    _tasks.applyEvent(eventBody);
    if (envelopeBody['terminal_output_gap'] == true) {
      for (final terminal in _projectTerminals.values) {
        terminal.markOutputGap();
      }
    }
    final snapshotReplaced = eventBody['SnapshotReplaced'];
    if (snapshotReplaced is Map<String, dynamic>) {
      _hydrateRuntimeSnapshot({'Snapshot': snapshotReplaced});
      return;
    }

    _interactions.applyEvent(
      eventBody,
      epoch: envelopeBody['epoch']?.toString(),
      sequence: (envelopeBody['sequence'] as num?)?.toInt(),
    );

    final remoteRestart = eventBody['RemoteRuntimeRestarted'];
    if (remoteRestart is Map) {
      final alias = remoteRestart['alias']?.toString();
      if (alias != null) {
        _remoteTerminalAutoOpenSuppressed.add(alias);
        for (final project in _projects.where((p) => p.sshHostAlias == alias)) {
          _projectTerminals[project.id]?.exited();
        }
      }
      return;
    }
    final terminalEvent =
        eventBody['ProjectTerminalOutput'] ??
        eventBody['ProjectTerminalExited'] ??
        eventBody['ProjectTerminalOutputGap'] ??
        eventBody['ProjectTerminalFailed'];
    if (terminalEvent is Map) {
      final id = terminalEvent['terminal_id']?.toString();
      final terminal = _projectTerminals.values
          .where((t) => t.id == id)
          .firstOrNull;
      if (terminal != null) {
        _deliverTerminalEvent(terminal, eventBody);
      } else if (id != null &&
          _projectTerminals.values.any(
            (t) => t.state == ProjectTerminalState.connecting,
          )) {
        final size = terminalEvent['data'] is List
            ? (terminalEvent['data'] as List).length
            : 32;
        if (_earlyTerminalBytes + size > 256 * 1024 &&
            terminalEvent['data'] is! List) {
          _earlyTerminalGap = true;
          for (final events in _earlyTerminalEvents.values) {
            events.removeWhere(
              (event) => event.containsKey('ProjectTerminalOutput'),
            );
          }
          _earlyTerminalBytes = _earlyTerminalEvents.values.fold(
            0,
            (total, events) => total + events.length * 32,
          );
        }
        if (_earlyTerminalBytes + size <= 256 * 1024 &&
            (_earlyTerminalEvents.containsKey(id) ||
                _earlyTerminalEvents.length < 64)) {
          (_earlyTerminalEvents[id] ??= []).add(eventBody);
          _earlyTerminalBytes += size;
        } else {
          _earlyTerminalGap = true;
        }
      }
      return;
    }

    final projectChanged = eventBody['ProjectChanged'];
    final remotePresence = eventBody['RemoteHostStatusChanged'];
    if (remotePresence is Map) {
      final alias = remotePresence['ssh_host_alias']?.toString();
      final status = remotePresence['state']?.toString();
      if (alias != null && status != null) {
        setState(() => _remoteHostStatus[alias] = status);
      }
      return;
    }
    if (projectChanged != null) {
      final project = _projectFromRuntime(projectChanged);
      if (project == null) {
        return;
      }
      setState(() {
        upsertProject(_projects, project);
      });
      return;
    }

    final projectDeleted = eventBody['ProjectDeleted'];
    if (projectDeleted is Map<String, dynamic>) {
      final id = _agentIdToString(projectDeleted['project_id']);
      if (id != null) _removeProjectFromUi(id);
      return;
    }

    if (eventBody.containsKey('PermissionResolved')) return;
    final agentChanged = eventBody['AgentChanged'];
    if (agentChanged != null) {
      final incoming = _agentSessionFromRuntime(agentChanged, const []);
      if (incoming == null) {
        return;
      }
      setState(() {
        reconcileAgentSession(_agentSessions, incoming);
      });
      _syncInteractions();
      final updated = _agentSessionByLocalId(incoming.localId);
      if (updated != null &&
          _projects.any(
            (project) => project.id == updated.projectId && project.isRemote,
          )) {
        unawaited(_loadAgentMessages(updated, refreshLatest: true));
      }
      _scheduleStatusBarUpdate();
      return;
    }

    final agentDeleted = eventBody['AgentDeleted'];
    if (agentDeleted is Map<String, dynamic>) {
      final id = _agentIdToString(agentDeleted['agent_id']);
      if (id != null) {
        final removedViewport = _chatViewports.remove(id);
        setState(() {
          _agentSessions.removeWhere((session) => session.localId == id);
          _composerKeys.remove(id);
          _promptDrafts.removeAgent(id);
          _interactions.removeAgent(id);
          _attention.removeWhere((event) => event.sessionLocalId == id);
          if (_expandedAgentLocalId == id) _expandedAgentLocalId = null;
          if (_focusedAgentLocalId == id) _focusedAgentLocalId = null;
        });
        if (removedViewport != null) {
          WidgetsBinding.instance.addPostFrameCallback(
            (_) => removedViewport.dispose(),
          );
        }
        _scheduleStatusBarUpdate();
      }
      return;
    }

    if (eventBody['AgentStreamingText'] case final Map stream) {
      final session = _agentSessionByLocalId(stream['agent_id'] as String);
      if (session != null) {
        setState(() {
          final text = stream['text'] as String;
          session.streamingCreatedAt = text.isEmpty
              ? null
              : DateTime.tryParse(stream['created_at']?.toString() ?? '') ??
                    session.streamingCreatedAt ??
                    DateTime.now();
          session.streamingText = text;
        });
      }
      return;
    }

    final messageAppended = eventBody['AgentMessageAppended'];
    if (messageAppended != null) {
      final agentId = _agentIdFromRuntimeMessage(messageAppended);
      final message = _agentChatMessageFromRuntime(messageAppended);
      if (agentId == null || message == null) {
        return;
      }
      final session = _agentSessionByLocalId(agentId);
      if (session == null) {
        return;
      }
      _addChatMessage(
        session,
        message.role,
        message.text,
        identity: message.identity,
        createdAt: message.createdAt,
        turnId: message.turnId,
      );
      return;
    }

    final attentionRaised = eventBody['AttentionRaised'];
    if (attentionRaised != null) {
      final attention = _attentionFromRuntime(attentionRaised);
      if (attention == null ||
          _attention.any((existing) => existing.id == attention.id)) {
        return;
      }
      setState(() => _attention.insert(0, attention));
      _scheduleStatusBarUpdate();
      return;
    }

    final attentionRead = eventBody['AttentionRead'];
    if (attentionRead is Map<String, dynamic>) {
      final values = attentionRead['attention_ids'];
      if (values is List) {
        setState(() {
          _readAttentionIds.addAll(values.map((value) => value.toString()));
        });
      }
      return;
    }

    final attentionDismissed = eventBody['AttentionDismissed'];
    if (attentionDismissed is Map<String, dynamic>) {
      final id = attentionDismissed['attention_id']?.toString();
      if (id != null) {
        setState(() {
          _attention.removeWhere((item) => item.id == id);
          _readAttentionIds.remove(id);
        });
        _scheduleStatusBarUpdate();
      }
      return;
    }

    if (eventBody.containsKey('PermissionRequested')) return;

    final bell = eventBody['Bell'];
    if (bell is Map<String, dynamic>) {
      _addAttentionRequired(
        kind: AttentionKind.needsInput,
        icon: Icons.notifications_active_outlined,
        title: 'Codex needs attention',
        body: bell['reason']?.toString() ?? 'Agent session needs attention.',
        sessionLocalId: _agentIdToString(bell['agent_id']),
      );
    }
  }

  bool _interactionHostOnline(AgentInteractionRequest request) {
    final project = _projects
        .where((p) => p.id == request.projectId)
        .firstOrNull;
    return project != null &&
        (!project.isRemote ||
            _remoteHostStatus[project.sshHostAlias] == 'online');
  }

  void _syncInteractions() {
    if (!mounted) return;
    setState(() {
      for (final session in _agentSessions) {
        session.interactions = List.unmodifiable(
          _interactions.forAgent(session.projectId ?? '', session.localId),
        );
      }
    });
  }

  AgentSession? _agentSessionFromRuntime(
    Object? agentJson,
    List<AgentChatMessage> messages,
  ) {
    if (agentJson is! Map<String, dynamic>) {
      return null;
    }
    final agentId = _agentIdFromRuntimeAgent(agentJson);
    if (agentId == null) {
      return null;
    }
    final state = agentJson['state']?.toString();
    return AgentSession(
      attachedSkills:
          ((agentJson['execution_profile'] as Map?)?['skills'] as List? ?? [])
              .map((s) => Map<String, dynamic>.from(s as Map))
              .toList(),
      localId: agentId,
      projectId: agentJson['project_id']?.toString(),
      coordinatorGroup: agentJson['coordinator_group']?.toString(),
      executionSettings: AgentExecutionSettings(
        profile: agentJson['execution_profile'] as Map?,
      ),
      provider: AgentProvider.codex,
      status: _agentStatusFromRuntime(state),
      messages: List<AgentChatMessage>.from(messages),
      messagesLoaded: messages.isNotEmpty,
      hasOlderMessages: messages.isNotEmpty,
      codexThreadId: agentJson['native_session_id']?.toString(),
      codexTitle: agentJson['codex_title']?.toString(),
      namingFailed: agentJson['naming_failed'] == true,
      provisionalTitle: agentJson['provisional_title']?.toString(),
      userTitle: agentJson['user_title']?.toString(),
      originCodexHome: agentJson['origin_codex_home']?.toString(),
      currentPrompt: agentJson['current_prompt']?.toString(),
      lastVisibleAction: agentJson['last_visible_action']?.toString(),
      resumeBlockReason: agentJson['resume_block_reason']?.toString(),
      exitCode: agentJson['exit_code'] is int
          ? agentJson['exit_code'] as int
          : null,
      finishedAt: agentJson['finished_at'] == null
          ? null
          : _dateTimeFromRuntime(agentJson['finished_at']),
      canStop: agentJson['can_stop'] == true,
      createdAt: _dateTimeFromRuntime(agentJson['started_at']),
      updatedAt: _dateTimeFromRuntime(agentJson['updated_at']),
    )..mergeTurnTimings([agentJson['last_turn_timing']]);
  }

  AttentionEvent? _attentionFromRuntime(Object? value) {
    if (value is! Map<String, dynamic>) {
      return null;
    }
    final id = value['id']?.toString();
    final title = value['title']?.toString();
    final body = value['body']?.toString();
    if (id == null || title == null || body == null) {
      return null;
    }
    final kind = switch (value['kind']?.toString()) {
      'ApprovalRequired' => AttentionKind.approvalRequired,
      'Blocked' => AttentionKind.blocked,
      'Completed' => AttentionKind.completed,
      'Failed' => AttentionKind.failed,
      _ => AttentionKind.needsInput,
    };
    return AttentionEvent(
      id: id,
      kind: kind,
      icon: switch (kind) {
        AttentionKind.failed => Icons.error_outline,
        AttentionKind.completed => Icons.task_alt_outlined,
        _ => Icons.notifications_active_outlined,
      },
      title: title,
      body: body,
      sessionLocalId: _agentIdToString(value['agent_id']),
      projectId: value['project_id']?.toString(),
      projectName: value['project_name']?.toString(),
      agentName: value['agent_name']?.toString(),
      createdAt: _dateTimeFromRuntime(value['created_at']),
      isRead: value['read_at'] != null,
    );
  }

  AgentChatMessage? _agentChatMessageFromRuntime(
    Object? messageJson, {
    String? identity,
    ChatMessageArrival arrival = ChatMessageArrival.live,
  }) {
    if (messageJson is! Map<String, dynamic>) {
      return null;
    }
    final text = messageJson['text']?.toString();
    if (text == null || text.trim().isEmpty) {
      return null;
    }
    final role = _chatRoleFromRuntime(messageJson['role']?.toString());
    final createdAt = _dateTimeFromRuntime(messageJson['created_at']);
    final agentId = _agentIdFromRuntimeMessage(messageJson) ?? 'unknown-agent';
    final runtimeIdentity = messageJson['id']?.toString();
    return AgentChatMessage(
      identity:
          runtimeIdentity ??
          identity ??
          '$agentId:${createdAt.toUtc().microsecondsSinceEpoch}:${role.name}',
      role: role,
      text: role == ChatMessageRole.system
          ? codexModelUnavailableMessage(text) ?? text
          : text,
      createdAt: createdAt,
      turnId: messageJson['turn_id']?.toString(),
      arrival: arrival,
    );
  }

  String? _agentIdFromRuntimeAgent(Object? agentJson) {
    if (agentJson is! Map<String, dynamic>) {
      return null;
    }
    return _agentIdToString(agentJson['id']);
  }

  String? _agentIdFromRuntimeMessage(Object? messageJson) {
    if (messageJson is! Map<String, dynamic>) {
      return null;
    }
    return _agentIdToString(messageJson['agent_id']);
  }

  String? _agentIdToString(Object? value) {
    if (value is String && value.isNotEmpty) {
      return value;
    }
    if (value is Map && value['0'] is String) {
      return value['0'] as String;
    }
    return null;
  }

  AgentStatus _agentStatusFromRuntime(String? state) {
    return switch (state) {
      'Starting' => AgentStatus.starting,
      'Working' || 'AwaitingApproval' || 'Blocked' => AgentStatus.working,
      'Stopping' => AgentStatus.stopping,
      'Completed' => AgentStatus.completed,
      'Failed' || 'Stale' || 'Unknown' => AgentStatus.failed,
      'Interrupted' => AgentStatus.stopped,
      _ => AgentStatus.idle,
    };
  }

  ChatMessageRole _chatRoleFromRuntime(String? role) {
    return switch (role) {
      'User' => ChatMessageRole.user,
      'Assistant' => ChatMessageRole.assistant,
      'Tool' => ChatMessageRole.tool,
      _ => ChatMessageRole.system,
    };
  }

  DateTime _dateTimeFromRuntime(Object? value) {
    if (value is String) {
      return DateTime.tryParse(value)?.toLocal() ?? DateTime.now();
    }
    return DateTime.now();
  }

  void _addChatMessage(
    AgentSession session,
    ChatMessageRole role,
    String text, {
    String? identity,
    DateTime? createdAt,
    String? turnId,
  }) {
    if (!mounted) {
      return;
    }
    setState(() {
      if (turnId != null && identity != null) {
        if (session.messages.any((message) => message.identity == identity)) {
          return;
        }
      } else if (session.messages.isNotEmpty) {
        final lastMessage = session.messages.last;
        if (lastMessage.role == role && lastMessage.text == text) {
          return;
        }
      }
      session.messages.add(
        AgentChatMessage(
          identity: identity,
          role: role,
          text: text,
          createdAt: createdAt ?? DateTime.now(),
          turnId: turnId,
        ),
      );
      session.updatedAt = DateTime.now();
    });
    _scheduleStatusBarUpdate();
  }

  Future<void> _rejoinAgent(AgentSession session) async {
    var sequence = session.latestMessageSequence;
    final pendingTurnIds = session.pendingTurnIds.toList(growable: false);
    var pendingOffset = 0;
    while (mounted) {
      final pendingBatch = pendingTurnIds
          .skip(pendingOffset)
          .take(200)
          .toList();
      pendingOffset += pendingBatch.length;
      final result = await _runtimeClient.request({
        'RejoinAgent': {
          'agent_id': session.localId,
          'after_sequence': sequence,
          if (pendingBatch.isNotEmpty) 'pending_turn_ids': pendingBatch,
        },
      });
      final page = result['AgentRejoined'];
      if (page is! Map) {
        throw const FormatException('Invalid agent rejoin response');
      }
      final target = _agentSessionByLocalId(session.localId);
      if (target == null || !mounted) return;
      final items = <AgentChatMessage>[];
      for (final raw
          in (page['messages'] as List? ?? const []).whereType<Map>()) {
        final message = _agentChatMessageFromRuntime(
          raw['message'],
          identity: 'persisted:${session.localId}:${raw['sequence']}',
        );
        if (message != null) items.add(message);
      }
      final next = page['next_sequence'] as int? ?? sequence;
      setState(() {
        target.messages.addAll(uniqueRuntimeMessages(target.messages, items));
        if (page['agent'] case final Map agent) {
          target.mergeTurnTimings([agent['last_turn_timing']]);
        }
        target.mergeTurnTimings(page['turn_timings']);
        target.latestMessageSequence = next;
        target.messagesLoaded = true;
      });
      for (final request in page['permissions'] as List? ?? const []) {
        if (request is Map) {
          _interactions.upsert(Map<String, dynamic>.from(request));
        }
      }
      final hasMoreMessages = page['has_more'] == true;
      if (!hasMoreMessages && pendingOffset == pendingTurnIds.length) return;
      if (hasMoreMessages && next <= sequence) {
        throw const FormatException('Transcript cursor did not advance');
      }
      sequence = next;
    }
  }

  Future<void> _loadAgentMessages(
    AgentSession session, {
    bool refreshLatest = false,
  }) async {
    if (session.messagesLoading) {
      if (refreshLatest) _pendingMessageRefresh.add(session.localId);
      return;
    }
    if (!refreshLatest && session.messagesLoaded && !session.hasOlderMessages) {
      return;
    }
    final wasLoaded = session.messagesLoaded;
    final initial = refreshLatest || !wasLoaded;
    final arrival = refreshLatest && wasLoaded
        ? ChatMessageArrival.live
        : ChatMessageArrival.history;
    setState(() {
      session.messagesLoading = true;
      session.historyError = null;
    });
    try {
      final remote = _projects.any(
        (project) => project.id == session.projectId && project.isRemote,
      );
      if (refreshLatest &&
          session.messagesLoaded &&
          (remote || session.pendingTurnIds.isNotEmpty)) {
        await _rejoinAgent(session);
        if (mounted) {
          setState(
            () => _agentSessionByLocalId(session.localId)?.messagesLoading =
                false,
          );
        }
        return;
      }
      final response = await _runtimeClient.listAgentMessages(
        agentId: session.localId,
        beforeSequence: initial ? null : session.nextBeforeSequence,
      );
      final page = response['AgentMessages'];
      if (page is! Map<String, dynamic>) {
        throw const FormatException(
          'Runtime returned an invalid message page.',
        );
      }
      final pageItems = <AgentChatMessage>[];
      final rawMessages = page['messages'];
      if (rawMessages is List) {
        for (final rawItem in rawMessages) {
          if (rawItem is! Map<String, dynamic>) continue;
          final sequence = rawItem['sequence'];
          final message = _agentChatMessageFromRuntime(
            rawItem['message'],
            identity: sequence is int
                ? 'persisted:${session.localId}:$sequence'
                : null,
            arrival: arrival,
          );
          if (message != null) pageItems.add(message);
        }
      }
      if (!mounted) return;
      final target = _agentSessionByLocalId(session.localId);
      if (target == null) return;
      setState(() {
        final additions = uniqueRuntimeMessages(target.messages, pageItems);
        target.mergeTurnTimings(page['turn_timings']);
        if (refreshLatest && target.messagesLoaded) {
          target.messages.addAll(additions);
        } else {
          target.messages.insertAll(0, additions);
        }
        if (rawMessages is List) {
          for (final raw in rawMessages.whereType<Map>()) {
            final seq = raw['sequence'];
            if (seq is int && seq > target.latestMessageSequence) {
              target.latestMessageSequence = seq;
            }
          }
        }
        target.messagesLoaded = true;
        target.messagesLoading = false;
        if (!refreshLatest || target.nextBeforeSequence == null) {
          target.hasOlderMessages = page['has_more'] == true;
          target.nextBeforeSequence = page['next_before_sequence'] is int
              ? page['next_before_sequence'] as int
              : null;
        }
      });
    } on Object catch (error) {
      if (!mounted) return;
      final target = _agentSessionByLocalId(session.localId);
      if (target == null) return;
      setState(() {
        target.messagesLoading = false;
        target.historyError = 'Could not load message history. $error';
      });
    } finally {
      if (mounted && _pendingMessageRefresh.remove(session.localId)) {
        final current = _agentSessionByLocalId(session.localId);
        if (current != null) {
          unawaited(_loadAgentMessages(current, refreshLatest: true));
        }
      }
    }
  }

  void _focusAgentComposerAfterLayout(String agentId) {
    final generation = ++_composerFocusGeneration;
    final composerKey = _composerKeyForAgent(agentId);

    void focusWhenMounted(int remainingAttempts) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || generation != _composerFocusGeneration) return;
        final activeAgentId = _focusedAgentLocalId ?? _expandedAgentLocalId;
        if (activeAgentId != agentId) return;
        final composer = composerKey.currentState;
        if (composer != null) {
          composer.focus();
        } else if (remainingAttempts > 0) {
          focusWhenMounted(remainingAttempts - 1);
        }
      });
    }

    focusWhenMounted(2);
  }

  void _toggleExpandedAgent(AgentSession session) {
    final collapsing = _expandedAgentLocalId == session.localId;
    _markAgentResultsRead(session);
    setState(() {
      _expandedAgentLocalId = collapsing ? null : session.localId;
    });
    if (collapsing) return;
    _chatViewports
        .putIfAbsent(session.localId, ConversationViewportController.new)
        .beginOpening();
    _focusAgentComposerAfterLayout(session.localId);
    unawaited(_loadAgentMessages(session));
  }

  Future<void> _loadProjectDirectory(
    String projectId,
    String relativePath, {
    bool refresh = false,
  }) async {
    final files = _projectFiles.putIfAbsent(projectId, ProjectFilesState.new);
    if (files.loadingDirectories.contains(relativePath) ||
        (!refresh && files.directories.containsKey(relativePath))) {
      return;
    }
    setState(() {
      files.loadingDirectories.add(relativePath);
      files.error = null;
    });
    try {
      final response = await _runtimeClient.listProjectDirectory(
        projectId: projectId,
        relativePath: relativePath,
      );
      final value = response['ProjectDirectory'];
      if (value is! Map<String, dynamic> || value['entries'] is! List) {
        throw const FormatException('Runtime returned an invalid directory.');
      }
      final entries = (value['entries'] as List)
          .whereType<Map>()
          .map((entry) {
            final kind = switch (entry['kind']?.toString()) {
              'Directory' => ProjectFileEntryKind.directory,
              'File' => ProjectFileEntryKind.file,
              _ => ProjectFileEntryKind.symlink,
            };
            return ProjectFileEntry(
              name: entry['name']?.toString() ?? '',
              relativePath: entry['relative_path']?.toString() ?? '',
              kind: kind,
              size: (entry['size'] as num?)?.toInt() ?? 0,
            );
          })
          .where((entry) => entry.name.isNotEmpty)
          .toList();
      if (!mounted) return;
      setState(() {
        files.directories[relativePath] = entries;
        files.loadingDirectories.remove(relativePath);
      });
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        files.loadingDirectories.remove(relativePath);
        files.error = '$error';
      });
    }
  }

  Future<void> _toggleProjectDirectory(
    String projectId,
    ProjectFileEntry entry,
  ) async {
    final files = _projectFiles.putIfAbsent(projectId, ProjectFilesState.new);
    if (files.expandedDirectories.contains(entry.relativePath)) {
      setState(() => files.expandedDirectories.remove(entry.relativePath));
      return;
    }
    setState(() => files.expandedDirectories.add(entry.relativePath));
    await _loadProjectDirectory(projectId, entry.relativePath);
  }

  Future<bool> _confirmDiscardEditor(ProjectFilesState files) async {
    final document = files.document;
    if (document == null || !document.dirty) return true;
    final result = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Unsaved changes'),
        content: Text('Save changes to ${document.relativePath}?'),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, 'cancel'),
            child: const Text('Cancel'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(context, 'discard'),
            child: const Text('Discard'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, 'save'),
            child: const Text('Save'),
          ),
        ],
      ),
    );
    if (result == 'save') return _saveProjectFile(files);
    return result == 'discard';
  }

  Future<void> _openProjectFile(
    String projectId,
    ProjectFileEntry entry,
  ) async {
    final files = _projectFiles.putIfAbsent(projectId, ProjectFilesState.new);
    if (!await _confirmDiscardEditor(files)) return;
    try {
      final response = await _runtimeClient.readProjectFile(
        projectId: projectId,
        relativePath: entry.relativePath,
      );
      final value = response['ProjectFile'];
      if (value is! Map<String, dynamic>) {
        throw const FormatException('Runtime returned an invalid file.');
      }
      final document = ProjectEditorDocument(
        relativePath: entry.relativePath,
        content: value['content']?.toString() ?? '',
        revision: value['revision']?.toString() ?? '',
        readOnly: _projects.any(
          (project) => project.id == projectId && project.isRemote,
        ),
      );
      document.controller.addListener(() {
        if (mounted && identical(files.document, document)) setState(() {});
      });
      if (!mounted) {
        document.dispose();
        return;
      }
      setState(() {
        files.document?.dispose();
        files.document = document;
        files.error = null;
      });
    } on Object catch (error) {
      if (!mounted) return;
      setState(() => files.error = '$error');
    }
  }

  Future<bool> _saveProjectFile(
    ProjectFilesState files, {
    bool overwrite = false,
  }) async {
    final projectId = _selectedProject.id;
    final document = files.document;
    if (projectId == null || document == null || document.saving) return false;
    if (document.readOnly) return false;
    setState(() {
      document.saving = true;
      document.conflict = false;
      document.error = null;
    });
    try {
      final response = await _runtimeClient.writeProjectFile(
        projectId: projectId,
        relativePath: document.relativePath,
        expectedRevision: overwrite ? null : document.revision,
        content: document.controller.text,
      );
      final value = response['ProjectFileSaved'];
      if (value is! Map<String, dynamic>) {
        throw const FormatException('Runtime returned an invalid save result.');
      }
      if (!mounted) return false;
      setState(() {
        document.revision = value['revision']?.toString() ?? document.revision;
        document.originalContent = document.controller.text;
        document.saving = false;
        document.conflict = false;
      });
      return true;
    } on Object catch (error) {
      if (!mounted) return false;
      setState(() {
        document.saving = false;
        document.conflict =
            error is DitchRuntimeException && error.code == 'file_changed';
        document.error = document.conflict
            ? 'This file changed on disk.'
            : '$error';
      });
      return false;
    }
  }

  Future<void> _closeProjectFile(ProjectFilesState files) async {
    if (!await _confirmDiscardEditor(files)) return;
    setState(() {
      files.document?.dispose();
      files.document = null;
      if (_presentedTool == WorkspaceToolKind.editor) {
        _presentedTool = WorkspaceToolKind.terminal;
        _terminalPresentation = TerminalPresentation.docked;
      }
    });
  }

  Future<void> _reloadProjectFile(
    String projectId,
    ProjectFilesState files,
  ) async {
    final path = files.document?.relativePath;
    if (path == null) return;
    await _openProjectFile(
      projectId,
      ProjectFileEntry(
        name: path.split('/').last,
        relativePath: path,
        kind: ProjectFileEntryKind.file,
        size: 0,
      ),
    );
  }

  Future<void> _overwriteProjectFile(ProjectFilesState files) async {
    final document = files.document;
    if (document == null) return;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Overwrite external changes?'),
        content: Text(
          '${document.relativePath} changed on disk. Overwriting will replace those external changes.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Overwrite'),
          ),
        ],
      ),
    );
    if (confirmed == true) {
      await _saveProjectFile(files, overwrite: true);
    }
  }

  Widget _workspaceToolbar(
    BuildContext context,
    CommandCenterPresentationState presentation, {
    required bool showSidebar,
    required bool showInspector,
    HostedProject? hostedProject,
  }) {
    final peerNotifications = _hostedProjects?.notifications ?? const [];
    return DitchToolbar(
      projectName:
          hostedProject?.name ?? _selectedProjectOrNull?.name ?? 'Projects',
      projectHost: hostedProject?.hostName,
      connection: presentation.connection,
      notifications: [..._attention, ...peerNotifications],
      unreadNotificationCount:
          _unreadNotificationCount +
          peerNotifications.where((event) => !event.isRead).length,
      sidebarVisible: showSidebar,
      inspectorVisible: showInspector,
      onNotificationsViewed: _markNotificationsRead,
      onOpenNotification: _openAttentionSession,
      onDismissNotification: _dismissAttention,
      onDismissAllNotifications: _dismissAllNotifications,
      onOpenCodexSettings: _openAppSettings,
      codexAvailable: _codexBinary != null,
      updateAvailable: _productUpdates.available,
      onToggleSidebar: _presentation.toggleSidebar,
      onToggleInspector: _presentation.toggleInspector,
    );
  }

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<CommandCenterPresentationState>(
      valueListenable: _presentation,
      builder: (context, presentation, _) {
        return Scaffold(
          bottomNavigationBar: _hostedProjects?.approvalBanner(context),
          body: LayoutBuilder(
            builder: (context, constraints) {
              if (widget.connectRuntimeOnStart && !_runtimeSnapshotHydrated) {
                if (presentation.connection ==
                    RuntimeConnectionPhase.unavailable) {
                  return RuntimeRecoveryView(
                    socketPath: _runtimeClient.socketPath,
                    error: presentation.connectionError,
                    onRetry: _connectRuntime,
                    onOpenActivityMonitor: () => _applicationChannel
                        .invokeMethod<bool>('openActivityMonitor'),
                    onQuit: () =>
                        _applicationChannel.invokeMethod<bool>('quitUI'),
                  );
                }
                if (presentation.connection !=
                    RuntimeConnectionPhase.connected) {
                  return const Center(
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        SizedBox(
                          width: 24,
                          height: 24,
                          child: CircularProgressIndicator(),
                        ),
                        SizedBox(height: 16),
                        Text('Starting runtime'),
                      ],
                    ),
                  );
                }
              }
              final hostedProject =
                  !_showBoard && !_showSkills && _editionWorkspace == null
                  ? _hostedProjects?.selectedProject
                  : null;
              final hostedAgentFocused =
                  hostedProject != null && _hostedProjects!.agentFocused;
              if (_projects.isEmpty) {
                final onboarding = CodexOnboardingView(
                  introduced: _onboardingIntroduced,
                  checking: _codexSetupChecking,
                  updating: _codexSetupUpdating,
                  readiness: _codexReadiness,
                  error: _codexSetupError,
                  notificationReadiness: _notificationReadiness,
                  notificationChecking: _notificationSetupChecking,
                  notificationError: _notificationSetupError,
                  onContinue: () {
                    setState(() => _onboardingIntroduced = true);
                    unawaited(_refreshCodexReadiness());
                  },
                  onCheckAgain: _refreshCodexReadiness,
                  onChooseInstallation: _openCodexSettings,
                  onUpdate: _updateCodex,
                  onSignIn: _startCodexLogin,
                  onOpenInstallInstructions: _openCodexInstallInstructions,
                  onManageNotifications: _manageNotificationSetup,
                  onCheckNotifications: _refreshNotificationReadiness,
                  onAddProject: _addProject,
                );
                if (_hostedProjects == null) return onboarding;
                return Column(
                  children: [
                    _workspaceToolbar(
                      context,
                      presentation,
                      showSidebar:
                          presentation.sidebarVisible && !hostedAgentFocused,
                      showInspector:
                          hostedProject != null &&
                          !hostedAgentFocused &&
                          presentation.inspectorVisible,
                      hostedProject: hostedProject,
                    ),
                    const Divider(height: 1),
                    Expanded(
                      child: Row(
                        children: [
                          if (presentation.sidebarVisible &&
                              !hostedAgentFocused)
                            ProjectSidebar(
                              width: _defaultProjectSidebarWidth,
                              projects: const [],
                              controller: _projectSidebar,
                              remoteHostStatus: const {},
                              selectedProjectKey: null,
                              hostedProjects: _hostedProjects.projects,
                              hostedProjectListStatus:
                                  _hostedProjects.projectListStatus,
                              selectedHostedKey: _hostedProjects.selectedKey,
                              hostSelector: _hostedProjects.selector(context),
                              onSelectHosted: _hostedProjects.select,
                              hostedProjectActions:
                                  _hostedProjects.projectActions,
                              onAddProject: _addProject,
                              onSelectProject: (_) {},
                              onRevealProject: (_) {},
                              onCopyProjectPath: (_) {},
                              onReconnectRemoteProject: (_) {},
                              onDeleteProject: (_) {},
                              summaryForProject: (_) =>
                                  const ProjectAgentSummary(
                                    runningCount: 0,
                                    stoppedCount: 0,
                                    hasUnreadResult: false,
                                  ),
                            ),
                          Expanded(
                            child: Stack(
                              fit: StackFit.expand,
                              children: [
                                if (hostedProject == null) onboarding,
                                if (_hostedProjects.workspace(
                                      context,
                                      visible: hostedProject != null,
                                      showInspector:
                                          presentation.inspectorVisible,
                                      inspectorWidth: _inspectorWidth,
                                    )
                                    case final workspace?)
                                  workspace,
                              ],
                            ),
                          ),
                        ],
                      ),
                    ),
                  ],
                );
              }
              final compact = constraints.maxWidth < 760;
              final showSidebar =
                  presentation.sidebarVisible &&
                  (hostedProject != null
                      ? !hostedAgentFocused
                      : _focusedAgentLocalId == null);
              final showInspector =
                  presentation.inspectorVisible &&
                  !compact &&
                  _focusedAgentLocalId == null;
              final hostedInspectorVisible =
                  hostedProject != null &&
                  !hostedAgentFocused &&
                  presentation.inspectorVisible;
              final projectSidebarWidth = _projectSidebarWidth.clamp(
                _minimumProjectSidebarWidth,
                _maximumProjectSidebarWidth(
                  constraints.maxWidth,
                  showInspector,
                ),
              );
              final inspectorWidth = _inspectorWidth.clamp(
                _minimumInspectorWidth,
                _maximumInspectorWidth(constraints.maxWidth, showSidebar),
              );
              final workspaces = <EditionWorkspace>[
                if (widget.editionSurface
                    case final EditionWorkspaceProvider edition)
                  for (final item in edition.workspaces())
                    if ((showUnfinishedFeatureControls ||
                            item.id != 'ditchmaster') &&
                        (item.projectBuilder == null || hostedProject == null))
                      item,
              ];
              final modelProjectId = _selectedProject.id;
              final agentsSurface = ChatLinkScope(
                projectPath: _selectedProject.path,
                isRemote: _selectedProject.isRemote,
                remoteHost: _selectedProject.sshHostAlias,
                child: AgentPromptDraftScope(
                  drafts: _promptDrafts,
                  projectKey: _projectKey(_selectedProject),
                  isRemote: _selectedProject.isRemote,
                  child: AgentSettingsScope(
                    runtimeClient: _runtimeClient,
                    projectId: modelProjectId,
                    composerProvider: _composerProvider,
                    settings: _settingsForProject(_selectedProject.id),
                    loadModels:
                        presentation.connection ==
                            RuntimeConnectionPhase.connected
                        ? () => _runtimeClient.listCodexModels(
                            projectId: modelProjectId,
                          )
                        : null,
                    child: AgentsSurface(
                      projectActions: [
                        for (final item in workspaces)
                          if (item.projectActionBuilder?.call(
                                _selectedProject,
                                () => _openEditionWorkspace(item),
                              )
                              case final action?)
                            action,
                      ],
                      onOpenBoard: () => _openBoard(_selectedProject.id),
                      sessions: _visibleSessions,
                      expandedAgentLocalId: _expandedAgentLocalId,
                      focusedAgentLocalId: _focusedAgentLocalId,
                      chatViewport: _chatViewport,
                      agentListController: _agentListController,
                      composerKey: _idleComposerKey,
                      composerKeyForAgent: _composerKeyForAgent,
                      headerKeyForAgent: _agentHeaderKey,
                      initialPrompt: _defaultStartPrompt,
                      effectiveCodexHome: _selectedProject.isRemote
                          ? null
                          : _effectiveRuntimeCodexHome,
                      onStartCodex: _startCodex,
                      onStartPrompt: _startCodexRuntime,
                      onSubmitPrompt: _submitComposer,
                      onLoadMessages: _loadAgentMessages,
                      onStopCodex: _stopCodex,
                      onDeleteAgent: _deleteAgent,
                      onRenameAgent: _renameAgent,
                      hasUnreadResult: (session) =>
                          unreadResultAttentionIdsForAgent(
                            attention: _attention,
                            agentId: session.localId,
                            readAttentionIds: _readAttentionIds,
                          ).isNotEmpty,
                      onFocusAgent: (session) {
                        if (session != null) _markAgentResultsRead(session);
                        setState(() {
                          _focusedAgentLocalId = session?.localId;
                          if (session != null) {
                            _expandedAgentLocalId = session.localId;
                          }
                        });
                        final agentId =
                            session?.localId ?? _expandedAgentLocalId;
                        if (agentId != null) {
                          _focusAgentComposerAfterLayout(agentId);
                        }
                      },
                      onToggleExpanded: _toggleExpandedAgent,
                    ),
                  ),
                ),
              );
              final selectedTerminal = _selectedProject.id == null
                  ? null
                  : _projectTerminals[_selectedProject.id];
              final VoidCallback? openClosedTerminal =
                  selectedTerminal == null &&
                      _remoteTerminalAutoOpenSuppressed.contains(
                        _selectedProject.sshHostAlias,
                      )
                  ? () => unawaited(
                      _ensureSelectedProjectTerminal(userRequested: true),
                    )
                  : null;
              final selectedFiles = _selectedProject.id == null
                  ? null
                  : _projectFiles.putIfAbsent(
                      _selectedProject.id!,
                      ProjectFilesState.new,
                    );
              ProjectToolsPanel projectToolsPanel({required bool showFiles}) {
                final displayedProject = _selectedProject;
                final editorOwnsHorizontalPresentation =
                    _presentedTool == WorkspaceToolKind.editor &&
                    _terminalPresentation == TerminalPresentation.horizontal;
                return ProjectToolsPanel(
                  width: inspectorWidth,
                  projectId: _selectedProject.id,
                  terminal: selectedTerminal,
                  files: selectedFiles,
                  showFiles: showFiles,
                  onEnsureTerminal: _ensureSelectedProjectTerminal,
                  onStartTerminal: openClosedTerminal,
                  onEnsureFiles: () {
                    final projectId = _selectedProject.id;
                    if (projectId != null) {
                      return _loadProjectDirectory(projectId, '');
                    }
                    return Future.value();
                  },
                  presentation: editorOwnsHorizontalPresentation
                      ? TerminalPresentation.docked
                      : _terminalPresentation,
                  presentedTool: editorOwnsHorizontalPresentation
                      ? WorkspaceToolKind.terminal
                      : _presentedTool,
                  dockedTerminalExpanded: _dockedTerminalExpanded,
                  dockedFilesExpanded: _dockedFilesExpanded,
                  onToggleDocked: () => setState(
                    () => _dockedTerminalExpanded = !_dockedTerminalExpanded,
                  ),
                  onToggleFiles: () => setState(
                    () => _dockedFilesExpanded = !_dockedFilesExpanded,
                  ),
                  onPresentationChanged: _setTerminalPresentation,
                  onToolPresentationChanged: _setToolPresentation,
                  onToggleDirectory: (entry) {
                    final projectId = _selectedProject.id;
                    if (projectId != null) {
                      unawaited(_toggleProjectDirectory(projectId, entry));
                    }
                  },
                  onOpenFile: (entry) {
                    final projectId = _selectedProject.id;
                    if (projectId != null) {
                      unawaited(_openProjectFile(projectId, entry));
                    }
                  },
                  onRevealFile: (entry) =>
                      unawaited(_revealProjectEntry(entry)),
                  onCopyFilePath: (entry) =>
                      unawaited(_copyFilePath(displayedProject, entry)),
                  onBackToFiles: selectedFiles == null
                      ? null
                      : () => unawaited(_closeProjectFile(selectedFiles)),
                  onSaveFile: selectedFiles == null
                      ? null
                      : () => unawaited(_saveProjectFile(selectedFiles)),
                  onReloadFile:
                      selectedFiles == null || _selectedProject.id == null
                      ? null
                      : () => unawaited(
                          _reloadProjectFile(
                            _selectedProject.id!,
                            selectedFiles,
                          ),
                        ),
                  onOverwriteFile: selectedFiles == null
                      ? null
                      : () => unawaited(_overwriteProjectFile(selectedFiles)),
                  onRefreshFiles: () {
                    final projectId = _selectedProject.id;
                    if (projectId != null) {
                      unawaited(
                        _loadProjectDirectory(projectId, '', refresh: true),
                      );
                    }
                  },
                );
              }

              Widget expandedToolSurface({VoidCallback? onClose}) {
                if (_presentedTool == WorkspaceToolKind.editor &&
                    selectedFiles?.document != null) {
                  return ProjectFileEditorSurface(
                    files: selectedFiles!,
                    presentation: _terminalPresentation,
                    onBack: () => unawaited(_closeProjectFile(selectedFiles)),
                    onSave: () => unawaited(_saveProjectFile(selectedFiles)),
                    onReload: () => unawaited(
                      _reloadProjectFile(_selectedProject.id!, selectedFiles),
                    ),
                    onOverwrite: () =>
                        unawaited(_overwriteProjectFile(selectedFiles)),
                    onPresentationChanged: (value) =>
                        _setToolPresentation(WorkspaceToolKind.editor, value),
                    onClose: onClose,
                  );
                }
                return ProjectTerminalSurface(
                  terminal: selectedTerminal,
                  onStartTerminal: openClosedTerminal,
                  presentation: _terminalPresentation,
                  onTitleTap: () =>
                      _setTerminalPresentation(TerminalPresentation.docked),
                  onPresentationChanged: _setTerminalPresentation,
                  onClose: onClose,
                );
              }

              Widget inspectorResizeHandle() => WorkspaceResizeHandle(
                key: const Key('inspector-resize-handle'),
                onDragUpdate: (delta) {
                  setState(() {
                    _inspectorWidth = (inspectorWidth - delta).clamp(
                      _minimumInspectorWidth,
                      _maximumInspectorWidth(constraints.maxWidth, showSidebar),
                    );
                  });
                },
                onDragEnd: _persistPaneWidths,
                onReset: () {
                  setState(() => _inspectorWidth = _defaultInspectorWidth);
                  unawaited(_persistPaneWidths());
                },
              );

              Widget standardWorkspace({
                required bool includeInspector,
                bool hideFileSurface = false,
              }) {
                return ProjectWorkspaceSplit(
                  agents: agentsSurface,
                  resizeHandle: inspectorResizeHandle(),
                  inspector: showInspector && includeInspector
                      ? projectToolsPanel(showFiles: !hideFileSurface)
                      : null,
                );
              }

              Widget terminalWorkspace() {
                final body = switch (_terminalPresentation) {
                  TerminalPresentation.horizontal
                      when _presentedTool == WorkspaceToolKind.editor =>
                    Column(
                      children: [
                        Expanded(
                          child: standardWorkspace(
                            includeInspector: true,
                            hideFileSurface: true,
                          ),
                        ),
                        const Divider(height: 1),
                        SizedBox(
                          height: (constraints.maxHeight * 0.34).clamp(
                            190.0,
                            340.0,
                          ),
                          child: expandedToolSurface(),
                        ),
                      ],
                    ),
                  TerminalPresentation.horizontal => Column(
                    children: [
                      SizedBox(
                        height: (constraints.maxHeight * 0.34).clamp(
                          190.0,
                          340.0,
                        ),
                        child: expandedToolSurface(),
                      ),
                      const Divider(height: 1),
                      Expanded(
                        child: standardWorkspace(includeInspector: false),
                      ),
                    ],
                  ),
                  TerminalPresentation.maximized => CallbackShortcuts(
                    bindings: {
                      const SingleActivator(LogicalKeyboardKey.escape):
                          _restoreMaximizedTerminal,
                    },
                    child: Focus(
                      autofocus: true,
                      child: expandedToolSurface(
                        onClose: _restoreMaximizedTerminal,
                      ),
                    ),
                  ),
                  _ => standardWorkspace(includeInspector: true),
                };
                return Row(
                  children: [
                    if (showSidebar) ...[
                      ProjectSidebar(
                        width: projectSidebarWidth,
                        projects: _hostedProjects?.showLocalProjects == false
                            ? const []
                            : _projects,
                        hostedProjects: _hostedProjects?.projects ?? const [],
                        hostedProjectListStatus:
                            _hostedProjects?.projectListStatus,
                        selectedHostedKey: _hostedProjects?.selectedKey,
                        hostSelector: _hostedProjects?.selector(context),
                        hostedProjectActions: _hostedProjects?.projectActions,
                        onSelectHosted: (project) {
                          setState(() {
                            _editionWorkspace = null;
                            _showBoard = false;
                            _showSkills = false;
                          });
                          _hostedProjects?.select(project);
                        },
                        remoteHostStatus: _remoteHostStatus,
                        controller: _projectSidebar,
                        selectedProjectKey:
                            (_showBoard ||
                                _showSkills ||
                                _editionWorkspace != null ||
                                _hostedProjects?.selectedKey != null)
                            ? null
                            : _selectedProjectKey,
                        editionNavigation: [
                          for (final item in workspaces)
                            item.navigationBuilder(
                              _runtimeClient,
                              _editionWorkspace?.id == item.id,
                              () => _openEditionWorkspace(item),
                            ),
                        ],
                        onOpenBoard: () => _openBoard(),
                        boardSelected: _showBoard,
                        skillsSelected: _showSkills,
                        onOpenSkills: () => setState(() {
                          _editionWorkspace = null;
                          _showSkills = true;
                          _showBoard = false;
                        }),
                        onAddProject: _addProject,
                        onRenameProject: _renameProject,
                        onSelectProject: (project) {
                          _hostedProjects?.selectLocal();
                          setState(() {
                            _editionWorkspace = null;
                            _showSkills = false;
                            _showBoard = false;
                          });
                          unawaited(_selectProject(project));
                        },
                        onRevealProject: (project) =>
                            unawaited(_revealProjectInFinder(project)),
                        onCopyProjectPath: (project) =>
                            unawaited(_copyProjectPath(project)),
                        onSetupRemoteProject: (project) =>
                            unawaited(_setupRemoteProject(project)),
                        onReconnectRemoteProject: (project) =>
                            unawaited(_reconnectRemoteProject(project)),
                        onDeleteProject: (project) =>
                            unawaited(_deleteProject(project)),
                        summaryForProject: (project) => summarizeProjectAgents(
                          sessions: _agentSessions,
                          attention: _attention,
                          projectId: project.id,
                          readAttentionIds: _readAttentionIds,
                        ),
                      ),
                      WorkspaceResizeHandle(
                        key: const Key('projects-resize-handle'),
                        onDragUpdate: (delta) {
                          setState(() {
                            _projectSidebarWidth = (projectSidebarWidth + delta)
                                .clamp(
                                  _minimumProjectSidebarWidth,
                                  _maximumProjectSidebarWidth(
                                    constraints.maxWidth,
                                    showInspector,
                                  ),
                                );
                          });
                        },
                        onDragEnd: _persistPaneWidths,
                        onReset: () {
                          setState(
                            () => _projectSidebarWidth =
                                _defaultProjectSidebarWidth,
                          );
                          unawaited(_persistPaneWidths());
                        },
                      ),
                    ],
                    Expanded(
                      child: Stack(
                        fit: StackFit.expand,
                        children: [
                          if (hostedProject == null)
                            _editionWorkspace != null
                                ? _editionWorkspace!.projectBuilder != null &&
                                          _selectedProjectOrNull != null
                                      ? _editionWorkspace!.projectBuilder!(
                                          _runtimeClient, _selectedProject)
                                      : _editionWorkspace!.builder(
                                          _runtimeClient,
                                          _openBoard,
                                          _openTaskAgent,
                                        )
                                : _showSkills
                                ? SkillsDirectory(
                                    controller: _tasks.skills,
                                    projects: _taskProjects,
                                    connected:
                                        presentation.connection ==
                                        RuntimeConnectionPhase.connected,
                                  )
                                : _showBoard
                                ? TaskBoard(
                                    key: ValueKey(_boardProjectId),
                                    controller: _tasks,
                                    projects: _taskProjects,
                                    connected:
                                        presentation.connection ==
                                        RuntimeConnectionPhase.connected,
                                    initialProjectId: _boardProjectId,
                                    onRunSelected:
                                        widget.editionSurface
                                            is EditionBoardProvider
                                        ? (requestId, tasks) =>
                                              (widget.editionSurface
                                                      as EditionBoardProvider)
                                                  .runBoardTasks(
                                                    _runtimeClient,
                                                    requestId,
                                                    [
                                                      for (final t in tasks)
                                                        {
                                                          'task_id': t.id,
                                                          'revision':
                                                              t.revision,
                                                        },
                                                    ],
                                                  )
                                        : null,
                                    onPause:
                                        widget.editionSurface
                                            is EditionBoardProvider
                                        ? () =>
                                              (widget.editionSurface
                                                      as EditionBoardProvider)
                                                  .pauseBoardWork(
                                                    _runtimeClient,
                                                  )
                                        : null,
                                    executionProfile: () => _settingsForProject(
                                      _selectedProject.id,
                                    ).protocolValue,
                                    onOpenAgent: _openTaskAgent,
                                  )
                                : body,
                          if (_hostedProjects?.workspace(
                                context,
                                visible: hostedProject != null,
                                showInspector: presentation.inspectorVisible,
                                inspectorWidth: inspectorWidth,
                                resizeHandle: inspectorResizeHandle(),
                              )
                              case final workspace?)
                            workspace,
                        ],
                      ),
                    ),
                  ],
                );
              }

              return Material(
                color: context.ditch.workspace,
                child: Column(
                  children: [
                    _workspaceToolbar(
                      context,
                      presentation,
                      showSidebar: showSidebar,
                      showInspector: hostedProject == null
                          ? showInspector
                          : hostedInspectorVisible,
                      hostedProject: hostedProject,
                    ),
                    if (_codexReadiness != null &&
                        _codexReadiness!.ready == false)
                      CodexSetupBanner(
                        report: _codexReadiness!,
                        onRepair: _repairCodexSetup,
                        onCheckAgain: _refreshCodexReadiness,
                      ),
                    if ((_notificationReadiness != null &&
                            _notificationReadiness!.ready == false) ||
                        _notificationSetupError != null)
                      NotificationSetupBanner(
                        readiness:
                            _notificationReadiness ??
                            const NotificationReadiness(
                              authorization:
                                  NotificationAuthorizationState.unknown,
                              alertsEnabled: false,
                              notificationCenterEnabled: false,
                              soundsEnabled: false,
                            ),
                        checking: _notificationSetupChecking,
                        error: _notificationSetupError,
                        onManage: _manageNotificationSetup,
                        onCheckAgain: _refreshNotificationReadiness,
                      ),
                    const Divider(height: 1),
                    Expanded(
                      child:
                          presentation.connection ==
                              RuntimeConnectionPhase.unavailable
                          ? RuntimeRecoveryView(
                              socketPath: _runtimeClient.socketPath,
                              error: presentation.connectionError,
                              onRetry: _connectRuntime,
                              onOpenActivityMonitor: () => _applicationChannel
                                  .invokeMethod<bool>('openActivityMonitor'),
                              onQuit: () => _applicationChannel
                                  .invokeMethod<bool>('quitUI'),
                            )
                          : terminalWorkspace(),
                    ),
                  ],
                ),
              );
            },
          ),
        );
      },
    );
  }
}

class CodexOnboardingView extends StatelessWidget {
  const CodexOnboardingView({
    required this.introduced,
    required this.checking,
    required this.updating,
    required this.readiness,
    required this.error,
    required this.notificationReadiness,
    required this.notificationChecking,
    required this.notificationError,
    required this.onContinue,
    required this.onCheckAgain,
    required this.onChooseInstallation,
    required this.onUpdate,
    required this.onSignIn,
    required this.onOpenInstallInstructions,
    required this.onManageNotifications,
    required this.onCheckNotifications,
    required this.onAddProject,
    super.key,
  });

  final bool introduced;
  final bool checking;
  final bool updating;
  final CodexReadinessReport? readiness;
  final String? error;
  final NotificationReadiness? notificationReadiness;
  final bool notificationChecking;
  final String? notificationError;
  final VoidCallback onContinue;
  final VoidCallback onCheckAgain;
  final VoidCallback onChooseInstallation;
  final VoidCallback onUpdate;
  final VoidCallback onSignIn;
  final VoidCallback onOpenInstallInstructions;
  final VoidCallback onManageNotifications;
  final VoidCallback onCheckNotifications;
  final VoidCallback onAddProject;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return ColoredBox(
      color: context.ditch.workspace,
      child: Center(
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(32),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 620),
            child: Card(
              child: Padding(
                padding: const EdgeInsets.all(32),
                child: !introduced
                    ? Column(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(
                            Icons.hub_outlined,
                            size: 46,
                            color: theme.colorScheme.primary,
                          ),
                          const SizedBox(height: 20),
                          Text(
                            'Welcome to Ditch',
                            style: theme.textTheme.headlineSmall,
                          ),
                          const SizedBox(height: 10),
                          const Text(
                            'Ditch runs your existing Codex CLI. First, it will verify the installation, required capabilities, authentication, and diagnostics. It will not create a private Codex installation or change your PATH.',
                            textAlign: TextAlign.center,
                          ),
                          const SizedBox(height: 24),
                          FilledButton(
                            key: const Key('onboarding-continue'),
                            onPressed: onContinue,
                            child: const Text('Check Codex Setup'),
                          ),
                        ],
                      )
                    : _buildSetup(context),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildSetup(BuildContext context) {
    final report = readiness;
    final busy = checking || updating || notificationChecking;
    if (report == null && error == null) {
      return const Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          CircularProgressIndicator(),
          SizedBox(height: 18),
          Text('Checking your Codex setup…'),
        ],
      );
    }
    final theme = Theme.of(context);
    final ready = report?.ready == true;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(
          ready ? 'Codex is ready' : 'Finish Codex setup',
          style: theme.textTheme.headlineSmall,
          textAlign: TextAlign.center,
        ),
        const SizedBox(height: 22),
        _SetupCheckRow(
          label: 'Installation found',
          complete: report?.path != null,
          detail: report?.path ?? 'No Codex CLI found',
        ),
        _SetupCheckRow(
          label: 'Compatible CLI',
          complete: report?.compatible == true,
          detail: report?.version ?? 'Version unavailable',
        ),
        _SetupCheckRow(
          label: 'Signed in',
          complete: report?.authenticated == true,
          detail: report?.authenticated == true
              ? 'Codex authentication is active'
              : 'Sign in is required',
        ),
        if (report?.doctorSupported == true)
          const _SetupCheckRow(
            label: 'Diagnostics',
            complete: true,
            detail: 'Codex diagnostic command is available',
          ),
        if (ready) ...[
          _SetupCheckRow(
            label: 'Notifications',
            complete: notificationReadiness?.ready == true,
            detail: _notificationDetail,
          ),
          if (notificationError != null)
            Padding(
              padding: const EdgeInsets.only(top: 6),
              child: SelectableText(
                notificationError!,
                style: TextStyle(color: theme.colorScheme.error),
              ),
            ),
        ],
        if (report != null && report.issues.isNotEmpty) ...[
          const SizedBox(height: 12),
          ...report.issues.map(
            (issue) => Padding(
              padding: const EdgeInsets.only(bottom: 6),
              child: Text(
                issue,
                style: TextStyle(color: theme.colorScheme.error),
              ),
            ),
          ),
        ],
        if (error != null) ...[
          const SizedBox(height: 10),
          SelectableText(
            error!,
            style: TextStyle(color: theme.colorScheme.error),
          ),
        ],
        if (busy) ...[
          const SizedBox(height: 18),
          const LinearProgressIndicator(),
          const SizedBox(height: 8),
          Text(updating ? 'Updating Codex…' : 'Checking Codex…'),
        ],
        const SizedBox(height: 24),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 10,
          runSpacing: 10,
          children: [
            if (!ready)
              OutlinedButton(
                onPressed: busy ? null : onCheckAgain,
                child: const Text('Check Again'),
              ),
            if (report?.path == null)
              OutlinedButton(
                onPressed: busy ? null : onOpenInstallInstructions,
                child: const Text('Codex Install Instructions'),
              ),
            if (report != null &&
                report.path != null &&
                !report.compatible &&
                !report.updateSupported)
              OutlinedButton(
                onPressed: busy ? null : onOpenInstallInstructions,
                child: const Text('Update Instructions'),
              ),
            if (report?.path != null && !ready)
              OutlinedButton(
                onPressed: busy ? null : onChooseInstallation,
                child: const Text('Choose Installation'),
              ),
            if (report != null && !report.compatible && report.updateSupported)
              FilledButton.tonal(
                onPressed: busy ? null : onUpdate,
                child: const Text('Update Codex'),
              ),
            if (report != null && report.compatible && !report.authenticated)
              FilledButton.tonal(
                onPressed: busy ? null : onSignIn,
                child: const Text('Sign In to Codex'),
              ),
            if (ready && notificationReadiness?.ready != true)
              FilledButton.tonalIcon(
                key: const Key('enable-notifications'),
                onPressed: busy ? null : onManageNotifications,
                icon: const Icon(Icons.notifications_active_outlined),
                label: Text(
                  notificationReadiness?.authorization ==
                          NotificationAuthorizationState.denied
                      ? 'Open Notification Settings'
                      : 'Enable Notifications',
                ),
              ),
            if (ready &&
                notificationReadiness != null &&
                notificationReadiness?.ready != true)
              OutlinedButton(
                onPressed: busy ? null : onCheckNotifications,
                child: const Text('Check Notifications Again'),
              ),
            if (ready && notificationReadiness?.ready == true)
              FilledButton.icon(
                key: const Key('first-project-add'),
                onPressed: onAddProject,
                icon: const Icon(Icons.add),
                label: const Text('Add Your First Project'),
              ),
            if (!ready && report?.readyWithoutOpenAIAuth == true)
              FilledButton(
                onPressed: busy ? null : onAddProject,
                child: const Text('Continue with OSS models'),
              ),
          ],
        ),
      ],
    );
  }

  String get _notificationDetail {
    final value = notificationReadiness;
    if (value == null) {
      return notificationChecking
          ? 'Checking Ditch Runtime…'
          : 'Notification status has not been checked';
    }
    if (value.ready) {
      return value.soundsEnabled
          ? 'Alerts and sounds are enabled'
          : 'Alerts are enabled; sounds are disabled';
    }
    return switch (value.authorization) {
      NotificationAuthorizationState.denied =>
        'Permission was denied. Enable Ditch in System Settings.',
      NotificationAuthorizationState.authorized ||
      NotificationAuthorizationState.provisional ||
      NotificationAuthorizationState.ephemeral =>
        'Permission exists, but alerts are disabled in System Settings.',
      NotificationAuthorizationState.notDetermined =>
        'Allow the runtime helper to notify you when agents finish.',
      NotificationAuthorizationState.unknown =>
        'The runtime helper returned an unknown notification status.',
    };
  }
}

class _SetupCheckRow extends StatelessWidget {
  const _SetupCheckRow({
    required this.label,
    required this.complete,
    required this.detail,
  });

  final String label;
  final bool complete;
  final String detail;

  @override
  Widget build(BuildContext context) {
    final color = complete
        ? context.ditch.success
        : Theme.of(context).colorScheme.error;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(
            complete ? Icons.check_circle : Icons.cancel_outlined,
            color: color,
            size: 20,
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  label,
                  style: const TextStyle(fontWeight: FontWeight.w600),
                ),
                Text(detail, style: Theme.of(context).textTheme.bodySmall),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class CodexSetupBanner extends StatelessWidget {
  const CodexSetupBanner({
    required this.report,
    required this.onRepair,
    required this.onCheckAgain,
    super.key,
  });

  final CodexReadinessReport report;
  final VoidCallback onRepair;
  final VoidCallback onCheckAgain;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: Theme.of(context).colorScheme.errorContainer,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        child: Row(
          children: [
            Icon(
              Icons.warning_amber_rounded,
              color: Theme.of(context).colorScheme.onErrorContainer,
            ),
            const SizedBox(width: 10),
            const Expanded(
              child: Text(
                'Codex setup needs attention. New agents are disabled until it is repaired.',
              ),
            ),
            TextButton(onPressed: onCheckAgain, child: const Text('Recheck')),
            FilledButton.tonal(
              onPressed: onRepair,
              child: const Text('Repair'),
            ),
          ],
        ),
      ),
    );
  }
}

class NotificationSetupBanner extends StatelessWidget {
  const NotificationSetupBanner({
    required this.readiness,
    required this.checking,
    required this.error,
    required this.onManage,
    required this.onCheckAgain,
    super.key,
  });

  final NotificationReadiness readiness;
  final bool checking;
  final String? error;
  final VoidCallback onManage;
  final VoidCallback onCheckAgain;

  @override
  Widget build(BuildContext context) {
    final denied =
        readiness.authorization == NotificationAuthorizationState.denied;
    return Material(
      color: Theme.of(context).colorScheme.secondaryContainer,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        child: Row(
          children: [
            Icon(
              Icons.notifications_off_outlined,
              color: Theme.of(context).colorScheme.onSecondaryContainer,
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                error ??
                    'Enable macOS notifications to know when an agent completes, fails, or needs attention.',
              ),
            ),
            TextButton(
              onPressed: checking ? null : onCheckAgain,
              child: const Text('Recheck'),
            ),
            FilledButton.tonal(
              key: const Key('notification-setup-action'),
              onPressed: checking ? null : onManage,
              child: Text(denied ? 'Open Settings' : 'Enable Notifications'),
            ),
          ],
        ),
      ),
    );
  }
}

class DitchUpdateDialog extends StatefulWidget {
  const DitchUpdateDialog({
    required this.client,
    this.updates,
    this.deploymentEnvironment = ditchDeploymentEnvironment,
    this.relayOrigin = ditchRelayOrigin,
    super.key,
  });

  final DitchRuntimeClient client;
  final ProductUpdateController? updates;
  final String deploymentEnvironment;
  final String relayOrigin;

  @override
  State<DitchUpdateDialog> createState() => _DitchUpdateDialogState();
}

class _DitchUpdateDialogState extends State<DitchUpdateDialog> {
  static const _applicationChannel = MethodChannel('the_ditch/application');
  late final _updates =
      widget.updates ?? productUpdateController(widget.client);
  RuntimeStatusDto? _runtime;
  DitchCurrentLicense? _license;
  Map<String, dynamic>? _release;
  String? _installedVersion;
  String? _message;
  String? _error;
  bool _loading = true;
  bool _checking = false;
  bool _installing = false;

  @override
  void initState() {
    super.initState();
    _updates.addListener(_syncUpdates);
    unawaited(_load());
  }

  @override
  void dispose() {
    _updates.removeListener(_syncUpdates);
    if (widget.updates == null) _updates.dispose();
    super.dispose();
  }

  String? get _availabilityMessage {
    final manifest = _updates.manifest;
    if (manifest != null) {
      final version = manifest['version']?.toString() ?? 'new';
      final build = manifest['build']?.toString();
      return build == null
          ? 'Ditch $version is available.'
          : 'Ditch $version.$build is available.';
    }
    if (_updates.lastCheckedAt == null) return null;
    if (_updates.noCompatibleRelease) {
      return 'No compatible ${_usesCommercialUpdates ? 'Commercial' : 'Community'} update is currently available.';
    }
    return 'Ditch is up to date for ${_license?.displayName ?? 'your license'}.';
  }

  void _syncUpdates() {
    if (!mounted) return;
    setState(() {
      _runtime = _updates.context?.runtime ?? _runtime;
      _license = _updates.context?.license ?? _license;
      _checking = _updates.checking;
      _release = _updates.manifest == null
          ? null
          : {'manifest': _updates.manifest};
      if (!_installing) {
        _message = _availabilityMessage;
        _error = _updates.error == null
            ? null
            : _friendlyError(_updates.error!);
      }
    });
  }

  Future<void> _load() async {
    try {
      final runtime = await widget.client.runtimeStatus();
      final entitlement = await widget.client.commercialEntitlement();
      final metadata = await _applicationChannel
          .invokeMapMethod<String, dynamic>('appVersion');
      final version = metadata?['version']?.trim();
      final build = metadata?['build']?.trim();
      if (!mounted) return;
      _updates.reconcileContext((
        runtime: runtime,
        license: DitchCurrentLicense.fromEntitlement(entitlement),
      ));
      setState(() {
        _runtime = runtime;
        _license = DitchCurrentLicense.fromEntitlement(entitlement);
        _installedVersion = version == null || version.isEmpty
            ? null
            : build == null || build.isEmpty
            ? 'v$version'
            : 'v$version.$build';
        _loading = false;
      });
      _syncUpdates();
      if (widget.updates != null) unawaited(_updates.check());
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        _error = _friendlyError(error);
        _loading = false;
      });
    }
  }

  Future<void> _checkForUpdates() => _updates.check(force: true);

  bool get _usesCommercialUpdates => _license?.hasCommercialAccess == true;

  Future<void> _installCommercialUpdate() async {
    final release = _release;
    if (release == null) return;
    setState(() {
      _installing = true;
      _error = null;
    });
    try {
      // Discovery permissions expire. Obtain a freshly verified release and
      // session for every install attempt, including retries.
      final freshRelease = await _updates.prepareInstallation();
      if (!mounted) return;
      if (freshRelease == null) {
        setState(() {
          _installing = false;
          _message = _availabilityMessage;
        });
        return;
      }
      final arguments = authorizedCommercialUpdateArguments(freshRelease);
      final selectedManifest = release['manifest'] as Map;
      if (arguments['release_id'] != selectedManifest['release_id']) {
        setState(() {
          _release = {'manifest': _updates.manifest};
          _installing = false;
          _message =
              'Ditch ${arguments['version']}.${arguments['build']} is now available. Click Install Update to install this version.';
        });
        return;
      }
      await startAuthorizedCommercialUpdate(freshRelease);
      if (!mounted) return;
      setState(() {
        _installing = false;
        _message =
            'Verified update ready. Follow the Sparkle window to install and restart Ditch.';
      });
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        _installing = false;
        _error = _friendlyError(error, action: 'start installation');
      });
    }
  }

  String _friendlyError(Object error, {String action = 'check for updates'}) {
    if (error is DitchRuntimeException) {
      return switch (error.code) {
        'official_build_required' ||
        'commercial_offers_official_build_required' ||
        'commercial_entitlement_official_build_required' =>
          'This source build cannot use DitchNow hosted services. Install an official signed Community build to check prices, licenses, and hosted updates.',
        'commercial_release_unavailable' =>
          'No compatible ${_usesCommercialUpdates ? 'Commercial' : 'Community'} update is currently available.',
        'commercial_release_incompatible' =>
          'This update requires a newer installed version of Ditch. Manually install the latest official app to continue.',
        'commercial_entitlement_failed' =>
          'Ditch could not load the current license from the Relay.',
        _ => error.message,
      };
    }
    if (error is PlatformException) {
      return switch (error.code) {
        'update_verification_not_configured' =>
          'This source build has no official update verification key. Install an official signed Community build to receive Ditch updates.',
        'invalid_update_session' =>
          'Ditch could not start installation because the download permission is invalid or expired. Click Install Update to request fresh permission and try again.',
        'update_already_in_progress' =>
          'An update is already in progress. Follow the update window to continue.',
        _ => 'Ditch could not $action. Please try again.',
      };
    }
    if (error is FormatException) return error.message;
    return 'Ditch could not $action. Please try again.';
  }

  @override
  Widget build(BuildContext context) {
    final license = _license;
    final busy = _loading || _checking || _installing;
    return AlertDialog(
      icon: const Icon(Icons.system_update_alt),
      title: const Text('App Updates'),
      content: SizedBox(
        width: 520,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (widget.deploymentEnvironment == 'staging') ...[
              StagingEnvironmentBanner(
                key: const Key('update-staging-environment'),
                relayOrigin: widget.relayOrigin,
              ),
              const SizedBox(height: 12),
            ],
            if (_loading)
              const Center(child: CircularProgressIndicator())
            else
              Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  ListTile(
                    contentPadding: EdgeInsets.zero,
                    leading: const Icon(Icons.verified_outlined),
                    title: Text(
                      license == null
                          ? 'Current license unavailable'
                          : 'Current license: ${license.displayName}',
                      key: const Key('ditch-current-license'),
                    ),
                    subtitle: Text(
                      license == null
                          ? 'The current license could not be loaded.'
                          : '${license.edition == 'commercial' ? 'Commercial' : 'Community'} · ${license.status}',
                    ),
                  ),
                  if (license != null && license.plans.length > 1)
                    ...license.plans.map(
                      (plan) => Padding(
                        padding: const EdgeInsets.only(left: 40, bottom: 4),
                        child: Text(plan.displayName),
                      ),
                    ),
                  if (_runtime != null)
                    Text(
                      'Installed app: ${_runtime!.edition == 'commercial' ? 'Commercial' : 'Community'}',
                    ),
                  if (_installedVersion != null)
                    Text(
                      'Installed $_installedVersion',
                      key: const Key('ditch-installed-version'),
                    ),
                  if (_checking || _installing) ...[
                    const SizedBox(height: 16),
                    const LinearProgressIndicator(),
                  ],
                  if (_message != null) ...[
                    const SizedBox(height: 12),
                    Text(_message!, key: const Key('ditch-update-message')),
                  ],
                  if (_error != null) ...[
                    const SizedBox(height: 12),
                    SelectableText(
                      _error!,
                      key: const Key('ditch-update-error'),
                      style: TextStyle(
                        color: Theme.of(context).colorScheme.error,
                      ),
                    ),
                  ],
                ],
              ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Close'),
        ),
        if (_release != null)
          FilledButton(
            key: const Key('install-ditch-update'),
            onPressed: busy ? null : _installCommercialUpdate,
            child: const Text('Install Update'),
          )
        else
          FilledButton(
            key: const Key('check-ditch-update'),
            onPressed: busy || license == null ? null : _checkForUpdates,
            child: const Text('Check for Updates'),
          ),
      ],
    );
  }
}

class CommercialUpgradeDialog extends StatefulWidget {
  const CommercialUpgradeDialog({
    required this.client,
    this.deploymentEnvironment = ditchDeploymentEnvironment,
    this.relayOrigin = ditchRelayOrigin,
    this.hostedProjects,
    super.key,
  });

  final DitchRuntimeClient client;
  final String deploymentEnvironment;
  final String relayOrigin;
  final HostedProjectsController? hostedProjects;

  @override
  State<CommercialUpgradeDialog> createState() =>
      _CommercialUpgradeDialogState();
}

class _CommercialUpgradeDialogState extends State<CommercialUpgradeDialog> {
  static const _applicationChannel = MethodChannel('the_ditch/application');
  static const _deferredInstallRetryInterval = Duration(seconds: 2);
  final _licenseController = TextEditingController();
  CommercialOfferCatalog? _catalog;
  Map<String, dynamic>? _entitlement;
  RuntimeStatusDto? _installedRuntime;
  String? _runtimeError;
  bool _loading = true;
  bool _busy = false;
  bool _finishing = false;
  String? _pendingCheckoutOfferId;
  String? _pendingCheckoutUrl;
  DateTime? _pendingCheckoutExpiresAt;
  String? _catalogError;
  String? _entitlementError;
  String? _actionError;
  String? _installationStatus;
  Timer? _commercialInstallRetryTimer;
  bool _waitingForAgents = false;
  bool _confirmedMacActivation = false;
  bool _offerMacVerification = false;
  bool _openingMacVerification = false;

  Future<void> _refreshMacVerification() async {
    final hosted = widget.hostedProjects;
    if (hosted == null || !_macActivated) return;
    try {
      final status = await hosted.macVerification();
      if (mounted)
        setState(
          () => _offerMacVerification = status.available && !status.verified,
        );
    } on Object {
      // License management is available independently of Mac verification.
    }
  }

  Future<void> _verifyMacForConnections() async {
    setState(() => _openingMacVerification = true);
    try {
      final enrolled = await widget.hostedProjects!.verifyMac(context);
      if (mounted && enrolled) {
        setState(() {
          _offerMacVerification = false;
          _installationStatus = 'This Mac is ready to connect.';
        });
      }
    } on Object {
      if (mounted)
        setState(
          () => _actionError = 'Couldn’t set up this Mac for connections.',
        );
    } finally {
      if (mounted) setState(() => _openingMacVerification = false);
    }
  }

  bool _removedMac = false;
  bool _addingAgain = false;

  bool get _disabledMac => _entitlement?['installation']?['machine_state'] == 'disabled';

  bool get _macActivated {
    final installation = _entitlement?['installation'];
    if (installation is Map) {
      return installation['machine_state'] == 'active' &&
          installation['activation_state'] == 'active';
    }
    return _confirmedMacActivation;
  }

  @override
  void initState() {
    super.initState();
    unawaited(_loadCommercialState().then((_) => _refreshMacVerification()));
  }

  @override
  void dispose() {
    _commercialInstallRetryTimer?.cancel();
    _licenseController.clear();
    _licenseController.dispose();
    super.dispose();
  }

  Future<void> _loadCommercialState() async {
    if (mounted) {
      setState(() {
        _loading = true;
        _catalogError = null;
        _entitlementError = null;
        _removedMac = false;
        _addingAgain = false;
        _actionError = null;
        _installationStatus = null;
      });
    }
    RuntimeStatusDto? runtime;
    _runtimeError = null;
    try {
      runtime = await widget.client.runtimeStatus();
    } on Object {
      _runtimeError =
          'Ditch could not identify the installed app. Retry before activating Commercial.';
    }
    CommercialOfferCatalog? catalog;
    Map<String, dynamic>? entitlement;
    try {
      catalog = await widget.client.commercialOffers();
    } on Object catch (error) {
      debugPrint('Commercial catalog unavailable: $error');
      _catalogError = 'Pricing is temporarily unavailable.';
    }
    try {
      entitlement = await widget.client.commercialEntitlement();
    } on Object catch (error) {
      debugPrint('Commercial entitlement unavailable: $error');
      _removedMac = runtime?.edition == 'commercial' &&
          error is DitchRuntimeException && error.code == 'machine_removed';
      if (!_removedMac) {
        _entitlementError = 'Commercial status is temporarily unavailable.';
      }
    }
    if (mounted) {
      setState(() {
        _installedRuntime = runtime;
        _catalog = catalog;
        _entitlement = entitlement;
        _confirmedMacActivation = false;
        _loading = false;
      });
    }
  }

  Future<void> _checkout(CommercialOffer offer) async {
    final baseline = Map<String, dynamic>.from(_entitlement ?? const {});
    setState(() {
      _busy = true;
      _actionError = null;
    });
    try {
      final checkout = await widget.client.createCommercialCheckout(
        offer.offerId,
      );
      final hostedUrl = checkout['hosted_url']?.toString();
      if (hostedUrl == null || hostedUrl.isEmpty) {
        throw const FormatException('Checkout did not provide a hosted URL.');
      }
      final opened = await _applicationChannel.invokeMethod<bool>(
        'openURL',
        hostedUrl,
      );
      if (opened != true) {
        throw const FormatException('The hosted checkout could not be opened.');
      }
      if (!mounted) return;
      final expiresAt = DateTime.tryParse(
        checkout['expires_at']?.toString() ?? '',
      )?.toUtc();
      setState(() {
        _busy = false;
        _finishing = true;
        _pendingCheckoutOfferId = offer.offerId;
        _pendingCheckoutUrl = hostedUrl;
        _pendingCheckoutExpiresAt =
            expiresAt ?? DateTime.now().toUtc().add(const Duration(minutes: 5));
      });
      await _waitForEntitlement(offer, baseline);
    } on Object catch (error) {
      debugPrint('Commercial checkout failed: $error');
      if (mounted) {
        setState(() {
          _busy = false;
          _finishing = false;
          _pendingCheckoutOfferId = null;
          _pendingCheckoutUrl = null;
          _pendingCheckoutExpiresAt = null;
          _actionError = 'Checkout could not be started. Please try again.';
        });
      }
    }
  }

  Future<void> _waitForEntitlement(
    CommercialOffer offer,
    Map<String, dynamic> baseline,
  ) async {
    var pollIndex = 0;
    final deadline =
        _pendingCheckoutExpiresAt ??
        DateTime.now().toUtc().add(const Duration(minutes: 5));
    while (mounted && DateTime.now().toUtc().isBefore(deadline)) {
      try {
        final entitlement = await widget.client.commercialEntitlement();
        if (_entitlementCompleted(offer, baseline, entitlement)) {
          if (!mounted) return;
          setState(() {
            _entitlement = entitlement;
            _finishing = false;
            _pendingCheckoutOfferId = null;
            _pendingCheckoutUrl = null;
            _pendingCheckoutExpiresAt = null;
            _actionError = null;
          });
          if (baseline['active'] != true && entitlement['active'] == true) {
            await _completeCommercialActivation();
          } else {
            await _loadCommercialState();
          }
          return;
        }
        if (pollIndex.isEven) {
          final catalog = await widget.client.commercialOffers();
          final currentOffer = _offerWithId(catalog, offer.offerId);
          if (!mounted) return;
          setState(() => _catalog = catalog);
          if (offer.kind == CommercialOfferKind.commercialMonthly &&
              currentOffer?.eligible == true) {
            setState(() {
              _finishing = false;
              _pendingCheckoutOfferId = null;
              _pendingCheckoutUrl = null;
              _pendingCheckoutExpiresAt = null;
              _actionError =
                  'Payment was not completed. The plan is available to try again.';
            });
            return;
          }
        }
      } on Object {
        // Checkout may still be settling. A browser redirect is never treated
        // as payment proof; only an active backend entitlement completes it.
      }
      pollIndex += 1;
      await Future<void>.delayed(const Duration(seconds: 2));
    }
    if (mounted) {
      setState(() {
        _finishing = false;
        _pendingCheckoutUrl = null;
        _pendingCheckoutExpiresAt = null;
      });
      await _loadCommercialState();
      if (mounted) {
        setState(() {
          _actionError =
              'Checkout expired before payment was confirmed. The plan remains visible and can be checked again.';
        });
      }
    }
  }

  CommercialOffer? _offerWithId(
    CommercialOfferCatalog catalog,
    String offerId,
  ) {
    for (final offer in catalog.offers) {
      if (offer.offerId == offerId) return offer;
    }
    return null;
  }

  Future<void> _reopenPendingCheckout() async {
    final url = _pendingCheckoutUrl;
    if (url == null) {
      await _loadCommercialState();
      return;
    }
    final opened = await _applicationChannel.invokeMethod<bool>('openURL', url);
    if (opened != true && mounted) {
      setState(() {
        _actionError = 'The hosted checkout could not be reopened.';
      });
    }
  }

  bool _entitlementCompleted(
    CommercialOffer offer,
    Map<String, dynamic> baseline,
    Map<String, dynamic> current,
  ) {
    switch (offer.purchaseAction) {
      case CommercialPurchaseAction.acquire:
      case CommercialPurchaseAction.renew:
        return current['active'] == true && baseline['active'] != true;
      case CommercialPurchaseAction.addCapacity:
        final oldMacs = (baseline['mac_slots'] as num?)?.toInt() ?? 0;
        final oldPhones = (baseline['iphone_slots'] as num?)?.toInt() ?? 0;
        final newMacs = (current['mac_slots'] as num?)?.toInt() ?? 0;
        final newPhones = (current['iphone_slots'] as num?)?.toInt() ?? 0;
        return current['active'] == true &&
            (newMacs > oldMacs || newPhones > oldPhones);
      case CommercialPurchaseAction.upgrade:
        return current['active'] == true &&
            (current['plan'] != baseline['plan'] ||
                current['mac_slots'] != baseline['mac_slots'] ||
                current['iphone_slots'] != baseline['iphone_slots']);
    }
  }

  Future<void> _installAuthorizedRelease() async {
    final release = await widget.client.currentCommercialRelease();
    await startAuthorizedCommercialUpdate(release);
  }

  void _scheduleDeferredInstallRetry() {
    _commercialInstallRetryTimer ??= Timer.periodic(
      _deferredInstallRetryInterval,
      (_) => unawaited(_retryDeferredCommercialInstallation()),
    );
  }

  void _stopDeferredInstallRetry() {
    _commercialInstallRetryTimer?.cancel();
    _commercialInstallRetryTimer = null;
    _waitingForAgents = false;
  }

  Future<void> _retryDeferredCommercialInstallation() async {
    if (!mounted || !_waitingForAgents || _busy) return;
    await _completeCommercialActivation(automaticRetry: true);
  }

  String _commercialInstallationErrorMessage(Object error) {
    if (error is DitchRuntimeException) {
      return switch (error.code) {
        'commercial_release_unavailable' =>
          'Commercial is active, but no compatible Commercial build has been published for this environment yet. Your purchase is safe. Try again after a release is published.',
        'commercial_release_verification_not_configured' =>
          'This Ditch build is not configured to verify official Commercial releases. Install an official build and try again.',
        'commercial_release_network_failed' =>
          'Ditch could not reach the Relay to authorize the Commercial download. Check your connection and try again.',
        'commercial_activation_network_failed' =>
          'Ditch could not reach Relay to activate this Mac. Check your connection and try again.',
        'commercial_activation_invalid_response' =>
          'Relay responded, but Ditch could not read the activation result. This Mac may already be activated. Please report this error to DitchNow.',
        'commercial_activation_failed' =>
          'Ditch could not confirm activation on this Mac. Please try again.',
        'device_not_licensed' ||
        'mac_slot_unavailable' ||
        'commercial_device_not_licensed' =>
          'This Mac could not be activated for the Commercial license. Check the available Mac slots and try again.',
        'commercial_release_authorization_expired' =>
          'The secure download authorization expired before installation started. Try again to request a fresh authorization.',
        'commercial_release_incompatible' =>
          'This update requires a newer installed version of Ditch. Manually install the latest official app to continue.',
        'commercial_release_downgrade_refused' =>
          'Ditch refused to install an older Commercial build over this installation.',
        'commercial_release_signature_invalid' ||
        'commercial_release_artifact_invalid' ||
        'commercial_release_identity_invalid' =>
          'Ditch could not verify the Commercial release, so nothing was installed. Please report this release to DitchNow.',
        'commercial_release_rejected' =>
          'The Relay did not authorize this Commercial release for the current installation. Your purchase is unchanged; try again or check the license status.',
        _ => 'Commercial installation could not start: ${error.message}',
      };
    }
    if (error is PlatformException) {
      return switch (error.code) {
        'update_verification_not_configured' =>
          'This Ditch build is missing its public Sparkle verification key. Install an official build and try again.',
        'invalid_update_feed' =>
          'The Commercial release returned an invalid secure update feed.',
        'unauthorized_update_host' =>
          'Ditch refused the update because its download host is not authorized for this environment.',
        _ =>
          error.message?.isNotEmpty == true
              ? error.message!
              : 'The secure updater could not be started.',
      };
    }
    if (error is FormatException) return error.message;
    return 'The secure updater could not be started. Please try again.';
  }

  Future<void> _completeCommercialActivation({
    bool automaticRetry = false,
    bool verifyAfterActivation = false,
  }) async {
    if (!automaticRetry) _stopDeferredInstallRetry();
    if (mounted) {
      setState(() {
        _busy = true;
        _actionError = null;
        if (!automaticRetry) _installationStatus = null;
      });
    }
    try {
      final runtime = await widget.client.runtimeStatus();
      // Once activation succeeded, waiting for agents must not repeatedly
      // consume Relay activation requests. The eventual release request still
      // revalidates device access before authorizing any download.
      final entitlement =
          _entitlement != null &&
              (_macActivated ||
                  (automaticRetry && runtime.edition == 'community'))
          ? _entitlement!
          : await widget.client.activateCommercialDevice();
      if (!mounted) return;
      setState(() {
        _installedRuntime = runtime;
        _runtimeError = null;
        _entitlement = entitlement;
      });
      if (!DitchCurrentLicense.fromEntitlement(
            entitlement,
          ).hasCommercialAccess ||
          entitlement['active'] != true ||
          (entitlement['installation'] is Map && !_macActivated)) {
        throw const FormatException(
          'Relay has not confirmed Commercial access for this Mac.',
        );
      }
      if (runtime.edition == 'commercial') {
        _stopDeferredInstallRetry();
        setState(() {
          _busy = false;
          _confirmedMacActivation = true;
          _installationStatus = null;
        });
        if (verifyAfterActivation && widget.hostedProjects != null) {
          setState(() => _offerMacVerification = true);
          await _verifyMacForConnections();
        } else {
          unawaited(_refreshMacVerification());
        }
        return;
      }
      if (runtime.edition != 'community') {
        throw const FormatException(
          'Ditch could not identify the installed app edition.',
        );
      }
      await _installAuthorizedRelease();
      _stopDeferredInstallRetry();
      if (mounted) {
        setState(() {
          _busy = false;
          _installationStatus =
              'The secure Commercial installer is ready. Follow the update window to finish installation.';
        });
      }
    } on Object catch (error) {
      debugPrint('Commercial installation could not start: $error');
      final deferred =
          error is DitchRuntimeException &&
          error.code == 'commercial_upgrade_deferred';
      if (deferred) {
        _waitingForAgents = true;
        _scheduleDeferredInstallRetry();
      } else {
        _stopDeferredInstallRetry();
      }
      if (mounted) {
        setState(() {
          _busy = false;
          if (deferred) {
            _actionError = null;
            _installationStatus =
                '${error.message} Installation will retry automatically.';
          } else {
            _installationStatus = null;
            _actionError = _commercialInstallationErrorMessage(error);
          }
        });
      }
    }
  }

  Future<void> _activateLicense() async {
    final rawKey = _licenseController.text.trim();
    if (_busy || rawKey.isEmpty) return;
    setState(() {
      _busy = true;
      _actionError = null;
    });
    _licenseController.clear();
    try {
      final generation = _entitlement?['installation']?['authority_generation'] as int?;
      final rejoining = _removedMac && _addingAgain;
      final entitlement = rejoining
          ? await widget.client.reenrollRemovedMac(rawKey)
          : generation == null
          ? await widget.client.redeemCommercialLicense(rawKey)
          : await widget.client.submitLicense(rawKey, generation, _disabledMac);
      if (!mounted) return;
      setState(() {
        _busy = false;
        _entitlement = entitlement;
        if (rejoining) {
          _removedMac = false;
          _addingAgain = false;
          _entitlementError = null;
          _catalogError = null;
        }
      });
      if (entitlement['installation'] is Map && !_macActivated) {
        setState(
          () => _actionError =
              'This Mac is no longer activated. Review its current status before retrying.',
        );
      } else if (entitlement['active'] == true) {
        await _completeCommercialActivation(verifyAfterActivation: rejoining);
      } else {
        setState(
          () => _actionError =
              'Ditch did not return an active Commercial license.',
        );
      }
    } on Object catch (error) {
      if (mounted) {
        setState(() {
          _busy = false;
          if (error is DitchRuntimeException &&
              error.code == 'machine_removed' &&
              _installedRuntime?.edition == 'commercial') {
            _removedMac = true;
            _addingAgain = false;
            _entitlement = null;
          }
          _actionError = switch (error) {
            DitchRuntimeException(code: 'mac_slot_unavailable', :final message)
                when message.startsWith('No Mac slots available.') =>
              message,
            DitchRuntimeException(code: 'license_invalid') =>
              'This license key could not be verified.',
            DitchRuntimeException(code: 'machine_removed') =>
              _removedMac
                  ? 'This installation was removed. Choose Add this Mac again.'
                  : 'Open License & Plans in Ditch Commercial to add this Mac again.',
            DitchRuntimeException(code: 'replacement_key_required') =>
              'Use the replacement owner key to add this Mac.',
            DitchRuntimeException(code: 'owner_conflict') =>
              'This Mac belongs to another licensed setup.',
            DitchRuntimeException(code: 'authority_changed' || 'operation_conflict') =>
              'This activation changed. Reopen License & Plans to check this Mac.',
            DitchRuntimeException(code: 'license_first_mac_required') =>
              'Activate this license on its designated first Mac, or contact your license administrator.',
            DitchRuntimeException(
              code: 'commercial_activation_network_failed',
            ) =>
              'Activation could not be confirmed. Try again to check the same request.',
            DitchRuntimeException(:final message) => message,
            _ => 'The Ditch license could not be activated.',
          };
        });
      }
    }
  }

  Future<void> _manageBilling() async {
    setState(() {
      _busy = true;
      _actionError = null;
    });
    try {
      final session = await widget.client.commercialBillingManagement();
      final url = session['billing_management_url']?.toString();
      if (url == null || url.isEmpty) {
        throw const FormatException(
          'Billing management did not provide a destination.',
        );
      }
      final opened = await _applicationChannel.invokeMethod<bool>(
        'openURL',
        url,
      );
      if (opened != true) {
        throw const FormatException('Billing management could not be opened.');
      }
      if (mounted) setState(() => _busy = false);
    } on Object catch (error) {
      debugPrint('Commercial billing management failed: $error');
      if (mounted) {
        setState(() {
          _busy = false;
          _actionError = 'Billing management is temporarily unavailable.';
        });
      }
    }
  }

  Future<void> _openRelayOrigin() async {
    try {
      final opened = await _applicationChannel.invokeMethod<bool>(
        'openURL',
        widget.relayOrigin,
      );
      if (opened != true) {
        throw const FormatException('The Relay URL could not be opened.');
      }
    } on Object catch (error) {
      debugPrint('Configured Relay URL could not be opened: $error');
      if (mounted) {
        setState(() {
          _actionError = 'The configured Relay URL could not be opened.';
        });
      }
    }
  }

  String _billingSuffix(CommercialOffer offer) {
    if (offer.billingType == CommercialBillingType.oneTime) return ' once';
    final interval = offer.recurringInterval!;
    final count = offer.recurringIntervalCount!;
    return count == 1
        ? '/${interval.name}'
        : ' every $count ${interval.label(count)}';
  }

  String _offerButtonLabel(CommercialOffer offer) =>
      switch (offer.purchaseAction) {
        CommercialPurchaseAction.addCapacity => 'Add pair',
        CommercialPurchaseAction.upgrade => 'Upgrade',
        CommercialPurchaseAction.renew => 'Renew',
        CommercialPurchaseAction.acquire =>
          offer.kind == CommercialOfferKind.commercialLifetime
              ? 'Buy Lifetime'
              : 'Upgrade',
      };

  Widget _offerCard(BuildContext context, CommercialOffer offer) {
    final locale = Localizations.localeOf(context);
    final base = offer.basePrice.format(locale);
    final suffix = _billingSuffix(offer);
    final introductory = offer.introductoryPrice;
    final introductoryMoney = offer.introductoryMoney;
    final slots = offer.entitlement;
    final description = offer.description;
    final price = introductoryMoney?.format(locale);
    final introDuration = introductory == null
        ? null
        : '${introductory.durationCount} ${introductory.durationUnit.label(introductory.durationCount)}';
    final checkoutPending =
        !offer.eligible && offer.ineligibleReason == 'checkout_in_progress';
    final canReopenCheckout =
        checkoutPending &&
        _pendingCheckoutOfferId == offer.offerId &&
        _pendingCheckoutUrl != null;
    final actionLabel = checkoutPending
        ? (canReopenCheckout ? 'Return to checkout' : 'Check status')
        : _offerButtonLabel(offer);
    return Card(
      key: Key('commercial-offer-${offer.offerId}'),
      margin: const EdgeInsets.only(bottom: 10),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    offer.title,
                    style: Theme.of(context).textTheme.titleMedium,
                  ),
                  if (description != null) ...[
                    const SizedBox(height: 3),
                    Text(description),
                  ],
                  const SizedBox(height: 8),
                  if (introductory != null &&
                      introductoryMoney != null &&
                      price != null &&
                      introDuration != null)
                    Semantics(
                      container: true,
                      label:
                          'Introductory price: $price${_billingSuffix(offer)} plus VAT for $introDuration. Then $base${_billingSuffix(offer)} plus VAT.',
                      child: ExcludeSemantics(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Wrap(
                              spacing: 8,
                              crossAxisAlignment: WrapCrossAlignment.center,
                              children: [
                                Text(
                                  '$base$suffix',
                                  key: Key(
                                    'commercial-base-price-${offer.offerId}',
                                  ),
                                  style: Theme.of(context).textTheme.bodyLarge
                                      ?.copyWith(
                                        decoration: TextDecoration.lineThrough,
                                      ),
                                ),
                                Text(
                                  '$price$suffix',
                                  key: Key(
                                    'commercial-intro-price-${offer.offerId}',
                                  ),
                                  style: Theme.of(context).textTheme.titleLarge,
                                ),
                                const Text('+ VAT'),
                              ],
                            ),
                            Text('for the first $introDuration'),
                            Text('Then $base$suffix + VAT'),
                          ],
                        ),
                      ),
                    )
                  else
                    Wrap(
                      spacing: 8,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: [
                        Text(
                          '$base$suffix',
                          style: Theme.of(context).textTheme.titleLarge,
                        ),
                        const Text('+ VAT'),
                      ],
                    ),
                  const Text(
                    'VAT is calculated at checkout for your billing location.',
                  ),
                  const SizedBox(height: 5),
                  Text(
                    '${slots.macSlots} Mac${slots.macSlots == 1 ? '' : 's'} + ${slots.iPhoneSlots} iPhone${slots.iPhoneSlots == 1 ? '' : 's'}',
                  ),
                  if (checkoutPending) ...[
                    const SizedBox(height: 9),
                    Row(
                      key: Key('commercial-checkout-status-${offer.offerId}'),
                      children: [
                        if (_finishing &&
                            _pendingCheckoutOfferId == offer.offerId) ...[
                          const SizedBox.square(
                            dimension: 14,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          ),
                          const SizedBox(width: 8),
                        ] else ...[
                          const Icon(Icons.hourglass_top, size: 16),
                          const SizedBox(width: 6),
                        ],
                        const Expanded(
                          child: Text(
                            'Checkout in progress — payment has not yet been confirmed.',
                          ),
                        ),
                      ],
                    ),
                  ],
                ],
              ),
            ),
            const SizedBox(width: 12),
            FilledButton(
              key: Key('commercial-offer-action-${offer.offerId}'),
              onPressed: _busy || (!checkoutPending && _finishing)
                  ? null
                  : checkoutPending
                  ? _reopenPendingCheckout
                  : offer.eligible
                  ? () => _checkout(offer)
                  : null,
              child: Text(actionLabel),
            ),
          ],
        ),
      ),
    );
  }

  Widget _offerSection(
    BuildContext context,
    String title,
    List<CommercialOffer> offers,
  ) {
    if (offers.isEmpty) return const SizedBox.shrink();
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(title, style: Theme.of(context).textTheme.titleMedium),
        const SizedBox(height: 8),
        ...offers.map((offer) => _offerCard(context, offer)),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final entitlement = _entitlement;
    final currentLicense = entitlement == null
        ? null
        : DitchCurrentLicense.fromEntitlement(entitlement);
    final active = entitlement?['active'] == true;
    final status =
        entitlement?['status']?.toString() ?? (active ? 'active' : 'inactive');
    final expired = status == 'expired';
    final eligible =
        _catalog?.offers
            .where((offer) => offer.eligible)
            .toList(growable: false) ??
        const <CommercialOffer>[];
    final acquisitionOffers =
        _catalog?.offers
            .where(
              (offer) =>
                  offer.purchaseAction == CommercialPurchaseAction.acquire &&
                  (offer.eligible ||
                      offer.ineligibleReason == 'checkout_in_progress'),
            )
            .toList(growable: false) ??
        const <CommercialOffer>[];
    final renewalOffers = eligible
        .where(
          (offer) => offer.purchaseAction == CommercialPurchaseAction.renew,
        )
        .toList(growable: false);
    final upgradeOffers = eligible
        .where(
          (offer) => offer.purchaseAction == CommercialPurchaseAction.upgrade,
        )
        .toList(growable: false);
    final capacityOffers = eligible
        .where(
          (offer) =>
              offer.purchaseAction == CommercialPurchaseAction.addCapacity,
        )
        .toList(growable: false);
    return AlertDialog(
      icon: const Icon(Icons.phone_iphone),
      title: const Text('License & Plans'),
      content: SizedBox(
        width: 580,
        child: SingleChildScrollView(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              const Text(
                'Control your agents from your iPhone, receive alerts and keep work moving away from your Mac.',
              ),
              const SizedBox(height: 18),
              Text(
                'Commercial',
                style: Theme.of(context).textTheme.titleMedium,
              ),
              const SizedBox(height: 8),
              if (widget.deploymentEnvironment == 'staging') ...[
                StagingEnvironmentBanner(
                  key: const Key('commercial-staging-environment'),
                  relayOrigin: widget.relayOrigin,
                  relayLinkKey: const Key('commercial-staging-relay-link'),
                  onOpenRelay: _openRelayOrigin,
                ),
                const SizedBox(height: 12),
              ],
              if (_installedRuntime != null)
                Text(
                  'Installed app: ${_installedRuntime!.edition == 'commercial' ? 'Commercial' : 'Community'}',
                ),
              if (_runtimeError != null) ...[
                Text(_runtimeError!),
                TextButton(
                  onPressed: _busy ? null : _loadCommercialState,
                  child: const Text('Retry'),
                ),
              ],
              if (_loading)
                const Center(child: CircularProgressIndicator())
              else if (_removedMac) ...[
                Text(
                  'This Mac was removed from your setup.',
                  style: Theme.of(context).textTheme.titleLarge,
                ),
                const SizedBox(height: 8),
                const Text(
                  'Your local projects and conversations are still here. '
                  'Adding this Mac again uses a free slot and creates a new '
                  'installation. Verify it again and reconnect your devices. '
                  'You may need to reconnect GitHub.',
                ),
                if (!_addingAgain)
                  Align(
                    alignment: Alignment.centerLeft,
                    child: FilledButton(
                      onPressed: _busy ? null : () => setState(() {
                        _addingAgain = true;
                        _actionError = null;
                      }),
                      child: const Text('Add this Mac again'),
                    ),
                  ),
              ] else if (_entitlementError != null) ...[
                Text(_entitlementError!),
                const SizedBox(height: 8),
                Align(
                  alignment: Alignment.centerLeft,
                  child: OutlinedButton(
                    key: const Key('commercial-retry'),
                    onPressed: _busy ? null : _loadCommercialState,
                    child: const Text('Retry'),
                  ),
                ),
              ] else ...[
                if (active) ...[
                  Text(
                    'Commercial active',
                    key: const Key('commercial-active-status'),
                    style: Theme.of(context).textTheme.titleLarge,
                  ),
                  Text(currentLicense?.displayName ?? 'Ditch Commercial'),
                  Text(
                    '${entitlement?['mac_slots'] ?? 0} Mac slots · ${entitlement?['iphone_slots'] ?? 0} iPhone slots',
                  ),
                  const SizedBox(height: 12),
                  if (_disabledMac)
                    const Text('This Mac is disabled. Enable it from Mac settings or use your license below.')
                  else if (_installedRuntime?.edition == 'commercial' &&
                      _macActivated)
                    const Text(
                      'Activated on this Mac',
                      key: Key('commercial-installation-status'),
                    )
                  else
                    Align(
                      alignment: Alignment.centerLeft,
                      child: FilledButton(
                        key: Key(
                          _installedRuntime?.edition == 'commercial'
                              ? 'activate-commercial-device'
                              : 'install-commercial-build',
                        ),
                        onPressed: _busy || _installedRuntime == null
                            ? null
                            : _completeCommercialActivation,
                        child: Text(
                          _waitingForAgents
                              ? 'Check again'
                              : _installedRuntime?.edition == 'commercial'
                              ? 'Activate on this Mac'
                              : 'Install Commercial',
                        ),
                      ),
                    ),
                  const SizedBox(height: 8),
                  if (entitlement?['billing_management_available'] == true)
                    Align(
                      alignment: Alignment.centerLeft,
                      child: OutlinedButton(
                        key: const Key('manage-commercial-billing'),
                        onPressed: _busy ? null : _manageBilling,
                        child: const Text('Manage Billing'),
                      ),
                    ),
                  const SizedBox(height: 12),
                  _offerSection(context, 'Available upgrade', upgradeOffers),
                  _offerSection(context, 'Add capacity', capacityOffers),
                ] else if (expired) ...[
                  Text(
                    '${currentLicense?.displayName ?? 'Ditch Commercial'} expired.',
                    style: Theme.of(context).textTheme.titleLarge,
                  ),
                  const Text('Local and SSH Ditch continue to work.'),
                  const SizedBox(height: 12),
                  _offerSection(context, 'Renew', renewalOffers),
                ] else ...[
                  _offerSection(
                    context,
                    'Choose Commercial',
                    acquisitionOffers,
                  ),
                ],
                if (_catalog?.stale == true) ...[
                  const SizedBox(height: 6),
                  const Text(
                    'Showing the last verified pricing while Ditch refreshes the catalog.',
                  ),
                ],
                if (_catalogError != null) ...[
                  Text(_catalogError!),
                  const SizedBox(height: 8),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: OutlinedButton(
                      key: const Key('commercial-pricing-retry'),
                      onPressed: _busy ? null : _loadCommercialState,
                      child: const Text('Retry'),
                    ),
                  ),
                ] else if (!active && !expired && acquisitionOffers.isEmpty)
                  const Text('No Commercial offers are currently available.'),
              ],
              const Text(
                'SSH execution hosts are unlimited and do not consume Mac slots.',
              ),
              if (_finishing) ...[
                const SizedBox(height: 16),
                const LinearProgressIndicator(),
                const SizedBox(height: 8),
                const Text('Finishing upgrade…'),
              ],
              if (!_loading &&
                  (_removedMac ? _addingAgain : !active || _disabledMac)) ...[
                const Divider(height: 28),
                Text(
                  _addingAgain
                      ? 'Enter your current license key. If the owner key was replaced, use the new key.'
                      : 'Already purchased?',
                  style: Theme.of(context).textTheme.titleSmall,
                ),
                const SizedBox(height: 8),
                Row(
                  children: [
                    Expanded(
                      child: TextField(
                        key: const Key('commercial-license-key'),
                        controller: _licenseController,
                        obscureText: true,
                        autocorrect: false,
                        enableSuggestions: false,
                        decoration: const InputDecoration(
                          labelText: 'Ditch license key',
                          border: OutlineInputBorder(),
                        ),
                        onSubmitted: _busy ? null : (_) => _activateLicense(),
                      ),
                    ),
                    const SizedBox(width: 10),
                    OutlinedButton(
                      key: const Key('activate-commercial-license'),
                      onPressed: _busy ? null : _activateLicense,
                      child: Text(
                        _addingAgain
                            ? 'Add Mac'
                            : _disabledMac
                            ? 'Enable and activate'
                            : 'Activate',
                      ),
                    ),
                  ],
                ),
              ],
              if (_entitlement?['installation'] case {
                'machine_id': final String id,
              } when !_macActivated || _offerMacVerification)
                TextButton(
                  onPressed: () async {
                    await Clipboard.setData(ClipboardData(text: id));
                    if (mounted) {
                      setState(
                        () => _installationStatus = 'Mac setup ID copied.',
                      );
                    }
                  },
                  child: const Text('Copy Mac setup ID'),
                ),
              if (_macActivated && _offerMacVerification)
                TextButton(
                  onPressed: _openingMacVerification
                      ? null
                      : _verifyMacForConnections,
                  child: const Text('Set up Mac connections'),
                ),
              if (_actionError != null) ...[
                const SizedBox(height: 10),
                SelectableText(
                  _actionError!,
                  style: TextStyle(color: Theme.of(context).colorScheme.error),
                ),
              ],
              if (_installationStatus != null) ...[
                const SizedBox(height: 10),
                SelectableText(
                  _installationStatus!,
                  key: const Key('commercial-installation-message'),
                ),
              ],
              const SizedBox(height: 14),
              const Text(
                'Local projects, Codex, sessions and SSH remote projects remain Community features.',
              ),
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Close'),
        ),
      ],
    );
  }
}

class DitchToolbar extends StatelessWidget {
  const DitchToolbar({
    required this.projectName,
    this.projectHost,
    required this.connection,
    required this.notifications,
    required this.unreadNotificationCount,
    required this.sidebarVisible,
    required this.inspectorVisible,
    required this.onToggleSidebar,
    required this.onToggleInspector,
    required this.onNotificationsViewed,
    required this.onOpenNotification,
    required this.onDismissNotification,
    required this.onDismissAllNotifications,
    required this.onOpenCodexSettings,
    required this.codexAvailable,
    this.updateAvailable = false,
    super.key,
  });

  final String projectName;
  final String? projectHost;
  final RuntimeConnectionPhase connection;
  final List<AttentionEvent> notifications;
  final int unreadNotificationCount;
  final bool sidebarVisible;
  final bool inspectorVisible;
  final VoidCallback onToggleSidebar;
  final VoidCallback onToggleInspector;
  final VoidCallback onNotificationsViewed;
  final ValueChanged<AttentionEvent> onOpenNotification;
  final ValueChanged<AttentionEvent> onDismissNotification;
  final VoidCallback onDismissAllNotifications;
  final VoidCallback onOpenCodexSettings;
  final bool codexAvailable;
  final bool updateAvailable;

  @override
  Widget build(BuildContext context) {
    final tokens = context.ditch;
    final connectionStatus = switch (connection) {
      RuntimeConnectionPhase.connected => null,
      RuntimeConnectionPhase.connecting => ('Starting runtime', tokens.waiting),
      RuntimeConnectionPhase.reconnecting => ('Reconnecting', tokens.waiting),
      RuntimeConnectionPhase.unavailable => (
        'Runtime unavailable',
        Theme.of(context).colorScheme.error,
      ),
    };
    return SizedBox(
      height: tokens.toolbarHeight,
      child: Padding(
        padding: const EdgeInsets.only(left: 78, right: 10),
        child: Row(
          children: [
            IconButton(
              tooltip: sidebarVisible ? 'Hide sidebar' : 'Show sidebar',
              onPressed: onToggleSidebar,
              icon: Icon(
                sidebarVisible
                    ? Icons.view_sidebar
                    : Icons.view_sidebar_outlined,
              ),
            ),
            const SizedBox(width: 8),
            Expanded(
              child: Row(
                children: [
                  Flexible(
                    child: Text(
                      projectName,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: Theme.of(context).textTheme.titleMedium,
                    ),
                  ),
                  if (projectHost case final host?) ...[
                    const SizedBox(width: 8),
                    Flexible(
                      child: Text(
                        host,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: Theme.of(context).textTheme.labelSmall,
                      ),
                    ),
                  ],
                ],
              ),
            ),
            if (connectionStatus != null) ...[
              Container(
                width: 7,
                height: 7,
                decoration: BoxDecoration(
                  color: connectionStatus.$2,
                  shape: BoxShape.circle,
                ),
              ),
              const SizedBox(width: 7),
              Text(
                connectionStatus.$1,
                style: Theme.of(context).textTheme.bodySmall,
              ),
              const SizedBox(width: 6),
            ],
            PopupMenuButton<ThemeMode>(
              key: const Key('theme-mode-menu'),
              tooltip: 'Appearance',
              initialValue: ditchThemeMode.value,
              onSelected: (mode) => unawaited(setDitchThemeMode(mode)),
              icon: Icon(
                Theme.of(context).brightness == Brightness.dark
                    ? Icons.dark_mode_outlined
                    : Icons.light_mode_outlined,
              ),
              itemBuilder: (context) => const [
                PopupMenuItem(
                  value: ThemeMode.system,
                  child: Text('System appearance'),
                ),
                PopupMenuItem(value: ThemeMode.light, child: Text('Light')),
                PopupMenuItem(value: ThemeMode.dark, child: Text('Dark')),
              ],
            ),
            IconButton(
              key: const Key('app-settings-button'),
              tooltip: updateAvailable
                  ? 'Settings — update available'
                  : codexAvailable
                  ? 'Settings'
                  : 'Codex not found — choose an installation',
              onPressed: onOpenCodexSettings,
              icon: Stack(
                clipBehavior: Clip.none,
                children: [
                  Icon(
                    codexAvailable
                        ? Icons.settings_outlined
                        : Icons.warning_amber_rounded,
                    color: codexAvailable
                        ? null
                        : Theme.of(context).colorScheme.error,
                  ),
                  if (updateAvailable)
                    const Positioned(
                      top: -3,
                      right: -3,
                      child: UpdateAvailableDot(key: Key('toolbar-update-dot')),
                    ),
                ],
              ),
            ),
            NotificationCenterButton(
              notifications: notifications,
              unreadCount: unreadNotificationCount,
              onViewed: onNotificationsViewed,
              onOpen: onOpenNotification,
              onDismiss: onDismissNotification,
              onDismissAll: onDismissAllNotifications,
            ),
            IconButton(
              tooltip: projectHost == null
                  ? (inspectorVisible ? 'Hide terminal' : 'Show terminal')
                  : (inspectorVisible
                        ? 'Hide project tools'
                        : 'Show project tools'),
              onPressed: onToggleInspector,
              icon: Icon(
                inspectorVisible
                    ? Icons.vertical_split
                    : Icons.vertical_split_outlined,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class RuntimeConnectionBanner extends StatelessWidget {
  const RuntimeConnectionBanner({
    this.message,
    required this.onRetry,
    super.key,
  });

  final String? message;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    return ColoredBox(
      color: Theme.of(context).colorScheme.error.withValues(alpha: 0.08),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 9),
        child: Row(
          children: [
            Icon(
              Icons.warning_amber_rounded,
              color: Theme.of(context).colorScheme.error,
            ),
            const SizedBox(width: 9),
            Expanded(
              child: Text(
                message == null
                    ? 'Ditch Runtime is not responding. Agents may still be running.'
                    : 'Ditch Runtime is not responding. Agents may still be running. $message',
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
              ),
            ),
            TextButton(onPressed: onRetry, child: const Text('Retry')),
          ],
        ),
      ),
    );
  }
}

class RuntimeRecoveryView extends StatelessWidget {
  const RuntimeRecoveryView({
    required this.socketPath,
    required this.error,
    required this.onRetry,
    required this.onOpenActivityMonitor,
    required this.onQuit,
    super.key,
  });

  final String socketPath;
  final String? error;
  final VoidCallback onRetry;
  final Future<bool?> Function() onOpenActivityMonitor;
  final Future<bool?> Function() onQuit;

  @override
  Widget build(BuildContext context) {
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(32),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 620),
          child: DitchSurface(
            padding: const EdgeInsets.all(24),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Icon(
                  Icons.sync_problem_rounded,
                  size: 30,
                  color: Theme.of(context).colorScheme.error,
                ),
                const SizedBox(height: 16),
                Text(
                  'Ditch Runtime is not responding',
                  style: Theme.of(context).textTheme.headlineSmall,
                ),
                const SizedBox(height: 8),
                const Text(
                  'Agent processes may still be running. Ditch could not reconnect to its local runtime service.',
                ),
                const SizedBox(height: 20),
                Text(
                  'Expected process',
                  style: Theme.of(context).textTheme.labelLarge,
                ),
                const SizedBox(height: 4),
                const SelectableText('Ditch Runtime'),
                const SizedBox(height: 12),
                Text('Socket', style: Theme.of(context).textTheme.labelLarge),
                const SizedBox(height: 4),
                SelectableText(socketPath),
                if (error != null) ...[
                  const SizedBox(height: 12),
                  Text(
                    'Last error',
                    style: Theme.of(context).textTheme.labelLarge,
                  ),
                  const SizedBox(height: 4),
                  SelectableText(error!),
                ],
                const SizedBox(height: 20),
                const Text(
                  'Search for “Ditch Runtime” in Activity Monitor. Force Quit Applications does not list macOS background services.',
                ),
                const SizedBox(height: 20),
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: [
                    FilledButton.icon(
                      onPressed: onRetry,
                      icon: const Icon(Icons.refresh, size: 16),
                      label: const Text('Retry Connection'),
                    ),
                    OutlinedButton.icon(
                      onPressed: onOpenActivityMonitor,
                      icon: const Icon(Icons.monitor_heart_outlined, size: 16),
                      label: const Text('Open Activity Monitor'),
                    ),
                    TextButton(onPressed: onQuit, child: const Text('Quit UI')),
                  ],
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class WorkspaceResizeHandle extends StatefulWidget {
  const WorkspaceResizeHandle({
    required this.onDragUpdate,
    required this.onDragEnd,
    required this.onReset,
    super.key,
  });

  final ValueChanged<double> onDragUpdate;
  final Future<void> Function() onDragEnd;
  final VoidCallback onReset;

  @override
  State<WorkspaceResizeHandle> createState() => _WorkspaceResizeHandleState();
}

class _WorkspaceResizeHandleState extends State<WorkspaceResizeHandle> {
  bool _active = false;

  void _setActive(bool value) {
    if (_active == value) return;
    setState(() => _active = value);
  }

  @override
  Widget build(BuildContext context) {
    return MouseRegion(
      cursor: SystemMouseCursors.resizeLeftRight,
      onEnter: (_) => _setActive(true),
      onExit: (_) => _setActive(false),
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onDoubleTap: widget.onReset,
        onHorizontalDragStart: (_) => _setActive(true),
        onHorizontalDragUpdate: (details) =>
            widget.onDragUpdate(details.delta.dx),
        onHorizontalDragEnd: (_) {
          _setActive(false);
          unawaited(widget.onDragEnd());
        },
        child: Semantics(
          label: 'Resize pane',
          child: SizedBox(
            width: _CommandCenterScreenState._splitterExtent,
            child: Center(
              child: AnimatedContainer(
                duration: MediaQuery.disableAnimationsOf(context)
                    ? const Duration(milliseconds: 1)
                    : const Duration(milliseconds: 170),
                width: _active ? 2 : 1,
                color: _active ? context.ditch.accent : context.ditch.separator,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class NotificationCenterButton extends StatefulWidget {
  const NotificationCenterButton({
    required this.notifications,
    required this.unreadCount,
    required this.onViewed,
    required this.onOpen,
    required this.onDismiss,
    required this.onDismissAll,
    super.key,
  });

  final List<AttentionEvent> notifications;
  final int unreadCount;
  final VoidCallback onViewed;
  final ValueChanged<AttentionEvent> onOpen;
  final ValueChanged<AttentionEvent> onDismiss;
  final VoidCallback onDismissAll;

  @override
  State<NotificationCenterButton> createState() =>
      _NotificationCenterButtonState();
}

class _NotificationCenterButtonState extends State<NotificationCenterButton> {
  final _controller = MenuController();

  void _toggle() {
    if (_controller.isOpen) {
      _controller.close();
    } else {
      widget.onViewed();
      _controller.open();
    }
  }

  @override
  Widget build(BuildContext context) {
    final notifications = List<AttentionEvent>.from(widget.notifications)
      ..sort((a, b) => b.createdAt.compareTo(a.createdAt));
    return MenuAnchor(
      controller: _controller,
      alignmentOffset: const Offset(-340, 4),
      style: MenuStyle(
        padding: const WidgetStatePropertyAll(EdgeInsets.zero),
        backgroundColor: WidgetStatePropertyAll(context.ditch.surface),
      ),
      menuChildren: [
        SizedBox(
          key: const Key('notification-center'),
          width: 380,
          height: notifications.isEmpty ? 150 : 430,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 12, 8, 8),
                child: Row(
                  children: [
                    Expanded(
                      child: Text(
                        'Notifications',
                        style: Theme.of(context).textTheme.titleMedium,
                      ),
                    ),
                    if (notifications.isNotEmpty)
                      TextButton(
                        key: const Key('clear-notifications'),
                        onPressed: widget.onDismissAll,
                        child: const Text('Clear all'),
                      ),
                  ],
                ),
              ),
              const Divider(height: 1),
              Expanded(
                child: notifications.isEmpty
                    ? const Center(child: Text('No notifications'))
                    : ListView.separated(
                        primary: false,
                        padding: const EdgeInsets.all(10),
                        itemCount: notifications.length,
                        separatorBuilder: (_, _) => const SizedBox(height: 8),
                        itemBuilder: (context, index) {
                          final event = notifications[index];
                          return _NotificationCenterItem(
                            event: event,
                            onOpen: event.canOpen
                                ? () {
                                    _controller.close();
                                    widget.onOpen(event);
                                  }
                                : null,
                            onDismiss: () => widget.onDismiss(event),
                          );
                        },
                      ),
              ),
            ],
          ),
        ),
      ],
      builder: (context, controller, _) => Badge(
        isLabelVisible: widget.unreadCount > 0,
        label: Text('${widget.unreadCount}'),
        child: IconButton(
          key: const Key('notification-bell'),
          tooltip: 'Notifications',
          onPressed: _toggle,
          icon: Icon(
            controller.isOpen
                ? Icons.notifications
                : Icons.notifications_outlined,
          ),
        ),
      ),
    );
  }
}

class _NotificationCenterItem extends StatelessWidget {
  const _NotificationCenterItem({
    required this.event,
    required this.onDismiss,
    this.onOpen,
  });

  final AttentionEvent event;
  final VoidCallback? onOpen;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final project = event.projectName?.trim();
    final agent = event.agentName?.trim();
    final source = [
      if (event.hostName case final host?) host,
      if (project != null && project.isNotEmpty) project,
      if (agent != null && agent.isNotEmpty) agent,
    ].join(' · ');
    return DitchSurface(
      padding: const EdgeInsets.all(12),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(event.icon, size: 19),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  event.title,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: Theme.of(context).textTheme.titleSmall,
                ),
                if (source.isNotEmpty) ...[
                  const SizedBox(height: 2),
                  Text(
                    source,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: Theme.of(context).textTheme.labelSmall,
                  ),
                ],
                const SizedBox(height: 5),
                Text(event.body, maxLines: 3, overflow: TextOverflow.ellipsis),
                const SizedBox(height: 8),
                Row(
                  children: [
                    if (onOpen != null)
                      TextButton.icon(
                        onPressed: onOpen,
                        icon: Icon(
                          event.action == AttentionAction.installProductUpdate
                              ? Icons.system_update_alt
                              : Icons.open_in_full,
                          size: 15,
                        ),
                        label: Text(
                          event.action == AttentionAction.installProductUpdate
                              ? 'Install'
                              : 'Open',
                        ),
                      ),
                    const Spacer(),
                    IconButton(
                      tooltip: 'Dismiss notification',
                      visualDensity: VisualDensity.compact,
                      onPressed: onDismiss,
                      icon: const Icon(Icons.close, size: 16),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class AgentsSurface extends StatelessWidget {
  const AgentsSurface({
    required this.sessions,
    required this.expandedAgentLocalId,
    required this.focusedAgentLocalId,
    required this.chatViewport,
    required this.agentListController,
    required this.composerKey,
    this.composerKeyForAgent,
    required this.headerKeyForAgent,
    required this.initialPrompt,
    this.effectiveCodexHome,
    required this.onStartCodex,
    this.onStartPrompt,
    required this.onSubmitPrompt,
    this.onLoadMessages = _ignoreAgentSession,
    required this.onStopCodex,
    required this.onDeleteAgent,
    required this.onRenameAgent,
    this.hasUnreadResult = _neverUnreadAgentResult,
    required this.onFocusAgent,
    required this.onToggleExpanded,
    this.onOpenBoard,
    this.projectActions = const [],
    this.showTitle = true,
    super.key,
  });

  final VoidCallback? onOpenBoard;
  final List<Widget> projectActions;
  final bool showTitle;
  final List<AgentSession> sessions;
  final String? expandedAgentLocalId;
  final String? focusedAgentLocalId;
  final ConversationViewportController chatViewport;
  final ScrollController agentListController;
  final GlobalKey<AgentComposerState> composerKey;
  final GlobalKey<AgentComposerState> Function(String agentId)?
  composerKeyForAgent;
  final Key Function(String agentId) headerKeyForAgent;
  final String initialPrompt;
  final String? effectiveCodexHome;
  final VoidCallback? onStartCodex;
  final Future<bool> Function(String)? onStartPrompt;
  final Future<bool> Function(AgentSession session, String prompt)
  onSubmitPrompt;
  final ValueChanged<AgentSession> onLoadMessages;
  final ValueChanged<AgentSession> onStopCodex;
  final ValueChanged<AgentSession>? onDeleteAgent;
  final void Function(AgentSession session, String? title)? onRenameAgent;
  final bool Function(AgentSession session) hasUnreadResult;
  final ValueChanged<AgentSession?> onFocusAgent;
  final ValueChanged<AgentSession> onToggleExpanded;

  @override
  Widget build(BuildContext context) {
    return SafeArea(
      top: false,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(18, 14, 18, 18),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (focusedAgentLocalId == null) ...[
              Row(
                children: [
                  if (showTitle)
                    Expanded(
                      child: Text(
                        'Agents',
                        style: Theme.of(context).textTheme.headlineSmall,
                      ),
                    )
                  else
                    const Spacer(),
                  ...projectActions,
                  if ((showUnfinishedFeatureControls ||
                          showGitHubBoardControls) &&
                      onOpenBoard != null)
                    Tooltip(
                      message: 'Open project board',
                      constraints: const BoxConstraints(maxWidth: 180),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 6,
                      ),
                      child: IconButton(
                        onPressed: onOpenBoard,
                        icon: const Icon(Icons.view_kanban_outlined, size: 20),
                      ),
                    ),
                  FilledButton.icon(
                    key: const Key('agents-new-agent-button'),
                    onPressed: onStartCodex,
                    icon: const Icon(Icons.add, size: 16),
                    label: const Text('New Agent'),
                  ),
                ],
              ),
              const SizedBox(height: 12),
            ],
            Expanded(
              child: AgentSessionList(
                sessions: sessions,
                expandedAgentLocalId: expandedAgentLocalId,
                focusedAgentLocalId: focusedAgentLocalId,
                chatViewport: chatViewport,
                agentListController: agentListController,
                composerKey: composerKey,
                composerKeyForAgent: composerKeyForAgent,
                headerKeyForAgent: headerKeyForAgent,
                initialPrompt: initialPrompt,
                effectiveCodexHome: effectiveCodexHome,
                onStartPrompt: onStartPrompt ?? (_) async => false,
                startPromptEnabled: onStartCodex != null,
                onToggleExpanded: onToggleExpanded,
                onSubmitPrompt: onSubmitPrompt,
                onLoadMessages: onLoadMessages,
                onStopCodex: onStopCodex,
                onDeleteAgent: onDeleteAgent,
                onRenameAgent: onRenameAgent,
                hasUnreadResult: hasUnreadResult,
                onFocusAgent: onFocusAgent,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class AgentSessionList extends StatelessWidget {
  const AgentSessionList({
    required this.sessions,
    required this.expandedAgentLocalId,
    required this.focusedAgentLocalId,
    required this.chatViewport,
    required this.agentListController,
    required this.composerKey,
    this.composerKeyForAgent,
    required this.headerKeyForAgent,
    required this.initialPrompt,
    this.effectiveCodexHome,
    required this.onStartPrompt,
    this.startPromptEnabled = true,
    required this.onToggleExpanded,
    required this.onSubmitPrompt,
    this.onLoadMessages = _ignoreAgentSession,
    required this.onStopCodex,
    required this.onDeleteAgent,
    required this.onRenameAgent,
    this.hasUnreadResult = _neverUnreadAgentResult,
    required this.onFocusAgent,
    super.key,
  });

  final List<AgentSession> sessions;
  final String? expandedAgentLocalId;
  final String? focusedAgentLocalId;
  final ConversationViewportController chatViewport;
  final ScrollController agentListController;
  final GlobalKey<AgentComposerState> composerKey;
  final GlobalKey<AgentComposerState> Function(String agentId)?
  composerKeyForAgent;
  final Key Function(String agentId) headerKeyForAgent;
  final String initialPrompt;
  final String? effectiveCodexHome;
  final Future<bool> Function(String) onStartPrompt;
  final bool startPromptEnabled;
  final ValueChanged<AgentSession> onToggleExpanded;
  final Future<bool> Function(AgentSession session, String prompt)
  onSubmitPrompt;
  final ValueChanged<AgentSession> onLoadMessages;
  final ValueChanged<AgentSession> onStopCodex;
  final ValueChanged<AgentSession>? onDeleteAgent;
  final void Function(AgentSession session, String? title)? onRenameAgent;
  final bool Function(AgentSession session) hasUnreadResult;
  final ValueChanged<AgentSession?> onFocusAgent;

  @override
  Widget build(BuildContext context) {
    GlobalKey<AgentComposerState> keyForAgent(AgentSession session) =>
        composerKeyForAgent?.call(session.localId) ?? composerKey;

    if (sessions.isEmpty) {
      return DitchSurface(
        key: const Key('ready-agent-card'),
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Row(
              children: [
                Icon(Icons.memory, size: 24),
                SizedBox(width: 12),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [Text('Codex'), Text('Ready for a new prompt')],
                  ),
                ),
              ],
            ),
            const SizedBox(height: 12),
            Expanded(
              child: AgentChatPanel(
                conversationId: 'new-agent',
                messages: const [],
                viewport: chatViewport,
                enlarged: false,
                composerKey: composerKey,
                initialPrompt: initialPrompt,
                hasSession: false,
                isWorking: false,
                enabled: startPromptEnabled,
                autofocusAfterInitialPositioning: true,
                onSubmitPrompt: onStartPrompt,
                onStopCodex: () {},
              ),
            ),
          ],
        ),
      );
    }
    AgentSession? focused;
    if (focusedAgentLocalId != null) {
      for (final item in sessions) {
        if (item.localId == focusedAgentLocalId) {
          focused = item;
          break;
        }
      }
    }
    if (focused != null) {
      final focusedSession = focused;
      return Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 1180),
          child: Padding(
            padding: const EdgeInsets.all(12),
            child: ExpandableAgentPanel(
              key: ValueKey('focused-${focusedSession.localId}'),
              headerKey: headerKeyForAgent(focusedSession.localId),
              session: focusedSession,
              hasUnreadResult: hasUnreadResult(focusedSession),
              expanded: true,
              enlarged: true,
              chatViewport: chatViewport,
              composerKey: keyForAgent(focusedSession),
              initialPrompt: initialPrompt,
              effectiveCodexHome: effectiveCodexHome,
              onTap: () {},
              onEnlarge: () => onFocusAgent(null),
              onDelete: onDeleteAgent == null
                  ? null
                  : () => onDeleteAgent!(focusedSession),
              onRename: onRenameAgent == null
                  ? null
                  : (title) => onRenameAgent!(focusedSession, title),
              onSubmitPrompt: (prompt) =>
                  onSubmitPrompt(focusedSession, prompt),
              onLoadMessages: () => onLoadMessages(focusedSession),
              onStopCodex: () => onStopCodex(focusedSession),
            ),
          ),
        ),
      );
    }
    final expandedIndex = expandedAgentLocalId == null
        ? -1
        : sessions.indexWhere(
            (session) => session.localId == expandedAgentLocalId,
          );
    if (expandedIndex >= 0) {
      final session = sessions[expandedIndex];
      return ExpandableAgentPanel(
        key: ValueKey(session.localId),
        headerKey: headerKeyForAgent(session.localId),
        session: session,
        hasUnreadResult: hasUnreadResult(session),
        expanded: true,
        enlarged: false,
        chatViewport: chatViewport,
        composerKey: keyForAgent(session),
        initialPrompt: initialPrompt,
        effectiveCodexHome: effectiveCodexHome,
        onTap: () => onToggleExpanded(session),
        onEnlarge: () => onFocusAgent(session),
        onDelete: onDeleteAgent == null ? null : () => onDeleteAgent!(session),
        onRename: onRenameAgent == null
            ? null
            : (title) => onRenameAgent!(session, title),
        onSubmitPrompt: (prompt) => onSubmitPrompt(session, prompt),
        onLoadMessages: () => onLoadMessages(session),
        onStopCodex: () => onStopCodex(session),
      );
    }
    return LayoutBuilder(
      builder: (context, _) => Scrollbar(
        controller: agentListController,
        interactive: true,
        child: ListView.separated(
          key: const PageStorageKey<String>('agent-session-list'),
          controller: agentListController,
          physics: null,
          itemCount: sessions.length,
          separatorBuilder: (_, _) => const SizedBox(height: 10),
          itemBuilder: (context, index) {
            final session = sessions[index];
            return ExpandableAgentPanel(
              key: ValueKey(session.localId),
              headerKey: headerKeyForAgent(session.localId),
              session: session,
              hasUnreadResult: hasUnreadResult(session),
              expanded: false,
              enlarged: false,
              chatViewport: null,
              composerKey: null,
              initialPrompt: initialPrompt,
              effectiveCodexHome: effectiveCodexHome,
              onTap: () => onToggleExpanded(session),
              onEnlarge: () => onFocusAgent(session),
              onDelete: onDeleteAgent == null
                  ? null
                  : () => onDeleteAgent!(session),
              onRename: onRenameAgent == null
                  ? null
                  : (title) => onRenameAgent!(session, title),
              onSubmitPrompt: (prompt) => onSubmitPrompt(session, prompt),
              onLoadMessages: () => onLoadMessages(session),
              onStopCodex: () => onStopCodex(session),
            );
          },
        ),
      ),
    );
  }
}

class EditableAgentTitle extends StatefulWidget {
  const EditableAgentTitle({
    required this.title,
    required this.hasOverride,
    required this.onRename,
    this.usesOssModel = false,
    super.key,
  });

  final String title;
  final bool hasOverride;
  final ValueChanged<String?> onRename;
  final bool usesOssModel;

  @override
  State<EditableAgentTitle> createState() => _EditableAgentTitleState();
}

class _EditableAgentTitleState extends State<EditableAgentTitle> {
  late final TextEditingController _controller;
  bool _editing = false;

  @override
  void initState() {
    super.initState();
    _controller = TextEditingController(text: widget.title);
  }

  @override
  void didUpdateWidget(EditableAgentTitle oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!_editing && oldWidget.title != widget.title) {
      _controller.text = widget.title;
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  void _save() {
    final value = normalizeSessionTitle(_controller.text);
    setState(() => _editing = false);
    widget.onRename(value);
  }

  void _cancel() {
    _controller.text = widget.title;
    setState(() => _editing = false);
  }

  @override
  Widget build(BuildContext context) {
    if (_editing) {
      return CallbackShortcuts(
        bindings: {const SingleActivator(LogicalKeyboardKey.escape): _cancel},
        child: TextField(
          key: const Key('agent-title-editor'),
          controller: _controller,
          autofocus: true,
          maxLines: 1,
          onSubmitted: (_) => _save(),
          decoration: const InputDecoration(isDense: true),
        ),
      );
    }
    return Tooltip(
      message: widget.usesOssModel
          ? 'Click to rename. Save an empty name to generate a title with the selected model.'
          : widget.hasOverride
          ? 'Click to rename. Clear to restore the Codex title.'
          : widget.title == sessionTitleFailed
          ? 'Automatic naming failed. Click to rename, or save an empty name to retry.'
          : 'Click to rename',
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: () => setState(() {
          _controller.text =
              !widget.hasOverride &&
                  (widget.title == sessionTitlePending ||
                      widget.title == sessionTitleFailed)
              ? ''
              : widget.title;
          _editing = true;
        }),
        child: Text(widget.title),
      ),
    );
  }
}

bool _canResumeSession(AgentSession session, String? effectiveCodexHome) {
  final homeMismatch =
      session.hasCodexThread &&
      session.originCodexHome != null &&
      effectiveCodexHome != null &&
      session.originCodexHome != effectiveCodexHome;
  final noThread =
      session.cannotResumeWithoutThread ||
      session.resumeBlockReason == 'NoCodexThread';
  return !(noThread || homeMismatch);
}

String? _resumeBlockedMessage(
  AgentSession session,
  String? effectiveCodexHome,
) {
  final noThread =
      session.cannotResumeWithoutThread ||
      session.resumeBlockReason == 'NoCodexThread';
  if (noThread) {
    return 'This session cannot be resumed because Codex never created a thread. Start a new agent to continue.';
  }
  if (session.hasCodexThread &&
      session.originCodexHome != null &&
      effectiveCodexHome != null &&
      session.originCodexHome != effectiveCodexHome) {
    return 'This session used ${session.originCodexHome}. Switch the runtime to that CODEX_HOME to resume it, or start a new agent.';
  }
  return null;
}

class ExpandableAgentPanel extends StatelessWidget {
  const ExpandableAgentPanel({
    required this.headerKey,
    required this.session,
    this.hasUnreadResult = false,
    required this.expanded,
    required this.enlarged,
    required this.chatViewport,
    required this.composerKey,
    required this.initialPrompt,
    this.effectiveCodexHome,
    required this.onTap,
    required this.onEnlarge,
    required this.onDelete,
    required this.onRename,
    required this.onSubmitPrompt,
    this.onLoadMessages = _ignoreCallback,
    required this.onStopCodex,
    super.key,
  });

  final AgentSession session;
  final bool hasUnreadResult;
  final Key headerKey;
  final bool expanded;
  final bool enlarged;
  final ConversationViewportController? chatViewport;
  final GlobalKey<AgentComposerState>? composerKey;
  final String initialPrompt;
  final String? effectiveCodexHome;
  final VoidCallback onTap;
  final VoidCallback onEnlarge;
  final VoidCallback? onDelete;
  final ValueChanged<String?>? onRename;
  final Future<bool> Function(String) onSubmitPrompt;
  final VoidCallback onLoadMessages;
  final VoidCallback onStopCodex;

  @override
  Widget build(BuildContext context) {
    final resumeBlocked = !_canResumeSession(session, effectiveCodexHome);
    final stopping = session.status == AgentStatus.stopping;
    final resumeBlockedMessage = _resumeBlockedMessage(
      session,
      effectiveCodexHome,
    );

    return LayoutBuilder(
      builder: (context, constraints) {
        final details = Row(
          children: [
            Icon(_providerIcon(session.provider), size: 24),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Flexible(
                        child: onRename == null
                            ? Text(session.displayName)
                            : EditableAgentTitle(
                                title: session.displayName,
                                hasOverride:
                                    session.userTitle?.trim().isNotEmpty ??
                                    false,
                                onRename: onRename!,
                                usesOssModel:
                                    session
                                        .executionSettings
                                        .inferenceEndpointId !=
                                    null,
                              ),
                      ),
                      if (hasUnreadResult) ...[
                        const SizedBox(width: 8),
                        Tooltip(
                          message: 'New agent result',
                          child: Container(
                            key: ValueKey('agent-unread-${session.localId}'),
                            width: 8,
                            height: 8,
                            decoration: BoxDecoration(
                              color: context.ditch.accent,
                              shape: BoxShape.circle,
                            ),
                          ),
                        ),
                      ],
                    ],
                  ),
                  const SizedBox(height: 2),
                  Wrap(
                    spacing: 8,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      AgentStatusChip(status: session.status),
                      Text(
                        session.coordinatorGroup == null
                            ? 'User agent'
                            : 'Ditchmaster agent',
                        style: Theme.of(context).textTheme.bodySmall,
                      ),
                    ],
                  ),
                  if (session.lastVisibleAction != null) ...[
                    const SizedBox(height: 2),
                    Text(
                      session.lastVisibleAction!,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: Theme.of(context).textTheme.bodySmall,
                    ),
                  ],
                  if (session.currentPrompt != null) ...[
                    const SizedBox(height: 2),
                    Text(
                      session.currentPrompt!,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: Theme.of(context).textTheme.bodySmall,
                    ),
                  ],
                ],
              ),
            ),
          ],
        );
        final actions = Wrap(
          spacing: 8,
          runSpacing: 8,
          children: [
            IconButton(
              onPressed: onEnlarge,
              tooltip: enlarged
                  ? 'Return to agents (Esc)'
                  : 'Focus agent (⇧⌘F)',
              icon: Icon(
                enlarged ? Icons.close_fullscreen : Icons.open_in_full,
              ),
            ),
            IconButton(
              onPressed: onTap,
              tooltip: expanded ? 'Collapse agent' : 'Expand agent',
              icon: Icon(
                expanded ? Icons.keyboard_arrow_up : Icons.keyboard_arrow_down,
              ),
            ),
            OutlinedButton.icon(
              onPressed: session.canStop ? onStopCodex : null,
              icon: const Icon(Icons.stop_circle_outlined),
              label: const Text('Stop'),
            ),
            IconButton(
              onPressed: session.isActive ? null : onDelete,
              tooltip: 'Delete agent permanently',
              icon: const Icon(Icons.delete_outline),
            ),
          ],
        );
        Widget buildChatPanel() => AgentChatPanel(
          conversationId: session.localId,
          executionSettings: session.executionSettings,
          interactions: session.interactions,
          turnTimings: session.turnTimings,
          messages: [
            ...session.messages,
            if (session.streamingText.isNotEmpty &&
                session.streamingCreatedAt != null)
              AgentChatMessage(
                identity: 'stream-${session.localId}',
                role: ChatMessageRole.assistant,
                text: session.streamingText,
                createdAt: session.streamingCreatedAt!,
              ),
          ],
          viewport: chatViewport!,
          enlarged: enlarged,
          composerKey: composerKey!,
          initialPrompt: session.hasCodexThread ? '' : initialPrompt,
          hasSession: session.hasCodexThread,
          isWorking: session.isWorking,
          canStop: session.canStop,
          enabled: session.allowPrompts && !resumeBlocked && !stopping,
          disabledMessage: stopping
              ? 'Stopping Codex and waiting for the thread to be released…'
              : resumeBlockedMessage,
          onSubmitPrompt: onSubmitPrompt,
          messagesReady: session.messagesLoaded,
          messagesLoading: session.messagesLoading,
          hasOlderMessages: session.hasOlderMessages,
          historyError: session.historyError,
          onLoadOlder: onLoadMessages,
          onStopCodex: onStopCodex,
          onEnlarge: onEnlarge,
        );

        return CallbackShortcuts(
          bindings: {
            const SingleActivator(
              LogicalKeyboardKey.keyF,
              meta: true,
              shift: true,
            ): onEnlarge,
            if (enlarged)
              const SingleActivator(LogicalKeyboardKey.escape): onEnlarge,
          },
          child: Focus(
            child: DitchSurface(
              padding: const EdgeInsets.all(12),
              bordered: false,
              child: Column(
                children: [
                  InkWell(
                    key: headerKey,
                    onTap: onTap,
                    borderRadius: BorderRadius.circular(8),
                    child: Padding(
                      padding: const EdgeInsets.all(4),
                      child: constraints.maxWidth < 500
                          ? Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                details,
                                const SizedBox(height: 12),
                                actions,
                              ],
                            )
                          : Row(
                              children: [
                                Expanded(child: details),
                                const SizedBox(width: 12),
                                actions,
                              ],
                            ),
                    ),
                  ),
                  if (showUnfinishedFeatureControls &&
                      expanded &&
                      session.attachedSkills.isNotEmpty)
                    Align(
                      alignment: Alignment.centerLeft,
                      child: Tooltip(
                        message: 'Recorded when this thread was launched',
                        child: SkillChips(skills: session.attachedSkills),
                      ),
                    ),
                  if (expanded)
                    Expanded(
                      child: Padding(
                        padding: const EdgeInsets.only(top: 12),
                        child: buildChatPanel(),
                      ),
                    ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }

  IconData _providerIcon(AgentProvider provider) {
    return switch (provider) {
      AgentProvider.codex => Icons.memory,
    };
  }
}

class AgentStatusChip extends StatelessWidget {
  const AgentStatusChip({required this.status, super.key});

  final AgentStatus status;

  @override
  Widget build(BuildContext context) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    final (label, color) = switch (status) {
      AgentStatus.starting || AgentStatus.working => (
        'Running',
        dark ? Colors.blue.shade300 : Colors.blue.shade700,
      ),
      AgentStatus.stopping => (
        'Stopping',
        dark ? Colors.orange.shade200 : Colors.orange.shade800,
      ),
      AgentStatus.completed => (
        'Completed',
        dark ? Colors.green.shade300 : Colors.green.shade700,
      ),
      AgentStatus.failed => (
        'Failed',
        dark ? Colors.red.shade300 : Colors.red.shade700,
      ),
      AgentStatus.stopped => (
        'Stopped',
        dark ? Colors.blueGrey.shade200 : Colors.blueGrey.shade700,
      ),
      AgentStatus.idle => (
        'Ready',
        dark ? Colors.grey.shade300 : Colors.grey.shade700,
      ),
    };
    return Align(
      alignment: Alignment.centerLeft,
      child: Container(
        key: ValueKey('agent-status-${status.name}'),
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
        decoration: BoxDecoration(
          color: color.withValues(alpha: dark ? 0.20 : 0.12),
          borderRadius: BorderRadius.circular(6),
          border: Border.all(color: color.withValues(alpha: 0.28)),
        ),
        child: Text(
          label,
          style: Theme.of(context).textTheme.labelSmall?.copyWith(
            color: color,
            fontWeight: FontWeight.w700,
          ),
        ),
      ),
    );
  }
}

class AgentChatPanel extends StatelessWidget {
  const AgentChatPanel({
    required this.conversationId,
    required this.messages,
    this.turnTimings = const {},
    this.interactions = const [],
    required this.viewport,
    required this.enlarged,
    required this.composerKey,
    required this.initialPrompt,
    required this.hasSession,
    required this.isWorking,
    this.canStop = false,
    this.messagesReady = true,
    this.messagesLoading = false,
    this.hasOlderMessages = false,
    this.historyError,
    this.onLoadOlder = _ignoreCallback,
    this.enabled = true,
    this.disabledMessage,
    required this.onSubmitPrompt,
    required this.onStopCodex,
    this.onEnlarge,
    this.autofocusAfterInitialPositioning = false,
    this.executionSettings,
    super.key,
  });

  final String conversationId;
  final List<AgentChatMessage> messages;
  final Map<String, AgentTurnTiming> turnTimings;
  final List<AgentInteraction> interactions;
  final ConversationViewportController viewport;
  final bool enlarged;
  final GlobalKey<AgentComposerState> composerKey;
  final String initialPrompt;
  final AgentExecutionSettings? executionSettings;
  final bool hasSession;
  final bool isWorking;
  final bool canStop;
  final bool messagesReady;
  final bool messagesLoading;
  final bool hasOlderMessages;
  final String? historyError;
  final VoidCallback onLoadOlder;
  final bool enabled;
  final String? disabledMessage;
  final Future<bool> Function(String) onSubmitPrompt;
  final VoidCallback onStopCodex;
  final VoidCallback? onEnlarge;
  final bool autofocusAfterInitialPositioning;

  @override
  Widget build(BuildContext context) {
    final toolbar = SizedBox(
      height: 36,
      child: Row(
        mainAxisAlignment: MainAxisAlignment.end,
        children: [
          IconButton(
            tooltip: 'Copy conversation',
            icon: const Icon(Icons.copy_all_outlined, size: 18),
            onPressed: messages.isEmpty
                ? null
                : () => Clipboard.setData(
                    ClipboardData(
                      text: messages
                          .map(
                            (message) =>
                                '${message.role.name}: ${message.text}',
                          )
                          .join('\n\n'),
                    ),
                  ),
          ),
        ],
      ),
    );
    final footer = <Widget>[
      const Divider(height: 1),
      AgentInteractionStatusStrip(
        interactions: interactions,
        working: ThinkingStatusStrip(visible: isWorking),
      ),
      if (disabledMessage != null)
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 8, 16, 0),
          child: Text(disabledMessage!),
        ),
      AgentComposer(
        key: composerKey,
        agentId: hasSession ? conversationId : null,
        isRemote: AgentPromptDraftScope.maybeOf(context)?.isRemote ?? false,
        draft: AgentPromptDraftScope.maybeOf(
          context,
        )?.forConversation(conversationId, initialPrompt),
        executionSettings: executionSettings,
        initialText: initialPrompt,
        hasSession: hasSession,
        isWorking: isWorking,
        canStop: canStop,
        enabled: enabled,
        onSubmit: onSubmitPrompt,
        onStop: onStopCodex,
        onEnlarge: onEnlarge,
        onEscape: enlarged ? onEnlarge : null,
      ),
    ];

    return ColoredBox(
      color: context.ditch.workspace,
      child: Column(
        children: [
          toolbar,
          const Divider(height: 1),
          Expanded(
            child: ConversationTranscript(
              key: ValueKey('conversation-$conversationId'),
              messages: messages,
              turnTimings: turnTimings,
              interactions: interactions,
              isWorking: isWorking,
              viewport: viewport,
              ready: messagesReady,
              loadingOlder: messagesLoading,
              hasOlderMessages: hasOlderMessages,
              historyError: historyError,
              onLoadOlder: onLoadOlder,
              onInitialPositioned: autofocusAfterInitialPositioning
                  ? () => composerKey.currentState?.focus()
                  : null,
            ),
          ),
          ...footer,
        ],
      ),
    );
  }
}

class ConversationTranscript extends StatefulWidget {
  const ConversationTranscript({
    required this.messages,
    this.turnTimings = const {},
    this.interactions = const [],
    required this.viewport,
    this.isWorking = false,
    this.ready = true,
    this.loadingOlder = false,
    this.hasOlderMessages = false,
    this.historyError,
    this.onLoadOlder = _ignoreCallback,
    this.onInitialPositioned,
    super.key,
  });

  final List<AgentChatMessage> messages;
  final Map<String, AgentTurnTiming> turnTimings;
  final List<AgentInteraction> interactions;
  final ConversationViewportController viewport;
  final bool isWorking;
  final bool ready;
  final bool loadingOlder;
  final bool hasOlderMessages;
  final String? historyError;
  final VoidCallback onLoadOlder;
  final VoidCallback? onInitialPositioned;

  @override
  State<ConversationTranscript> createState() => _ConversationTranscriptState();
}

class _ConversationTranscriptState extends State<ConversationTranscript> {
  bool get _canRender => widget.ready || widget.interactions.isNotEmpty;
  List<ConversationItem> _items = const [];
  final Map<String, GlobalKey> _anchorKeys = {};
  List<_ConversationAnchor> _anchors = const [];
  int _anchorGeneration = 0;
  bool _historyRequestPending = false;

  GlobalKey _anchorKey(String id) => _anchorKeys.putIfAbsent(id, GlobalKey.new);

  _RenderConversationAnchorMarker? _anchorRenderObject(GlobalKey key) {
    final element = key.currentContext;
    // Lazy slivers can deactivate a row during this very layout. Its key may
    // still have a context until finalization; findRenderObject() rejects it.
    if (element is! RenderObjectElement || !element.mounted) return null;
    final row = element.renderObject;
    return row is _RenderConversationAnchorMarker && row.attached ? row : null;
  }

  void _bindAnchoring() {
    final controller = widget.viewport.scrollController;
    if (controller is _ConversationScrollController) {
      controller.anchorCorrection = _anchorCorrection;
    }
  }

  void _captureAnchors() {
    _anchors = const [];
    final generation = ++_anchorGeneration;
    if (!widget.viewport.isDetached || !mounted) return;
    final anchors = <_ConversationAnchor>[];
    for (final entry in _anchorKeys.entries) {
      final row = _anchorRenderObject(entry.value);
      if (row == null) continue;
      final y = row.viewportY;
      if (y != null &&
          y < widget.viewport.scrollController.position.viewportDimension &&
          y + row.layoutHeight > 0) {
        anchors.add(_ConversationAnchor(entry.value, y));
      }
    }
    // Prefer a row whose top is visible over a large partially visible group.
    anchors.sort(
      (a, b) => (a.y < 0 ? double.infinity : a.y).compareTo(
        b.y < 0 ? double.infinity : b.y,
      ),
    );
    _anchors = anchors;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && generation == _anchorGeneration) _anchors = const [];
    });
  }

  double? _anchorCorrection(double pixels) {
    if (!mounted || !widget.viewport.isDetached || _anchors.isEmpty) {
      return null;
    }
    for (final anchor in _anchors) {
      final row = _anchorRenderObject(anchor.key);
      if (row == null) continue;
      final y = row.viewportY;
      if (y == null) continue;
      _anchors = const [];
      // AxisDirection.up: increasing pixels moves an existing row downward.
      return anchor.y - y;
    }
    return null;
  }

  @override
  void dispose() {
    final controller = widget.viewport.scrollController;
    if (controller is _ConversationScrollController &&
        controller.anchorCorrection == _anchorCorrection) {
      controller.anchorCorrection = null;
    }
    super.dispose();
  }

  @override
  void initState() {
    super.initState();
    _bindAnchoring();
    if (_canRender) {
      _synchronizeItems();
      widget.viewport.attach(onInitialPositioned: widget.onInitialPositioned);
    }
    if (!widget.ready) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) widget.onLoadOlder();
      });
    }
  }

  @override
  void didUpdateWidget(ConversationTranscript oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.viewport != widget.viewport) {
      final oldController = oldWidget.viewport.scrollController;
      if (oldController is _ConversationScrollController &&
          oldController.anchorCorrection == _anchorCorrection) {
        oldController.anchorCorrection = null;
      }
      _anchors = const [];
      _anchorKeys.clear();
      _bindAnchoring();
      if (_canRender) {
        widget.viewport.attach(onInitialPositioned: widget.onInitialPositioned);
      }
    } else {
      _captureAnchors();
    }
    if (oldWidget.loadingOlder && !widget.loadingOlder) {
      _historyRequestPending = false;
    }
    if (_canRender) {
      _synchronizeItems();
      if (!oldWidget.ready && oldWidget.interactions.isEmpty) {
        widget.viewport.attach(onInitialPositioned: widget.onInitialPositioned);
      }
    }
  }

  void _synchronizeItems() {
    final items = buildConversationItems(
      widget.messages,
      isWorking: widget.isWorking,
      previousItems: widget.viewport._items,
    );
    for (final interaction in widget.interactions) {
      final index = items.indexWhere(
        (item) => item.createdAt.isAfter(interaction.createdAt),
      );
      items.insert(
        index < 0 ? items.length : index,
        ConversationItem.interaction(interaction),
      );
    }
    _items = List.unmodifiable(items);
    widget.viewport.synchronizeItems(_items);
    final retained = <String>{
      for (final item in items) ...[
        item.identity,
        for (final tool in item.toolMessages) 'tool-entry:${tool.identity}',
      ],
    };
    _anchorKeys.removeWhere((id, _) => !retained.contains(id));
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.viewport.scrollController;
    if (!_canRender) {
      return Center(
        child: widget.historyError == null
            ? const CircularProgressIndicator(
                key: Key('conversation-initial-loading'),
              )
            : _HistoryLoadFailure(
                message: widget.historyError!,
                onRetry: widget.onLoadOlder,
              ),
      );
    }
    final showHistoryControl =
        !widget.ready ||
        widget.hasOlderMessages ||
        widget.loadingOlder ||
        widget.historyError != null;
    final showEmptyState =
        widget.messages.isEmpty && widget.interactions.isEmpty;
    final items = _items;
    final indices = <String, int>{
      for (var i = 0; i < items.length; i++)
        items[i].identity: items.length - 1 - i,
    };
    return Stack(
      fit: StackFit.expand,
      children: [
        NotificationListener<ScrollNotification>(
          onNotification: (notification) {
            if (notification.depth != 0 ||
                notification.metrics.axis != Axis.vertical) {
              return false;
            }
            final towardHistory = widget.viewport.handleScrollNotification(
              notification,
            );
            if (towardHistory &&
                widget.viewport.isNearOldest &&
                widget.hasOlderMessages &&
                !widget.loadingOlder &&
                !_historyRequestPending &&
                widget.historyError == null) {
              _historyRequestPending = true;
              widget.onLoadOlder();
              WidgetsBinding.instance.addPostFrameCallback((_) {
                if (mounted && !widget.loadingOlder) {
                  _historyRequestPending = false;
                }
              });
            }
            return false;
          },
          child: Scrollbar(
            controller: controller,
            interactive: true,
            child: ListView.separated(
              key: PageStorageKey<String>('transcript-${widget.key}'),
              controller: controller,
              reverse: true,
              findItemIndexCallback: (key) {
                if (key is! ValueKey<String>) return null;
                return indices[key.value];
              },
              padding: const EdgeInsets.fromLTRB(12, 12, 12, 20),
              itemCount: showEmptyState
                  ? 1
                  : items.length + (showHistoryControl ? 1 : 0),
              separatorBuilder: (_, _) => const SizedBox(height: 10),
              itemBuilder: (context, index) {
                if (showEmptyState) {
                  return const Center(child: Text('No messages yet.'));
                }
                if (index == items.length) {
                  return _HistoryLoadControl(
                    loading:
                        widget.loadingOlder ||
                        (!widget.ready && widget.historyError == null),
                    error: widget.historyError,
                    onRetry: widget.onLoadOlder,
                  );
                }
                final item = items[items.length - 1 - index];
                return KeyedSubtree(
                  key: ValueKey(item.identity),
                  child: _ConversationAnchorMarker(
                    key: _anchorKey(item.identity),
                    child: item.interaction != null
                        ? (item.interaction!.isQuestion
                              ? InlineQuestionCard(
                                  interaction: item.interaction!,
                                )
                              : InlineApprovalCard(approval: item.interaction!))
                        : item.isToolGroup
                        ? ToolActivityGroup(
                            messages: item.toolMessages,
                            active: item.isActiveToolGroup,
                            anchorKeyForTool: (id) =>
                                _anchorKey('tool-entry:$id'),
                            onBeforeResize: _captureAnchors,
                          )
                        : AgentChatBubble(
                            message: item.message!,
                            timing: widget.turnTimings[item.message!.turnId],
                          ),
                  ),
                );
              },
            ),
          ),
        ),
        ListenableBuilder(
          listenable: widget.viewport,
          builder: (context, _) {
            final count = widget.viewport.unseenCount;
            return AnimatedSwitcher(
              duration: const Duration(milliseconds: 140),
              child: count == 0
                  ? const SizedBox.shrink(
                      key: ValueKey('no-new-conversation-items'),
                    )
                  : Align(
                      key: const ValueKey('new-conversation-items'),
                      alignment: Alignment.bottomCenter,
                      child: Padding(
                        padding: const EdgeInsets.only(bottom: 16),
                        child: Semantics(
                          label:
                              '$count new ${count == 1 ? "message" : "messages"}',
                          button: true,
                          child: FilledButton.icon(
                            key: const Key('conversation-new-messages'),
                            onPressed: widget.viewport.showLatest,
                            icon: const Icon(Icons.arrow_downward, size: 16),
                            label: Text(
                              '$count new ${count == 1 ? "message" : "messages"}',
                            ),
                          ),
                        ),
                      ),
                    ),
            );
          },
        ),
      ],
    );
  }
}

class _HistoryLoadControl extends StatelessWidget {
  const _HistoryLoadControl({
    required this.loading,
    required this.error,
    required this.onRetry,
  });

  final bool loading;
  final String? error;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    if (error != null) {
      return _HistoryLoadFailure(message: error!, onRetry: onRetry);
    }
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 12),
      child: Center(
        child: loading
            ? const SizedBox.square(
                dimension: 20,
                child: CircularProgressIndicator(strokeWidth: 2),
              )
            : TextButton.icon(
                key: const Key('conversation-load-older'),
                onPressed: onRetry,
                icon: const Icon(Icons.history, size: 16),
                label: const Text('Load earlier messages'),
              ),
      ),
    );
  }
}

class _HistoryLoadFailure extends StatelessWidget {
  const _HistoryLoadFailure({required this.message, required this.onRetry});

  final String message;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.all(12),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(message, textAlign: TextAlign.center),
          const SizedBox(height: 8),
          OutlinedButton.icon(
            key: const Key('conversation-history-retry'),
            onPressed: onRetry,
            icon: const Icon(Icons.refresh, size: 16),
            label: const Text('Retry'),
          ),
        ],
      ),
    );
  }
}

class ThinkingStatusStrip extends StatefulWidget {
  const ThinkingStatusStrip({required this.visible, super.key});

  final bool visible;

  @override
  State<ThinkingStatusStrip> createState() => _ThinkingStatusStripState();
}

class _ThinkingStatusStripState extends State<ThinkingStatusStrip>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 900),
    );
    if (widget.visible) {
      _controller.repeat();
    }
  }

  @override
  void didUpdateWidget(ThinkingStatusStrip oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.visible && !_controller.isAnimating) {
      _controller.repeat();
    } else if (!widget.visible && _controller.isAnimating) {
      _controller.stop();
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final tokens = context.ditch;
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    if (reduceMotion && _controller.isAnimating) {
      _controller.stop();
    } else if (!reduceMotion && widget.visible && !_controller.isAnimating) {
      _controller.repeat();
    }

    return AnimatedSwitcher(
      duration: reduceMotion
          ? const Duration(milliseconds: 1)
          : const Duration(milliseconds: 170),
      child: widget.visible
          ? Container(
              key: const ValueKey('thinking-status'),
              width: double.infinity,
              padding: const EdgeInsets.fromLTRB(16, 8, 16, 0),
              child: Align(
                alignment: Alignment.centerLeft,
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    color: tokens.waitingSoft,
                    borderRadius: BorderRadius.circular(
                      context.ditch.radiusCompact,
                    ),
                  ),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 7,
                    ),
                    child: AnimatedBuilder(
                      animation: _controller,
                      builder: (context, _) {
                        final dots = reduceMotion
                            ? 1
                            : 1 + (_controller.value * 3).floor();
                        return Text(
                          'Thinking${'.' * dots}',
                          style: Theme.of(context).textTheme.labelLarge
                              ?.copyWith(color: tokens.waiting),
                        );
                      },
                    ),
                  ),
                ),
              ),
            )
          : const SizedBox.shrink(key: ValueKey('thinking-status-hidden')),
    );
  }
}

class ToolActivityGroup extends StatefulWidget {
  const ToolActivityGroup({
    required this.messages,
    required this.active,
    this.anchorKeyForTool,
    this.onBeforeResize,
    super.key,
  });

  final List<AgentChatMessage> messages;
  final bool active;
  final GlobalKey Function(String)? anchorKeyForTool;
  final VoidCallback? onBeforeResize;

  @override
  State<ToolActivityGroup> createState() => _ToolActivityGroupState();
}

class _ToolActivityGroupState extends State<ToolActivityGroup> {
  late bool _expanded;

  @override
  void initState() {
    super.initState();
    _expanded = widget.active;
  }

  @override
  void didUpdateWidget(ToolActivityGroup oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.active && !widget.active) {
      _expanded = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final foreground = colors.onTertiaryContainer;
    final count = widget.messages.length;
    final summary =
        'Tool activity · $count ${count == 1 ? "action" : "actions"}';
    return LayoutBuilder(
      builder: (context, constraints) {
        final maxWidth = constraints.maxWidth < 520
            ? constraints.maxWidth * 0.9
            : (constraints.maxWidth * 0.72).clamp(360.0, 760.0);
        return Align(
          alignment: Alignment.centerLeft,
          child: ConstrainedBox(
            constraints: BoxConstraints(maxWidth: maxWidth),
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: colors.tertiaryContainer,
                borderRadius: BorderRadius.circular(context.ditch.radiusMedium),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Semantics(
                    button: true,
                    expanded: _expanded,
                    label: summary,
                    child: InkWell(
                      key: const Key('tool-activity-toggle'),
                      borderRadius: BorderRadius.circular(
                        context.ditch.radiusMedium,
                      ),
                      onTap: () {
                        widget.onBeforeResize?.call();
                        setState(() => _expanded = !_expanded);
                      },
                      child: Padding(
                        padding: const EdgeInsets.fromLTRB(12, 8, 8, 8),
                        child: Row(
                          children: [
                            Icon(Icons.terminal, size: 16, color: foreground),
                            const SizedBox(width: 7),
                            Expanded(
                              child: Text(
                                summary,
                                style: Theme.of(context).textTheme.labelMedium
                                    ?.copyWith(
                                      color: foreground,
                                      fontWeight: FontWeight.w700,
                                    ),
                              ),
                            ),
                            if (widget.active)
                              Padding(
                                padding: const EdgeInsets.only(right: 6),
                                child: Text(
                                  'Running',
                                  style: Theme.of(context).textTheme.labelSmall
                                      ?.copyWith(color: foreground),
                                ),
                              ),
                            Icon(
                              _expanded
                                  ? Icons.keyboard_arrow_up
                                  : Icons.keyboard_arrow_down,
                              color: foreground,
                            ),
                          ],
                        ),
                      ),
                    ),
                  ),
                  if (_expanded) ...[
                    Divider(
                      height: 1,
                      color: foreground.withValues(alpha: .18),
                    ),
                    Padding(
                      padding: const EdgeInsets.fromLTRB(12, 10, 12, 12),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          for (var index = 0; index < count; index++) ...[
                            _ConversationAnchorMarker(
                              key: widget.anchorKeyForTool?.call(
                                widget.messages[index].identity,
                              ),
                              child: Row(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: [
                                  Expanded(
                                    child: SelectionArea(
                                      child: Text(
                                        widget.messages[index].text,
                                        style: Theme.of(context)
                                            .textTheme
                                            .bodySmall
                                            ?.copyWith(
                                              color: foreground,
                                              height: 1.4,
                                              fontFamily: 'SF Mono',
                                              fontSize: 12.5,
                                            ),
                                      ),
                                    ),
                                  ),
                                  IconButton(
                                    visualDensity: VisualDensity.compact,
                                    tooltip: 'Copy tool action',
                                    icon: const Icon(
                                      Icons.copy_outlined,
                                      size: 15,
                                    ),
                                    onPressed: () => Clipboard.setData(
                                      ClipboardData(
                                        text: widget.messages[index].text,
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ),
                            if (index < count - 1)
                              Divider(
                                height: 16,
                                color: foreground.withValues(alpha: .14),
                              ),
                          ],
                        ],
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

class AgentChatBubble extends StatelessWidget {
  const AgentChatBubble({required this.message, this.timing, super.key});

  final AgentChatMessage message;
  final AgentTurnTiming? timing;

  @override
  Widget build(BuildContext context) {
    final linkContext = ChatLinkScope.maybeOf(context);
    final colors = Theme.of(context).colorScheme;
    final (
      label,
      icon,
      foreground,
      background,
      alignment,
    ) = switch (message.role) {
      ChatMessageRole.user => (
        'You',
        Icons.person_outline,
        colors.onPrimaryContainer,
        colors.primaryContainer,
        Alignment.centerRight,
      ),
      ChatMessageRole.assistant => (
        'Codex',
        Icons.smart_toy_outlined,
        colors.onSurface,
        context.ditch.surfaceHover,
        Alignment.centerLeft,
      ),
      ChatMessageRole.tool => (
        'Tool',
        Icons.terminal,
        colors.onTertiaryContainer,
        colors.tertiaryContainer,
        Alignment.centerLeft,
      ),
      ChatMessageRole.system => (
        'Ditch',
        Icons.info_outline,
        colors.onSecondaryContainer,
        colors.secondaryContainer,
        Alignment.centerLeft,
      ),
    };

    final localTime = message.createdAt.toLocal();
    final localizations = MaterialLocalizations.of(context);
    final time = localizations.formatTimeOfDay(
      TimeOfDay.fromDateTime(localTime),
      alwaysUse24HourFormat: MediaQuery.alwaysUse24HourFormatOf(context),
    );
    final showTime =
        message.role == ChatMessageRole.user ||
        message.role == ChatMessageRole.assistant;
    final footer = timing?.footerMessageId == message.identity ? timing : null;
    return LayoutBuilder(
      builder: (context, constraints) {
        final availableWidth = constraints.maxWidth;
        final maxBubbleWidth = availableWidth < 520
            ? availableWidth * 0.86
            : (availableWidth * 0.68).clamp(340.0, 720.0);
        final bubble = DecoratedBox(
          decoration: BoxDecoration(
            color: background,
            borderRadius: BorderRadius.circular(context.ditch.radiusMedium),
          ),
          child: Padding(
            padding: const EdgeInsets.all(12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Wrap(
                  spacing: 6,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Icon(icon, size: 16, color: foreground),
                    Text(
                      label,
                      style: Theme.of(context).textTheme.labelMedium?.copyWith(
                        color: foreground,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (showTime)
                      Tooltip(
                        message:
                            "${localizations.formatFullDate(localTime)} · $time",
                        child: Text(
                          time,
                          style: Theme.of(context).textTheme.labelSmall
                              ?.copyWith(
                                color: foreground.withValues(alpha: 0.75),
                              ),
                        ),
                      ),
                    IconButton(
                      visualDensity: VisualDensity.compact,
                      tooltip: 'Copy message',
                      icon: const Icon(Icons.copy_outlined, size: 16),
                      onPressed: () =>
                          Clipboard.setData(ClipboardData(text: message.text)),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                if (message.role == ChatMessageRole.assistant)
                  AssistantMessageContent(
                    text: message.text,
                    projectPath: linkContext?.projectPath,
                    isRemote: linkContext?.isRemote ?? false,
                    remoteHost: linkContext?.remoteHost,
                  )
                else if (message.role == ChatMessageRole.tool)
                  SelectionArea(
                    child: Text(
                      message.text,
                      style: Theme.of(context).textTheme.bodySmall?.copyWith(
                        color: foreground,
                        height: 1.4,
                        fontFamily: 'SF Mono',
                        fontSize: 12.5,
                      ),
                    ),
                  )
                else
                  SelectionArea(
                    child: Text(
                      message.text,
                      style: Theme.of(context).textTheme.bodyMedium?.copyWith(
                        color: foreground,
                        height: 1.45,
                        fontSize: 14,
                      ),
                    ),
                  ),
              ],
            ),
          ),
        );
        return Align(
          alignment: alignment,
          child: ConstrainedBox(
            constraints: BoxConstraints(maxWidth: maxBubbleWidth),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: message.role == ChatMessageRole.user
                  ? CrossAxisAlignment.end
                  : CrossAxisAlignment.start,
              children: [
                bubble,
                if (footer != null)
                  Padding(
                    padding: const EdgeInsets.fromLTRB(12, 4, 12, 0),
                    child: Text(
                      _turnTimingLabel(footer),
                      style: Theme.of(context).textTheme.labelSmall?.copyWith(
                        color: context.ditch.mutedText,
                      ),
                    ),
                  ),
              ],
            ),
          ),
        );
      },
    );
  }

  String _turnTimingLabel(AgentTurnTiming timing) {
    final elapsed = timing.elapsed;
    final hours = elapsed.inHours;
    final minutes = elapsed.inMinutes.remainder(60);
    final seconds = elapsed.inSeconds.remainder(60);
    final units = [
      if (hours > 0) "${hours}h",
      if (minutes > 0) "${minutes}m",
      if (seconds > 0) "${seconds}s",
    ];
    final verb = switch (timing.outcome) {
      AgentTurnOutcome.completed => "Completed in",
      AgentTurnOutcome.interrupted => "Stopped after",
      AgentTurnOutcome.failed => "Failed after",
    };
    return "$verb ${units.isEmpty ? "<1s" : units.join(" ")}";
  }
}

class ProjectWorkspaceSplit extends StatelessWidget {
  const ProjectWorkspaceSplit({
    required this.agents,
    this.resizeHandle,
    this.inspector,
    super.key,
  });

  final Widget agents;
  final Widget? resizeHandle;
  final Widget? inspector;

  @override
  Widget build(BuildContext context) => Row(
    children: [
      Expanded(child: agents),
      if (inspector case final pane?) ...[
        resizeHandle ?? const VerticalDivider(width: 1),
        pane,
      ],
    ],
  );
}

class ProjectToolsPanel extends StatefulWidget {
  const ProjectToolsPanel({
    required this.width,
    required this.projectId,
    required this.terminal,
    required this.files,
    required this.showFiles,
    required this.onEnsureTerminal,
    this.onStartTerminal,
    required this.onEnsureFiles,
    required this.presentation,
    required this.presentedTool,
    required this.dockedTerminalExpanded,
    required this.dockedFilesExpanded,
    required this.onToggleDocked,
    required this.onToggleFiles,
    required this.onPresentationChanged,
    required this.onToolPresentationChanged,
    required this.onToggleDirectory,
    required this.onOpenFile,
    required this.onRevealFile,
    required this.onCopyFilePath,
    required this.onBackToFiles,
    required this.onSaveFile,
    required this.onReloadFile,
    required this.onOverwriteFile,
    required this.onRefreshFiles,
    super.key,
  });

  final double width;
  final String? projectId;
  final ProjectTerminalSession? terminal;
  final ProjectFilesState? files;
  final bool showFiles;
  final Future<void> Function() onEnsureTerminal;
  final VoidCallback? onStartTerminal;
  final Future<void> Function() onEnsureFiles;
  final TerminalPresentation presentation;
  final WorkspaceToolKind presentedTool;
  final bool dockedTerminalExpanded;
  final bool dockedFilesExpanded;
  final VoidCallback onToggleDocked;
  final VoidCallback onToggleFiles;
  final ValueChanged<TerminalPresentation> onPresentationChanged;
  final void Function(WorkspaceToolKind, TerminalPresentation)
  onToolPresentationChanged;
  final ValueChanged<ProjectFileEntry> onToggleDirectory;
  final ValueChanged<ProjectFileEntry> onOpenFile;
  final ValueChanged<ProjectFileEntry> onRevealFile;
  final ValueChanged<ProjectFileEntry> onCopyFilePath;
  final VoidCallback? onBackToFiles;
  final VoidCallback? onSaveFile;
  final VoidCallback? onReloadFile;
  final VoidCallback? onOverwriteFile;
  final VoidCallback onRefreshFiles;

  @override
  State<ProjectToolsPanel> createState() => _ProjectToolsPanelState();
}

class _ProjectToolsPanelState extends State<ProjectToolsPanel> {
  @override
  void initState() {
    super.initState();
    if (widget.terminal == null && widget.onStartTerminal == null) {
      WidgetsBinding.instance.addPostFrameCallback(
        (_) => widget.onEnsureTerminal(),
      );
    }
    WidgetsBinding.instance.addPostFrameCallback((_) => widget.onEnsureFiles());
  }

  @override
  void didUpdateWidget(ProjectToolsPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.terminal == null &&
        widget.onStartTerminal == null &&
        oldWidget.terminal?.projectId != widget.terminal?.projectId) {
      WidgetsBinding.instance.addPostFrameCallback(
        (_) => widget.onEnsureTerminal(),
      );
    }
    if (oldWidget.projectId != widget.projectId) {
      WidgetsBinding.instance.addPostFrameCallback(
        (_) => widget.onEnsureFiles(),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final terminal = widget.terminal;
    if (widget.presentation == TerminalPresentation.vertical) {
      return SizedBox(
        width: widget.width,
        child:
            widget.presentedTool == WorkspaceToolKind.editor &&
                widget.files?.document != null
            ? ProjectFileEditorSurface(
                files: widget.files!,
                presentation: widget.presentation,
                onBack: widget.onBackToFiles!,
                onSave: widget.onSaveFile!,
                onReload: widget.onReloadFile!,
                onOverwrite: widget.onOverwriteFile!,
                onPresentationChanged: (value) => widget
                    .onToolPresentationChanged(WorkspaceToolKind.editor, value),
              )
            : ProjectTerminalSurface(
                terminal: terminal,
                onStartTerminal: widget.onStartTerminal,
                presentation: widget.presentation,
                onTitleTap: () =>
                    widget.onPresentationChanged(TerminalPresentation.docked),
                onPresentationChanged: widget.onPresentationChanged,
              ),
      );
    }
    return SizedBox(
      width: widget.width,
      child: Column(
        children: [
          ProjectTerminalHeader(
            terminal: terminal,
            terminalAvailable: terminal != null,
            expanded: widget.dockedTerminalExpanded,
            presentation: widget.presentation,
            onTitleTap: widget.onToggleDocked,
            onPresentationChanged: widget.onPresentationChanged,
          ),
          if (widget.dockedTerminalExpanded)
            Expanded(
              child: ProjectTerminalBody(
                terminal: terminal,
                onStartTerminal: widget.onStartTerminal,
              ),
            ),
          if (widget.showFiles) ...[
            ProjectFilesHeader(
              expanded: widget.dockedFilesExpanded,
              hasDocument: widget.files?.document != null,
              onTitleTap: widget.onToggleFiles,
              onRefresh: widget.onRefreshFiles,
            ),
            if (widget.dockedFilesExpanded)
              Expanded(
                child: ProjectFilesBody(
                  files: widget.files,
                  presentation: widget.presentation,
                  onToggleDirectory: widget.onToggleDirectory,
                  onOpenFile: widget.onOpenFile,
                  onRevealFile: widget.onRevealFile,
                  onCopyFilePath: widget.onCopyFilePath,
                  onBack: widget.onBackToFiles,
                  onSave: widget.onSaveFile,
                  onReload: widget.onReloadFile,
                  onOverwrite: widget.onOverwriteFile,
                  onPresentationChanged: (value) =>
                      widget.onToolPresentationChanged(
                        WorkspaceToolKind.editor,
                        value,
                      ),
                ),
              ),
          ],
          if (!widget.showFiles)
            const Expanded(child: SizedBox())
          else if (!widget.dockedTerminalExpanded &&
              !widget.dockedFilesExpanded)
            const Spacer(),
        ],
      ),
    );
  }
}

class ProjectFilesHeader extends StatelessWidget {
  const ProjectFilesHeader({
    required this.expanded,
    required this.hasDocument,
    required this.onTitleTap,
    required this.onRefresh,
    super.key,
  });

  final bool expanded;
  final bool hasDocument;
  final VoidCallback onTitleTap;
  final VoidCallback onRefresh;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: context.ditch.inspector,
      child: SizedBox(
        height: 44,
        child: Row(
          children: [
            Expanded(
              child: InkWell(
                onTap: onTitleTap,
                child: Padding(
                  padding: const EdgeInsets.only(left: 14),
                  child: Row(
                    children: [
                      Icon(
                        expanded ? Icons.expand_more : Icons.chevron_right,
                        size: 18,
                      ),
                      const SizedBox(width: 6),
                      const Icon(Icons.folder_outlined, size: 17),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          hasDocument ? 'Editor' : 'File Explorer',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
            IconButton(
              key: const Key('files-refresh'),
              tooltip: 'Refresh files',
              onPressed: onRefresh,
              icon: const Icon(Icons.refresh, size: 18),
            ),
            const SizedBox(width: 4),
          ],
        ),
      ),
    );
  }
}

class ProjectFilesBody extends StatelessWidget {
  const ProjectFilesBody({
    required this.files,
    required this.presentation,
    required this.onToggleDirectory,
    required this.onOpenFile,
    required this.onRevealFile,
    required this.onCopyFilePath,
    required this.onBack,
    required this.onSave,
    required this.onReload,
    required this.onOverwrite,
    required this.onPresentationChanged,
    this.onCloseEditor,
    super.key,
  });

  final ProjectFilesState? files;
  final TerminalPresentation presentation;
  final ValueChanged<ProjectFileEntry> onToggleDirectory;
  final ValueChanged<ProjectFileEntry> onOpenFile;
  final ValueChanged<ProjectFileEntry>? onRevealFile;
  final ValueChanged<ProjectFileEntry> onCopyFilePath;
  final VoidCallback? onBack;
  final VoidCallback? onSave;
  final VoidCallback? onReload;
  final VoidCallback? onOverwrite;
  final ValueChanged<TerminalPresentation> onPresentationChanged;
  final VoidCallback? onCloseEditor;

  Future<void> _showContextMenu(
    BuildContext context,
    TapDownDetails details,
    ProjectFileEntry entry,
  ) async {
    final overlay = Overlay.of(context).context.findRenderObject() as RenderBox;
    final position = overlay.globalToLocal(details.globalPosition);
    final copyPath = await showMenu<bool>(
      context: context,
      position: RelativeRect.fromRect(
        position & Size.zero,
        Offset.zero & overlay.size,
      ),
      items: const [PopupMenuItem(value: true, child: Text('Copy Path'))],
    );
    if (copyPath == true) onCopyFilePath(entry);
  }

  List<(ProjectFileEntry, int)> _visibleEntries(ProjectFilesState state) {
    final visible = <(ProjectFileEntry, int)>[];
    void append(String directory, int depth) {
      for (final entry in state.directories[directory] ?? const []) {
        visible.add((entry, depth));
        if (entry.isDirectory &&
            state.expandedDirectories.contains(entry.relativePath)) {
          append(entry.relativePath, depth + 1);
        }
      }
    }

    append('', 0);
    return visible;
  }

  @override
  Widget build(BuildContext context) {
    final state = files;
    if (state == null) return const Center(child: Text('Select a project.'));
    final document = state.document;
    if (document != null) {
      return ProjectFileEditorBody(
        document: document,
        presentation: presentation,
        onBack: onBack!,
        onSave: onSave!,
        onReload: onReload!,
        onOverwrite: onOverwrite,
        onPresentationChanged: onPresentationChanged,
        onClose: onCloseEditor,
      );
    }
    if (!state.directories.containsKey('') &&
        state.loadingDirectories.contains('')) {
      return const Center(child: CircularProgressIndicator());
    }
    final entries = _visibleEntries(state);
    return Column(
      children: [
        if (state.error != null)
          Padding(
            padding: const EdgeInsets.all(10),
            child: Text(
              state.error!,
              style: TextStyle(color: context.ditch.error),
            ),
          ),
        Expanded(
          child: entries.isEmpty
              ? const Center(child: Text('No files to show.'))
              : ListView.builder(
                  key: const Key('project-file-tree'),
                  primary: false,
                  itemCount: entries.length,
                  itemBuilder: (context, index) {
                    final (entry, depth) = entries[index];
                    final expanded = state.expandedDirectories.contains(
                      entry.relativePath,
                    );
                    final loading = state.loadingDirectories.contains(
                      entry.relativePath,
                    );
                    return GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onSecondaryTapDown: (details) =>
                          _showContextMenu(context, details, entry),
                      child: ListTile(
                        dense: true,
                        contentPadding: EdgeInsets.only(
                          left: 10 + depth * 16,
                          right: 8,
                        ),
                        leading: loading
                            ? const SizedBox.square(
                                dimension: 16,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : Icon(
                                entry.isDirectory
                                    ? expanded
                                          ? Icons.folder_open_outlined
                                          : Icons.folder_outlined
                                    : entry.isFile
                                    ? Icons.description_outlined
                                    : Icons.link,
                                size: 17,
                              ),
                        title: Text(
                          entry.name,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(fontSize: 13),
                        ),
                        trailing: onRevealFile == null
                            ? null
                            : IconButton(
                                tooltip: 'Reveal in Finder',
                                visualDensity: VisualDensity.compact,
                                onPressed: () => onRevealFile!(entry),
                                icon: const Icon(Icons.open_in_new, size: 15),
                              ),
                        onTap: entry.isDirectory
                            ? () => onToggleDirectory(entry)
                            : entry.isFile
                            ? () => onOpenFile(entry)
                            : null,
                      ),
                    );
                  },
                ),
        ),
      ],
    );
  }
}

class ProjectFileEditorSurface extends StatelessWidget {
  const ProjectFileEditorSurface({
    required this.files,
    required this.presentation,
    required this.onBack,
    required this.onSave,
    required this.onReload,
    required this.onOverwrite,
    required this.onPresentationChanged,
    this.onClose,
    super.key,
  });

  final ProjectFilesState files;
  final TerminalPresentation presentation;
  final VoidCallback onBack;
  final VoidCallback onSave;
  final VoidCallback onReload;
  final VoidCallback onOverwrite;
  final ValueChanged<TerminalPresentation> onPresentationChanged;
  final VoidCallback? onClose;

  @override
  Widget build(BuildContext context) {
    final document = files.document!;
    return ColoredBox(
      color: context.ditch.workspace,
      child: ProjectFileEditorBody(
        document: document,
        presentation: presentation,
        onBack: onBack,
        onSave: onSave,
        onReload: onReload,
        onOverwrite: onOverwrite,
        onPresentationChanged: onPresentationChanged,
        onClose: onClose,
      ),
    );
  }
}

class ProjectFileEditorBody extends StatelessWidget {
  const ProjectFileEditorBody({
    required this.document,
    required this.presentation,
    required this.onBack,
    required this.onSave,
    required this.onReload,
    required this.onOverwrite,
    required this.onPresentationChanged,
    this.onClose,
    super.key,
  });

  final ProjectEditorDocument document;
  final TerminalPresentation presentation;
  final VoidCallback onBack;
  final VoidCallback onSave;
  final VoidCallback onReload;
  final VoidCallback? onOverwrite;
  final ValueChanged<TerminalPresentation> onPresentationChanged;
  final VoidCallback? onClose;

  void _toggle(TerminalPresentation target) {
    onPresentationChanged(
      presentation == target ? TerminalPresentation.docked : target,
    );
  }

  @override
  Widget build(BuildContext context) {
    return CallbackShortcuts(
      bindings: {
        if (!document.readOnly)
          const SingleActivator(LogicalKeyboardKey.keyS, meta: true): onSave,
      },
      child: Column(
        children: [
          Material(
            color: context.ditch.inspector,
            child: SizedBox(
              height: 44,
              child: Row(
                children: [
                  IconButton(
                    key: const Key('editor-back'),
                    tooltip: 'Back to file tree',
                    onPressed: onBack,
                    icon: const Icon(Icons.arrow_back, size: 18),
                  ),
                  Expanded(
                    child: Text(
                      '${document.dirty ? '● ' : ''}${document.relativePath}',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontSize: 13),
                    ),
                  ),
                  IconButton(
                    key: const Key('editor-save'),
                    tooltip: document.readOnly
                        ? 'Remote files are read-only'
                        : 'Save file (⌘S)',
                    onPressed:
                        !document.readOnly && document.dirty && !document.saving
                        ? onSave
                        : null,
                    icon: document.saving
                        ? const SizedBox.square(
                            dimension: 16,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : const Icon(Icons.save_outlined, size: 18),
                  ),
                  IconButton(
                    key: const Key('editor-expand-horizontal'),
                    tooltip: 'Expand editor horizontally',
                    onPressed: () => _toggle(TerminalPresentation.horizontal),
                    icon: const Icon(Icons.swap_horiz, size: 18),
                  ),
                  IconButton(
                    key: const Key('editor-expand-vertical'),
                    tooltip: 'Expand editor vertically',
                    onPressed: () => _toggle(TerminalPresentation.vertical),
                    icon: const Icon(Icons.swap_vert, size: 18),
                  ),
                  IconButton(
                    key: const Key('editor-maximize'),
                    tooltip: 'Maximize editor',
                    onPressed: () => _toggle(TerminalPresentation.maximized),
                    icon: const Icon(Icons.fullscreen, size: 19),
                  ),
                  if (onClose != null)
                    IconButton(
                      key: const Key('editor-maximize-close'),
                      tooltip: 'Restore editor',
                      onPressed: onClose,
                      icon: const Icon(Icons.close, size: 18),
                    ),
                ],
              ),
            ),
          ),
          if (document.error != null)
            Material(
              color: context.ditch.error.withValues(alpha: .10),
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 8,
                ),
                child: Row(
                  children: [
                    Expanded(child: Text(document.error!)),
                    TextButton(
                      onPressed: onReload,
                      child: const Text('Reload'),
                    ),
                    if (document.conflict && onOverwrite != null)
                      TextButton(
                        onPressed: onOverwrite,
                        child: const Text('Overwrite'),
                      ),
                  ],
                ),
              ),
            ),
          Expanded(
            child: Padding(
              padding: const EdgeInsets.all(10),
              child: TextField(
                key: const Key('project-file-editor'),
                controller: document.controller,
                readOnly: document.readOnly,
                expands: true,
                maxLines: null,
                minLines: null,
                keyboardType: TextInputType.multiline,
                textAlignVertical: TextAlignVertical.top,
                style: const TextStyle(
                  fontFamily: 'SF Mono',
                  fontSize: 13,
                  height: 1.45,
                ),
                decoration: const InputDecoration(
                  border: OutlineInputBorder(),
                  contentPadding: EdgeInsets.all(12),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class ProjectTerminalSurface extends StatelessWidget {
  const ProjectTerminalSurface({
    required this.terminal,
    required this.presentation,
    required this.onTitleTap,
    required this.onPresentationChanged,
    this.onClose,
    this.onStartTerminal,
    super.key,
  });

  final ProjectTerminalSession? terminal;
  final TerminalPresentation presentation;
  final VoidCallback onTitleTap;
  final ValueChanged<TerminalPresentation> onPresentationChanged;
  final VoidCallback? onClose;
  final VoidCallback? onStartTerminal;

  @override
  Widget build(BuildContext context) {
    final terminalTheme = ditchTerminalTheme(context);
    return ColoredBox(
      color: terminalTheme.background,
      child: Column(
        children: [
          ProjectTerminalHeader(
            terminal: terminal,
            terminalAvailable: terminal != null,
            expanded: true,
            presentation: presentation,
            onTitleTap: onTitleTap,
            onPresentationChanged: onPresentationChanged,
            onClose: onClose,
          ),
          Expanded(
            child: ProjectTerminalBody(
              terminal: terminal,
              onStartTerminal: onStartTerminal,
              onEscape: presentation == TerminalPresentation.maximized
                  ? onClose
                  : null,
            ),
          ),
        ],
      ),
    );
  }
}

class ProjectTerminalBody extends StatelessWidget {
  const ProjectTerminalBody({
    required this.terminal,
    this.onEscape,
    this.onStartTerminal,
    super.key,
  });
  final ProjectTerminalSession? terminal;
  final VoidCallback? onEscape;
  final VoidCallback? onStartTerminal;

  static Future<void> restartTerminal(
    BuildContext context,
    ProjectTerminalSession session,
  ) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Restart terminal?'),
        content: const Text(
          'This terminates the current shell and its running work, and starts a clean terminal. Scrollback will be cleared.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Restart Terminal'),
          ),
        ],
      ),
    );
    if (confirmed == true) await session.restart();
  }

  @override
  Widget build(BuildContext context) {
    final session = terminal;
    if (session == null) {
      return Center(
        child: onStartTerminal == null
            ? const Text('Starting project shell…')
            : TextButton.icon(
                onPressed: onStartTerminal,
                icon: const Icon(Icons.terminal, size: 16),
                label: const Text('Open terminal'),
              ),
      );
    }
    return ListenableBuilder(
      listenable: session,
      builder: (context, _) => TerminalView(
        session.terminal,
        key: session.viewKey,
        controller: session.viewController,
        focusNode: session.focusNode,
        readOnly: !session.acceptsInput,
        autofocus: false,
        theme: ditchTerminalTheme(context),
        padding: const EdgeInsets.all(8),
        // Focused terminal applications own Escape, including Vim Insert mode.
      ),
    );
  }
}

TerminalTheme ditchTerminalTheme(BuildContext context) {
  final tokens = context.ditch;
  final dark = Theme.of(context).brightness == Brightness.dark;
  return TerminalTheme(
    cursor: tokens.accent,
    selection: tokens.accent.withValues(alpha: 0.30),
    foreground: dark ? const Color(0xffeef0f4) : const Color(0xff272d39),
    background: dark ? const Color(0xff090c12) : const Color(0xfff7f6f2),
    black: dark ? const Color(0xff111620) : const Color(0xff272d39),
    red: tokens.error,
    green: tokens.success,
    yellow: tokens.waiting,
    blue: tokens.running,
    magenta: dark ? const Color(0xffd7a7f2) : const Color(0xff7f3ca3),
    cyan: dark ? const Color(0xff7fd8df) : const Color(0xff167078),
    white: dark ? const Color(0xffeef0f4) : const Color(0xfff7f6f2),
    brightBlack: tokens.muted,
    brightRed: dark ? const Color(0xffffaaa0) : const Color(0xffd55245),
    brightGreen: dark ? const Color(0xff91e2b9) : const Color(0xff249361),
    brightYellow: dark ? const Color(0xffffca79) : const Color(0xffba6e08),
    brightBlue: dark ? const Color(0xffc7d5ff) : const Color(0xff4469bb),
    brightMagenta: dark ? const Color(0xffe6bef7) : const Color(0xff9852b8),
    brightCyan: dark ? const Color(0xffa0eaf0) : const Color(0xff238891),
    brightWhite: tokens.ink,
    searchHitBackground: tokens.accentSoft,
    searchHitBackgroundCurrent: tokens.accent,
    searchHitForeground: const Color(0xff17120d),
  );
}

class ProjectTerminalHeader extends StatelessWidget {
  const ProjectTerminalHeader({
    required this.terminalAvailable,
    required this.expanded,
    required this.presentation,
    required this.onTitleTap,
    required this.onPresentationChanged,
    this.onClose,
    this.terminal,
    this.canRestoreShell = true,
    this.canRestart = true,
    this.showUnavailableIndicator = true,
    this.terminalAction,
    this.showPresentationActions = true,
    super.key,
  });

  final ProjectTerminalSession? terminal;
  final bool terminalAvailable;
  final bool expanded;
  final TerminalPresentation presentation;
  final VoidCallback onTitleTap;
  final ValueChanged<TerminalPresentation> onPresentationChanged;
  final VoidCallback? onClose;
  final bool canRestoreShell;
  final bool canRestart;
  final bool showUnavailableIndicator;
  final Widget? terminalAction;
  final bool showPresentationActions;

  void _toggle(TerminalPresentation target) {
    onPresentationChanged(
      presentation == target ? TerminalPresentation.docked : target,
    );
  }

  @override
  Widget build(BuildContext context) {
    return Material(
      color: context.ditch.inspector,
      child: SizedBox(
        height: 44,
        child: Row(
          children: [
            if (onClose != null)
              IconButton(
                key: const Key('terminal-maximize-close'),
                tooltip: 'Restore terminal',
                onPressed: onClose,
                icon: const Icon(Icons.close, size: 18),
              ),
            Expanded(
              child: InkWell(
                onTap: onTitleTap,
                child: LayoutBuilder(
                  builder: (context, constraints) => Padding(
                    padding: EdgeInsets.only(left: onClose == null ? 14 : 4),
                    child: Row(
                      children: [
                        Icon(
                          expanded ? Icons.expand_more : Icons.chevron_right,
                          size: 18,
                        ),
                        const SizedBox(width: 6),
                        if (constraints.maxWidth >= 128) ...[
                          if (terminal
                              case final ProjectTerminalSession session)
                            _ProjectTerminalStatus(
                              session: session,
                              showIdle: true,
                              canRestoreShell: canRestoreShell,
                            )
                          else
                            const Icon(Icons.terminal, size: 17),
                          const SizedBox(width: 8),
                        ],
                        const Expanded(
                          child: Text(
                            'Terminal',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                        if (constraints.maxWidth < 128)
                          if (terminal
                              case final ProjectTerminalSession session)
                            _ProjectTerminalStatus(
                              session: session,
                              canRestoreShell: canRestoreShell,
                            ),
                        if (showUnavailableIndicator &&
                            !terminalAvailable &&
                            constraints.maxWidth >= 96) ...[
                          const SizedBox(width: 6),
                          const Icon(Icons.more_horiz, size: 18),
                        ],
                      ],
                    ),
                  ),
                ),
              ),
            ),
            if (terminalAction case final Widget action)
              action
            else if (terminal case final ProjectTerminalSession session
                when canRestart)
              ListenableBuilder(
                listenable: session,
                builder: (context, _) => IconButton(
                  key: const Key('terminal-restart'),
                  tooltip: 'Restart terminal',
                  onPressed:
                      session.isRestarting ||
                          session.state == ProjectTerminalState.connecting
                      ? null
                      : () => unawaited(
                          ProjectTerminalBody.restartTerminal(context, session),
                        ),
                  icon: const Icon(Icons.refresh, size: 18),
                ),
              ),
            if (showPresentationActions) ...[
              IconButton(
                key: const Key('terminal-expand-horizontal'),
                tooltip: 'Expand terminal horizontally',
                onPressed: () => _toggle(TerminalPresentation.horizontal),
                icon: Icon(
                  Icons.swap_horiz,
                  size: 18,
                  color: presentation == TerminalPresentation.horizontal
                      ? context.ditch.accent
                      : null,
                ),
              ),
              IconButton(
                key: const Key('terminal-expand-vertical'),
                tooltip: 'Expand terminal vertically',
                onPressed: () => _toggle(TerminalPresentation.vertical),
                icon: Icon(
                  Icons.swap_vert,
                  size: 18,
                  color: presentation == TerminalPresentation.vertical
                      ? context.ditch.accent
                      : null,
                ),
              ),
              IconButton(
                key: const Key('terminal-maximize'),
                tooltip: 'Maximize terminal',
                onPressed: () => _toggle(TerminalPresentation.maximized),
                icon: Icon(
                  Icons.fullscreen,
                  size: 19,
                  color: presentation == TerminalPresentation.maximized
                      ? context.ditch.accent
                      : null,
                ),
              ),
            ],
            const SizedBox(width: 4),
          ],
        ),
      ),
    );
  }
}

/// Recovery details belong to the header; the PTY viewport never changes size.
class _ProjectTerminalStatus extends StatelessWidget {
  const _ProjectTerminalStatus({
    required this.session,
    this.showIdle = false,
    this.canRestoreShell = true,
  });
  final ProjectTerminalSession session;
  final bool showIdle;
  final bool canRestoreShell;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: session,
    builder: (context, _) {
      final status = session.outputGap
          ? 'Output was lost. The screen is preserved. Restart terminal to continue.'
          : session.message ??
                switch (session.state) {
                  ProjectTerminalState.connecting =>
                    'Connecting to the project shell…',
                  ProjectTerminalState.disconnected => 'Terminal disconnected.',
                  ProjectTerminalState.exited =>
                    'Shell exited. Restart terminal to open a new shell.',
                  ProjectTerminalState.failed => 'Terminal connection failed.',
                  ProjectTerminalState.ready =>
                    session.uncertainDelivery
                        ? 'Input delivery is uncertain. Inspect the shell before resuming.'
                        : null,
                };
      if (status == null) {
        return showIdle
            ? const Icon(Icons.terminal, size: 17)
            : const SizedBox.shrink();
      }
      final canReconnect =
          canRestoreShell &&
          !session.outputGap &&
          !session.isRestarting &&
          (session.state == ProjectTerminalState.disconnected ||
              session.state == ProjectTerminalState.failed);
      final canResume =
          canRestoreShell &&
          !session.outputGap &&
          session.state == ProjectTerminalState.ready &&
          session.uncertainDelivery;
      final indicator = Icon(
        session.state == ProjectTerminalState.connecting
            ? Icons.sync
            : Icons.info_outline,
        size: 16,
        color: context.ditch.muted,
      );
      if (!canReconnect && !canResume) {
        return Tooltip(
          key: const Key('terminal-status'),
          message: status,
          child: indicator,
        );
      }
      return PopupMenuButton<String>(
        key: const Key('terminal-status'),
        tooltip: status,
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 8),
          child: indicator,
        ),
        itemBuilder: (_) => [
          PopupMenuItem<String>(
            enabled: false,
            child: SizedBox(width: 240, child: Text(status)),
          ),
          PopupMenuItem<String>(
            value: canResume ? 'resume' : 'reconnect',
            child: Text(canResume ? 'Resume input' : 'Reconnect'),
          ),
        ],
        onSelected: (action) =>
            unawaited(session.reconnect(resumeInput: action == 'resume')),
      );
    },
  );
}

enum AddProjectKind { local, remote, github }

class AddProjectKindDialog extends StatelessWidget {
  const AddProjectKindDialog({this.hostName, super.key});

  final String? hostName;

  @override
  Widget build(BuildContext context) => AlertDialog(
    scrollable: true,
    title: const Text('Add Project'),
    content: SizedBox(
      width: 480,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          const Text(projectWriteDisclosure),
          const SizedBox(height: 12),
          ListTile(
            leading: const Icon(Icons.laptop_mac_outlined),
            title: const Text('Local Project'),
            subtitle: Text(
              hostName == null ? 'Runs on this Mac' : 'Runs on $hostName',
            ),
            onTap: () => Navigator.pop(context, AddProjectKind.local),
          ),
          const SizedBox(height: 8),
          ListTile(
            leading: const GitHubMark(size: 24),
            title: const Text('GitHub'),
            subtitle: Text(
              hostName == null
                  ? 'Clone a repository onto this Mac'
                  : 'Clone a repository onto $hostName',
            ),
            onTap: () => Navigator.pop(context, AddProjectKind.github),
          ),
          const SizedBox(height: 8),
          ListTile(
            leading: const Icon(Icons.dns_outlined),
            title: const Text('Remote Project'),
            subtitle: Text(
              hostName == null
                  ? 'Runs on a machine over SSH'
                  : 'Connects over SSH from $hostName',
            ),
            onTap: () => Navigator.pop(context, AddProjectKind.remote),
          ),
        ],
      ),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Cancel'),
      ),
    ],
  );
}

bool remoteSetupCheckHasState(
  Map<String, dynamic> setup, {
  required String key,
  required String state,
}) {
  final checks = setup['checks'];
  return checks is List &&
      checks.whereType<Map>().any(
        (item) => item['key'] == key && item['state'] == state,
      );
}

bool remoteSetupReadyForExecution(
  Map<String, dynamic> setup, {
  required bool requireCodexSandbox,
  bool requireOpenAIAuth = true,
}) =>
    (requireOpenAIAuth
        ? setup['ready'] == true
        : remoteSetupCheckHasState(
            setup,
            key: 'oss_execution',
            state: 'ready',
          )) &&
    (!requireCodexSandbox ||
        remoteSetupCheckHasState(setup, key: 'codex_sandbox', state: 'ready'));

bool remoteSetupShouldConfigureSandbox(
  Map<String, dynamic> setup, {
  required bool repairOnly,
  required bool requireCodexSandbox,
  required bool alreadyOffered,
}) =>
    !repairOnly &&
    requireCodexSandbox &&
    !alreadyOffered &&
    remoteSetupCheckHasState(setup, key: 'runtime', state: 'ready') &&
    remoteSetupCheckHasState(
      setup,
      key: 'codex_sandbox',
      state: 'install_available',
    );

class AddRemoteProjectDialog extends StatefulWidget {
  const AddRemoteProjectDialog({
    required this.client,
    this.initialAlias,
    this.initialSetup,
    this.repairOnly = false,
    this.requireCodexSandbox = false,
    this.requireOpenAIAuth = true,
    this.hostName,
    super.key,
  });
  final RemoteProjectSetupClient client;
  final String? initialAlias;
  final Map<String, dynamic>? initialSetup;
  final bool repairOnly;
  final bool requireCodexSandbox;
  final bool requireOpenAIAuth;
  final String? hostName;

  @override
  State<AddRemoteProjectDialog> createState() => _AddRemoteProjectDialogState();
}

class _AddRemoteProjectDialogState extends State<AddRemoteProjectDialog> {
  final _password = TextEditingController();
  final _path = TextEditingController();
  final _name = TextEditingController();
  String? _inferredName;
  List<Map<String, dynamic>> _hosts = const [];
  List<Map<String, dynamic>> _entries = const [];
  Map<String, dynamic>? _setup;
  String? _alias;
  String? _error;
  bool _busy = true;
  bool _selectingDirectory = false;
  bool _sandboxSetupOffered = false;
  bool _remember = false;
  ProjectGitPolicy _gitPolicy = ProjectGitPolicy.requireRepository;

  @override
  void initState() {
    super.initState();
    _alias = widget.initialAlias;
    _setup = widget.initialSetup;
    if (widget.initialSetup != null) {
      _busy = widget.initialSetup!['connection_state'] == 'updating';
      if (_busy) unawaited(_followRuntimeUpdate(widget.initialSetup!));
    } else if (widget.repairOnly && widget.initialAlias != null) {
      unawaited(_check());
    } else {
      unawaited(_loadHosts());
    }
  }

  @override
  void dispose() {
    _password.dispose();
    _path.dispose();
    _name.dispose();
    super.dispose();
  }

  Future<void> _loadHosts() async {
    try {
      final hosts = await widget.client.discoverSshHosts();
      if (mounted) {
        setState(() {
          _hosts = hosts;
          _busy = false;
        });
      }
    } on Object catch (error) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = '$error';
        });
      }
    }
  }

  Future<void> _check({bool trust = false}) async {
    final alias = _alias;
    if (alias == null) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final setup = await widget.client.checkRemoteSetup(
        alias: alias,
        password: _password.text.isEmpty ? null : _password.text,
        rememberPassword: _remember,
        trustUnknownHost: trust,
      );
      if (!mounted) return;
      await _followRuntimeUpdate(setup);
      if (!mounted) return;
      if (setup['connection_state'] == 'host_key_confirmation_required') {
        final fingerprint =
            setup['host_key_fingerprint']?.toString() ?? 'Unknown fingerprint';
        final approved = await showDialog<bool>(
          context: context,
          builder: (context) => AlertDialog(
            icon: const Icon(Icons.security),
            title: const Text('Trust this SSH host?'),
            content: Text(
              'The authenticity of $alias has not been established.\n\nFingerprint:\n$fingerprint',
            ),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(context, false),
                child: const Text('Cancel'),
              ),
              FilledButton(
                onPressed: () => Navigator.pop(context, true),
                child: const Text('Trust & Connect'),
              ),
            ],
          ),
        );
        if (approved == true) await _check(trust: true);
      }
    } on Object catch (error) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = '$error';
        });
      }
    }
  }

  Future<void> _acceptSetup(Map<String, dynamic> setup) async {
    if (!mounted) return;
    final ready = remoteSetupReadyForExecution(
      setup,
      requireCodexSandbox: widget.requireCodexSandbox,
      requireOpenAIAuth: widget.requireOpenAIAuth,
    );
    final home = setup['home_directory']?.toString().trim();
    final offerSandboxSetup = remoteSetupShouldConfigureSandbox(
      setup,
      repairOnly: widget.repairOnly,
      requireCodexSandbox: widget.requireCodexSandbox,
      alreadyOffered: _sandboxSetupOffered,
    );
    setState(() {
      _setup = setup;
      _busy = false;
      if (!widget.repairOnly && ready && home != null && home.isNotEmpty) {
        _selectingDirectory = true;
        _path.text = home;
      }
    });
    if (offerSandboxSetup) {
      _sandboxSetupOffered = true;
      await _setupCodexSandbox();
      return;
    }
    if (ready && !widget.repairOnly) {
      if (home == null || home.isEmpty) {
        setState(() {
          _error = 'The remote runtime did not report its home directory.';
        });
        return;
      }
      await _browse(home);
    }
  }

  Future<void> _installRuntime() async {
    final alias = _alias;
    if (alias == null) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await _followRuntimeUpdate(
        await widget.client.installRemoteRuntime(alias),
      );
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        _busy = false;
        _error = '$error';
      });
    }
  }

  Future<void> _followRuntimeUpdate(Map<String, dynamic> setup) async {
    var pollFailures = 0;
    while (mounted && setup['connection_state'] == 'updating') {
      setState(() {
        _setup = setup;
        _busy = true;
        _error = null;
      });
      await Future<void>.delayed(const Duration(seconds: 1));
      if (!mounted) return;
      try {
        setup = await widget.client.remoteRuntimeUpdateStatus(_alias!);
        pollFailures = 0;
      } on Object catch (error) {
        // Losing a progress response does not cancel the runtime's operation
        // or require another Install / Repair click.
        if (++pollFailures < 5) continue;
        if (!mounted) return;
        setState(() {
          _busy = false;
          _error = '$error';
        });
        return;
      }
    }
    if (!mounted) return;
    if (setup['connection_state'] == 'update_failed') {
      setState(() {
        _setup = setup;
        _busy = false;
        _error = setup['last_error']?.toString();
      });
      return;
    }
    await _acceptSetup(setup);
  }

  Future<void> _installCodex() async {
    final alias = _alias;
    if (alias == null) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final setup = await widget.client.installRemoteCodex(alias);
      if (!mounted) return;
      await _acceptSetup(setup);
    } on Object catch (error) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = '$error';
        });
      }
    }
  }

  Future<void> _installGit() async {
    final alias = _alias;
    if (alias == null) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final setup = await widget.client.installRemoteGit(alias);
      if (!mounted) return;
      await _acceptSetup(setup);
    } on Object catch (error) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = '$error';
        });
      }
    }
  }

  Future<void> _authenticateCodex() async {
    final alias = _alias;
    if (alias == null) return;
    final authenticated = await showDialog<bool>(
      context: context,
      barrierDismissible: true,
      builder: (context) =>
          CodexAuthenticationDialog(client: widget.client, alias: alias),
    );
    if (authenticated == true) await _check();
  }

  Future<void> _setupCodexSandbox() async {
    final alias = _alias;
    if (alias == null) return;
    final configured = await showDialog<bool>(
      context: context,
      barrierDismissible: true,
      builder: (context) => CodexAuthenticationDialog(
        client: widget.client,
        alias: alias,
        sandboxSetup: true,
      ),
    );
    if (configured == true) await _check();
  }

  Future<void> _browse(String path) async {
    final alias = _alias;
    if (alias == null) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final directory = await widget.client.listRemoteDirectory(alias, path);
      final entries = directory['entries'];
      if (!mounted) return;
      setState(() {
        _path.text = directory['absolute_path']?.toString() ?? path;
        _entries = entries is List
            ? entries
                  .whereType<Map>()
                  .map((item) => Map<String, dynamic>.from(item))
                  .toList()
            : const [];
        final inferred =
            _path.text.split('/').where((v) => v.isNotEmpty).lastOrNull ??
            alias;
        if (_name.text.trim().isEmpty || _name.text == _inferredName) {
          _name.text = inferred;
        }
        _inferredName = inferred;
        _busy = false;
      });
    } on Object catch (error) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = '$error';
        });
      }
    }
  }

  Future<void> _addHost() async {
    final host = await showDialog<Map<String, dynamic>>(
      context: context,
      builder: (context) => const AddSshHostDialog(),
    );
    if (host == null) return;
    try {
      final preview = await widget.client.previewSshHost(host);
      if (!mounted) return;
      final approved = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: const Text('Add to ~/.ssh/config?'),
          content: SelectableText(preview),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: const Text('Cancel'),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(context, true),
              child: const Text('Add SSH Host'),
            ),
          ],
        ),
      );
      if (approved != true) return;
      await widget.client.addSshHost(host);
      await _loadHosts();
      if (mounted) setState(() => _alias = host['alias']?.toString());
    } on Object catch (error) {
      if (mounted) setState(() => _error = '$error');
    }
  }

  Future<void> _create() async {
    final alias = _alias;
    if (alias == null || _path.text.isEmpty || _name.text.trim().isEmpty) {
      return;
    }
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final response = await widget.client.createRemoteProject(
        alias: alias,
        name: _name.text.trim(),
        root: _path.text,
        gitPolicy: _gitPolicy,
      );
      final project = parseRuntimeProject(response['ProjectCreated']);
      if (project == null) {
        throw const FormatException(
          'Remote runtime returned an invalid project.',
        );
      }
      if (mounted) Navigator.pop(context, project);
    } on Object catch (error) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = '$error';
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final checks = _setup?['checks'];
    final effectiveReady =
        _setup != null &&
        remoteSetupReadyForExecution(
          _setup!,
          requireCodexSandbox: widget.requireCodexSandbox,
          requireOpenAIAuth: widget.requireOpenAIAuth,
        );
    final selectingDirectory = effectiveReady && _selectingDirectory;
    final runtimeNeedsInstall =
        checks is List &&
        checks.whereType<Map>().any(
          (item) =>
              item['key'] == 'runtime' &&
              [
                'missing',
                'install_available',
                'checking',
              ].contains(item['state']),
        );
    final codexNeedsInstall =
        checks is List &&
        checks.whereType<Map>().any(
          (item) => item['key'] == 'codex' && item['state'] != 'ready',
        );
    final gitInstallAvailable =
        checks is List &&
        checks.whereType<Map>().any(
          (item) =>
              item['key'] == 'git' && item['state'] == 'install_available',
        );
    final codexNeedsAuthentication =
        checks is List &&
        checks.whereType<Map>().any(
          (item) =>
              item['key'] == 'codex_auth' &&
              item['state'] == 'authentication_required',
        );
    final codexSandboxNeedsSetup =
        widget.requireCodexSandbox &&
        !runtimeNeedsInstall &&
        checks is List &&
        checks.whereType<Map>().any(
          (item) =>
              item['key'] == 'codex_sandbox' &&
              item['state'] == 'install_available',
        );
    final dialogTitle = widget.repairOnly
        ? 'Remote setup · ${_alias ?? ''}'
        : _setup == null
        ? 'Choose a machine'
        : selectingDirectory
        ? 'Choose project folder · ${_alias ?? ''}'
        : 'Remote setup · ${_alias ?? ''}';
    return AlertDialog(
      clipBehavior: Clip.antiAlias,
      titlePadding: EdgeInsets.zero,
      title: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SizedBox(
            height: 3,
            child: _busy
                ? const LinearProgressIndicator(
                    key: Key('remote-setup-progress'),
                    minHeight: 3,
                  )
                : null,
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(24, 20, 24, 0),
            child: Text(
              widget.hostName == null
                  ? dialogTitle
                  : '$dialogTitle · ${widget.hostName}',
            ),
          ),
        ],
      ),
      content: SizedBox(
        width: 600,
        height: 520,
        child:
            _busy && _hosts.isEmpty && _setup?['connection_state'] != 'updating'
            ? const Center(child: CircularProgressIndicator())
            : ListView(
                children: [
                  if (_setup == null) ...[
                    if (widget.repairOnly)
                      Padding(
                        padding: const EdgeInsets.only(bottom: 12),
                        child: Text(
                          'Reconnect to ${_alias ?? 'this machine'} to inspect and repair its Ditch setup.',
                        ),
                      ),
                    ..._hosts.map(
                      (host) => ListTile(
                        leading: const Icon(Icons.dns_outlined),
                        title: Text(host['alias']?.toString() ?? ''),
                        selected: _alias == host['alias'],
                        onTap: () =>
                            setState(() => _alias = host['alias']?.toString()),
                      ),
                    ),
                    if (!widget.repairOnly) ...[
                      TextButton.icon(
                        onPressed: _addHost,
                        icon: const Icon(Icons.add),
                        label: const Text('Add SSH Host'),
                      ),
                      const Divider(),
                    ],
                    TextField(
                      controller: _password,
                      obscureText: true,
                      decoration: const InputDecoration(
                        labelText: 'Password (only if required)',
                      ),
                    ),
                    CheckboxListTile(
                      value: _remember,
                      onChanged: (value) =>
                          setState(() => _remember = value ?? false),
                      title: const Text('Remember in Keychain'),
                      controlAffinity: ListTileControlAffinity.leading,
                    ),
                  ] else if (!selectingDirectory) ...[
                    if (checks is List)
                      ...checks
                          .whereType<Map>()
                          .where(
                            (item) =>
                                widget.requireCodexSandbox ||
                                item['key'] != 'codex_sandbox',
                          )
                          .map(
                            (item) => ListTile(
                              dense: true,
                              leading: Icon(
                                item['state'] == 'ready'
                                    ? Icons.check_circle_outline
                                    : Icons.info_outline,
                              ),
                              title: Text(item['label']?.toString() ?? ''),
                              subtitle: Text(
                                [
                                      item['detail']?.toString(),
                                      item['technical_detail']?.toString(),
                                    ]
                                    .whereType<String>()
                                    .where((value) => value.isNotEmpty)
                                    .join('\n'),
                              ),
                            ),
                          ),
                    if (runtimeNeedsInstall ||
                        remoteSetupCheckHasState(
                          _setup ?? const <String, dynamic>{},
                          key: 'runtime_update',
                          state: 'install_available',
                        ))
                      FilledButton.tonalIcon(
                        onPressed: _busy ? null : _installRuntime,
                        icon: const Icon(Icons.system_update_alt),
                        label: const Text(
                          ditchDeploymentEnvironment == 'staging'
                              ? 'Install / Repair Staging Runtime'
                              : 'Install / Repair Ditch Runtime',
                        ),
                      ),
                    if (codexNeedsInstall)
                      FilledButton.tonalIcon(
                        onPressed: _busy ? null : _installCodex,
                        icon: const Icon(Icons.download_outlined),
                        label: const Text('Install Codex'),
                      ),
                    if (gitInstallAvailable)
                      FilledButton.tonalIcon(
                        onPressed: _busy ? null : _installGit,
                        icon: const Icon(Icons.download_outlined),
                        label: const Text('Install Git'),
                      ),
                    if (codexNeedsAuthentication)
                      FilledButton.tonalIcon(
                        onPressed: _busy ? null : _authenticateCodex,
                        icon: const Icon(Icons.login),
                        label: const Text('Authenticate Codex'),
                      ),
                    if (codexSandboxNeedsSetup)
                      FilledButton.tonalIcon(
                        onPressed: _busy ? null : _setupCodexSandbox,
                        icon: const Icon(Icons.security_outlined),
                        label: const Text('Set up Codex sandbox'),
                      ),
                    if (!effectiveReady)
                      Padding(
                        padding: const EdgeInsets.only(top: 12),
                        child: Text(
                          'Complete the indicated Git or Codex setup on this machine, then retry. Credentials are never copied from this Mac.',
                        ),
                      ),
                  ] else ...[
                    Row(
                      children: [
                        IconButton(
                          tooltip: 'Go up',
                          onPressed: _busy || _path.text == '/'
                              ? null
                              : () {
                                  final parts = _path.text
                                      .split('/')
                                      .where((part) => part.isNotEmpty)
                                      .toList();
                                  final parent = parts.length <= 1
                                      ? '/'
                                      : '/${parts.take(parts.length - 1).join('/')}';
                                  _browse(parent);
                                },
                          icon: const Icon(Icons.arrow_upward),
                        ),
                        Expanded(
                          child: TextField(
                            controller: _path,
                            decoration: const InputDecoration(
                              labelText: 'Remote directory',
                            ),
                            onSubmitted: _busy ? null : _browse,
                          ),
                        ),
                        IconButton(
                          tooltip: 'Refresh',
                          onPressed: _busy ? null : () => _browse(_path.text),
                          icon: const Icon(Icons.refresh),
                        ),
                      ],
                    ),
                    const SizedBox(height: 8),
                    ..._entries.map(
                      (entry) => ListTile(
                        dense: true,
                        leading: const Icon(Icons.folder_outlined),
                        title: Text(entry['name']?.toString() ?? ''),
                        onTap: entry['is_directory'] == true
                            ? () => _browse(
                                entry['absolute_path']?.toString() ?? '',
                              )
                            : null,
                      ),
                    ),
                    const Divider(),
                    TextField(
                      controller: _name,
                      decoration: const InputDecoration(
                        labelText: 'Project name',
                      ),
                    ),
                    DropdownButtonFormField<ProjectGitPolicy>(
                      initialValue: _gitPolicy,
                      decoration: const InputDecoration(
                        labelText: 'Git policy',
                      ),
                      items: const [
                        DropdownMenuItem(
                          value: ProjectGitPolicy.requireRepository,
                          child: Text('Require existing Git repository'),
                        ),
                        DropdownMenuItem(
                          value: ProjectGitPolicy.initializeRepository,
                          child: Text('Initialize Git repository'),
                        ),
                        DropdownMenuItem(
                          value: ProjectGitPolicy.allowOutsideGit,
                          child: Text('Allow outside Git'),
                        ),
                      ],
                      onChanged: (value) =>
                          setState(() => _gitPolicy = value ?? _gitPolicy),
                    ),
                    const SizedBox(height: 8),
                    const Text(
                      'Ditch will validate this directory remotely and create its .ditch project metadata on the remote machine.',
                    ),
                  ],
                  if (_error != null)
                    Padding(
                      padding: const EdgeInsets.only(top: 12),
                      child: Text(
                        _error!,
                        style: TextStyle(
                          color: Theme.of(context).colorScheme.error,
                        ),
                      ),
                    ),
                ],
              ),
      ),
      actions: [
        TextButton(
          onPressed: _busy ? null : () => Navigator.pop(context),
          child: Text(widget.repairOnly ? 'Close' : 'Cancel'),
        ),
        if (widget.repairOnly && effectiveReady)
          FilledButton(
            onPressed: _busy ? null : () => Navigator.pop(context, true),
            child: const Text('Done'),
          )
        else if (_setup == null)
          FilledButton(
            onPressed: _alias == null || _busy ? null : _check,
            child: Text(widget.repairOnly ? 'Retry Connection' : 'Connect'),
          )
        else if (!selectingDirectory)
          OutlinedButton(
            onPressed: _busy ? null : _check,
            child: const Text('Check Again'),
          )
        else
          FilledButton(
            onPressed: _busy ? null : _create,
            child: const Text('Add Project'),
          ),
      ],
    );
  }
}

class CodexAuthenticationDialog extends StatefulWidget {
  const CodexAuthenticationDialog({
    required this.client,
    required this.alias,
    this.sandboxSetup = false,
    super.key,
  });
  final RemoteProjectSetupClient client;
  final String alias;
  final bool sandboxSetup;

  @override
  State<CodexAuthenticationDialog> createState() =>
      _CodexAuthenticationDialogState();
}

class _CodexAuthenticationDialogState extends State<CodexAuthenticationDialog> {
  final terminal = Terminal(
    maxLines: 5000,
    platform: TerminalTargetPlatform.macos,
  );
  String? terminalId;
  Timer? timer;
  StreamSubscription<void>? terminalSignals;
  bool polling = false;
  bool outputDirty = false;
  bool closing = false;
  String? error;
  bool awaitingMacAuthorization = false;

  @override
  void initState() {
    super.initState();
    unawaited(_open());
  }

  Future<void> _open() async {
    try {
      final id = widget.sandboxSetup
          ? await widget.client.openRemoteCodexSandboxSetup(widget.alias)
          : await widget.client.openRemoteCodexAuthentication(widget.alias);
      if (!mounted) {
        await widget.client.closeSetupTerminal(id);
        return;
      }
      terminalId = id;
      awaitingMacAuthorization = true;
      terminal.onOutput = (data) {
        if (!awaitingMacAuthorization) {
          unawaited(
            _sendTerminal(
              () => widget.client.writeSetupTerminal(id, utf8.encode(data)),
            ),
          );
        }
      };
      terminal.onResize = (columns, rows, _, _) {
        if (!awaitingMacAuthorization) {
          unawaited(
            _sendTerminal(
              () => widget.client.resizeSetupTerminal(id, columns, rows),
            ),
          );
        }
      };
      final client = widget.client;
      if (client is RemoteSetupTerminalSignals) {
        terminalSignals = (client as RemoteSetupTerminalSignals)
            .setupTerminalSignals(id)
            .listen((_) => unawaited(_poll()));
      } else {
        timer = Timer.periodic(
          const Duration(milliseconds: 150),
          (_) => unawaited(_poll()),
        );
      }
      await _poll();
    } on Object catch (caught) {
      if (mounted) setState(() => error = '$caught');
    }
  }

  Future<void> _sendTerminal(Future<void> Function() send) async {
    try {
      await send();
    } on Object catch (failure) {
      if (mounted) setState(() => error = '$failure');
    }
  }

  Future<void> _poll() async {
    final id = terminalId;
    if (id == null) return;
    if (polling) {
      outputDirty = true;
      return;
    }
    polling = true;
    outputDirty = false;
    try {
      final chunk = await widget.client.takeSetupTerminalOutput(id);
      if (!mounted || terminalId != id) return;
      final waiting =
          chunk['phase'] == 'waiting' || chunk['phase'] == 'connecting';
      if (waiting != awaitingMacAuthorization) {
        setState(() => awaitingMacAuthorization = waiting);
      }
      final raw = chunk['data'];
      if (terminalSignals != null && raw is List && raw.length >= 32768) {
        outputDirty = true;
      }
      if (raw is List && raw.isNotEmpty) {
        terminal.write(
          utf8.decode(
            raw.whereType<num>().map((byte) => byte.toInt()).toList(),
            allowMalformed: true,
          ),
        );
      }
      if (chunk['exited'] == true) {
        timer?.cancel();
        await terminalSignals?.cancel();
        terminalSignals = null;
        outputDirty = false;
        final status = await widget.client.checkRemoteSetup(
          alias: widget.alias,
        );
        final checks = status['checks'];
        final completed =
            checks is List &&
            checks.whereType<Map>().any(
              (item) =>
                  item['key'] ==
                      (widget.sandboxSetup ? 'codex_sandbox' : 'codex_auth') &&
                  item['state'] == 'ready',
            );
        if (completed) {
          await _closeTerminal();
          if (mounted) Navigator.pop(context, true);
        }
        if (!completed && mounted) {
          setState(
            () => error = widget.sandboxSetup
                ? 'Codex sandbox setup did not complete.'
                : 'Codex authentication did not complete.',
          );
        }
      }
    } on Object catch (caught) {
      if (mounted) setState(() => error = '$caught');
      timer?.cancel();
      await terminalSignals?.cancel();
      terminalSignals = null;
      outputDirty = false;
    } finally {
      polling = false;
      if (outputDirty && mounted && terminalId != null) unawaited(_poll());
    }
  }

  Future<void> _cancel() async {
    await _closeTerminal();
    if (mounted) Navigator.pop(context, false);
  }

  Future<void> _closeTerminal() async {
    if (closing) return;
    closing = true;
    timer?.cancel();
    final id = terminalId;
    terminalId = null;
    await terminalSignals?.cancel();
    terminalSignals = null;
    if (id != null) {
      try {
        await widget.client.closeSetupTerminal(id);
      } on Object catch (_) {}
    }
  }

  @override
  void dispose() {
    timer?.cancel();
    unawaited(_closeTerminal());
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text(
      '${widget.sandboxSetup ? 'Set up Codex sandbox' : 'Authenticate Codex'} · ${widget.alias}',
    ),
    content: SizedBox(
      width: 720,
      height: 430,
      child: Column(
        children: [
          Align(
            alignment: Alignment.centerLeft,
            child: Text(
              widget.sandboxSetup
                  ? 'Ditch will install the official Linux bubblewrap package and the Ubuntu AppArmor profile when required. Sudo credentials stay inside this temporary remote terminal and are never stored.'
                  : 'This terminal is owned by the remote Ditch runtime and can only run the Codex sign-in flow.',
            ),
          ),
          const SizedBox(height: 10),
          if (awaitingMacAuthorization)
            const Text(
              'Approve this setup terminal in Ditch on the Mac that owns the project.',
            ),
          Expanded(
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: Colors.black,
                borderRadius: BorderRadius.circular(6),
              ),
              child: TerminalView(
                terminal,
                autofocus: true,
                theme: ditchTerminalTheme(context),
                padding: const EdgeInsets.all(8),
              ),
            ),
          ),
          if (terminalId == null && error == null)
            const LinearProgressIndicator(),
          if (error != null)
            Align(
              alignment: Alignment.centerLeft,
              child: Text(
                error!,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
            ),
        ],
      ),
    ),
    actions: [TextButton(onPressed: _cancel, child: const Text('Cancel'))],
  );
}

class AddSshHostDialog extends StatefulWidget {
  const AddSshHostDialog({super.key});
  @override
  State<AddSshHostDialog> createState() => _AddSshHostDialogState();
}

class _AddSshHostDialogState extends State<AddSshHostDialog> {
  final alias = TextEditingController();
  final hostname = TextEditingController();
  final user = TextEditingController();
  final port = TextEditingController(text: '22');
  final identity = TextEditingController();
  @override
  void dispose() {
    alias.dispose();
    hostname.dispose();
    user.dispose();
    port.dispose();
    identity.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Add SSH Host'),
    content: SizedBox(
      width: 460,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          TextField(
            controller: alias,
            decoration: const InputDecoration(labelText: 'Name / SSH alias'),
          ),
          TextField(
            controller: hostname,
            decoration: const InputDecoration(labelText: 'Hostname / IP'),
          ),
          TextField(
            controller: user,
            decoration: const InputDecoration(labelText: 'User'),
          ),
          TextField(
            controller: port,
            keyboardType: TextInputType.number,
            decoration: const InputDecoration(labelText: 'Port'),
          ),
          TextField(
            controller: identity,
            decoration: const InputDecoration(
              labelText: 'Identity file (optional)',
            ),
          ),
        ],
      ),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Cancel'),
      ),
      FilledButton(
        onPressed: () {
          final parsedPort = int.tryParse(port.text);
          if (alias.text.trim().isEmpty ||
              hostname.text.trim().isEmpty ||
              user.text.trim().isEmpty ||
              parsedPort == null) {
            return;
          }
          Navigator.pop(context, <String, dynamic>{
            'alias': alias.text.trim(),
            'hostname': hostname.text.trim(),
            'user': user.text.trim(),
            'port': parsedPort,
            'identity_file': identity.text.trim().isEmpty
                ? null
                : identity.text.trim(),
          });
        },
        child: const Text('Preview'),
      ),
    ],
  );
}

class AddProjectDialog extends StatefulWidget {
  const AddProjectDialog({
    this.chooseDirectory,
    this.inspectRepository,
    super.key,
  });

  final Future<String?> Function(BuildContext)? chooseDirectory;
  final Future<bool> Function(String)? inspectRepository;

  @override
  State<AddProjectDialog> createState() => _AddProjectDialogState();
}

class _AddProjectDialogState extends State<AddProjectDialog> {
  static const _projectPickerChannel = MethodChannel(
    'the_ditch/project_picker',
  );
  final _name = TextEditingController();
  final _path = TextEditingController();
  bool _checkingGit = false;
  bool? _isGitRepository;
  ProjectGitPolicy? _gitPolicy;
  bool _showValidation = false;

  String? _browseError;

  Future<void> _browseForFolder() async {
    try {
      final picker = widget.chooseDirectory;
      final path = picker == null
          ? await _projectPickerChannel.invokeMethod<String>('chooseDirectory')
          : await picker(context);
      if (path == null || path.trim().isEmpty || !mounted) return;
      final normalized = path.trim();
      final segments = Uri.directory(
        normalized,
      ).pathSegments.where((segment) => segment.isNotEmpty).toList();
      setState(() {
        _path.text = normalized;
        _checkingGit = true;
        _isGitRepository = null;
        _gitPolicy = null;
        _browseError = null;
        if (_name.text.trim().isEmpty && segments.isNotEmpty) {
          _name.text = segments.last;
        }
      });
      final inspect = widget.inspectRepository;
      final isGitRepository = inspect == null
          ? isInsideGitWorkTree(normalized)
          : await inspect(normalized);
      if (!mounted || _path.text != normalized) return;
      setState(() {
        _checkingGit = false;
        _isGitRepository = isGitRepository;
        _gitPolicy = isGitRepository
            ? ProjectGitPolicy.requireRepository
            : null;
        _showValidation = !isGitRepository;
      });
    } on Object catch (error) {
      if (!mounted) return;
      setState(() {
        _checkingGit = false;
        _browseError = '$error';
      });
    }
  }

  @override
  void dispose() {
    _name.dispose();
    _path.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final canSubmit =
        !_checkingGit &&
        _name.text.trim().isNotEmpty &&
        _path.text.trim().isNotEmpty &&
        _gitPolicy != null;
    return AlertDialog(
      scrollable: true,
      title: const Text('Add Project'),
      content: SizedBox(
        width: 520,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Align(
              alignment: Alignment.centerLeft,
              child: FilledButton.tonalIcon(
                onPressed: _checkingGit ? null : _browseForFolder,
                icon: const Icon(Icons.folder_open),
                label: const Text('Browse Folder…'),
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _path,
              decoration: const InputDecoration(labelText: 'Selected folder'),
              readOnly: true,
            ),
            if (_browseError case final error?) Text(error),
            if (_checkingGit) ...[
              const SizedBox(height: 12),
              const LinearProgressIndicator(),
            ] else if (_isGitRepository == false) ...[
              const SizedBox(height: 12),
              DropdownButtonFormField<ProjectGitPolicy>(
                initialValue: _gitPolicy,
                decoration: InputDecoration(
                  labelText: 'This folder is not a Git repository',
                  errorText: _showValidation && _gitPolicy == null
                      ? 'Choose how this project should handle Git.'
                      : null,
                ),
                hint: const Text('Choose how Codex should run'),
                items: const [
                  DropdownMenuItem(
                    value: ProjectGitPolicy.initializeRepository,
                    child: Text('Initialize Git Repository'),
                  ),
                  DropdownMenuItem(
                    value: ProjectGitPolicy.allowOutsideGit,
                    child: Text('Allow Codex Outside Git'),
                  ),
                ],
                onChanged: (value) => setState(() {
                  _gitPolicy = value;
                  _showValidation = false;
                }),
              ),
              const SizedBox(height: 8),
              const Align(
                alignment: Alignment.centerLeft,
                child: Text(
                  'Allowing outside Git applies --skip-git-repo-check only to this project.',
                ),
              ),
            ],
            const SizedBox(height: 12),
            TextField(
              controller: _name,
              decoration: const InputDecoration(labelText: 'Project name'),
              onChanged: (_) => setState(() {}),
            ),
            const SizedBox(height: 16),
            const Align(
              alignment: Alignment.centerLeft,
              child: Text(projectWriteDisclosure),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: !canSubmit
              ? null
              : () {
                  final name = _name.text.trim();
                  final path = _path.text.trim();
                  final gitPolicy = _gitPolicy;
                  if (gitPolicy == null) return;
                  Navigator.of(context).pop(
                    DitchProject(name: name, path: path, gitPolicy: gitPolicy),
                  );
                },
          child: const Text('Add & Configure'),
        ),
      ],
    );
  }
}

class StartCodexSessionDialog extends StatefulWidget {
  const StartCodexSessionDialog({
    required this.initialPrompt,
    this.onTask,
    this.onSubmit,
    this.settings,
    this.loadModels,
    this.runtimeClient,
    this.skillsController,
    this.projectId,
    this.promptDraft,
    this.composerProvider,
    this.isRemote = false,
    this.hostName,
    this.requiresModel = false,
    super.key,
  });

  final String initialPrompt;
  final AgentExecutionSettings? settings;
  final Future<List<AgentModelOption>> Function()? loadModels;
  final DitchRuntimeClient? runtimeClient;
  final VoidCallback? onTask;
  final Future<bool> Function(String)? onSubmit;
  final SkillsController? skillsController;
  final String? projectId;
  final AgentPromptDraft? promptDraft;
  final EditionComposerProvider? composerProvider;
  final bool isRemote;
  final String? hostName;
  final bool requiresModel;

  @override
  State<StartCodexSessionDialog> createState() =>
      _StartCodexSessionDialogState();
}

class _StartCodexSessionDialogState extends State<StartCodexSessionDialog> {
  final _composerKey = GlobalKey<AgentComposerState>();
  late final AgentPromptDraft _draft;
  bool _expanded = false;
  AgentExecutionSettings get settings =>
      widget.settings ?? agentExecutionSettings;
  bool get canSubmitModel {
    if (!widget.requiresModel) return true;
    if (settings.loadingModels || settings.modelError != null) return false;
    final selected = settings.model;
    return settings.models.any(
      (option) => selected == null ? option.isDefault : option.id == selected,
    );
  }

  List<Map<String, dynamic>> selectedSkills = [];

  @override
  void initState() {
    super.initState();
    _draft = widget.promptDraft ?? AgentPromptDraft(widget.initialPrompt);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) {
        return;
      }
      _composerKey.currentState?.focus();
    });
  }

  @override
  void dispose() {
    if (widget.promptDraft == null) _draft.dispose();
    super.dispose();
  }

  Future<bool> _submit(String prompt) async {
    if (!canSubmitModel) return false;
    settings.launchSkills = selectedSkills;
    final accepted =
        await (widget.onSubmit?.call(prompt) ?? Future.value(true));
    if (accepted) {
      settings.launchSkills = [];
      if (mounted) Navigator.of(context).pop(prompt);
    }
    return accepted;
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: _draft,
    builder: (context, _) => PopScope(
      canPop: !_draft.submitting,
      child: Dialog(
        insetPadding: const EdgeInsets.all(24),
        child: SizedBox(
          width: 688,
          child: SingleChildScrollView(
            child: Padding(
              padding: const EdgeInsets.all(24),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Row(
                    children: [
                      Expanded(
                        child: Text(
                          widget.hostName == null
                              ? 'Start Codex Session'
                              : 'Start Codex Session on ${widget.hostName}',
                        ),
                      ),
                      IconButton(
                        tooltip: _expanded
                            ? 'Collapse prompt (⌘⇧F)'
                            : 'Expand prompt (⌘⇧F)',
                        onPressed: () => setState(() => _expanded = !_expanded),
                        icon: Icon(
                          _expanded
                              ? Icons.close_fullscreen
                              : Icons.open_in_full,
                          size: 16,
                        ),
                        style: IconButton.styleFrom(
                          minimumSize: const Size(28, 28),
                          maximumSize: const Size(28, 28),
                          padding: EdgeInsets.zero,
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 12),
                  SizedBox(
                    width: 640,
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        ListenableBuilder(
                          listenable: settings,
                          builder: (context, _) => AgentComposer(
                            key: _composerKey,
                            initialText: widget.initialPrompt,
                            draft: _draft,
                            composerProvider: widget.composerProvider,
                            executionSettings: settings,
                            runtimeClient: widget.runtimeClient,
                            projectId: widget.projectId,
                            loadModels: widget.loadModels,
                            submitEnabled: canSubmitModel,
                            isRemote: widget.isRemote,
                            hasSession: false,
                            isWorking: false,
                            expanded: _expanded,
                            onSubmit: _submit,
                            onStop: () {},
                            onEnlarge: () =>
                                setState(() => _expanded = !_expanded),
                            onEscape: () {
                              if (_expanded) {
                                setState(() => _expanded = false);
                                return;
                              }
                              if (!_draft.submitting)
                                Navigator.of(context).pop();
                            },
                          ),
                        ),
                        if (showUnfinishedFeatureControls &&
                            widget.skillsController != null &&
                            widget.projectId != null)
                          SkillChips(
                            skills: selectedSkills,
                            onEdit: () async {
                              final result = await showSkillPicker(
                                context,
                                widget.skillsController!,
                                widget.projectId!,
                                selectedSkills,
                              );
                              if (result != null && mounted) {
                                setState(() {
                                  selectedSkills = result;
                                });
                              }
                            },
                          ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 12),
                  Row(
                    mainAxisAlignment: MainAxisAlignment.end,
                    children: [
                      if (showUnfinishedFeatureControls &&
                          widget.onTask != null)
                        TextButton(
                          onPressed: _draft.submitting ? null : widget.onTask,
                          child: const Text("Create / select task…"),
                        ),
                      TextButton(
                        onPressed: _draft.submitting
                            ? null
                            : () => Navigator.of(context).pop(),
                        child: const Text('Cancel'),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    ),
  );
}
