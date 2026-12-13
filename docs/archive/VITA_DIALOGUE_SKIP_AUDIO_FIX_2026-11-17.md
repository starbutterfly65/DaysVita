# Manual dialogue skip audio fix (2026-11-17)

The School Days HQ build was audited directly from the connected installation's
`Packs/Script.GPK`: 1,859 scripts, 30,366 subtitles. At a subtitle start, 30,167
scripts have a voice beginning on the same frame, 19 have a still-active voice
that began earlier, and 180 have no active voice. This confirms that selecting
the voice only by matching event start times misses real School Days lines.

Right on an unfocused control bar now selects the next `[PrintText]` start.
Explicit dialogue jumps cut the old dialogue voice and dispatch at most the
newest voice event active at the destination, including a line whose start is
before the last render tick. Crossed old voice events are suppressed. This
behavior is marked by the input path, never guessed from elapsed frames, so
ordinary playback stalls and naturally overlapping voice tails keep their
existing behavior. BGM and numbered SE/music channels are left running.

Validation: 68 host audio/IO/navigation tests, five School Days archive audit
tests, desktop library/test type-check, Vita release build, and VPK checker (25
entries, no errors or warnings). The VPK retains all 24 non-executable
resources from the verified stable template. Hardware listening remains
unverified.
