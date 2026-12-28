part of 'main.dart';

final _modelChanges = ValueNotifier<int>(0);

Future<Map> readModelDefaults(
  DitchRuntimeClient client,
  String? projectId, {
  Map? update,
  bool inherit = false,
}) async {
  final reply = await client.request({
    'ModelDefaults': {
      'project_id': projectId,
      'update': update,
      'inherit': inherit,
    },
  });
  if (reply['ModelDefaults'] case final Map value) return value;
  throw FormatException(
    reply['Error']?['message'] ?? 'Model settings unavailable',
  );
}

class ModelDefaultsDialog extends StatefulWidget {
  const ModelDefaultsDialog({
    super.key,
    required this.client,
    this.project,
    this.projectScope = false,
  });
  final DitchRuntimeClient client;
  final DitchProject? project;
  final bool projectScope;

  @override
  State<ModelDefaultsDialog> createState() => _ModelDefaultsDialogState();
}

class _ModelDefaultsDialogState extends State<ModelDefaultsDialog> {
  final settings = AgentExecutionSettings();
  late bool project = widget.projectScope && widget.project?.id != null;
  bool inherit = false, saving = false;
  Map? defaults;
  String? error;

  @override
  void initState() {
    super.initState();
    load();
  }

  void selectScope(bool local) {
    project = local;
    inherit = local && defaults!['project'] == null;
    final choice = local && !inherit
        ? defaults!['project']
        : defaults!['global'];
    settings.model = choice['model'];
    settings.inferenceEndpointId = choice['endpoint'];
  }

  Future<void> load() async {
    try {
      final id = widget.project?.id;
      final data = await readModelDefaults(widget.client, id);
      if (!mounted) return;
      setState(() {
        defaults = data;
        selectScope(project);
      });
      unawaited(
        settings.loadModels(() => widget.client.listCodexModels(projectId: id)),
      );
      if (id != null) unawaited(settings.loadOssModels(widget.client, id));
    } catch (e) {
      if (mounted) setState(() => error = e.toString());
    }
  }

  @override
  void dispose() {
    settings.dispose();
    super.dispose();
  }

  Future<void> save() async {
    setState(() => saving = true);
    try {
      await readModelDefaults(
        widget.client,
        project ? widget.project!.id : null,
        inherit: inherit,
        update: inherit
            ? null
            : {
                'model': settings.model,
                'endpoint': settings.inferenceEndpointId,
              },
      );
      _modelChanges.value++;
      if (mounted) Navigator.pop(context, true);
    } catch (e) {
      if (mounted) {
        setState(() {
          saving = false;
          error = e.toString();
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Default model'),
    content: SizedBox(
      width: 420,
      child: SingleChildScrollView(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            if (defaults == null && error == null)
              const LinearProgressIndicator(),
            if (defaults != null) ...[
              if (widget.project?.id != null) ...[
                SegmentedButton<bool>(
                  segments: const [
                    ButtonSegment(value: false, label: Text('Ditch')),
                    ButtonSegment(value: true, label: Text('This project')),
                  ],
                  selected: {project},
                  onSelectionChanged: saving
                      ? null
                      : (value) => setState(() => selectScope(value.single)),
                ),
                const SizedBox(height: 12),
              ],
              if (project)
                CheckboxListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text('Use Ditch default for ${widget.project!.name}'),
                  value: inherit,
                  onChanged: saving
                      ? null
                      : (v) => setState(() {
                          if (v == true) {
                            selectScope(false);
                            project = true;
                          }
                          inherit = v == true;
                        }),
                ),
              if (inherit)
                Text('Using ${settings.model ?? "Codex default"}')
              else
                AgentModelPicker(
                  settings: settings,
                  onRetryOpenAI: () => settings.loadModels(
                    () => widget.client.listCodexModels(
                      projectId: widget.project?.id,
                    ),
                  ),
                  onRetryOss: widget.project?.id == null
                      ? null
                      : () => settings.loadOssModels(
                          widget.client,
                          widget.project!.id!,
                        ),
                ),
              const SizedBox(height: 12),
              const Text(
                'Applies to new agents and AI requests on this Mac. Choosing Codex default uses your signed-in account. Existing conversations keep their provider.',
              ),
              if (!project && defaults!['project'] != null)
                Text('${widget.project!.name} has a project override.'),
            ],
            if (error != null)
              Text(
                error!,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
          ],
        ),
      ),
    ),
    actions: [
      TextButton(
        onPressed: saving ? null : () => Navigator.pop(context),
        child: const Text('Cancel'),
      ),
      FilledButton(
        onPressed: saving || defaults == null ? null : save,
        child: const Text('Save'),
      ),
    ],
  );
}
