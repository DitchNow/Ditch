import 'project_models.dart';

abstract interface class RemoteSetupTerminalSignals {
  Stream<void> setupTerminalSignals(String terminalId);
}

/// Operations performed by the Mac that owns the project being configured.
abstract interface class RemoteProjectSetupClient {
  Future<List<Map<String, dynamic>>> discoverSshHosts();
  Future<String> previewSshHost(Map<String, dynamic> host);
  Future<void> addSshHost(Map<String, dynamic> host);
  Future<Map<String, dynamic>> checkRemoteSetup({
    required String alias,
    String? password,
    bool rememberPassword = false,
    bool trustUnknownHost = false,
  });
  Future<Map<String, dynamic>> installRemoteRuntime(String alias);
  Future<Map<String, dynamic>> remoteRuntimeUpdateStatus(String alias);
  Future<Map<String, dynamic>> installRemoteCodex(String alias);
  Future<Map<String, dynamic>> installRemoteGit(String alias);
  Future<String> openRemoteCodexAuthentication(String alias);
  Future<String> openRemoteCodexSandboxSetup(String alias);
  Future<void> writeSetupTerminal(String terminalId, List<int> data);
  Future<Map<String, dynamic>> takeSetupTerminalOutput(String terminalId);
  Future<void> resizeSetupTerminal(String terminalId, int columns, int rows);
  Future<void> closeSetupTerminal(String terminalId);
  Future<Map<String, dynamic>> listRemoteDirectory(
    String alias,
    String absolutePath,
  );
  Future<Map<String, dynamic>> createRemoteProject({
    required String alias,
    required String name,
    required String root,
    required ProjectGitPolicy gitPolicy,
  });
}
