# Teams terminal routing

## Status

Implemented.

## Context

A terminal could open the wrong Teams project when its tab group matched multiple projects. The panel's group shortcut ran before the Hub and registry path matches. Polls could keep the previous project as if the user had selected it.

## Evidence

The registry exposes member bindings, project roots and WSL distribution identifiers. An active Hub resolve can supply a more specific registered alias. Older responses can omit bindings entirely. An empty binding list explicitly reports the absence of bindings.

## Decision

Active resolve and polling share the same selection function. Explicit selection and unique pane bindings precede worktrees and project roots. Equal-strength evidence remains visible for manual selection. Group fallback requires a unique running project with a confirmed root. Resolve can discover projects, so the panel lists the registry afterward. Before routing or caching a hit, it checks that the later list still registers the matched root or the main checkout of its worktree alias for that project in the same path namespace. Cached Hub paths remain scoped to that project's registry roots and path namespace. A populated root list is authoritative. The display root is used for routing only when the list is absent or empty. Legacy pane ownership is scoped to the focused terminal view's GPUI entity ID and expires without fresh registry binding evidence.

## Rejected alternatives

Using the Hub's first match would keep the result sensitive to registry order and bypass same-root conflict handling. Passing the previous selected ID through every poll would prevent routing from adapting to updated bindings. Reusing local registry hits as cached aliases would let a removed root keep routing a project.

## Consequences

The terminal supplies cwd and pane facts without checking the filesystem in the render path. A background fetch supplies health for accessible host roots. WSL and UNC paths retain namespace-aware matching without waking distributions or opening network shares for a health probe. A valid explicit ID and a missing explicit ID remain distinct outcomes.

## Validation

See the route module's unit cases and the Teams pane tests for pane ownership, ties, path namespaces, active and cached evidence, and missing selections. The poll regressions transfer a live directory between projects without changing the terminal cwd, including a transfer between the resolve and registry responses. The panel regression reuses a numeric pane ID with a new terminal entity and covers legacy missing and empty bindings.

## Supersedes

None.

## Revisit when

The Hub exposes authoritative pane-instance identities and root health, or the registry no longer supports legacy summaries.
