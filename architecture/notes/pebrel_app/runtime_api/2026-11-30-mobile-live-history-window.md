# Bound the mobile live terminal history window

## Status

Implemented for mobile terminal reads with desktop history support.

## Context

The Windows Runtime exposes `pane.read` for mobile terminal previews. A read includes a color grid and independent scrollback coordinates. The phone used the entire 200-row history page even while following live output. This repeatedly projected terminal cells on the desktop and decoded and reflowed rows on the phone that were mainly needed for browsing history.

## Evidence

[`SessionRepository.watchDesktop`](../../../../mobile/android/app/src/main/java/io/github/kuddev/pebrel/mobile/session/SessionRepository.kt) fetches the visible pane through a single in-flight request. [`ScreenBaseline`](../../../../pebrel_app/src/runtime_api/mobile_screen.rs) computes row deltas after the Runtime projects the requested screen. [`TerminalSnapshotView`](../../../../mobile/android/ghostty/src/main/java/io/github/kuddev/pebrel/terminal/TerminalSnapshotView.kt) can request an older page using the retained history coordinates.

## Decision

Use the negotiated live row count plus 16 nearby rows for reads that follow output, up to the existing 200-row limit. Keep the full-sized request for the first read and anchored history pages. Reevaluate the live row count on each result to account for pane resizing. Move the Runtime screen value into the delta baseline and skip size comparisons when no rows changed.

## Rejected alternatives

- Lower the history page limit for every read. This increases trips for people browsing scrollback.
- Increase the polling rate. This increases repeated screen projection while leaving the network round trip and grid size in the input echo path.
- Enable the Android screen subscription without negotiation. The current Windows Runtime does not advertise that subscription.

## Consequences

The phone can ask for a history page sooner when scrolling back from the live screen. The request format and server page cap remain compatible with installed clients. Live echo still depends on the screen-read round trip and local rendering cost.

## Validation

Existing desktop tests exercise unchanged and single-row deltas, incompatible baselines and resize. Android regression coverage exercises input refresh, negotiated history reads and mobile history viewport behavior. A connected phone is required to measure perceived latency across the live public route.

## Supersedes

None.

## Revisit when

The Windows Runtime supports change-driven screen subscriptions with independent mobile scrollback or profiling shows that terminal projection dominates the live path after bounding the page size.
