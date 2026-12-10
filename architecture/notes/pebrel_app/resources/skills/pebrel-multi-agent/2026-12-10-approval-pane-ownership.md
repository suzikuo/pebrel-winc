# Ownership of the approval pane

## Status

Proposed for the member and approval controls update.

## Context

The daemon evaluates approvals in `auto-safe`, `manual`, and `smart` modes. `smart` can consult a resident ConPTY pane after the HTTP guard. The pane can be closed from the terminal or independently of the approval mode.

## Evidence

The mode switch cleared `conpty_pane_id` before asking the Runtime to reclaim the pane. A failed close lost the information needed to retry. A numeric id can also refer to a different terminal after the Runtime restarts. Runtime snapshots identify the process and its generation, and the close command addresses one pane in its window.

## Decision

The daemon serializes config updates, ConPTY mutations, and reconciliation. Each close uses the Runtime endpoint that verified its target, with the process generation and window recorded alongside the pane id in `approver.json`. The endpoint credential stays in memory. Terminal events trigger a fresh snapshot so delayed frames have no authority over the current binding.

The daemon atomically updates the JSON binding and then synchronizes the corresponding SQLite member before emitting `approval.conpty_changed`. After verified disappearance it records the closure intent in `conpty_auto_disabled`. Startup honors that intent. The user can reopen the fallback explicitly or select `smart` again after using another mode.

## Rejected alternatives

Clearing the record before calling the Runtime made failed requests unrecoverable. Closing the surrounding tab risked discarding other splits. Retaining a legacy numeric id without generation evidence exposed a replacement pane to the same close operation.

## Consequences

The Hub reads engine mode and ConPTY state from the live daemon. An offline Hub reads the effective disk mode. A legacy binding is reusable when its SQLite seat supplies matching generation and window evidence. Other legacy ids are cleared on the first verified Runtime scan, after which the user can reopen the fallback explicitly.

## Validation

The temporary-bus test exercises the mounted Hub and SQLite store with controlled Runtime snapshots and SSE. It covers overlapping requests, close failure and retry, lifecycle reconciliation, generation replacement, and suppression across daemon restarts. See [test-approver-conpty.mjs](../../../../../../pebrel_app/resources/skills/pebrel-multi-agent/v2/test-approver-conpty.mjs).

## Supersedes

None.

## Revisit when

Revisit the persisted binding and endpoint pinning if the Runtime exposes durable pane identities and a conditional close operation.
