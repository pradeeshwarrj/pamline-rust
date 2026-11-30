# Detect (Stage 03) in Rust: plan

Port of pamflow 0.6.0 `pam_detect` and pamflow Desktop's `job_detect`. Today pamflow
runs BirdNET through Python (`pam_birdnet_predict.py`, the `birdnet` 0.2.16 package,
TensorFlow). The Rust engine runs the same `.tflite` model through the TensorFlow
Lite C library (spike: `spikes/birdnet/REPORT.md`, verdict go), so Python and
TensorFlow are no longer needed for detection.

## What R and Python do (read from the sources)

**`job_detect` (bridge):** scan first if there is no `audio_master.csv`; stage event
`detect` with `run_dir` and `already_done` (lines in `done.txt`); run
`pam_run_stage("03_detect", pam_detect, cfg, sample_n)`; one `files` event per batch
(`batch`, `batches`, running `done`/`failed`/`detections`, and the new rows of
`file_results.csv`); finished with `run_dir`, `n_pending`, `n_done`, `n_failed`,
`n_detections`, `minutes`, `warnings`. The app overrides `birdnet.workers` and
`birdnet.chunk_size` per run, and may pass `sample_n` (test on 5 files).

**`pam_detect`:**
1. Check the config (`pam_detect_check_cfg`), settings (`pam_detect_settings`): model
   folder, `<classifier_name>.tflite`, labels file (`<name>_Labels.txt` or
   `labels_file`), workers (`pam_birdnet_resolve_workers`: null = half the physical
   cores, notes logged as WARN).
2. Recordings: `audio_master.csv` rows with `qc_pass`, `rel` from the standardized
   folder, path in the `input` folder (`standardized` or `filtered`); files that are
   missing are skipped with a WARN.
3. `sample_n`: `withr::with_seed(1, sample.int(n, k))` (R's Mersenne Twister and
   rejection sampling, reproduced exactly).
4. Pending = not in `done.txt`. Nothing pending: log and return zeros.
5. Log `birdnet <version>; N files pending; input=…; W workers; top_k=…`; write
   `run_settings_<time>.yml`.
6. Batches of `chunk_size` files. For each: run BirdNET, write
   `batches/batch_<time>_<b>.csv` (via `.part`) with `start_s,end_s,scientific_name,
   common_name,confidence,rel`, append `rel,ok,n_detections,seconds,message` to
   `file_results.csv`, add the ok files to `done.txt`, log
   `batch b/B: x ok, y failed, z detections | f files/h | ETA m min`.
7. Log `finished: …`.

**`birdnet` 0.2.16 per file (what the Rust side must match):**
- Read with libsndfile as float32 (int16 / 32768, int24 / 2^23, …); several channels:
  `np.mean(axis=1, dtype=float32)`.
- Segments in samples: length `round(3 × sr)`, hop `round(3 × sr) − round(overlap × sr)`,
  from 0 while `start < n_samples` (the last one may be very short).
- Each segment resampled to 48 kHz when `sr ≠ 48000` with `scipy.signal.resample`
  (rfft → keep `min(n,num)//2+1` bins, halve/double the unpaired bin, `/ (n/num)` →
  irfft, all float32), target length `round(len / sr × 48000)`; then zero-padded to 144,000.
- Bandpass only when `fmin > 0` or `fmax < 15000`: 5th-order Butterworth
  (high, low or band) with `scipy.signal.butter` + `lfilter`.
- Model → logits; confidence = float32 `sigmoid(clip(logit + (sensitivity − 1)·10, −15, 15))`
  in birdnet's form; invalid when `confidence < float32(min_confidence)`; `top_k`
  keeps the best k valid species per segment (null = all).
- Output order: by file, segment, then confidence descending.
- Times: `start = float32(segment) × hop`; `end = min(start + 3, duration)` with the
  file durations stored as float16 when the longest file in the batch is ≤ 2,048 s
  (float32 up to 2^24 s), so the last segment's end is the float16-rounded duration.
- The Python runner writes times with 3 decimals and confidence with 6; R reads them
  back as numbers and splits `species_name` at the first `_` into scientific and
  common name. Unreadable files: `ok = FALSE`, "audio could not be processed
  (unreadable or corrupt)"; missing or not wav/flac/…: "file missing or not a
  supported audio format".

## Rust design

- **`pamflow-core/src/tflite.rs`**: the C library loaded at run time (`libloading`), a
  `Model` (shared) and an `Interpreter` per worker thread, 1 thread each, input
  `[1, 144000]`, output logits. Located from `PAMFLOW_TFLITE`, next to the engine,
  then (dev builds) `spikes/birdnet/tflite/build/Release`.
- **`pamflow-core/src/audio_read.rs`**: WAV (PCM 8/16/24/32, float 32/64,
  WAVE_FORMAT_EXTENSIBLE) and FLAC (`claxon`) to float32 the way libsndfile scales,
  read per segment.
