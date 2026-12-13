# Real-time fast-forward: 2026-11-17

The user selected real 4x script/audio advancement with visible video skipping
when decoding cannot meet the deadline. This is not a promise of smooth 4x
video. The installed cut-recovery build decoded the tested Cross Days OP at
approximately 40 source frames/second, while 4x requires 96. Its WMV3 reference
chains cannot safely be skipped by dropping arbitrary compressed P packets.

## Behavior

- At 4x and above, more than 150 ms of wall-clock decode lag triggers a seek
  toward the following keyframe, rather than repeated recovery from an older
  keyframe. Script time and audio speed are unchanged.
- Actual picture timestamps are preserved. A keyframe ahead of script time is
  cached and published only once its presentation time arrives. Waiting does
  not repeatedly seek or decode expired history.
- Both a cached and an in-flight future keyframe are cancelled when reducing
  the speed below 4x. Normal decoding restores the current reference chain.
  Request coalescing retains that restoration even at the same target index.
- 2x retains sequential bounded decoding. One raw-movie prefetch blob is now
  capped at 6 MiB instead of 4 MiB, covering the measured 5.2 MiB OP lead-in.
  There is still only one speculative blob and no second speculative codec.
- A once-per-second fast-forward log records wanted/shown/future indices and
  frame lag for the next hardware test.

The tested OP has keyframe gaps of roughly ten source seconds. Under sustained
4x overload a displayed picture can therefore remain for approximately 2.5 wall
seconds before the next usable keyframe. This intentionally sacrifices video
continuity to avoid an ever-growing audio/video delay. It cannot deliver both
full motion and real 4x decoding on the measured CPU budget.

## Validation and limits

Twelve production-worker tests pass with a controlled fake codec, including
future-frame deadlines, no repeated seeks while waiting, monotonic publication,
speed reduction during an in-flight forward seek, target coalescing, sequential
2x behavior, recovery and codec release. Vita Release compilation/link passed.
Host PyAV verified forward ASF keyframe seeking against the extracted OP; that
host library is not the linked Vita FFmpeg library. No on-device playback test
has yet been performed for this build.

Packaging uses Stable 04 as the verified artwork template. All 24 non-executable
entries are retained byte for byte; the new SELF is compared with eboot.bin.
The source snapshot and native ELF symbols accompany the test build. This is
an experimental synchronization policy, not a new frozen stable release.
