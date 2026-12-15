# Appearance owns wallpaper controls and borrows runtime media

## Status

Implemented on the wallpaper restoration branch.

## Context

The cleanup in `f1871dd0` removed the draft editor together with wallpaper presentation. The remaining Appearance pane applies settings immediately. It has no separate draft source to publish or cancel.

## Evidence

`SettingsPane::apply_persisted_runtime` refreshes the shared settings snapshot. `wallpaper::update_wallpaper` owns source replacement, generation checks and the prepared sharp, blurred and Mica images. `animated/scene.rs` already coordinates playback across windows. The inherited static backdrop owns window alpha while independent tab materials preserve the card scrim.

## Decision

Use the existing Appearance background section, shared runtime keys and media backends. The preview borrows the prepared image or playback clock and clips painting to its own bounds. The native macOS video layer stays attached to the window. GIF decoding uses the bounded GIF reader, and H.264 uses Media Foundation, dynamically loaded GStreamer or AVPlayer on the corresponding host.

`background_image_blur` is an opt-in boolean in `pebrel_settings`. Missing or invalid values preserve the sharp image. The workspace, sidebar strip and preview select the same cached texture. Window material and the settings readability layer remain independent.

## Rejected alternatives

A separate draft image loader would duplicate cache ownership. A second animation clock would compete for the shared decoder lease. Reusing the window blur setting would couple image softness to platform capabilities.

## Consequences

Switching image blur requires no extra decoded copy. The setting has no effect on animated media. AVPlayer video is visible in the main window and has no inline video preview.

## Validation

The settings round-trip and reset test checks independent window material. GPUI fixtures click the blur switch, verify preview removal on clear, exercise inherited and custom tab materials and check cached image identity through layout changes.

## Supersedes

The draft preview ownership in [the former editor](2026-10-02-draft-background-preview.md) for the Appearance pane.

## Revisit when

Appearance gains unapplied draft media or a platform exposes a separately compositable video preview.
