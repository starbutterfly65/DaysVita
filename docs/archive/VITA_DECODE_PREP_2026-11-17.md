# Bounded decode and cut preparation (2026-11-17)

This pass targets render-loop waits without increasing the resident cache
budget. The active movie still owns the only FFmpeg WMV decoder.

- On Vita, the movie worker prepares at most two sequential frames beyond the
  requested timeline frame. It publishes a prepared frame only when its script
  frame is due. The combined queued pixel capacity is capped at 2 MiB, and the
  worker stops before an additional output would exceed the cap. 12x/24x keep
  the existing sparse-keyframe strategy; 2x/4x continue to use sequential
  decode.
- One upcoming visual uses the existing single preparation slot. A small WMV
  is read into a bounded raw blob up to 4 MiB. A larger, uncompressed WMV uses
  the existing two-window stream (two 1 MiB byte windows) and warms those
  windows before the cut. It does not create a second decoder.
- The nearest upcoming PNG is decoded on the preparation worker only when its
  compressed and RGBA allocations together fit in the same 4 MiB budget. When
  it does not fit, playback uses the previous synchronous path and does not
  exceed that budget speculatively.
- At 2x/4x the next visual search horizon scales with playback rate, up to the
  previously existing two-second media horizon at 1x. This gives storage and
  PNG preparation wall-clock time without growing the single-item queue.

Validation: worker tests cover deadlines, two-frame and byte ceilings, large
frames, EOF, an in-flight blocked decode, speed changes from sparse to normal,
and 2x/4x sequential recovery. The existing audio/IO suite includes read-ahead
window ownership and seek behavior. Desktop type-check and Vita release build
passed, and the package retains the verified stable template's menu resources.

This is a bounded policy change, not a claimed performance measurement. The
Vita CPU and storage workload must be compared on the same scenes against the
previous build using the existing per-clip decode wait, queue, stream-window,
PNG preparation, and cut-to-picture logs. It may shift storage/decode work
earlier and reduce main-loop stalls; the benefit on physical hardware remains
unverified. No larger persistent cache or video transcode cache was added.
