# Fast-forward music continuity: 2026-11-17

The real-time keyframe test was rejected for poor visual continuity. The user
declined a pre-generated low-resolution video cache and selected music repair
as the immediate priority. This build changes audio management only. It retains
the preceding video worker and decoder; it does not solve the reported sparse
OP motion and is not a replacement stable release.

## Confirmed stop path

The speed controls called `stop_scene_sounds` at rates above 4x. That clears
every numbered SE slot as well as dialogue. OP/ED vocal music often plays on
SE slots, so changing speed could permanently stop it while BGM survived. The
choice-speed restoration repeated this mistake. The high-speed menu trim also
cleared the slots before pausing.

Rate changes now clear dialogue only, centrally in the Vita mixer rate setter.
All nine SE slots and BGM retain their buffers and positions. Menu trimming
also clears only dialogue. Natural scene boundaries, explicit seeks/restarts,
script audio window expiry and leaving playback retain their existing rules.

The stage now refuses voice dispatch, held-voice playback and voice prefetch
above 4x on Vita. Previously the comments promised suppression, but the stage
still created voice decoders. Existing mouth/voice metadata is released when
entering high speed. Ordinary effects remain enabled because classifying all
SE as disposable effects also discards OP/ED music.

## Supply protection

A fixed eight-source-second PCM reserve lasts only 0.33 wall seconds at 24x.
Forward queues now track the consumer's current rate atomically. Their refill
threshold is max(8, ceil(rate)) source seconds, with the supported rate capped
at 24x. The mixer updates the current and follow-on intro/loop buffers when
the rate changes. The initial bounded head at high speed grows to approximately
150 ms of wall time, at most four source seconds, when opened at that rate.

The two existing tail workers choose the ready job nearest to starvation in
wall time. Bounded queues at rates above 4x publish one-source-second chunks
instead of holding four seconds until the whole block is decoded. At lower
rates they retain the existing four-second chunk policy. Worker count, weak
ownership cancellation and forward eviction are preserved.

The 24-second figure is a refill threshold, not a hard total-memory cap: the
fixed head, incomplete consumed block, codec packet overshoot, spare capacity
and in-flight decode also count. A 24-second stereo S16 reserve itself is
about 4.4 MiB, versus about 1.5 MiB for eight seconds. Larger reserves apply
only to faster consumers; dropping speed stops additional growth and consumed
blocks are reclaimed. This trades bounded extra PCM memory for audio safety.

Audio-health logs now separate BGM, SE and dialogue decoder waits. A remaining
SE wait during OP can therefore be distinguished from a discarded music slot
or unrelated dialogue starvation without logging inside the callback.

## Validation

62 host regression tests pass, including all nine SE slots across
4x/12x/24x/12x/4x/1x changes, preserved music after dialogue/menu trim, BGM
position continuity, separate underrun counters, dynamic refill after changing
rate, smaller high-speed publications, production queue priority, bounded
workers, loop recycling and cancellation. Scheduler tests substitute a fake
codec; host checks cannot establish Vita decoding throughput or listening
quality. Desktop library/test type checking passed. Vita Release compilation
and linking and the matching FFmpeg ABI check are performed for this package.

Packaging preserves Stable 04's complete artwork, verifying all 24
non-executable entries byte for byte. The source snapshot and native ELF symbols
are retained. Hardware listening validation remains pending. Test changing
between 4x, 12x and 24x during the OP, returning to 1x, and opening/closing a
menu without seeking. Check both continued music and per-channel wait counts.
