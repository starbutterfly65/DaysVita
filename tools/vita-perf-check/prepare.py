"""Extract only engine source from a frozen release to compare against it."""
from pathlib import Path
import sys, zipfile
root = Path(__file__).resolve().parent
out = root / "baseline"
out.mkdir(exist_ok=True)
with zipfile.ZipFile(sys.argv[1]) as archive:
    for source, name in [("DaysEngine/crates/days-gpk/src/lib.rs", "gpk.rs"),
                         ("DaysEngine/crates/days-gpk/src/pe.rs", "pe.rs"),
                         ("DaysEngine/src/playback/mixer.rs", "mixer.rs")]:
        (out / name).write_bytes(archive.read(source))
print("Prepared baseline engine source; no game assets or keys extracted.")
