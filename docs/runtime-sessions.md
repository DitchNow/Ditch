# Local and SSH Codex sessions

The desktop uses the same app-server adapter for every new turn on both execution targets:

- Local: Desktop → Mac runtime → Codex app-server.
- SSH: Desktop → Mac runtime → SSH → remote runtime → Codex app-server.

Mobile continues to reach SSH projects through the Mac. Commercial Mobile follow-ups preserve the conversation’s applied model, reasoning effort, and approval policy. This change introduces no remote enrollment, relay, or key ownership changes.

## Controls

| Selection | Codex approval policy | Sandbox |
| --- | --- | --- |
| Ask for approval | `on-request` | Workspace write, network enabled |
| Approve for me | `never` | Workspace write, network enabled |
| Full Access | `never` | Unrestricted |

Approve for me does not grant unrestricted filesystem access. A command forbidden by the workspace sandbox can fail; it must not silently switch to Full Access. User questions remain answerable in every mode.

## Inline questions

Structured Codex questions appear in the owning agent's conversation. Select an option or enter a custom answer when offered, then choose **Send answer**. Multiple questions submit together. Selecting an option alone does not submit. Secret inputs are masked and cleared after submission or resolution; their displayed summary is redacted. Ordinary Markdown lists remain ordinary text.

The shared desktop uses `AgentInteractionRequest` for the existing permission wire contract, `AgentInteractionsController` for window-owned drafts and reconciliation, and `InlineQuestionCard` for presentation. Questions and approvals share the lifecycle but use distinct `AnswerAgentQuestions` and approval commands. The runtime remains authoritative; answering cannot grant execution permission. While a question is pending, the footer says **Waiting for your answer** and the turn remains active.

For visible turns, the app-server adapter checks the execution host's paginated `experimentalFeature/list`. When supported, it enables `default_mode_request_user_input` for that thread and tells Codex to use the structured tool for clarification. This feature is experimental in Codex 0.166.0. Unsupported hosts retain their existing behavior. Global Codex configuration and hidden planning/naming jobs are unchanged. Existing structured requests remain renderable regardless of feature discovery.

Drafts and resolved cards live in the current window, without adding a durable transcript format. Pending requests restore from runtime snapshots. Offline SSH snapshots cannot close a request, older events cannot reopen a resolved request, and uncertain delivery disables resubmission until authoritative state is available. The runtime reserves responses before writing to Codex; only pre-send validation errors are immediately retryable, including through Mobile.

The composer and New Agent dialog use the same model and approval controls. There is no transport switch or fallback to CLI execution if App Server is unavailable. Profiles belong to a conversation. The new-agent composer has a separate draft per project. The model list comes from the project's runtime using the same project working directory and Codex home as execution, and an unavailable catalog does not replace a saved model. Model and policy changes apply to the next turn; an already waiting request must be answered or the turn stopped first. The runtime records the effective model returned by Codex.

Approve once, session approval, and Cancel are protocol responses, not chat prompts. Session approval forwards Codex's native `acceptForSession` or permission `scope: session`, retaining Codex's grant scope; it is not blanket approval of unrelated actions. The adapter currently runs one app-server process per turn, so native in-memory grants are not guaranteed across subsequent resumed turns. Choose Approve for me for a persistent no-approval policy on the conversation.

## Confirmation and recovery

Session titles use Codex's thread `name`, capped at 240 UTF-16 units to fit the Relay contract. Until a name exists, Ditch shows “Naming session…”. The first prompt, stored thread `title`, and preview are never automatic title fallbacks. A manual rename remains in effect when Codex supplies or updates its name; clearing the manual name restores the Codex name or placeholder.

Names are read from start/resume responses and `thread/name/updated` events. Each execution host also checks its local Codex state for unnamed sessions, using the session's original Codex home. Existing local automatic titles are reloaded from Codex's name on runtime startup. Empty, duplicate, or stale name events never complete a working turn.

When there is no Codex name or manual title, a single background worker asks Codex to summarize the first user message in a separate ephemeral thread, then saves the result on the original thread with `thread/name/set`. It uses the session's model and Codex home, an isolated runtime directory, read-only permissions, and disabled shell/MCP/app tools. This internal thread creates no Ditch agent, task, transcript message, or attention item. It never resumes or steers the working thread. Existing unnamed sessions are processed in most-recently-active order; manually named and archived sessions are skipped.

The worker polls every three seconds when idle. A generation has a 45-second response deadline; RPCs also have bounded timeouts. There are at most two attempts, with a one-minute retry delay and durable attempt counts. A generated result is cached locally so a failed name save can retry without another model request. Only title or naming-failure changes produce an agent update; unchanged polling produces no Relay traffic. After both attempts fail, the title becomes “Unnamed session”; clicking it allows a manual name, or submitting an empty name retries automatic naming. A manual edit made while generation runs always wins. One successful new name normally costs one extra Codex model request.

