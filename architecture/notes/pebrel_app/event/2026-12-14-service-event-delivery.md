# Legacy event delivery for shared services

## Status
Proposed

## Context
The desktop runtime serves both GPUI and the legacy event loop. Several shared workers depended on the legacy window identifier and message enum just to return their results.

## Evidence
[Runtime dispatch](../../../../pebrel_app/src/runtime_api/transport.rs) treats an enqueue rejection as an unavailable UI and rolls back a prepared worktree. A missing response after acceptance has a different lifetime policy because a delayed PTY might still open. The GPUI callback currently gives no acceptance signal. The legacy event loop returns one.

## Decision
Keep separate checked and fire-and-forget callback contracts in Runtime. The [legacy proxy](../../../../pebrel_app/src/event/proxy.rs) maps Attach and Control, forwards message-bar and hook events, and captures the originating window and optional pane for toast activation. Taskbar attention precedes the toast throttle. [Worker adapters](../../../../pebrel_app/src/event/workers.rs) own request and window routing. SSH, provider and assistant services continue to own the underlying operations.

## Rejected alternatives
Treating every callback as successful would change cleanup on a closed event loop. Routing GPUI through a synthetic legacy window would introduce another window identity and lifecycle. Moving service operations into legacy code would duplicate the product implementation.

## Consequences
Checked dispatch uses a shared callback allocated when the server starts. Existing work queues, worker runtimes, discovery files, hook startup order, toast limits and GPUI delivery remain in place. Removing the legacy event loop will retire its adapters together.

## Validation
The Runtime wire tests cover rejected control, attach and successful responses. Compare the legacy build diagnostics with the preexisting baseline and run the product callback and service tests.

## Supersedes
None

## Revisit when
The legacy frontend is removed or the GPUI event queue begins reporting enqueue failure to Runtime.
