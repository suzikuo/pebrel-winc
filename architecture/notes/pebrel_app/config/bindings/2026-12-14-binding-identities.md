# Persisted keyboard binding identities

## Status
Proposed

## Context
The numeric binding and raw binding readers both interpret a number as a platform scan code. The legacy event adapter uses the physical code name or the debug representation of an unknown native code. Changing either identity can silently disable existing bindings.

## Evidence
[Binding deserialization](../../../../../pebrel_app/src/config/bindings.rs) handles characters and aliases before consulting the named vocabulary. Plain strings cannot supply a dead key payload. [Matching](../../../../../pebrel_app/src/shared_ui/keymap.rs) distinguishes physical and logical values.

## Decision
Freeze the accepted names in original diagnostic order and the three desktop scan code mappings at the versions used by winit 0.30.13. Resolve the entire numeric value before applying the platform's unknown-code representation. Retain frontend event conversion inside the legacy feature.

## Rejected alternatives
Accepting arbitrary names would turn configuration errors into unreachable bindings. Using only the terminal encoder's subset loses valid non-terminal actions. Narrowing to 16 bits before lookup can reinterpret an unknown code as a real key.

## Consequences
Adding a supported key requires explicit consideration of persisted names and event identities. Linear name lookup occurs during configuration loading only. Event matching remains unchanged.

## Validation
Compare [names](../../../../../pebrel_app/src/config/bindings/key_names.rs) and [platform mappings](../../../../../pebrel_app/src/config/bindings/scancodes.rs) against the prior implementation. Test aliases, exact positions, numeric entry points and trigger matching.

## Supersedes
None

## Revisit when
A new platform or an intentional configuration migration changes the accepted vocabulary or native code encoding.
