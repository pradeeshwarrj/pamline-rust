//! Stage 04: clean the detections (port of pamflow 0.6.0 `pam_process_detections`,
//! `pam_clean_detections`, `pam_load_detections`, `pam_assemble_detections`,
//! `pam_match_species`, `pam_fwrite_local` and pamflow Desktop's `emit_processed`
//! in `bridge/run_job.R`).
//!
//! The batch files of a detection run are put together with the recording
//! table, then cleaned: invalid rows, recordings not in the table, windows past
//! the end of a recording, detections outside the deployment, species lists,
//! date range, seasons and confidence thresholds; overlapping windows become
//! events. Writes `detections.csv` in the run folder and `detections_clean.csv`,
//! `removed_detections.csv` and `processing_steps.csv` in its `processed` folder.

use crate::collate;
use crate::config::{num, Config};
use crate::filter::rel_to;
use crate::rframe::{local_date, Frame, TimeFormat, V};
use crate::rnum::{rmean, rround};
use crate::stage_log::StageLog;
use chrono::{Datelike, TimeZone};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use yaml_rust2::Yaml;

pub const STAGE: &str = "04_process";
pub const ASSEMBLE: &str = "03_assemble";

fn text(y: &Yaml) -> String {
    y.as_str().map(str::to_string).unwrap_or_default()
}

pub fn run_id(cfg: &Config) -> String {
    text(&cfg.data["birdnet"]["run_id"])
}

fn timezone(cfg: &Config) -> Result<chrono_tz::Tz, String> {
    let name = cfg.data["filenames"]["timezone"].as_str().unwrap_or("UTC");
    name.parse().map_err(|_| format!("unknown time zone: {name}"))
}

/// `<detections>/<run_id>/processed`
pub fn processed_dir(cfg: &Config) -> PathBuf {
    PathBuf::from(format!("{}/{}/processed", text(&cfg.data["paths"]["detections"]), run_id(cfg)))
}

fn parse_utc(s: &str) -> Option<f64> {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.fZ").ok().map(|t| t.and_utc().timestamp() as f64)
}

/// `fread` of the recording table, reduced to `cols` (in the order asked).
fn master(cfg: &Config, cols: &[&str]) -> Result<Frame, String> {
    let path = format!("{}/audio_master.csv", text(&cfg.data["paths"]["metadata"]));
    if !Path::new(&path).is_file() {
        return Err(format!("File '{path}' does not exist or is non-readable. getwd()=='{}'", cfg.root));
    }
    let f = Frame::read_csv(Path::new(&path)).ok_or_else(|| format!("Could not read {path}"))?;
    let missing: Vec<&&str> = cols.iter().filter(|c| f.idx(c).is_none()).collect();
    if !missing.is_empty() {
        return Err(format!("Column(s) [{}] not found in input", missing.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(", ")));
    }
    let mut out = Frame::new(cols);
    let idx: Vec<usize> = cols.iter().map(|c| f.idx(c).unwrap()).collect();
    out.rows = f.rows.iter().map(|r| idx.iter().map(|&i| r[i].clone()).collect()).collect();
    Ok(out)
}

fn with_rel(m: &mut Frame, root: &str) {
    let rel: Vec<V> = m.col("file_path").iter().map(|v| v.text().map(|p| V::S(rel_to(p, root))).unwrap_or(V::Na)).collect();
    m.set("rel", rel);
}

