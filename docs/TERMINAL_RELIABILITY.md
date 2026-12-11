# Project terminal reliability

Project shells remain owned by the single local or SSH `ditchd`. Flutter owns
their presentation and attachment lifecycle, not their processes. Setup
terminals retain their separate implementation.

## Input and recovery

`ProjectTerminalController` keeps one input request in flight, batches adjacent
input for 5 ms, sends at most 4 KiB per chunk, and admits at most 256 KiB of
pending input. Input older than ten seconds is discarded with an error. Resize
notifications retain only the latest dimensions. Disposing a presentation
releases callbacks and timers without closing the shell.

Terminal requests have an eight-second transport deadline including socket
connection and flush. Writes carry a five-second expiry. The remote bridge
translates that expiry using the verified runtime response timestamp, so clock
offset does not grant old input a new lifetime. The daemon additionally bounds
each PTY write to two seconds, sixteen admitted callers, and 64 KiB per request.
The writer runs synchronously on the request thread using nonblocking I/O;
there is no detached worker that can deliver the remainder after a timeout.

The SSH interactive lane is separate from background RPCs and the event lane.
It admits at most 32 waiting requests, preserves per-terminal order, and rotates
between terminals. A queue timeout does not evict a healthy bridge. An obsolete
bridge cannot evict its replacement or attach a stale terminal response.

Errors distinguish input not dispatched from partial or uncertain delivery.
Terminal mutations do not use agent-operation receipts. Uncertain delivery
stops further input and clears the unsent queue. Reconnect looks up the existing
shell without spawning one. It restores output transport before enabling input;
after uncertainty, the user must explicitly resume input. Nothing replays old
keystrokes or paste bytes. A different terminal ID requires explicit recovery.
The refresh icon immediately before horizontal expand restarts the terminal
after confirming termination of the shell and its work. Restart clears the old
screen and scrollback, decoder, pending output, selection, and continuity flags.
Concurrent restarts share one operation; a failed close preserves the existing
screen and never opens a replacement shell.

The additive `project_terminal_io_v1` capability gates the new remote terminal
contract. Older SSH runtimes expose an upgrade-required error. Commercial uses
the same runtime and Flutter implementation; its protocol declarations mirror
the additions. Updating the Commercial gitlink or `COMMUNITY_REVISION` is not
part of this change.

## Output and lifecycle

Event subscriptions immediately announce readiness, including an empty replay.
The sequenced envelope explicitly marks replacement subscription baselines with
`subscription_reset: true`. Ordinary broadcast and replayed snapshots carry
`false`; their epoch/sequence continuity and duplicates are handled exactly like
other events. A discontinuity first attempts replay from the last accepted
cursor. A failed replay reports lost output. The SSH bridge scopes that loss to
the affected host's terminals. Older envelopes without the marker use a
conservative first-snapshot fallback at the subscription boundary only.
Shell creation waits for the output subscription. Early output and exit events
are buffered during attachment with bounded storage; remote ownership is
verified before forwarding them. The remote snapshot watermark is separate
from the delivered-event cursor because snapshots contain no terminal output.

Flutter resumes subscriptions by epoch and sequence, uses incremental UTF-8
decoding, and drains output in batches of at most 16 KiB with a four-millisecond
work budget between frame yields. Its pending output is limited to 512 KiB or
512 chunks. Overflow pauses rendering and input, preserves the screen, and
exposes the loss in the header. Control and lifecycle events continue to be
consumed.

Normal background snapshots never reset terminal presentation. Reconnect with
complete replay preserves the same xterm instance, styled cells, cursor,
alternate screen, modes, and incremental decoder. A fresh attachment has no
historical scrollback; opening an existing PTY does not invalidate other views.

A confirmed live output gap or attachment overflow freezes the last intact
screen until explicit restart. Repeated gap notifications are inert. Missing
bytes may contain part of an escape sequence, so arbitrary suffixes cannot be
safely resumed through that parser. The screen is never flattened to text and
reinserted. Recovery details live in the header and do not resize the viewport;
the terminal body contains only the terminal view.

PTY readers handle interrupted/nonblocking reads and EOF separately. Cleanup
cancels writes, removes only the matching terminal/project identity, emits one
exit event, and reaps children. A failed reader leaves a surviving shell owned
and exposes a failed state; it does not kill shell work as an implicit recovery.
Process inspection, termination, and blocking
waits run outside the runtime-state lock. Maintenance keeps its admission and
process-ownership safeguards while closing project terminals.

Diagnostics contain IDs, queue sizes/age, write latency, overflow, and recovery
categories. They do not include terminal output or input bytes.

## Verification

Focused Flutter coverage lives in `project_terminal_controller_test.dart`,
`runtime_transport_test.dart`, `runtime_startup_test.dart`, and the terminal
interaction cases in `widget_test.dart`. Rust coverage lives in
`project_terminal_io.rs`, `ssh_remote.rs`, `remote_recovery_tests.rs`, and
`remote_maintenance.rs`.

The visual-regression tests feed 100 ordinary snapshots through transport and
through the mounted application, checking terminal identity, text, colors,
cursor, alternate-screen state, and viewport geometry. They also exercise
clean restart with a close-time exit event and late output from the old session.
Rust tests distinguish replayed snapshots from replacement baselines and verify
that a remote replay gap affects only its host's terminals.

Run both editions' Rust workspace suites and Flutter analysis/tests. When the
execution sandbox requires temporary fixtures inside the checkout, set
`GIT_CEILING_DIRECTORIES` to the checkout root so fixture Git discovery cannot
mistake the parent workspace for the test project. Use a short writable
`TMPDIR` for Unix sockets.

The real-machine acceptance run remains separate from automated fixtures:

- Simultaneous local and SSH shells, rapid typing, large paste, and output floods.
- Vim/other interactive applications, project switching, every terminal layout,
  and Escape ownership.
- Sleep/wake, idle SSH, network loss, lost acknowledgements, local daemon restart,
  and remote daemon restart.
- Confirm unchanged shell identity after recoverable transport loss, explicit
  output gaps where necessary, and no repeated input after recovery.
- Compare input/echo latency, Flutter frame time, memory, descriptors, threads,
  and SSH process counts against a pre-change baseline over a multi-hour run.

The deterministic tests do not substitute for that soak or establish a measured
pre-change latency/resource baseline.

### Implementation validation

- Community Rust workspace: passed, including 281 daemon tests per library and
  binary target (13 optional integration tests ignored in each).
- Community Flutter: full suite passed (560 tests), including the repeated
  snapshot transport and mounted-application regressions.
- Flutter analysis in both editions: no errors or warnings;
  informational lints remain.
- Commercial Flutter: 87 passed, four composer assertions failed. All four
  failures reproduced against unchanged baseline source.
- Commercial Rust: focused terminal tests passed in both library and binary
  targets (22 passed, one unrelated optional integration test ignored each).
  The earlier full workspace run found that
  `oldest_eligible_plan_claims_before_newer_work` fails its
  task-column assertion. The same failure reproduced against unchanged
  baseline source in isolation.
- Rendered narrow-pane previews were inspected for the normal shell, preserved
  gap state, restart confirmation, and output captured from a disposable Vim
  PTY. Terminal text, cursor placement, and viewport geometry remain intact.

The Commercial pin and `COMMUNITY_REVISION` were left untouched. Live SSH,
sleep/wake, and multi-hour soak acceptance remains pending.
