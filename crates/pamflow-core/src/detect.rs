//! Stage 03: BirdNET on the recordings (port of pamflow 0.6.0 `pam_detect`,
//! `pam_detect_check_cfg`, `pam_detect_settings`, `pam_birdnet_resolve_workers`,
//! `pam_birdnet_run_batch_py` and `pam_birdnet_normalise`; the model itself runs
//! through `birdnet.rs`/`tflite.rs` instead of Python).
//!
//! Files that passed the scan are run in batches of `chunk_size`, `workers` at a
//! time (one model interpreter each). After every batch its detections go to
//! `<detections>/<run_id>/batches/batch_<time>_<b>.csv`, one row per file to
//! `file_results.csv`, and the finished files to `done.txt`, so a stopped run
//! continues where it stopped.

use crate::birdnet::{self, BandFilter, DurType, FileOut, Settings, Timing};
use crate::config::{num, Config};
use crate::filter::{rel_to, Progress};
use crate::rcsv::{append_table, write_table, Cell, Table, EOL};
use crate::stage_log::StageLog;
use crate::tflite::Model;
use realfft::RealFftPlanner;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use yaml_rust2::Yaml;

pub const STAGE: &str = "03_detect";
const RESULT_COLS: [&str; 5] = ["rel", "ok", "n_detections", "seconds", "message"];
const DET_COLS: [&str; 6] = ["start_s", "end_s", "scientific_name", "common_name", "confidence", "rel"];

