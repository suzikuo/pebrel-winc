# Push mobile screen updates when desktop terminal output changes

## Status

Implemented in the GPUI Runtime and negotiated by Android.

## Context

The previous compact live history window reduced each read, but a physical keystroke on the PC could still wait for Android's next idle poll and a round trip. Phone input delivery can be fast while the same terminal output remains behind. The existing Android stream already applies ordered screen frames and grants credit after publication. The GPUI Runtime did not provide its producer.

## Evidence

[`TerminalView::process_event`](../../../../pebrel_app/src/gpui_shell/terminal/view.rs) receives mailbox-coalesced PTY wakeups, including grid changes. [`DesktopReadScheduler`](../../../../mobile/android/app/src/main/java/io/github/kuddev/pebrel/mobile/connection/DesktopReadScheduler.kt) backs off to 500 ms after idle reads. [`DesktopScreenStream`](../../../../mobile/android/app/src/main/java/io/github/kuddev/pebrel/mobile/connection/DesktopScreenStream.kt) checks the subscription, pane and frame sequence before applying deltas.

## Decision

Route terminal wakeups to the subscribed window and pane. The UI marks the pane dirty. A Runtime connection worker captures through the shared `ReadPane` path, coalesces bursts with a 32 ms minimum interval and keeps four unacknowledged frames at most. Further output leaves the pane dirty for the next available credit. The bridge reuses its authenticated subscription channel. Android negotiates history-aware streaming and replaces the subscription when its history anchor changes. Each subscription begins with a full baseline. Peers without the history-aware capability retain the previous read fallback when required.

## Rejected alternatives

- Poll faster from the phone. Each update still depends on an independent request, and idle terminals continue to consume work.
- Transmit raw PTY bytes. Mobile readers need the actual desktop grid, including resize, wide cells and independent read-only history coordinates.
- Echo keystrokes on the phone optimistically. Terminal applications may transform output, disable echo or change mode, and physical input on the PC would remain delayed.

## Consequences

An active subscription owns a bounded worker and a pane-local baseline. Screen acknowledgement controls publication pressure. The desktop GPU and input RPC lifecycles remain independent of screen credit. A history page change retires its previous baseline, so it fetches an initial frame over the same authenticated transport.

## Validation

The Windows wire regression changes the pane fixture after the first frame and receives a single-row delta without a second read request. Additional coverage exercises target validation, backpressure and unsubscribe. Android stream tests cover ordered decode, pipelined credit, replacement and cancellation during subscribe. GPUI display and Cloudflare mobile-data timing require native-device acceptance.

## Supersedes

None. The compact history window remains the negotiated snapshot fallback and informs the streaming window size.

## Revisit when

Native profiling shows the shared grid projection or rendering dominates after moving updates off remote polling, or clients require paging without replacing the subscription.
