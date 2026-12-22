# Orchestration test isolation

## Status

Implemented for the v2 Node test suite.

## Context

Daemon startup can register through inherited Hub credentials or discovery metadata. Its WSL beacon and Pebrel Runtime discovery use separate inputs. A temporary project root by itself leaves those discovery paths live.

## Evidence

A legacy daemon registration can create a durable project, even though stopping the daemon removes its live registration. The Hub's direct startup uses its registry argument or a default under the user home. The CLI's registry environment variable controls a different entry point.

## Decision

[The test fixture](../../../../../../pebrel_app/resources/skills/pebrel-multi-agent/v2/orch-test-fixture.mjs) gives each test worker a temporary home, temp directory and discovery root. Standalone daemons explicitly clear registration inputs. Hub tests bind an OS-selected loopback port and can start a legacy daemon against a fixture-owned Hub and explicitly grouped project. Runtime calls use injected substitutes or isolated discovery, and the fixture awaits service shutdown before deleting its directories.

## Rejected alternatives

Setting only the registry variable leaves both explicit daemon registration and metadata discovery active. Ad hoc environment overrides at individual call sites omit inputs inherited by children and allow the same startup path to drift between tests.

## Consequences

Use the fixture before creating temporary projects or starting orchestration subprocesses. Hub restarts within a test reuse the same explicit registry. Each fresh registry directory uses its own Hub-generated credentials.

## Validation

[test-orch-isolation.mjs](../../../../../../pebrel_app/resources/skills/pebrel-multi-agent/v2/test-orch-isolation.mjs) observes an HTTP Hub substitute and a TCP Runtime substitute, preserves default-path sentinels, and checks worker cleanup after success, failure and retry.

## Supersedes

None.

## Revisit when

The Hub, daemon and Runtime use a shared explicit discovery configuration that can be passed through all startup paths and child processes.
