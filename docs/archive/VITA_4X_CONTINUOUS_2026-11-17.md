# Restore continuous 4x decoding: 2026-11-17

## Vita decoder and upload measurements

The native-size YUV420P path can retain the decoder's reference-counted
picture and upload its planes with their original pitches. A frame with an
unsupported layout, a filtered frame, or a CPU-scaled frame uses the existing
packing or RGBA path. The bounded queue accounts for the retained FFmpeg
buffer sizes. The `direct_yuv` count in `movie decode probe` confirms that the
direct upload path was selected.

Compare the continuous baseline and the direct-upload build using the same
scene, rate, GPU scaler, and playback settings. For `00-00-A00-006`, compare
the matching `wanted` samples using `next`, `copy`, `max_hold`, and the clip's
`upload` time. Exclude samples taken with playback paused or a choice open.

### Direct upload on hardware (2026-11-22)

Replayed the opening of School Days HQ at 4x, with GPU scaling and filters
and grain disabled. The `00-00-A00-006` clip ended at `wanted=149` in both
runs. The continuous baseline and the direct build measured:

| Metric | Continuous baseline | Direct upload |
| --- | ---: | ---: |
| CPU copy/setup per output candidate | 4.550 ms | 0.019 ms |
| Next source frame at `wanted=149` | 48 | 57 |
| Pictures shown in clip profile | 26 | 30 |
| Longest picture hold in clip | 154.3 ms | 121.1 ms |
| Upload per displayed picture | 2.32 ms | 2.36 ms |

All 30 output candidates in the direct run used native planes. The
`00-00-A01-006` and `00-00-A02-006` clips also used direct upload for every
candidate (66 and 70 respectively); their maximum holds were 144.4 ms and
133.6 ms. These are single-run measurements. The GPU upload cost did not
materially change. At clip end, WMV3 alone still averaged 24.914, 14.781,
and 20.386 ms per source frame respectively, above the 10.4 ms budget for
24 fps content at 4x. The CPU packing savings are not a codec speedup or
evidence of sustained 4x video throughput.

Source logs: `target/vita-4x-device/continuous-feedback.log` (08:02:37 to
08:02:39) and `target/vita-4x-device/yuv-direct-full.log` (08:31:51 to
08:32:49), device log timestamps.

### Codec profiling build

The optional WMV3 profiler uses a separate FFmpeg build. Apply
`patches/ffmpeg-vita-vc1-probe.patch` to FFmpeg commit
`bf1b838f2ab88b4f8fd83443325c782ea0e0f7fa`, rebuild the Vita libraries,
and pass their prefix to `tools/build-vita.ps1 -FfmpegDir` with `-Vc1Probe`.
The `movie WMV3 macroblock probe v2` entries give cumulative microseconds
from sampled I and progressive P macroblocks. Read the last record per clip:

- `coeff_us`: intra coefficient blocks (including DC prediction and
  dequantization), or progressive P residual coefficient loops (including
  dequantization and coefficient placement). The clock is not read per symbol.
- `motion_us`: motion-compensation calls, including their pixel writes.
- `recon_us`: inverse transforms, including residual addition where the
  transform kernel writes to the destination itself.
- `filter_us`: overlap and in-loop filter calls within the sampled macroblock.
- `writeback_us`: standalone clamped pixel writes, excluding writes fused
  into reconstruction or motion compensation.

`total_us` also includes other work within sampled macroblocks and clock
overhead. B frames, interlaced paths, row tails, and frame-level work are
not measured. The new coefficient and reconstruction buckets are not
directly comparable to the original AC-symbol and transform buckets. Use
the direct-upload build without the profiler to measure playback throughput.

The v2 Vita Release build passed the 345-field FFmpeg ABI check and the
31-entry VPK check. The host builds of the pinned FFmpeg commit, with and
without the v2 patch, produced identical `framemd5` output for the three
opening clips (150, 275, and 277 frames). Both emitted the same corrupt-frame
warning on `00-00-A01-006`. This is a host output check, not a Vita timing
result.

### WMV3 v2 phase samples on hardware (2026-11-22)

Replayed the same School Days HQ opening at `rate=4` with `NEON=true`, GPU
scaling, no video filters, and no grain. Use the last cumulative record per
clip. Percentages are shares of sampled macroblock wall time.

