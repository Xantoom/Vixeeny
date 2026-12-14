Eighth release candidate of Vixeeny 1.0. Please report anything that goes wrong: Settings → About → Report a problem.

## Fixes

- Settings no longer initialize Direct3D 12 to detect integrated GPUs: hardware detection now queries WDDM directly through DXCore without loading GPU user-mode drivers, fixing crashes in drivers such as `amdxc64.dll` on multi-GPU systems (e.g. discrete GPU + iGPU).
- Hardware encoder probing now falls back to probing each GPU in its own isolated process if a driver crashes or hangs, so a faulty secondary GPU or iGPU never blocks healthy GPUs or software encoders.
- Native crashes of every Vixeeny process (including Settings and editors) and invalid or unreadable entries in `config.toml` are now logged directly in the daily log files alongside the crash dump in `crashes/`.
- Fixed background update checks failing to read formatted `update.json` files.
