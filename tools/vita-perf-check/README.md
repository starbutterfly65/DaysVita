# Vita performance regression checks

Run from the engine root, using the frozen Stable 03 source archive:

```powershell
python tools/vita-perf-check/prepare.py <source-stable-03.zip>
cargo test --manifest-path tools/vita-perf-check/Cargo.toml
cargo run --release --manifest-path tools/vita-perf-check/Cargo.toml -- <game-root> <report.json>
```

Only engine source is extracted into the ignored baseline directory. The runner reads the official game root and its Packs directory; it does not use back/bak backups. Keep the local pack key and game assets private.

The runner compares archive output byte for byte and PCM mixing sample for sample against Stable 03, then measures host archive allocations and mixing time. Allocation peaks are requested allocator bytes, not process RSS or Vita heap measurements. Timing depends on OS caching and host hardware. The PCM container, mixer and prefetch modules are compiled from production sources without desktop FFmpeg/SDL; these tests do not exercise video/audio decoding or GPU uploads. The native Vita build validates the decoder integration, but playback quality and hardware performance require runtime testing.


The current runner also checks independent archive-entry cursors and bounded
raw read-ahead against complete resource bytes, including random seeks. Large
stream checks report *incremental* requested allocations, excluding the live
reference resource and OS thread stacks. The real Vita audio scheduler is
compiled with a fake codec in tests to check thread limits, PCM backpressure
and cancellation; actual FFmpeg decoding and GPU uploads still require runtime
validation. Pixel-buffer ownership and PCM eviction address tests use the
production modules. School Days and Cross Days executable names are supported;
the supplied path must point to the official game directory.
