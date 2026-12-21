# Terminal key facts at the frontend boundary

## Status
Proposed

## Context
GPUI and Runtime synthesize terminal input. The legacy shell receives native events. Each feeds the same byte encoders.

## Evidence
[Kitty and Win32 encoding](../../../../pebrel_app/src/shared_ui/terminal_input.rs) distinguishes left and right modifiers and numeric keypad keys. Binding locations permit wildcard equality. Windows composition can carry multiple UTF-16 units independently of virtual key identity.

## Decision
Keep exact key facts in the app's input types and adapt native events inside the legacy shell. Reuse binding modifier flags by name. Depend directly on the already locked smol_str 0.2.2 for character and text storage to preserve inline strings and cheap clones in the input path.

## Rejected alternatives
Binding key names require formatting on the event path and wildcard locations lose side identity. Reconstructing virtual keys from characters loses native keyboard layout data.

## Consequences
New encoded named keys require a corresponding frontend mapping. Unsupported keys retain native records. The legacy conversion can be removed with its shell.

## Validation
Exercise terminal_input and GPUI keymap byte tests, including release, composition and runtime submission. Check native conversion in the legacy build.

## Supersedes
None

## Revisit when
A frontend supplies additional keyboard facts or changes its text representation.
