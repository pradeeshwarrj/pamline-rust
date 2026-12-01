# pamflow in Rust

Rewrite of pamflow Desktop (0.2.1) and the parts of the pamflow R package (0.6.0)
the app uses, so the app no longer ships R and Python. Plan: the handoff document
"rebuilding pamflow Desktop entirely in Rust" (2026-11-25).

The reference for every comparison is the app as shipped: pamflow 0.6.0 as
installed in pamflow Desktop 0.2.1's runtime (`runtime/.pixi/envs/default`). The comparison scripts run R the way the app does (isolated from any R library of your own, which may hold another pamflow version: see `r_env()` in `tools/compare/config_save.py`) and give the engine the runtime's PATH.

## Decisions (2026-11-25)

- The interface is rewritten in Rust too, with Leptos (Rust compiled to WebAssembly) inside the existing Tauri 2 shell (decided 2026-11-26). The app lives in this repository: the shell code (jobs, dialogs, close prompt, installers) is brought over from pamflow-desktop and the Svelte screens are ported one by one, Project first.
- BirdNET: the spike is done ([spikes/birdnet/REPORT.md](spikes/birdnet/REPORT.md)).
  The TensorFlow Lite C library (a 4.3 MB DLL) run from Rust matches Python's
  scores to 7.4e-5 on the global model and a custom classifier, and is faster.
  The pure-Rust runtime tract cannot load the models.
- Same project files as the R version: existing projects and half-finished runs
  keep working.
- Acoustic indices are implemented from the published papers; the GPL R packages
  (soundecology, seewave) are used only as black-box references.

## What runs in Rust

`pamflow-engine <job.json>` takes the same job file as `Rscript bridge/run_job.R`
and prints the same `@@PAM` events, with the same exit codes. Jobs ported:

| Job | Checked against R with |
|---|---|
| `inspect` | `tools/compare/inspect_job.py` |
| `config_save`, `config_save_as` | `tools/compare/config_save.py` |
| `project_create`, `example_project`, `diagnostics` | `tools/compare/project_jobs.py` |
| `scan`, `scan_results` | `tools/compare/scan.py` (see `tools/compare/SCAN_NOTES.md`) |
| `std_state`, `std_plan`, `standardize` | `tools/compare/standardize.py` (5 setting variants and 4 failure cases; converted files decode identically, see below) |
| `filter_info`, `filter` | `tools/compare/filter.py` (example, edge-case and real-recording projects, 3 failure cases; 23 filtered files byte for byte) |
| `detect` | `tools/compare/detect.py` against pamflow's Python BirdNET (birdnet 0.2.16), on 16 audio variants made by `tools/compare/birdnet_ref.py`: rates, bit depths, FLAC, channels, short files, a broken and a cut-short file; overlap, `top_k`, sensitivity, band filter, test on 5 files, resume, nothing pending, 3 failure cases; Process run on both outputs; and 12 real 40-60 min recordings with a user-trained classifier and the global model (`--real`, same detections). See `docs/detect-plan.md` |
| `process`, `process_results` | `tools/compare/process.py` (example project with hand-made detection batches: 8 rule/setting variants and 3 failure cases; every output file and log identical) |

Each comparison runs both engines on their own copies of the same projects
(pamflow's example project, hand-made edge cases, and the real 4,700-recording
project) and compares files byte for byte and events field by field. Build first
(`cargo build`), then for example:

```
python tools/compare/scan.py <pamflow-desktop> <scratch folder> D:/PAM_GNI/config/config.yml
```

