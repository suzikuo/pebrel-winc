# 群聊同角色成员的稳定辨识（头像、颜色、显示名）

## Status

Accepted — implemented in `teams_panel/member_identity.rs`,
`teams_panel/format.rs` (`member_name`, `participant_label`), chat feed,
main/sidebar member lists, roster/settings member rows and the `@` picker.

## Context

Permanent `dev` and temporary `temp-dev-workbuddy` members share the same role
label (`研发`). Message headers, member rows and `@` candidates previously showed
only that role or took a single initial from the same shared label, so users could
not tell who spoke or who a mention targets even when both members appeared side
by side. Hover/member cards also used raw ids in some places while lists used
`role (id)` / `role · id`, making the same member look different across surfaces.

## Evidence

- `format::participant_label` returned only `member.role` for roster members while
  `format::member_name` returned `role · id`; chat messages and reply previews used
  the former and lists used the latter.
- `chat_feed.rs` derived the avatar text from `from.chars().next()` (both same-role
  members rendered `研`) and drew every avatar with `theme.primary`.
- `chat_manage.rs` derived its avatar initial from the full display name, and the
  Overview member row had a status dot but no member avatar; the mention picker
  showed text only.
- `teams_panel_tests/chat_member_identity.rs` covers deterministic initials/colors
  for `dev` vs `temp-dev-workbuddy`, canonical labels in prose and ID-based mention
  selection; GPUI checks avatar presence in Overview, transcript, main member list
  and `@` picker and verify clicking a candidate inserts `@temp-dev-workbuddy `.
- `teams_panel_tests/mod.rs`/`overview.rs` continue to assert member row titles and
  special participant labels.

## Decision

- One presentation helper owns the member visual identity:
  - `avatar_text(id)` derives up to two initials from id tokens (`dev` → `DE`,
    `temp-dev-workbuddy` → `TD`), never from the shared role label.
  - `avatar_color(id)` selects one of 12 fixed hues via a mixed FNV-1a hash of the
    immutable member id, with fixed saturation/lightness so white initials keep
    readable contrast. Colors are deterministic across rejoins, new sessions and
    all surfaces; no persisted UI-only fields are needed.
  - `avatar(id, size)` renders the badge and is reused by chat feed, Overview rows,
    main member list, sidebar member detail, roster manager, settings and `@` picker.
- `format::member_name` remains the single canonical display name (`role · id`, or
  the id when the role is empty/identical). `participant_label` maps roster members
  through it, so messages, reply previews, thread previews, member cards, approval
  rows, picker labels and member lists show the same distinctive text.
- Mention selection still inserts and tracks the member id (`@dev `,
  `@temp-dev-workbuddy `); only the candidate label shows the avatar + display name.
  This keeps delivery/routing by ID while making the visible recipient unambiguous.

## Rejected alternatives

- Persisting avatar/color fields on the Hub roster: adds migration and drift risk
  for data that can be derived deterministically from the immutable id.
- Random or per-session colors: same member changes color after rejoin/new session.
- Only adding the id tag to the existing role header: still hides the distinction in
  member rows/picker where the role is shared and leaves avatars identical.
- Using the role initial for the avatar: `研发` produces the same glyph for all devs.

## Consequences

- Any rendering path that has a member id gets consistent initials and color without
  extra Hub fields; unknown/pseudo ids still receive a stable badge.
- The canonical name is slightly longer in prose (`研发 · dev`) because every member
  shows its id; this is intentional so text-only readers can distinguish senders and
  mentions.
- Twelve palette colors can repeat across large rosters; initials + canonical names
  remain the primary disambiguators, with color as a secondary cue.

## Validation

- `cargo test -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --locked --offline -- teams_panel::tests::` → 146 passed, 0 failed (includes the 3 new identity tests).
- `cargo test -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --locked --offline -- teams::tests::` → 58 passed, 0 failed.
- `cargo test -p pebrel --test i18n_contract --locked --offline` → 12 passed.
- `cargo check -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --tests --locked --offline` passes.
- `file_line_budget` / `check_architecture` keep only the pre-existing over-limit files (`teams_panel_tests/mod.rs` unchanged at 2017; new files are small).

## Supersedes

None.

## Revisit when

The Hub starts persisting explicit member display names/avatars, or the mention
syntax moves from member ids to display labels.
