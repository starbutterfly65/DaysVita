# Vita movie seek recovery, 2026-11-17

Status: this initial test failed hardware acceptance (black cuts and severe
fast-forward stalls). See VITA_SEEK_REGRESSION_2026-11-17.md for the correction.

The USB device log and VID20261117165729.mp4 show repeated pictures during
Cross Days 01-00-A00-016OP. An ASF backward seek returns a preceding keyframe,
not the requested frame. Labelling it with the requested index allowed old
pictures to pass the forward-only publication checks.

The current decoder obtains frame indices from decoded presentation timestamps
relative to the clip's first timestamp. After a seek, the movie worker decodes
forward to the actual target without the normal 33 ms catch-up budget. Normal
forward decoding retains its existing budget. This change does not alter the
selected speed or the script clock.

The new SELF built at 17:10 was initially absent from the VPK: CMake copied a
stale `.vpk.out`. The installed executable and that stale package both hash to
`b3c0ea00ed95308b2087dc73d9e320eedf6737d44456c7baed030ce334d44859`.
The corrected executable hashes to
`e044451cb2bc2292341279f71b9fa82e1e4f53f90f185338fd0680b43a99063c`.

`tools/package-vita.py` replaces the executable in the frozen Stable 04 artwork
template and verifies every output entry. All 24 non-executable entries are
preserved byte for byte. `tools/build-vita.ps1` now rejects a VPK whose executable
does not match the current SELF. The guard was exercised with both the stale
CMake package (rejected) and corrected package (accepted).

Validation: previous-turn desktop `cargo check --lib --tests` and Vita Release
compilation succeeded. Repackaged VPK: 25 entries, no errors or warnings from
the Vita packaging checker. Desktop linked unit tests were not run because the
host SDL3 static library is unavailable. The new executable has not yet been
tested on hardware. Frame decode counts include work performed after seeking
and do not establish the movie's full duration or completeness.

Hardware acceptance: replay the same OP at 2x and 4x, check for repeated earlier
shots and whether the ending is reached, then return to 1x and check audio/video
timing and the next scene. Retain the resulting device log and screen recording.