| Clip | Samples | Total | Coefficients | Motion | Reconstruction | Filter | Writeback | Unattributed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `00-00-A00-006` | 294 | 12.378 ms | 20.2% | 21.4% | 11.6% | 0.0% | 6.1% | 40.7% |
| `00-00-A01-006` | 943 | 23.204 ms | 13.6% | 23.3% | 8.5% | 0.0% | 8.5% | 46.1% |
| `00-00-A02-006` | 790 | 31.935 ms | 15.2% | 30.5% | 9.0% | 0.0% | 5.3% | 39.9% |
| Combined | 2027 | 67.517 ms | 15.6% | 26.4% | 9.3% | 0.0% | 6.6% | 42.2% |

Motion compensation leads the named phases in all three target clips.
Across the 32 opening clips with 4x v2 records in this snapshot, coefficients
and motion are nearly tied (22.0% and 21.6%). Filter calls contributed no
measured time in this sample; standalone writeback was only 6.6% in the
three target clips. Neither explains the previous unattributed share. The
remaining 42.2% includes uninstrumented macroblock work, timing overhead,
and possible preemption. The v1 and v2 buckets and sampled sets differ, so
their percentages are not a like-for-like throughput comparison.

Prioritize progressive P-frame motion compensation for these scenes. Before
changing interpolation, verify which dispatch paths dominate: integer and
fractional motion, edge emulation, and luma/chroma kernels. In the pinned
source, the ARM NEON setup leaves the integer 16x16 mspel entry on its C
default while overriding the integer 8x8 entry and fractional entries. Test
whether that entry matters before swapping it; its hit rate was not counted
in v2. Require bit-identical frames and compare a probe-free build against
the YUV direct-upload baseline without changing the playback clock or
reference frames.

Source log: `target/vita-4x-device/wmv3-block-probe-v2-device.log`, clip-end
records at 09:45:50, 09:46:25, and 09:46:47 (device timestamps).

### Integer motion compensation A/B on hardware (2026-11-22)

Desktop counts from full, single-threaded decodes of the three target clips
found 36,625, 346,611, and 168,716 calls to the integer 16x16 mspel luma
entry in progressive P frames, respectively. This was 22.6%, 88.3%, and
51.4% of their one-vector luma calls, before checking destination alignment.
These counts identify an exercised path, not its share of Vita wall time.

Apply `patches/ffmpeg-vita-vc1-integer-mc.patch` to the same pinned FFmpeg
commit, rebuild the Vita libraries, and build without `-Vc1Probe`. Integer
16x16 luma motion now uses the existing HpelDSP copy dispatch when the
destination and stride are aligned to 16 bytes. The original mspel path
handles unaligned destinations and fractional offsets. Edge preparation,
chroma, reference pictures, and the 4x scheduler are unchanged.

All 702 desktop frame hashes matched the unmodified decoder. The original
Vita scalar kernel and the reused NEON kernel each passed 160 emulated ARM
copies with guard bytes, five pitches, and all 16 source alignments. Vita
Release linking, the 345-field ABI check, and the 31-entry VPK check passed.

Two complete candidate runs replayed the same School Days HQ opening as the
two YUV direct-upload baselines, without macroblock timing. Both candidate
runs showed 4x selected and logged `rate=4`, `NEON=true`, GPU scaling, no
filters, and no grain. All output candidates in the matching records used
direct YUV. Each cell shows codec ms per source frame / pictures actually
shown in the clip profile / longest picture hold in ms:

| Clip | Final `wanted` | Earlier YUV | Fresh YUV | Integer MC run 1 | Integer MC run 2 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `00-00-A00-006` | 149 | 24.914 / 30 / 121.1 | 28.192 / 27 / 137.3 | 25.460 / 29 / 116.0 | 24.888 / 29 / 120.2 |
| `00-00-A01-006` | 274 | 14.781 / 66 / 144.4 | 14.620 / 66 / 105.3 | 13.578 / 63 / 150.1 | 14.060 / 63 / 120.7 |
| `00-00-A02-006` | 276 | 20.386 / 70 / 133.6 | 20.711 / 69 / 166.8 | 20.014 / 73 / 83.4 | 19.516 / 73 / 70.6 |

The first clip's codec time did not materially improve beyond baseline
variation. The second clip's codec time fell below both baselines in both
runs, but it consistently showed three fewer pictures and had no repeatable
improvement in longest hold. The third clip repeatedly showed more pictures
and held them for less time. These are end-to-end samples at the same clock
target, not decodes of identical source-frame spans. All codec times remain
above the 10.4 ms budget for 24 fps at 4x, so this is a scene-specific gain,
not a general 4x stutter fix or sufficient evidence to replace the baseline.

