# Teams activity journal and cache-loss evidence

## Status

Implemented for Teams IM polish 7.

## Context

Team timelines and alert indicators need the same activity history across the Teams panel and command center. Token accounting differs between Pi RPC and ACP. ACP permission decisions also need durable delivery state when the provider process or daemon exits.

## Evidence

Pi reports cache reads per assistant request, including later tool-loop requests that can hit a cache missed by the first request. ACP reports turn totals and can report context size independently through `usage_update`. Some ACP adapters omit cache readings entirely. In-memory permission bindings disappear when the process exits, even when an approval decision remains in SQLite.

## Decision

Write structured activity to the existing SQLite `events` journal and retain the latest 2,000 activity entries per team. The daemon and Hub project the same journal. A local Hub can read the persisted journal while a daemon is offline, subject to the existing filesystem and SQLite locking checks. UI preferences do not participate in retention.

Use the first assistant request for Pi RPC cache evidence and remove context growth from ACP turn totals when the provider reports cache telemetry. Carry a bounded set of notable observations alongside the existing Runtime pane snapshot, keyed by generation and sequence. Keep approval delivery state separate from the recorded decision, and clear it as the permission or session ends.

## Rejected alternatives

A second event database would introduce independent retention and synchronization. Polling provider APIs for cache status would add calls and rely on capabilities that the adapters do not share. Replacing an approved or denied decision during archival would erase audit history.

## Consequences

Cache-loss events identify a measured pattern for TTL calibration. They are suppressed when the context baseline or provider telemetry is missing. Compaction token counts remain null when the provider does not supply them. The bounded provider handoff can lose older observations if the daemon does not inspect a session for more than 32 notable events.

## Validation

`test-team-activity.mjs` covers Pi request selection, ACP thresholds, activity projections, separate unread and approval counts, and offline history. `test-session-cache.mjs` exercises keepalive timing and session-generation boundaries. `test-delivery.mjs` exercises reset archival and reply receipt routing.

## Supersedes

None.

## Revisit when

A provider adds authoritative cache eviction metadata or the Runtime host supplies a durable event cursor across daemon disconnects.