/// `pam_assemble_detections`: the batch files of a run, with the recording table.
pub fn assemble(cfg: &Config, run_id: &str, log: &mut StageLog) -> Result<Frame, String> {
    let tz = timezone(cfg)?;
    let run_dir = format!("{}/{run_id}", text(&cfg.data["paths"]["detections"]));
    let mut files: Vec<String> = std::fs::read_dir(format!("{run_dir}/batches"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with("batch_") && n.ends_with(".csv"))
                .map(|n| format!("{run_dir}/batches/{n}"))
                .collect()
        })
        .unwrap_or_default();
    collate::sort(&mut files);
    if files.is_empty() {
        return Err(format!("No detection batch files in {run_dir}"));
    }
    let frames: Vec<Frame> = files.iter().filter_map(|f| Frame::read_csv(Path::new(f))).collect();
    let mut det = Frame::rbind_fill(frames);
    let n_raw = det.nrow();
    for c in ["rel", "start_s", "end_s", "scientific_name"] {
        if det.idx(c).is_none() {
            return Err(format!("the detection batch files have no column {c}"));
        }
    }
    det = det.unique_by(&["rel", "start_s", "end_s", "scientific_name"]);

    let mut m = master(cfg, &["file_path", "grid", "recorder", "deployment_id", "start_time", "in_deployment"])?;
    with_rel(&mut m, &text(&cfg.data["paths"]["audio_standardized"]));
    let starts: Vec<V> = m.col("start_time").iter().map(|v| v.text().and_then(parse_utc).map(V::T).unwrap_or(V::Na)).collect();
    m.set("recording_start", starts);
    m.drop_cols(&["file_path", "start_time"]);
    let mut det = det.merge_left(&m, &["rel"]);

    let rel = det.col("rel");
    let sci = det.col("scientific_name");
    let common = det.col("common_name");
    let rs = det.col("recording_start");
    let start = det.col("start_s");
    det.set("filename", rel.iter().map(|r| r.text().map(|p| V::S(p.rsplit('/').next().unwrap_or(p).to_string())).unwrap_or(V::Na)).collect());
    det.set(
        "species",
        sci.iter()
            .zip(&common)
            .map(|(s, c)| match (s, c) {
                (V::S(s), V::Na) => V::S(s.clone()),
                (V::S(s), V::S(c)) => V::S(format!("{s}_{c}")),
                (V::S(s), V::N(c)) => V::S(format!("{s}_{}", crate::rnum::fwrite_num(*c))),
                _ => V::Na,
            })
            .collect(),
    );
    det.set("site", det.col("grid"));
    det.set("recording_date", rs.iter().map(|v| v.num().and_then(|t| local_date(t, &tz)).map(V::D).unwrap_or(V::Na)).collect());
    det.set(
        "detection_datetime",
        rs.iter().zip(&start).map(|(r, s)| match (r.num(), s.num()) { (Some(r), Some(s)) => V::T(r + s), _ => V::Na }).collect(),
    );
    det.rename("start_s", "start_time");
    det.rename("end_s", "end_time");
    det.set_order_by(&["grid", "recording_start", "start_time"]);
    det.set_order(&[
        "filename", "species", "scientific_name", "common_name", "confidence", "start_time", "end_time", "site", "grid", "recorder",
        "deployment_id", "in_deployment", "recording_date", "recording_start", "detection_datetime", "rel",
    ]);

    // detections.csv: the times as text
    let mut out = det.clone();
    let as_text = |col: &str, fmt: TimeFormat, out: &mut Frame| {
        let v: Vec<V> = out.col(col).iter().map(|v| v.num().map(|t| V::S(crate::rframe::format_time(t, &tz, fmt))).unwrap_or(V::Na)).collect();
        out.set(col, v);
    };
    as_text("recording_start", TimeFormat::Seconds, &mut out);
    as_text("detection_datetime", TimeFormat::Tenths, &mut out);
    out.write_csv(Path::new(&format!("{run_dir}/detections.csv")), &tz, TimeFormat::Tenths).map_err(|e| e.to_string())?;
    log.log_as(
        ASSEMBLE,
        "INFO",
        &format!("assembled {} detections ({} duplicates removed) from {} batch files", det.nrow(), n_raw - det.nrow(), files.len()),
    );
    Ok(det)
}

/// `pam_load_detections`: the assembled detections with each file's length.
pub fn load_detections(cfg: &Config, run_id: &str, log: &mut StageLog) -> Result<Frame, String> {
    let det = assemble(cfg, run_id, log)?;
    let mut m = master(cfg, &["file_path", "duration_s"])?;
    with_rel(&mut m, &text(&cfg.data["paths"]["audio_standardized"]));
    let mut lens = Frame::new(&["rel", "file_duration_s"]);
    lens.rows = m.rows.iter().map(|r| vec![r[2].clone(), r[1].clone()]).collect();
    Ok(det.merge_left(&lens, &["rel"]))
}

/// One cleaning step: `rule()` in `pam_clean_detections`.
struct Cleaner {
    steps: Vec<(String, i64, i64)>,
    removed: Vec<Frame>,
}