Logs under `target/vita-4x-device`: `yuv-direct-full.log`,
`yuv-direct-fresh-baseline.log`, `integer-mc-run1.log` (10:06:27 through
10:07:24), and `integer-mc-run2.log` (10:10:05 through 10:11:02). Use those
device timestamp windows to exclude earlier launches in the append-only log.

### WMV3 v1 phase samples on hardware (2026-11-22)

The profiling VPK replayed the same opening at `rate=4`. The device reported
`NEON=true`. Use the final cumulative entry from each clip, not the sum of
periodic reports. Percentages are shares of the sampled macroblock wall time:

| Clip | Samples | Total | AC coefficients | Motion compensation | Inverse transform | Unattributed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `00-00-A00-006` | 316 | 16.064 ms | 26.2% | 16.1% | 8.8% | 48.9% |
| `00-00-A01-006` | 1022 | 23.700 ms | 13.3% | 23.3% | 8.5% | 55.0% |
| `00-00-A02-006` | 779 | 31.100 ms | 24.7% | 18.8% | 9.0% | 47.5% |
| Combined | 2117 | 70.864 ms | 21.2% | 19.7% | 8.8% | 50.3% |

AC coefficients lead the named phases in two clips; motion compensation
leads in the third. Inverse transforms are a lower priority in this sample.
The unattributed share is not a single routine: it includes the untimed work
around the probes and timing overhead. The probe samples I and progressive
P macroblocks only. In particular, timing each AC symbol can bias its share
upward relative to coarser probes. Do not extrapolate these ratios to full
decode time or claimed speedups.

Next, use coarser timings around coefficient decode and residual block
reconstruction, and separate loop filtering and block writeback where the
call boundaries permit. Require pixel-identical frames for any optimization,
then measure playback with instrumentation disabled and no timing-policy change.

Source log: `target/vita-4x-device/wmv3-sample-first.log`, clip-end reports
at 08:44:20, 08:44:56, and 08:45:17 (device timestamps).

Update (2026-11-22). On hardware, the 12-source-frame display cutoff held
`00-00-A01-006` on frame 0 for over 2.7 seconds while the decoder advanced.
It averaged 12.5–13.3 ms per source frame in the first two samples, before
the cost of copying and uploading pictures. A 24 fps clip at 4x allows about
10.4 ms per source frame. Both output cutoffs are removed. Each bounded
decode pass can present its newest completed picture at or before the clock.
The 12-frame window still limits recovery to known preceding ASF keyframes.
Audio and script use the selected speed throughout. Decoder saturation can
still cause video delay. The changes below describe the earlier build.

The user rejected pre-generated video caches and requested 4x to use the same
video scheduling policy as 2x. This package keeps the fast-music fixes and
changes only the video worker's sparse-mode boundary and its regression tests.

At 4x, the worker now follows the normal continuous decode path with bounded
catch-up passes and the same preceding-keyframe recovery as 2x. It no longer
skips ahead to a future keyframe merely because its decoded position is behind
the clock. The audio/script speed is still 4x, not 2x. Sparse forward keyframe
handling remains available above 4x for the existing 12x/24x modes.

Cached and in-flight future frames from 12x/24x are cancelled when switching
down to 4x, restoring the current reference chain through the existing bounded
recovery. This prevents a high-speed future preview from making 4x wait for
that future picture. No new video caches are created or read.

The earlier music fixes are retained byte for byte: rate changes preserve BGM
and all SE music slots, high-speed dialogue is suppressed, and bounded PCM
refill follows the selected rate. Menu artwork and other non-program resources
are preserved from Stable 04.

Validation: 12 production-worker tests and 62 audio/IO/performance regression
tests passed; desktop library/test type checking passed. Worker tests confirm
identical 2x/4x dispatch and recovery, no forward seek at 4x even under large
lag, cached-future cancellation on 12x-to-4x, and in-flight seek restoration at
the same target. Native Vita Release compilation/linking and VPK checks are
recorded in the package manifest. Hardware playback acceptance is pending.

Restoring the continuous policy does not increase WMV3 decoder throughput.
At 4x, demanding clips can still fall behind audio under the measured CPU
budget. This package implements the requested behavior; it does not claim
smooth or fully synchronized 4x playback.