fn text(y: &Yaml) -> Option<String> {
    match y {
        Yaml::String(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Real(r) => Some(r.clone()),
        _ => None,
    }
}

fn is_absolute(p: &str) -> bool {
    crate::project::is_absolute(p)
}

/// The run folder `<detections>/<run_id>`.
pub fn run_dir(cfg: &Config) -> String {
    format!(
        "{}/{}",
        cfg.data["paths"]["detections"].as_str().unwrap_or(""),
        text(&cfg.data["birdnet"]["run_id"]).unwrap_or_default()
    )
}

/// rlang's bullets: the message, then "✖ x" / "ℹ i" lines.
fn bullets(head: &str, items: &[(&str, String)]) -> String {
    let mut s = head.to_string();
    for (kind, t) in items {
        let mark = if *kind == "i" { "ℹ" } else { "✖" };
        s.push_str(&format!("\n{mark} {t}"));
    }
    s
}

/// `pam_detect_check_cfg`.
fn check_cfg(cfg: &Config) -> Result<(), String> {
    let (p, b) = (&cfg.data["paths"], &cfg.data["birdnet"]);
    let present = |y: &Yaml| text(y).is_some_and(|s| !s.is_empty());
    let mut missing = Vec::new();
    for (y, name) in [
        (&p["detections"], "paths$detections"),
        (&p["logs"], "paths$logs"),
        (&p["audio_standardized"], "paths$audio_standardized"),
        (&p["metadata"], "paths$metadata"),
    ] {
        if !present(y) {
            missing.push(("x", name.to_string()));
        }
    }
    if b["input"].as_str() == Some("filtered") && !present(&p["filtered"]) {
        missing.push(("x", "paths$filtered".into()));
    }
    if !present(&b["run_id"]) {
        missing.push(("x", "birdnet$run_id".into()));
    }
    if !present(&b["chunk_size"]) {
        missing.push(("x", "birdnet$chunk_size".into()));
    }
    if missing.is_empty() {
        return Ok(());
    }
    missing.push(("i", "Reload it with cfg <- pam_load_config('<full path to your config.yml>').".into()));
    Err(bullets("The configuration is incomplete for pam_detect(); these entries are missing:", &missing))
}

/// `pam_birdnet_resolve_workers`: (workers, notes).
pub fn resolve_workers(requested: &Yaml, physical: usize, logical: usize) -> Result<(usize, Vec<String>), String> {
    let physical = physical.max(1);
    let logical = logical.max(physical);
    let Some(w) = num(requested) else {
        let w = (physical / 2).max(1);
        return Ok((w, vec![format!("birdnet$workers not set: using {w} (half of the {physical} physical cores)")]));
    };
    if w < 1.0 || w != w.round() {
        return Err("birdnet$workers must be a whole number >= 1".into());
    }
    let w = w as usize;
    if w > logical {
        Ok((logical, vec![format!("birdnet$workers = {w} is more than the {logical} logical cores: using {logical}")]))
    } else if w >= physical {
        Ok((
            w,
            vec![format!(
                "birdnet$workers = {w} uses all {physical} physical cores: the computer will be slow for other work. Consider {} or fewer.",
                physical.saturating_sub(2).max(1)
            )],
        ))
    } else {
        Ok((w, Vec::new()))
    }
}

/// `pam_detect_settings` (without the Python parts).
pub struct DetectSettings {
    pub model_dir: String,
    pub name: String,
    pub model_file: String,
    pub labels_file: String,
    pub workers: usize,
    pub worker_notes: Vec<String>,
    pub birdnet: Settings,
    pub use_bandpass: bool,
}

pub fn detect_settings(cfg: &Config) -> Result<DetectSettings, String> {
    let b = &cfg.data["birdnet"];
    let root = cfg.data["paths"]["project_root"].as_str().unwrap_or(&cfg.root).trim_end_matches('/').to_string();
    let resolve = |p: &str| if is_absolute(p) { p.to_string() } else { format!("{root}/{p}") };
    let model_dir = text(&b["model_dir"]).map(|p| resolve(&p));
    let Some(model_dir) = model_dir.filter(|d| Path::new(d).is_dir()) else {
        return Err(format!("Custom classifier folder not found: {}", text(&b["model_dir"]).map(|p| resolve(&p)).unwrap_or_default()));
    };
    let raw_name = text(&b["classifier_name"]).unwrap_or_default();
    let name = if raw_name.to_lowercase().ends_with(".tflite") { raw_name[..raw_name.len() - 7].to_string() } else { raw_name };
    let model_file = format!("{model_dir}/{name}.tflite");
    let labels_file = match text(&b["labels_file"]) {
        None => format!("{model_dir}/{name}_Labels.txt"),
        Some(l) => resolve(&l),
    };
    let missing: Vec<(&str, String)> =
        [&model_file, &labels_file].iter().filter(|p| !Path::new(p.as_str()).exists()).map(|p| ("x", p.to_string())).collect();
    if !missing.is_empty() {
        return Err(bullets("Custom classifier files not found:", &missing));
    }
    if let Some(backend) = text(&b["backend"]) {
        if backend != "birdnet" {
            return Err(bullets(
                &format!("birdnet$backend \"{backend}\" is not supported."),
                &[("i", "The birdnetR engine was removed. Delete the `backend` line or set it to \"birdnet\".".into())],
            ));
        }
    }
    let (workers, worker_notes) = resolve_workers(&b["workers"], num_cpus::get_physical(), num_cpus::get())?;
    let use_bandpass = b["use_bandpass"].as_bool().unwrap_or(false);
    let (fmin, fmax) = if use_bandpass {
        (num(&b["bandpass_fmin"]).unwrap_or(0.0) as i64, num(&b["bandpass_fmax"]).unwrap_or(15000.0) as i64)
    } else {
        (0, 15000)
    };
    Ok(DetectSettings {
        model_dir,
        name,
        model_file,
        labels_file,
        workers,
        worker_notes,
        use_bandpass,
        birdnet: Settings {
            min_confidence: num(&b["min_confidence"]).unwrap_or(0.1),
            overlap_s: num(&b["overlap_s"]).unwrap_or(0.0),
            fmin,
            fmax,
            top_k: num(&b["top_k"]).filter(|k| *k > 0.0).map(|k| k as usize),
            sensitivity: num(&b["sigmoid_sensitivity"]).unwrap_or(1.0),
        },
    })
}

/// `pam_checkpoint_read`: unique lines in order.
fn read_checkpoint(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut seen = std::collections::HashSet::new();
    text.lines().map(|l| l.trim_end_matches('\r').to_string()).filter(|l| seen.insert(l.clone())).collect()
}

/// New rows of `file_results.csv` since `seen` (`pd_new_results`): every column,
/// typed as fread types it (a message column empty in all new rows is null).
fn new_rows(path: &Path, seen: usize) -> (Vec<Value>, usize) {
    let Some(t) = Table::read(path) else { return (Vec::new(), seen) };
    if t.rows.len() <= seen {
        return (Vec::new(), seen);
    }
    let slice = &t.rows[seen..];
    let col = |n: &str| t.col(n);
    let (rel, ok, nd, sec, msg) = (col("rel"), col("ok"), col("n_detections"), col("seconds"), col("message"));
    let all_empty = msg.is_none_or(|m| slice.iter().all(|r| r[m].is_empty() || r[m] == "NA"));
    let number = |s: &str| -> Value {
        match s.trim().parse::<f64>() {
            Ok(x) if x == x.trunc() && x.abs() < 1e15 && !s.contains('.') => json!(x as i64),
            Ok(x) => json!(x),
            Err(_) => Value::Null,
        }
    };
    let rows = slice
        .iter()
        .map(|r| {
            json!({
                "rel": rel.map(|i| r[i].clone()).unwrap_or_default(),
                "ok": ok.map(|i| r[i] == "TRUE").unwrap_or(false),
                "n_detections": nd.map(|i| number(&r[i])).unwrap_or(Value::Null),
                "seconds": sec.map(|i| number(&r[i])).unwrap_or(Value::Null),
                "message": if all_empty { Value::Null } else { json!(msg.map(|i| r[i].clone()).unwrap_or_default()) },
            })
        })
        .collect();
    (rows, t.rows.len())
}

/// What the stage did.
pub struct Outcome {
    pub n_pending: usize,
    pub n_done: usize,
    pub n_failed: usize,
    pub n_detections: usize,
    pub run_dir: String,
}

struct Item {
    rel: String,
    path: String,
}

/// R's `%.1f`/`%.0f` of a number that may be infinite or missing.
fn r_fixed(x: f64, digits: usize) -> String {
    if x.is_nan() {
        "NaN".into()
    } else if x.is_infinite() {
        if x > 0.0 { "Inf" } else { "-Inf" }.into()
    } else {
        format!("{x:.digits$}")
    }
}

fn yaml_value(v: &Value) -> Yaml {
    crate::config::json_to_yaml(v)
}

/// `run_settings_<time>.yml`: what this run used.
fn write_run_settings(dir: &str, s: &DetectSettings, version: &str, input_dir: &str, n_files: usize) {
    let now = chrono::Local::now();
    let settings = json!({
        "model_dir": s.model_dir, "classifier_name": s.name, "model_file": s.model_file, "labels_file": s.labels_file,
        "min_confidence": s.birdnet.min_confidence, "overlap_s": s.birdnet.overlap_s, "use_bandpass": s.use_bandpass,
        "bandpass_fmin": s.birdnet.fmin, "bandpass_fmax": s.birdnet.fmax, "workers": s.workers, "worker_notes": s.worker_notes,
        "sigmoid_sensitivity": s.birdnet.sensitivity, "top_k": s.birdnet.top_k, "engine": "pamflow-engine (Rust, TensorFlow Lite)",
    });
    let doc = json!({
        "started": now.format("%Y-%m-%d %H:%M:%S").to_string(), "backend": "birdnet", "birdnet_version": version,
        "input_dir": input_dir, "n_files": n_files, "settings": settings,
    });
    let mut out = String::new();
    let mut em = yaml_rust2::YamlEmitter::new(&mut out);
    if em.dump(&yaml_value(&doc)).is_ok() {
        let body = out.strip_prefix("---\n").unwrap_or(&out).to_string() + "\n";
        let _ = std::fs::write(format!("{dir}/run_settings_{}.yml", now.format("%Y%m%d_%H%M%S")), body.replace('\n', EOL));
    }
}

/// `pam_detect`. `progress` is called right after the log line each step belongs to.
pub fn detect(cfg: &Config, sample_n: Option<usize>, log: &mut StageLog, progress: &mut dyn FnMut(Progress)) -> Result<Outcome, String> {
    check_cfg(cfg)?;
    let s = detect_settings(cfg)?;
    let paths = &cfg.data["paths"];
    let b = &cfg.data["birdnet"];
    let run_dir = run_dir(cfg);
    let batch_dir = format!("{run_dir}/batches");
    let _ = std::fs::create_dir_all(&batch_dir);
    let ckpt = PathBuf::from(format!("{run_dir}/done.txt"));
    let results = PathBuf::from(format!("{run_dir}/file_results.csv"));

    let master_path = format!("{}/audio_master.csv", paths["metadata"].as_str().unwrap_or(""));
    if !Path::new(&master_path).is_file() {
        return Err("audio_master.csv not found. Run Stage 1 first.".into());
    }
    let master = Table::read(Path::new(&master_path)).ok_or("audio_master.csv could not be read")?;
    let (Some(c_path), Some(c_qc)) = (master.col("file_path"), master.col("qc_pass")) else {
        return Err("audio_master.csv has no file_path or qc_pass column".into());
    };
    let root = paths["audio_standardized"].as_str().unwrap_or("").to_string();
    let input = b["input"].as_str().unwrap_or("standardized").to_string();
    let input_dir = if input == "filtered" { paths["filtered"].as_str().unwrap_or("").to_string() } else { root.clone() };
    let mut todo: Vec<Item> = master
        .rows
        .iter()
        .filter(|r| r[c_qc] == "TRUE")
        .map(|r| {
            let rel = rel_to(&r[c_path], &root);
            Item { path: format!("{input_dir}/{rel}"), rel }
        })
        .collect();
    let absent = todo.iter().filter(|i| !Path::new(&i.path).exists()).count();
    if absent > 0 {
        log.warn(&format!("{absent} files not found in {input} input folder (run Stage 2?); skipped"));
        todo.retain(|i| Path::new(&i.path).exists());
    }
    if let Some(n) = sample_n {
        let picks = crate::rrng::sample_int(1, todo.len(), n.min(todo.len()));
        let mut slots: Vec<Option<Item>> = todo.into_iter().map(Some).collect();
        todo = picks.into_iter().filter_map(|i| slots[i - 1].take()).collect();
    }
    let done: std::collections::HashSet<String> = read_checkpoint(&ckpt).into_iter().collect();
    let pending: Vec<Item> = todo.iter().filter(|i| !done.contains(&i.rel)).map(|i| Item { rel: i.rel.clone(), path: i.path.clone() }).collect();
    if pending.is_empty() {
        log.info("nothing pending for this run");
        progress(Progress::Total(0));
        return Ok(Outcome { n_pending: 0, n_done: 0, n_failed: 0, n_detections: 0, run_dir });
    }

    // the model (pam_birdnet_py_check)
    let loaded = (|| -> Result<(Model, Vec<String>, String), String> {
        let version = crate::tflite::version()?;
        let model = Model::load(Path::new(&s.model_file))?;
        let labels = birdnet::read_labels(Path::new(&s.labels_file))?;
        let n_out = model.interpreter()?.n_outputs();
        if n_out != labels.len() {
            return Err(format!("The model has {n_out} outputs but {} lists {} species.", s.labels_file, labels.len()));
        }
        Ok((model, labels, version))
    })();
    let (model, labels, tfl_version) =
        loaded.map_err(|e| bullets("BirdNET could not load the model.", &[("i", e)]))?;
    let version = format!("rust-tflite-{tfl_version}");
    for note in &s.worker_notes {
        log.warn(note);
    }
    log.info(&format!(
        "birdnet {version}; {} files pending; input={input}; {} workers; top_k={}",
        pending.len(),
        s.workers,
        s.birdnet.top_k.map(|k| k.to_string()).unwrap_or_else(|| "all".into())
    ));
    progress(Progress::Total(pending.len()));
    write_run_settings(&run_dir, &s, &version, &input_dir, todo.len());

    // one interpreter per worker, kept for the whole run
    let n_workers = s.workers.min(pending.len()).max(1);
    let mut interps = Vec::with_capacity(n_workers);
    for _ in 0..n_workers {
        interps.push(model.interpreter().map_err(|e| bullets("BirdNET could not load the model.", &[("i", e)]))?);
    }
    let band = BandFilter::new(s.birdnet.fmin, s.birdnet.fmax);
    let timing = Timing::new(s.birdnet.overlap_s);

    let chunk = num(&b["chunk_size"]).filter(|c| *c >= 1.0).unwrap_or(100.0) as usize;
    let batches: Vec<&[Item]> = pending.chunks(chunk).collect();
    let t_start = Instant::now();
    let mut seen = Table::read(&results).map(|t| t.rows.len()).unwrap_or(0);
    let (mut n_done, mut n_fail, mut n_det) = (0usize, 0usize, 0usize);
    for (bi, batch) in batches.iter().enumerate() {
        let t0 = Instant::now();
        let outs = run_batch(batch, &s.birdnet, &mut interps, &band);
        let per_file = t0.elapsed().as_secs_f64() / batch.len() as f64;
        // file durations: float16 when every runnable file in the batch is short
        let durations: Vec<f64> = outs.iter().filter(|o| o.ok).map(|o| o.duration_s).collect();
        let dur_t = if durations.is_empty() { DurType::F16 } else { birdnet::duration_type(&durations) };
        let mut det_rows: Vec<Vec<Cell>> = Vec::new();
        let mut log_rows: Vec<Vec<Cell>> = Vec::new();
        for (item, out) in batch.iter().zip(&outs) {
            let n = if out.ok { out.hits.len() } else { 0 };
            log_rows.push(vec![
                Cell::Str(item.rel.clone()),
                Cell::Bool(out.ok),
                Cell::Int(n as i64),
                Cell::Num(crate::rnum::rround(per_file, 1)),
                Cell::Str(out.message.clone()),
            ]);
            if out.ok {
                for h in &out.hits {
                    let (sci, common) = birdnet::split_label(&labels[h.species]);
                    det_rows.push(vec![
                        Cell::Num(birdnet::csv_round(timing.start(h.segment), 3)),
                        Cell::Num(birdnet::csv_round(timing.end(h.segment, out.duration_s, dur_t), 3)),
                        Cell::Str(sci),
                        Cell::opt_str(common.as_deref()),
                        Cell::Num(birdnet::csv_round(h.confidence, 6)),
                        Cell::Str(item.rel.clone()),
                    ]);
                }
            }
        }
        if !det_rows.is_empty() {
            let out_path = format!("{batch_dir}/batch_{}_{:03}.csv", chrono::Local::now().format("%Y%m%d%H%M%S"), bi + 1);
            let part = format!("{out_path}.part");
            write_table(Path::new(&part), &DET_COLS, &det_rows).map_err(|e| format!("Could not write {part}: {e}"))?;
            std::fs::rename(&part, &out_path).map_err(|e| format!("Could not write {out_path}: {e}"))?;
        }
        append_table(&results, &RESULT_COLS, &log_rows).map_err(|e| format!("Could not write {}: {e}", results.display()))?;
        let ok_rels: Vec<&str> = batch.iter().zip(&outs).filter(|(_, o)| o.ok).map(|(i, _)| i.rel.as_str()).collect();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&ckpt).map_err(|e| e.to_string())?;
        // R's cat(paste0(ids, "<newline>")): with no ids it still writes one empty line
        let text: String = if ok_rels.is_empty() { EOL.to_string() } else { ok_rels.iter().map(|r| format!("{r}{EOL}")).collect() };
        f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        let ok = ok_rels.len();
        let failed = batch.len() - ok;
        n_done += ok;
        n_fail += failed;
        n_det += det_rows.len();
        let mins = t_start.elapsed().as_secs_f64() / 60.0;
        let done_total = n_done + n_fail;
        let eta = if done_total > 0 { mins / done_total as f64 * (pending.len() - done_total) as f64 } else { f64::NAN };
        log.info(&format!(
            "batch {}/{}: {} ok, {} failed, {} detections | {} files/h | ETA {} min",
            bi + 1,
            batches.len(),
            ok,
            failed,
            det_rows.len(),
            r_fixed(done_total as f64 / mins * 60.0, 1),
            r_fixed(eta, 0)
        ));
        let (rows, now) = new_rows(&results, seen);
        seen = now;
        progress(Progress::Batch { batch: bi + 1, batches: batches.len(), ok, failed, detections: det_rows.len(), rows: &rows });
    }
    log.info(&format!("finished: {n_done} ok, {n_fail} failed, {n_det} detections"));
    Ok(Outcome { n_pending: pending.len(), n_done, n_failed: n_fail, n_detections: n_det, run_dir })
}