impl Cleaner {
    fn rule(&mut self, det: Frame, keep: Vec<Option<bool>>, label: &str) -> Frame {
        let keep: Vec<bool> = keep.into_iter().map(|k| k.unwrap_or(false)).collect();
        let n_removed = keep.iter().filter(|k| !**k).count();
        self.steps.push((label.to_string(), det.nrow() as i64, n_removed as i64));
        if n_removed > 0 {
            let not_keep: Vec<bool> = keep.iter().map(|k| !k).collect();
            let mut r = det.filter(&not_keep);
            r.set("reason", vec![V::S(label.to_string()); r.nrow()]);
            self.removed.push(r);
        }
        det.filter(&keep)
    }
}

/// `pam_match_species`
fn match_species(det: &Frame, terms: &[String]) -> Vec<Option<bool>> {
    let terms: Vec<String> = terms.iter().map(|t| t.trim().to_lowercase()).collect();
    let (sci, common, species) = (det.col("scientific_name"), det.col("common_name"), det.col("species"));
    (0..det.nrow())
        .map(|i| {
            let hit = |v: &V| v.text().is_some_and(|s| terms.contains(&s.to_lowercase()));
            Some(hit(&sci[i]) || hit(&common[i]) || hit(&species[i]))
        })
        .collect()
}

