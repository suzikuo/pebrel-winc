# Teams chat mention navigation

## Status

Implemented for the Teams conversation feed and composer.

## Context

Group messages persist `to_id = "all"` both for explicit mentions and for
broader delivery. The header previously displayed a recipient only for direct
messages. A mention in the body had no navigation action.

## Evidence

The runtime [mention scanner](../../../../../pebrel_app/resources/skills/pebrel-multi-agent/v2/mentions.mjs)
matches the longest known member ID, applies an ASCII suffix boundary, and
recognizes three broadcast spellings. Delivery receipts can include all
eligible members, including for messages whose body addresses nobody.

## Decision

The Teams [mention scanner](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel/chat_mentions.rs)
returns byte ranges for both the composer and the transcript using the
runtime's lexical exclusions. The composer sends the same source it scans,
including leading indentation. Known handles in Markdown links and file
paths can continue to address a recipient. Only the body rewrite consults
Markdown source positions and recognized attachment paths to preserve
existing formatting and link destinations. Protocol-field cleanup carries
the original mention ranges through its edits so it cannot turn protected
source text into a member link. The transcript converts surviving matches to
internal links and keeps the displayed handle. Both those links and the
header buttons validate the project and current roster before opening the
existing member drawer.

Group chips require a named mention and, when available, a matching receipt.
Broadcasts suppress group chips. A historical message without receipts can
show its known named mentions. Existing direct recipients retain a readable
label if the member has left the roster.

## Rejected alternatives

Using receipt keys alone could display an entire team as individually addressed.
Rendering a second body view would duplicate Markdown selection, formatting and
link dispatch. Persisting explicit targets would require a schema change and
still leave old messages to interpret.

## Consequences

Attachments and ordinary links continue through the existing transcript paths.
A stale member action is scoped to the project that rendered it. The frontend and runtime use a shared fixture for routing, joint review,
and persisted receipts. Using the rendering parser to determine recipients
would change how paragraph indentation and existing link labels affect delivery.

## Validation

The Rust tests cover shared routing vectors, byte ranges, generated Markdown and
receipt fallback. The GPUI test clicks both entry points at wide and narrow
sizes and verifies member drawer focus and back navigation.

## Supersedes

None.

## Revisit when

The message projection carries explicit per-message recipient intent or the
Markdown widget supports link annotations against the original source ranges.