/// Segments per piece of work: a long WAV is shared by all workers (as birdnet
/// shares segments), so a batch of files of different lengths keeps every worker busy.
const PIECE: usize = 100;

/// The files of one batch on `interps.len()` workers; results in input order.
fn run_batch(batch: &[Item], s: &Settings, interps: &mut [crate::tflite::Interpreter], band: &BandFilter) -> Vec<FileOut> {
    // pieces: (file, segments); FLAC (decoded front to back) and files that do not open stay whole
    let mut pieces: Vec<(usize, std::ops::Range<usize>)> = Vec::new();
    for (i, item) in batch.iter().enumerate() {
        let path = Path::new(&item.path);
        let is_wav = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"));
        let n = if is_wav && crate::audio_read::is_supported(path) {
            crate::audio_read::Audio::open(path).ok().map(|a| birdnet::n_segments(a.frames, a.sample_rate, s.overlap_s))
        } else {
            None
        };
        match n {
            Some(n) if n > PIECE => {
                let mut a = 0;
                while a < n {
                    pieces.push((i, a..(a + PIECE).min(n)));
                    a += PIECE;
                }
            }
            _ => pieces.push((i, 0..usize::MAX)),
        }
    }
    let next = AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<FileOut>>> = pieces.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for interp in interps.iter_mut() {
            let (next, slots, pieces) = (&next, &slots, &pieces);
            scope.spawn(move || {
                let mut planner = RealFftPlanner::new();
                loop {
                    let k = next.fetch_add(1, Ordering::SeqCst);
                    let Some((i, range)) = pieces.get(k) else { break };
                    let out = birdnet::analyze_file(Path::new(&batch[*i].path), range.clone(), s, interp, band, &mut planner, &|| false);
                    *slots[k].lock().unwrap() = Some(out);
                }
            });
        }
    });
    // the pieces of each file, in order, back into one result
    let mut outs: Vec<Option<FileOut>> = (0..batch.len()).map(|_| None).collect();
    for ((i, _), slot) in pieces.iter().zip(slots) {
        let part = slot.into_inner().unwrap().unwrap_or_default();
        match &mut outs[*i] {
            None => outs[*i] = Some(part),
            Some(whole) => {
                if whole.ok && !part.ok {
                    *whole = FileOut { ok: false, message: part.message, duration_s: whole.duration_s, hits: Vec::new() };
                } else if whole.ok {
                    whole.hits.extend(part.hits);
                }
            }
        }
    }
    outs.into_iter().map(Option::unwrap_or_default).collect()
}