Every App Server resume requests `excludeTurns: true`. Codex retains the full conversation context, while the response contains metadata instead of replaying the entire history that Ditch already persists. This applies through the shared client to local and SSH agents, task workers, and coordinator conversations. Older servers that ignore this option can return messages up to 64 MiB; the incoming queue holds only one message. Oversized, truncated, invalid UTF-8, and failed reads report specific transport errors. For an oversized resume on an older server, update Codex on the execution host; no thread migration is needed.

A Ditch acknowledgement means the runtime accepted the response; Codex confirmation is separate. The request remains visible with `response_pending: true` until `serverRequest/resolved`, completion of its corresponding item, or turn termination. This reservation also protects uncertain writes from being repeated. Repeated identical responses while pending do not write twice; conflicting responses are rejected. A response still unconfirmed after 30 seconds fails and closes that turn instead of leaving an indefinite approval wait.

Snapshots and rejoin include pending responses. Missing requests from an offline SSH host are not treated as confirmed resolutions; a recovered live request can replace a stale UI resolution. The inline card can refresh an uncertain outcome: a resolved request stays closed; an unsent request becomes actionable; a sent response stays disabled until confirmation. A second approval has its own ID and remains actionable even when it immediately follows the first one.

Stop first sends `turn/interrupt` with the native thread and turn IDs. If that does not finalize within the grace period, existing process-group termination handles cleanup. Stop, cancellation, failure, and completion dismiss pending permission attention. Later prompts resume the saved thread with the selected profile. An immediate follow-up waits briefly for the completed process to release its thread writer; late events from older runs cannot clear the new run’s controls.

SSH loss does not intentionally stop the remote daemon or its agent. Existing operation receipts, event replay, and paginated rejoin continue to handle bridge recovery. A daemon restart cannot preserve its in-memory app-server connection: active runs become stale, their old approvals are dismissed, and the saved thread can be resumed explicitly.

## Updating

Build and ship the desktop and its runtime together. Rebuild the bundled remote runtime artifacts from the same source. New remote turns require both `remote_runtime_protocol_v4` and `app_server_sessions_v2`; use Remote Runtime Setup to update an older host. Existing approval and Stop controls continue to work against protocol 4 hosts while preparing that update. No lingering/service change is required by this patch.

Existing running local CLI turns are not converted in place. They can finish or be stopped through their existing process handle; the next prompt resumes the saved native thread through App Server and retains its agent identity, title, and Ditch transcript. Old serialized Legacy profiles remain readable but cannot select CLI execution for new turns. A missing native thread or incompatible Codex home still blocks resumption explicitly. Do not replace a running remote daemon just to deploy this fix while it still has work that must be preserved.

## Validation

Run both editions' runtime tests and the shared desktop tests. `local_and_remote_app_server_approval_rejoin_model_and_stop_lifecycle` covers both runtime modes, immediate consecutive approvals, pending-response rejoin, duplicate responses, model/policy changes on the same thread, Stop and Cancel. The lifecycle test also covers requests carrying Legacy profiles and migration of saved conversations. `model_discovery_uses_project_and_codex_home_on_both_targets` covers discovery context and pagination. The existing SSH receipt/replay tests cover transport recovery.

`local_and_remote_questions_validate_rejoin_and_resume_the_same_turn` covers question discovery, exact answer routing, validation, duplicate submission, and pending-response recovery in both runtime modes. Adapter tests cover malformed questions and uncertain pipe writes; the Commercial Mobile test covers validation retries versus uncertain delivery. Desktop controller/card tests cover draft preservation, multiple questions, secret fields, offline recovery, and stale events. The full-screen runtime startup test verifies that a question remains answerable even when transcript loading fails, then closes after confirmation.

The lifecycle fixture checks compact resumes and an older server returning 12 MiB of history. Reader tests cover message limits, truncation, encoding, and I/O errors; a broken-resume test checks that the actual error reaches the turn before output closes. The ignored `live_large_history_resume` test can validate a copied historical rollout without starting a model turn: set `DITCH_TEST_CODEX_BINARY`, `DITCH_TEST_PROJECT_ROOT`, `DITCH_TEST_CODEX_HOME`, and `DITCH_TEST_RESUME_THREAD` to disposable test locations and run it with `--ignored --nocapture`. Never point it at the original Codex home.

The opt-in live test uses a disposable project and separate Codex home. It copies the existing authentication file only on its own machine, then deletes the copy and temporary project. It makes real model requests. Defaults require access to `gpt-6-astra` and `gpt-5.6-sol`.

```sh
# From the Community checkout:
python3 scripts/test-app-server-live.py
python3 scripts/test-app-server-live.py --legacy-first
python3 scripts/test-app-server-live.py --ssh YOUR_SSH_ALIAS
```

The live test drives the actual shared adapter: automatic execution without a permission request, Ask/approve/confirmation, same-thread model change, and interruption. `--legacy-first` creates a disposable CLI thread before exercising those same turns through App Server. Local temporary files honor `TMPDIR`. Its SSH wrapper tests app-server across a real SSH connection; it does not install a new remote ditchd or replace the running desktop. A packaged release still needs the normal desktop → Mac daemon → SSH daemon acceptance check, including disconnecting and reconnecting during a pending approval.