`pamflow-core` modules: `config_edit` (comment-keeping editor), `config` (reader:
template merge, paths, checks), `config_save`, `project`, `project_jobs`,
`inspect`, `audio_files` (listing, file-name parsing), `standardize` (Stage 00), `audio_header` (WAV like
tuneR, FLAC STREAMINFO), `scan`, `filter`, `detect` (Stage 03), `birdnet` (birdnet 0.2.16's
segments, resampling, band filter, scores and times), `tflite` (the TensorFlow Lite C library,
loaded at run time), `audio_read` (WAV/FLAC as libsndfile reads them), `rrng` (R's
`set.seed`/`sample.int`), `process` (Stage 04), `rframe` (data.table-like tables), `rcsv` (CSV like data.table fwrite/fread),
`rtime` (dates like R's strptime), `collate` (R's sort order), `stage_log`
(pamflow's stage log), `events`.

Known differences from R, on purpose:
- Two saves in the same second: R refuses the second one (the backup name exists); Rust numbers the second backup (`..._2.bak`).
- A number setting holding text (`min_confidence: "abc"`) is refused; R compares it as text and lets it through.
- `diagnostics` lists the Rust engine's versions instead of R and Python's.
- Sample-rate conversion in `standardize` can differ from R's by 1 in the last bit of some samples (R's audio package and the ffmpeg program round differently); same-rate conversions are identical.
- `detect` runs BirdNET through the TensorFlow Lite C library instead of Python/TensorFlow. Confidences match pamflow's within about 1e-6 on 48 kHz files (a different build of the same kernels); files at other sample rates are resampled by an FFT that rounds differently from scipy's (inputs within 4e-8), which the model can turn into confidence differences up to about 6e-3, mostly in a file's padded last segment. A detection whose confidence is that close to `min_confidence` can fall on the other side. Ties in confidence within one segment are ordered by species (birdnet's order is arbitrary).
- `detect` does not copy a birdnet 0.2.16 bug seen in testing: now and then (3 of the test runs, with and without overlap) a 2.2 s file in a batch of 30 s files got 3 × 6,522 junk rows (every species, confidence 0, end before start) for segments it does not have, and its `n_detections` counts them. Process removes such rows anyway. `tools/compare/detect.py` reports them and leaves them out.
- `detect` logs `birdnet rust-tflite-<version>` where R logs the Python package version, and a model whose outputs do not match its labels fails with one line of explanation instead of a Python traceback.
- The engine loads the TensorFlow Lite C library at run time: next to itself (the installed app), from `PAMFLOW_TFLITE`, or, for an engine built in this repository, from `vendor/tflite/windows-x64/` (built with `tools/tflite/build_windows.sh`, see `vendor/tflite/README.md`). The DLL and the engine link the C runtime statically (`.cargo/config.toml`), so neither needs the Visual C++ Redistributable.
- `standardize` converts audio with the `ffmpeg` program (on the PATH) where R uses its built-in libav. The converted audio is sample-identical on the test files, but the files differ in bytes (the encoder version tag differs: `Lavf61` in R's package, whatever ffmpeg is installed). Copied files are byte-identical. As in R's pamflow, mp3/m4a/ogg/wma/aiff are listed as unreadable (so isolated as corrupt): only WAV and FLAC headers are read.

## The app (`app/`)

Leptos (Rust compiled to WebAssembly) inside a Tauri 2 shell, ported from pamflow-desktop:

- `app/src-tauri`: the shell (job runner, engine launcher, dialogs, close prompt, first-launch setup). Jobs in the routing table run in `pamflow-engine`, the rest in the R bridge, which is still read from the `pamflow-desktop` folder next to this repository (or `PAMFLOW_DESKTOP`).
- `app/ui`: the screens. Done: the shell around them (sidebar with navigation), Project, Standardize, Scan, Filter, Detect and Process, plus the live job panel (progress, Stop, finished files) that Filter, Detect and later Soundscape use. Text comes from `en.json`, the look from the old app's tokens.

Tools: `rustup target add wasm32-unknown-unknown`, `cargo install trunk tauri-cli --locked`. Run it (build the engine first, `cargo build`):

```
cd app
cargo tauri dev
```

Build the Windows installer with the engine and the TensorFlow Lite library in it
(`tauri.bundle.json` builds the release engine first and puts it, the DLL and its
licenses in the app's `engine/` folder, where the app looks for the engine):

```
cd app/src-tauri
cargo tauri build --config tauri.bundle.json
```

The R runtime for the steps still running in R is not bundled yet.

## Tests

```
cargo test
```

`crates/pamflow-core/tests/birdnet_segments.rs` checks the model inputs (reading,
channel mean, resampling, padding, band filter) against birdnet's own Python functions
when `PAMFLOW_BIRDNET_REF` points at a folder made by `tools/compare/birdnet_ref.py`
(run with the runtime's Python): 16 clips, 40 cases.

The template tests read pamflow's `config_template.yml` from `../pamflow` (next to
this folder) or from `PAMFLOW_TEMPLATE`.

`crates/pamflow-core/tests/golden/config_edit/` holds edit cases whose expected
output was made by the R editor; the Rust editor must match it byte for byte.
To regenerate (with the runtime bundled in pamflow-desktop):

```
python tools/golden/config_edit_cases.py
<pamflow-desktop>/runtime/.pixi/envs/default/lib/R/bin/Rscript.exe tools/golden/config_edit.R <pamflow-desktop>
```