fn list(y: &Yaml) -> Vec<String> {
    fn walk(y: &Yaml, out: &mut Vec<String>) {
        match y {
            Yaml::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Yaml::String(s) => out.push(s.clone()),
            Yaml::Integer(i) => out.push(i.to_string()),
            Yaml::Real(r) => out.push(r.clone()),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(y, &mut out);
    out
}

fn as_date(s: &str) -> Result<i64, String> {
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
    chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
        .or_else(|_| chrono::NaiveDate::parse_from_str(s.trim(), "%Y/%m/%d"))
        .map(|d| (d - epoch).num_days())
        .map_err(|_| "character string is not in a standard unambiguous format".to_string())
}

/// The result of cleaning.
pub struct Cleaned {
    pub clean: Frame,
    pub removed: Frame,
    pub steps: Vec<(String, i64, i64)>,
}

/// `pam_clean_detections`.
pub fn clean_detections(det: &Frame, pc: &Yaml, thresholds: Option<&Frame>, seasons: Option<&Frame>, tz: &chrono_tz::Tz) -> Result<Cleaned, String> {
    let mut det = det.clone();
    let mut c = Cleaner { steps: Vec::new(), removed: Vec::new() };
    let dt = det.col("detection_datetime");
    det.set("detection_date", dt.iter().map(|v| v.num().and_then(|t| local_date(t, tz)).map(V::D).unwrap_or(V::Na)).collect());

    let (conf, start, end) = (det.col("confidence"), det.col("start_time"), det.col("end_time"));
    let keep = (0..det.nrow())
        .map(|i| match (conf[i].num(), start[i].num(), end[i].num()) {
            (Some(_), Some(s), Some(e)) => Some(s >= 0.0 && e > s),
            _ => Some(false),
        })
        .collect();
    det = c.rule(det, keep, "invalid confidence or timestamps");
    let keep = det.col("recording_start").iter().map(|v| Some(!v.is_na())).collect();
    det = c.rule(det, keep, "file not in master table");
    let overrun = num(&pc["max_overrun_s"]).unwrap_or(3.0);
    let (end, dur) = (det.col("end_time"), det.col("file_duration_s"));
    let keep = (0..det.nrow()).map(|i| match (end[i].num(), dur[i].num()) { (Some(e), Some(d)) => Some(e <= d + overrun), _ => None }).collect();
    det = c.rule(det, keep, "beyond end of recording");
    if pc["drop_outside_deployment"].as_bool().unwrap_or(true) {
        let keep = det.col("in_deployment").iter().map(|v| Some(matches!(v, V::B(true)))).collect();
        det = c.rule(det, keep, "outside deployment window");
    }
    let (wl, bl) = (list(&pc["species_whitelist"]), list(&pc["species_blacklist"]));
    if !wl.is_empty() {
        let keep = match_species(&det, &wl);
        det = c.rule(det, keep, "species not on whitelist");
    }
    if !bl.is_empty() {
        let keep = match_species(&det, &bl).into_iter().map(|k| k.map(|k| !k)).collect();
        det = c.rule(det, keep, "species on blacklist");
    }
    let dr = list(&pc["date_range"]);
    if dr.len() == 2 {
        let (lo, hi) = (as_date(&dr[0])?, as_date(&dr[1])?);
        let keep = det.col("detection_date").iter().map(|v| v.num().map(|d| d >= lo as f64 && d <= hi as f64)).collect();
        det = c.rule(det, keep, "outside date range");
    }
    if let Some(seasons) = seasons {
        let mut s3 = Frame::new(&["scientific_name", "month_start", "month_end"]);
        let idx: Vec<usize> = ["scientific_name", "month_start", "month_end"].iter().map(|n| seasons.idx(n).unwrap()).collect();
        s3.rows = seasons.rows.iter().map(|r| idx.iter().map(|&i| r[i].clone()).collect()).collect();
        det = det.merge_left(&s3, &["scientific_name"]);
        let (ms, me, dtm) = (det.col("month_start"), det.col("month_end"), det.col("detection_datetime"));
        let keep = (0..det.nrow())
            .map(|i| {
                let (Some(a), Some(b)) = (ms[i].num(), me[i].num()) else { return Some(true) };
                let mon = dtm[i].num().and_then(|t| tz.timestamp_opt(t.floor() as i64, 0).single()).map(|l| f64::from(l.month()))?;
                Some(if a <= b { mon >= a && mon <= b } else { mon >= a || mon <= b })
            })
            .collect();
        det = c.rule(det, keep, "outside species season");
        det.drop_cols(&["month_start", "month_end"]);
    }
    match thresholds {
        Some(t) => {
            let mut t2 = Frame::new(&["scientific_name", "thr_species"]);
            let (si, ti) = (t.idx("scientific_name").unwrap(), t.idx("threshold").unwrap());
            t2.rows = t.rows.iter().map(|r| vec![r[si].clone(), r[ti].clone()]).collect();
            det = det.merge_left(&t2, &["scientific_name"]);
        }
        None => det.set("thr_species", vec![V::Na; det.nrow()]),
    }
    let min_conf = num(&pc["min_confidence"]);
    let thr: Vec<V> = det.col("thr_species").iter().map(|v| match (v.num(), min_conf) { (Some(x), _) => V::N(x), (None, Some(m)) => V::N(m), _ => V::Na }).collect();
    det.set("threshold", thr);
    let (conf, thr) = (det.col("confidence"), det.col("threshold"));
    let keep = (0..det.nrow()).map(|i| match (conf[i].num(), thr[i].num()) { (Some(c), Some(t)) => Some(c >= t), _ => None }).collect();
    det = c.rule(det, keep, "below confidence threshold");

    let merged_label = "merged overlapping windows into events (not removed)";
    if det.nrow() == 0 {
        let mut clean = det.clone();
        clean.drop_cols(&["threshold", "thr_species", "file_duration_s"]);
        clean.set("mean_confidence", Vec::new());
        clean.set("n_windows", Vec::new());
        c.steps.push((merged_label.into(), 0, 0));
        return Ok(Cleaned { clean, removed: Frame::rbind_fill(c.removed), steps: c.steps });
    }
    let n_in = det.nrow() as i64;
    let gap = num(&pc["merge_gap_s"]).unwrap_or(0.0);
    det.set_order_by(&["rel", "scientific_name", "start_time"]);
    // events: a window starts a new event when it begins at or after the latest end so far, plus the gap
    let (rel, sci) = (det.col("rel"), det.col("scientific_name"));
    let (st, en, cf) = (det.col("start_time"), det.col("end_time"), det.col("confidence"));
    let mut agg = Frame::new(&["rel", "scientific_name", "event", "start_time", "end_time", "confidence", "mean_confidence", "n_windows"]);
    let mut i = 0;
    while i < det.nrow() {
        let mut j = i;
        while j < det.nrow() && rel[j] == rel[i] && sci[j] == sci[i] {
            j += 1;
        }
        let mut event = 0i64;
        let mut cummax = f64::NEG_INFINITY;
        let mut current: Option<(f64, f64, Vec<f64>)> = None;
        let flush = |event: i64, cur: &mut Option<(f64, f64, Vec<f64>)>, agg: &mut Frame| {
            if let Some((s, e, confs)) = cur.take() {
                let max = confs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                agg.rows.push(vec![rel[i].clone(), sci[i].clone(), V::N(event as f64), V::N(s), V::N(e), V::N(max), V::N(rmean(&confs)), V::N(confs.len() as f64)]);
            }
        };
        for k in i..j {
            let (s, e, cc) = (st[k].num().unwrap_or(f64::NAN), en[k].num().unwrap_or(f64::NAN), cf[k].num().unwrap_or(f64::NAN));
            if s >= cummax + gap {
                flush(event, &mut current, &mut agg);
                event += 1;
            }
            cummax = cummax.max(e);
            match &mut current {
                Some((cs, ce, confs)) => {
                    *cs = cs.min(s);
                    *ce = ce.max(e);
                    confs.push(cc);
                }
                None => current = Some((s, e, vec![cc])),
            }
        }
        flush(event, &mut current, &mut agg);
        i = j;
    }
    let drop = ["start_time", "end_time", "confidence", "event", "detection_datetime", "threshold", "thr_species", "file_duration_s"];
    let mut meta = det.clone();
    meta.drop_cols(&drop);
    let meta = meta.unique_by(&["rel", "scientific_name"]);
    let mut clean = agg.merge_left(&meta, &["rel", "scientific_name"]);
    clean.drop_cols(&["event"]);
    let (rs, st) = (clean.col("recording_start"), clean.col("start_time"));
    clean.set("detection_datetime", rs.iter().zip(&st).map(|(r, s)| match (r.num(), s.num()) { (Some(r), Some(s)) => V::T(r + s), _ => V::Na }).collect());
    c.steps.push((merged_label.into(), n_in, n_in - clean.nrow() as i64));
    clean.set_order(&[
        "filename", "species", "scientific_name", "common_name", "confidence", "mean_confidence", "n_windows", "start_time", "end_time", "site",
        "grid", "recorder", "deployment_id", "recording_date", "detection_date", "recording_start", "detection_datetime", "rel",
    ]);
    clean.set_order_by(&["grid", "detection_datetime"]);
    Ok(Cleaned { clean, removed: Frame::rbind_fill(c.removed), steps: c.steps })
}

/// A table of species thresholds or seasons (`read_table` in `pam_process_detections`).
fn read_table(cfg: &Config, path: &Yaml, needed: &[&str]) -> Result<Option<Frame>, String> {
    let Some(p) = path.as_str() else { return Ok(None) };
    let p = if crate::project::is_absolute(p) { p.to_string() } else { format!("{}/{p}", cfg.root.trim_end_matches('/')) };
    if !Path::new(&p).exists() {
        return Err(format!("File not found: {p}"));
    }
    let f = Frame::read_csv(Path::new(&p)).ok_or_else(|| format!("Could not read {p}"))?;
    if !needed.iter().all(|n| f.idx(n).is_some()) {
        return Err(format!("{} must have columns: {}", p.rsplit('/').next().unwrap_or(&p), needed.join(", ")));
    }
    Ok(Some(f))
}

/// What the stage did.
pub struct Outcome {
    pub n_raw: usize,
    pub n_events: usize,
    pub n_removed: usize,
}

/// `pam_process_detections`.
pub fn process_detections(cfg: &Config, log: &mut StageLog) -> Result<Outcome, String> {
    let tz = timezone(cfg)?;
    let run = run_id(cfg);
    let out_dir = processed_dir(cfg);
    let _ = std::fs::create_dir_all(&out_dir);
    let det = load_detections(cfg, &run, log)?;
    let pc = &cfg.data["processing"];
    let thr = read_table(cfg, &pc["species_thresholds_file"], &["scientific_name", "threshold"])?;
    let ss = read_table(cfg, &pc["species_season_file"], &["scientific_name", "month_start", "month_end"])?;
    let res = clean_detections(&det, pc, thr.as_ref(), ss.as_ref(), &tz)?;
    let mut write = |frame: &Frame, name: &str| -> Result<(), String> {
        let path = out_dir.join(name);
        if let Some(w) = frame.write_csv(&path, &tz, TimeFormat::Tenths).map_err(|e| format!("Could not write {}: {e}", path.display()))? {
            log.warning(&w);
        }
        Ok(())
    };
    write(&res.clean, "detections_clean.csv")?;
    write(&res.removed, "removed_detections.csv")?;
    let mut steps = Frame::new(&["rule", "n_before", "n_removed"]);
    steps.rows = res.steps.iter().map(|(r, b, x)| vec![V::S(r.clone()), V::N(*b as f64), V::N(*x as f64)]).collect();
    write(&steps, "processing_steps.csv")?;
    log.info(&format!(
        "{} raw detections -> {} events after cleaning ({} removed)",
        det.nrow(),
        res.clean.nrow(),
        res.removed.nrow()
    ));
    Ok(Outcome { n_raw: det.nrow(), n_events: res.clean.nrow(), n_removed: res.removed.nrow() })
}

/// The "processed" event: a summary read back from the files the stage wrote (`emit_processed`).
pub fn processed_event(cfg: &Config) -> Value {
    let dir = processed_dir(cfg);
    let out_dir = dir.to_string_lossy().replace('\\', "/");
    let (steps_path, clean_path) = (dir.join("processing_steps.csv"), dir.join("detections_clean.csv"));
    if !steps_path.is_file() || !clean_path.is_file() {
        return json!({ "available": false, "out_dir": out_dir });
    }
    let (Some(steps), Some(clean)) = (Frame::read_csv(&steps_path), Frame::read_csv(&clean_path)) else {
        return json!({ "available": false, "out_dir": out_dir });
    };
    let rule: Vec<V> = steps.col("rule");
    let (before, removed) = (steps.col("n_before"), steps.col("n_removed"));
    let is_merge = |i: usize| rule[i].text().is_some_and(|r| r.starts_with("merged"));
    let json_v = |v: &V| match v {
        V::Na => Value::Null,
        V::S(s) => json!(s),
        V::N(x) => json!(x),
        V::B(b) => json!(b),
        _ => Value::Null,
    };
    // species: events and the best confidence, most events first (ties keep clean's order)
    let (sci, common, conf) = (clean.idx("scientific_name"), clean.idx("common_name"), clean.idx("confidence"));
    let mut groups: Vec<(V, V, i64, f64)> = Vec::new();
    if let (Some(s), Some(cm), Some(cf)) = (sci, common, conf) {
        for r in &clean.rows {
            let c = r[cf].num().unwrap_or(f64::NAN);
            match groups.iter_mut().find(|g| g.0 == r[s] && g.1 == r[cm]) {
                Some(g) => {
                    g.2 += 1;
                    g.3 = g.3.max(c);
                }
                None => groups.push((r[s].clone(), r[cm].clone(), 1, c)),
            }
        }
    }
    let n_species = groups.len();
    groups.sort_by_key(|g| std::cmp::Reverse(g.2));
    let species: Vec<Value> = groups
        .iter()
        .take(15)
        .map(|g| json!({ "scientific_name": json_v(&g.0), "common_name": json_v(&g.1), "events": g.2, "max_confidence": rround(g.3, 3) }))
        .collect();
    let n_grids = clean.idx("grid").map(|i| {
        let mut seen: Vec<&V> = Vec::new();
        for r in &clean.rows {
            if !seen.contains(&&r[i]) {
                seen.push(&r[i]);
            }
        }
        seen.len()
    });
    let updated = std::fs::metadata(&clean_path)
        .and_then(|m| m.modified())
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    let n = |v: &V| v.num().unwrap_or(0.0) as i64;
    json!({
        "available": true,
        "out_dir": out_dir,
        "updated": updated,
        "raw": before.first().map(n).unwrap_or(0),
        "removed": (0..steps.nrow()).filter(|i| !is_merge(*i)).map(|i| n(&removed[i])).sum::<i64>(),
        "events": clean.nrow(),
        "n_species": n_species,
        "n_grids": n_grids.map(|g| json!(g)).unwrap_or(Value::Null),
        "steps": (0..steps.nrow()).map(|i| json!({ "rule": json_v(&rule[i]), "n_before": n(&before[i]), "n_removed": n(&removed[i]) })).collect::<Vec<_>>(),
        "species": species,
    })
}
