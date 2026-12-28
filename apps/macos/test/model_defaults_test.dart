import 'package:flutter_test/flutter_test.dart';
import 'package:flutter/material.dart';
import 'package:the_ditch/main.dart';

class _Client extends DitchRuntimeClient {
  final requests = <Map>[];
  @override
  Future<Map<String, dynamic>> request(Object body) async {
    if (body is! Map || body['ModelDefaults'] == null) return {};
    requests.add(body['ModelDefaults']);
    return {
      'ModelDefaults': {
        'global': {'model': 'default', 'endpoint': null},
        'project': {'model': 'local', 'endpoint': 'server'},
      },
    };
  }
}

void main() {
  test(
    'project selection never replaces the current chat or approval policy',
    () async {
      final client = _Client();
      final settings = AgentExecutionSettings()
        ..setApproval(AgentApprovalPreset.ask);
      await settings.inheritModel(client, 'project');
      expect(settings.model, 'local');
      expect(settings.inferenceEndpointId, 'server');
      expect(settings.approval, AgentApprovalPreset.ask);
      settings.selectOption(null);
      await settings.inheritModel(client, 'project');
      expect(settings.model, isNull);
      final existing = AgentExecutionSettings(profile: {'model': 'bound'});
      await existing.inheritModel(client, 'project');
      expect(existing.model, 'bound');
      expect(client.requests.length, 1);
    },
  );

  testWidgets('project can resume following the Ditch default', (t) async {
    final client = _Client();
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ModelDefaultsDialog(
            client: client,
            projectScope: true,
            project: const DitchProject(
              id: 'p',
              name: 'Project',
              path: '/demo',
            ),
          ),
        ),
      ),
    );
    await t.pumpAndSettle();
    expect(find.text('local'), findsOneWidget);
    await t.tap(find.text('Use Ditch default for Project'));
    await t.pumpAndSettle();
    await t.tap(find.text('Save'));
    await t.pumpAndSettle();
    expect(client.requests.last, {
      'project_id': 'p',
      'inherit': true,
      'update': null,
    });
  });
}
