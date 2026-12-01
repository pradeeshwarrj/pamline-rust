# TensorFlow Lite C library

`pamflow-engine` runs BirdNET models through the TensorFlow Lite C library,
loaded at run time (`crates/pamflow-core/src/tflite.rs`). The engine looks for it:

1. in `PAMFLOW_TFLITE` (the file, or the folder holding it);
2. next to the engine, or in a `lib` folder there (the installed app puts it next
   to `engine/pamflow-engine.exe`);
3. for an engine built in this repository (`target/<profile>/`), here, in
   `vendor/tflite/<platform>/`.

| Folder | File | Built with |
|---|---|---|
| `windows-x64/` | `tensorflowlite_c.dll` | `bash tools/tflite/build_windows.sh` (see its `BUILD.txt`) |

The Windows build links the C/C++ runtime statically, so it needs no Visual C++
Redistributable. `BUILD.txt` records the TensorFlow version and commit, the
settings and the file's SHA-256; `LICENSE.txt` (TensorFlow, Apache 2.0) and
`THIRD_PARTY_LICENSES.txt` (the libraries built into it) go with the file
wherever it is shipped.

Linux and macOS builds are not made yet (`linux-x64/`, `macos-arm64/`, `macos-x64/`
would go next to it); the same CMake project builds there.
