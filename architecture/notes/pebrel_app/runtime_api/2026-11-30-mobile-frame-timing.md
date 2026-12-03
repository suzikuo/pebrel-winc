# Mobile terminal latency diagnostics and row reuse

## Status

Implemented in the GPUI Runtime, mobile bridge and Android.

## Context

A phone connected to an older desktop can still poll after a newer desktop has been installed. A successful session and a transport label cannot determine which screen update path was used. The push path was also decoding every Android cell again after patching only one row and projecting a plain-text tail that the grid renderer did not use.

## Evidence

[`DesktopScreenSync`](../../../../mobile/android/app/src/main/java/io/github/kuddev/pebrel/mobile/connection/DesktopScreenSync.kt) carries the JSON array identities of unchanged rows into the next frame. [`screen_stream`](../../../../pebrel_app/src/runtime_api/screen_stream.rs) owns the coalescing and credit wait until a frame can be emitted.

## Decision

Time desktop frame preparation from the first pending screen wakeup through frame assembly. A separate Android monotonic interval covers accepted frame delivery to the screen consumer and preparation of its display model. The details dialog samples an existing read-only RPC over the authenticated connection for round-trip timing. Each side reports a local duration. On polling peers the desktop timer starts at the bridge's local read request when the peer supplies that measurement. Android reuses validated rows by identity and checks their retained byte counts against the same frame-wide limit. Palette or column changes invalidate reuse. GPUI grid subscriptions skip the text tail, and the bridge forwards bounded Runtime event frames without re-encoding their payload.

## Rejected alternatives

- Derive a one-way figure by subtracting Windows and Android timestamps. The clocks do not share a reliable offset and the route can be asymmetric.
- Read and clear the terminal rendering damage set for the mobile stream. The desktop renderer owns that state, and multiple subscribers and independent history pages need their own baselines.

## Consequences

The display describes the most recent prepared frame. A connection round trip includes desktop RPC handling. The phone duration ends before drawing. Both old and new desktops can be used with the new Android app. Older peers omit the desktop timing. Windows still captures the grid for delta comparison, which preserves history, scroll and resize behavior.

## Validation

The Runtime wire test checks timing metadata and absence of the redundant tail, and the Android decoder test checks that delta application retains unchanged rows and that palette changes invalidate them.

## Supersedes

None.

## Revisit when

Device measurements show that Windows grid projection, Android drawing or wait for frame credit is a substantial contributor to echo latency.
