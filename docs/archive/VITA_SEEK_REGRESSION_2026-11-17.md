# Seek recovery regression: 2026-11-17

The installed E044451C executable was confirmed by USB hash. The new device log
records a 4.364-second decode pass with 210 frames processed for Cross Days
01-00-A00-016OP. The first fix's unbounded worker-side seek was a regression.
The OP produced only 36 displayed frames, approximately 2.5 fps.

A local extraction of that single WMV and ffprobe confirmed several ten-second
keyframe gaps. A seek five seconds beyond the decoder can therefore land behind
its current position and repeat a long GOP. Decoded counts are not movie lengths.

Changes:

- Seek catch-up uses the ordinary Vita 33 ms pass budget. Completed forward
  frames are published even when a newer forward seek is already queued.
- A recovery target and cooldown prevent restarting an unfinished seek on every
  display tick. Once ASF has loaded its index, a seek whose indexed keyframe
  would rewind the decoder continues sequentially instead.
- A seek before the first decoded picture first establishes the clip's PTS
  origin; seek timestamps include that origin.
- A departing clip's worker is stopped and joined before the next codec opens.
  It can finish its current bounded pass, rather than decoding obsolete frames
  for seconds alongside the next clip. A slow individual FFmpeg operation or
  IO operation can still exceed the between-frame budget.
- The previous picture (and its original texture identity) survives until the
  replacement picture arrives. This is presentation fallback only: it does not
  make IO, codec opening or first-frame decoding faster.
- Movie-first-picture and previous-worker-stop logs expose the actual delay.
  Timing counters include work whose output was replaced or rejected.

Validation: Vita Release compilation/link and desktop type checks passed.
Seven production-worker tests run with a controlled fake decoder, covering
moving targets, no starvation, monotonically published indices, recovery and
codec release. Three production timestamp conversion tests were run separately
without the unavailable desktop SDL3 library. These tests do not establish
on-device frame rate, visual continuity or complete OP playback.

The VPK uses frozen Stable 04 artwork, preserving all 24 non-executable entries.
The executable is checked byte for byte against the new SELF. This is a test
build; hardware acceptance remains pending. Compare cut-to-picture timings and
OP behavior at 1x, 2x and 4x before drawing a performance conclusion.