- **`pamflow-core/src/birdnet.rs`**: segmentation, scipy-style FFT resampling
  (`rustfft`, f32), padding, Butterworth design + `lfilter` (f64), sigmoid, threshold,
  top-k, ordering, float16 durations (`half`), output rows rounded like the CSV round trip.
- **`pamflow-core/src/detect.rs`**: `pam_detect` with settings, worker resolution,
  `sample_n` (R RNG in `rrng.rs`), checkpoint, batches (files of a batch shared by
  `workers` threads, results kept in input order), the CSVs, logs and progress callbacks.
- **Engine**: `detect` job (scan first if needed, stage/files/finished events like the
  bridge). Model info and model download stay in R for now.
- **App**: route `detect` to the Rust engine; port `DetectLive.svelte` (workers, test
  on 5 files or all, Start/Continue, the live job panel with Stop).

## Known, accepted differences

- Confidences: logits differ from TensorFlow's by up to ~7e-5 (spike), so a
  confidence may differ in the 5th–6th decimal, and a score within ~2e-5 of
  `min_confidence` can fall on the other side. The compare reports these.
- Resampled files (not 48 kHz): our FFT rounds differently from pocketfft in float32;
  same tolerance.
- Ties in confidence within one segment (birdnet's `argpartition` order is
  arbitrary): we order ties by species index.
- The `birdnet <version>` in the log and `run_settings` names the Rust engine and the
  TFLite version instead of the Python package.

## Tests

- Unit tests: segment boundaries, resample against scipy outputs saved by a Python
  script, Butterworth coefficients against scipy, float16 rounding, sigmoid, R's
  `sample.int` with seed 1.
- `tools/compare/detect.py`: R (Python BirdNET) and Rust on copies of the same
  projects: the example project, edge files (stereo, 32 kHz, 24-bit, FLAC, short,
  broken, missing), overlap, top_k, sensitivity, bandpass, `sample_n`, filtered
  input, resume after deleting part of `done.txt`, nothing pending, missing model.
  Compared: events (timings masked), `file_results.csv`, `done.txt`, logs (masked),
  and detections matched on (rel, start, end, species) with confidence within 1e-4,
  reporting any detection on one side only.
- App: `tools/app/flow_detect.mjs` (test run on 5 files, full run, Stop, Continue).

## Results (2026-11-29)

- Model inputs (`crates/pamflow-core/tests/birdnet_segments.rs`, 16 clips, 40 cases against
  birdnet's own functions): identical for every 48 kHz file (8/16/24/32-bit, float32/64,
  FLAC, stereo, 3 channels, 2.2/7.01/10.37 s); resampled files within 4.5e-8; band filters
  within 2e-9. Butterworth coefficients match scipy to 1e-12; R's `sample.int` with seed 1
  matches for n from 1 to 100,000.
- `tools/compare/detect.py`, R (pamflow + Python BirdNET) against Rust, all 8 cases pass:
  the same events (timings masked), `file_results.csv`, `done.txt`, log, and the same
  detections (79, 717, 69, 19, 30 in the cases that find any). Confidences: identical or
  within 1e-6 at 48 kHz; resampled files within 5.6e-3 (overlap 1.5 s, last padded
  segment), 1.8e-4 or less in the other cases. Process on both outputs: the
  same 56 events in the same order, confidences within 1.8e-4.
- Found in pamflow's runner (birdnet 0.2.16): now and then a 2.2 s file in a batch of 30 s
  files gets 3 × 6,522 junk rows (confidence 0, end before start). Rust does not; the
  compare reports and leaves them out.
- Real data (`detect.py --real`): 12 standardized GNI recordings (grids G0059, G0238,
  G0110; 40 and 60 min, one of 59.2 min; about 10 h), 4 workers, batches of 6.
  - The user-trained 23-species classifier (`BirdNet_v3`, min_confidence 0.1): the same
    94,668 detections, 94,252 with identical confidence, the rest within 1e-6; the same
    `file_results.csv`, `done.txt`, log and events; Process: the same 829 events.
  - The global model (min_confidence 0.25): the same 1,543 detections (1,530 identical,
    13 within 1e-6); Process: the same 795 events.
  - Both checked again after long WAVs were split into pieces of 100 segments shared by
    the workers (birdnet shares segments too): unchanged.
  - Speed (release build, this i9-14900KS, 4 workers): 3.1–5.9 min against R's 2.7–5.8 min
    for the same 10 h; both are bound by the model (~55 ms per segment and worker), and
    the spread comes from which cores Windows picks.
- Not tested: Linux/macOS builds of the C library.
- App (`tools/app/flow_detect.mjs`): test on 5 files, then all 16 with Stop at 9 and
  Continue; every file finished once. Fixed on the way: every job event was handled once
  per job panel (the event listener was registered by each panel at startup).
