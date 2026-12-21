# Member quota recovery and verified agent replacement

## Status

Implemented for review.

## Context

Provider limits can interrupt a dispatched turn while the task assignment,
Thread obligations, and worktree still belong to the same seat. A replacement
CLI also needs to acquire that seat without inheriting authority from an old
transport or starting with an empty context.

## Evidence

Pi marks provider failures in typed assistant outcomes and settles after its
internal retries. The native terminal hook reports addressed failed turns after
Pebrel validates pane ownership and event ordering. Some PTY clients only show
known diagnostics on their live screen. A terminal viewport can contain both a
successful response that quotes an error and older occurrences of real errors.
A successful input delivery can also precede process exit or session replacement.
The delivery ledger already binds open obligations to a turn epoch and leases to
an assignment timestamp.

## Decision

The daemon owns the persisted pause, retry deadline, and in-progress candidate.
Scheduling checks the pause before work is selected and again before sending.
The transaction that releases a pause credits its duration back to assigned
leases without changing their identity. Timed protocol obligations keep their
remaining time during the pause. The interrupted turn releases its obligations
without counting a failed attempt.

Protected seats may resume an existing verified session. Replacement checks the
catalog, worktree, runtime generation, pending input, and generation-specific MCP
handshake. The new session accepts the working snapshot and task context before
its binding becomes available to the scheduler. After input acknowledgement, the
daemon obtains a fresh Runtime view and checks the candidate's window, pane, process
and runtime generation. Pi RPC also reads the uncommitted session from its host.
The candidate must still be live and have the identity that accepted the handoff.
The binding and MCP credential become active in the same SQLite transaction. A
candidate left by a daemon restart is discarded only after checking its recorded
runtime generation.

## Rejected alternatives

Provider error vocabulary alone cannot authorize pausing a member. The PTY
fallback requires an independently reported failed transition or nonzero exit
for the same session and a known diagnostic row that occurs more often than in
the viewport before submission. The count allows a repeated diagnostic to be
recognized while its previous occurrence is still visible. An ambiguous viewport
cannot provide enough evidence to pause a member. Requeuing the task to another
seat would change its assignment and can strand uncommitted work.

## Consequences

Switchable CLI targets expose a supported orchestrator MCP registration. Retry
attempts share backoff for five minutes after a successful resume. A controller
can trigger the same operation from the local Hub or authenticated CLI. Worker
MCP credentials are scoped to their committed session and the existing local
control plane remains the operator authority.

## Validation

`test-member-quota.mjs` exercises SQLite persistence, transitions, scheduling, and
replacement with a controllable runtime. It covers successful replies quoting a
429, independent repeated failures with identical diagnostics, PTY candidate exit
and replacement, and a Pi RPC process that exits after acknowledging the handoff.
`test-pi-agent-session.mjs` exercises settled provider outcomes independently
from ordinary assistant content.

## Supersedes

None.

## Revisit when

Provider-specific structured error coverage removes the need for live PTY
fallbacks, or the local orchestrator adopts per-process operating-system
credentials for all worker and operator commands.
