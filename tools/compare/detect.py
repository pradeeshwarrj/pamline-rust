"""Run detect through the R bridge (pamflow + Python BirdNET) and the Rust engine
(TensorFlow Lite) on copies of the same projects and compare what they report and write.

    python tools/compare/detect.py <pamflow-desktop folder> <work folder> <clips folder> <model folder>
                                   [--r-only] [--only NAME]

<clips folder>: made by tools/compare/birdnet_ref.py (16 variants of a 30 s recording
full of parakeet calls: 8-48 kHz, 8-32 bit, float, FLAC, stereo, 3 channels, 2.2 s,
7.01 s, 10.37 s). <model folder>: BirdNET's global model as birdnet downloads it
(model-fp32.tflite and labels/en_us.txt), used as a custom classifier.

Each project is scanned once by R; every file is then marked qc_pass so all variants
reach BirdNET; one file is overwritten with junk and one cut short after the scan.
Compared: events (timings masked), file_results.csv (seconds masked), done.txt, the
03_detect log (masked), and the detections: matched on (rel, start, end, species);
confidences may differ by float rounding (TFLite build); a detection on one side only
is accepted only when its confidence is within 1e-4 of the threshold. The default case
then runs Process on both outputs and compares detections_clean.csv.
"""
import csv
import io
import json
import re
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from config_save import ENV_DIR, run  # noqa: E402
from filter import diff_json  # noqa: E402

WORK = Path(sys.argv[2])
CLIPS = Path(sys.argv[3])
MODEL = Path(sys.argv[4])
ARGS = sys.argv[5:]
R_ONLY = "--r-only" in ARGS
ONLY = ARGS[ARGS.index("--only") + 1] if "--only" in ARGS else None
# --real <folder of real 48 kHz recordings, <grid>/<file>.wav> <custom classifier folder>:
# adds real_custom (that classifier) and real_global (the global model); files are only read
REAL = Path(ARGS[ARGS.index("--real") + 1]) if "--real" in ARGS else None
REAL_MODEL = Path(ARGS[ARGS.index("--real") + 2]) if "--real" in ARGS else None
SHEET = ("deployment_id,recorder,grid,habitat,deployer,latitude,longitude,deploy_date,deploy_time,"
         "retrieve_date,retrieve_time\n1,SW1,G0059,Forest,Asha,11.4,76.7,01-04-2026,00:00,30-04-2026,23:00\n"
         "2,SW2,G0110,Forest,Ravi,11.3,76.8,01-04-2026,00:00,30-04-2026,23:00\n")
TOL = 1e-4          # 48 kHz files: the TFLite builds differ by ~1e-5
TOL_RESAMPLED = 1e-2  # other rates: the FFT resampler rounds differently from pocketfft (~4e-8 per
                      # sample), which the model can amplify, most in the padded last segment
sys.stdout.reconfigure(encoding="utf-8")


def birdnet_block(**kw):
    base = dict(run_id='"run01"', input='"standardized"', model_dir=f'"{MODEL.as_posix()}"', classifier_name='"model-fp32"',
                labels_file=f'"{(MODEL / "labels" / "en_us.txt").as_posix()}"', min_confidence=0.1, overlap_s=0,
                use_bandpass="true", bandpass_fmin=0, bandpass_fmax=15000, workers=2, chunk_size=4)
    base.update(kw)
    return "birdnet:\n" + "".join(f"  {k}: {v}\n" for k, v in base.items())


def build(name: str, base: Path):
    std = base / "data" / "standardized"
    (base / "config").mkdir(parents=True)
    (base / "metadata").mkdir(parents=True)
    (base / "metadata" / "deployments.csv").write_text(SHEET, encoding="utf-8")
    if name.startswith("real"):
        # real recordings, read in place (never written): <REAL>/<grid>/<file>.wav
        cfg = ('paths:\n  project_root: "."\n  audio_standardized: "' + REAL.as_posix() + '"\n'
               'filenames:\n  timezone: "Asia/Kolkata"\n')
        if name == "real_custom":
            model = REAL_MODEL.as_posix()
            cfg += birdnet_block(model_dir=f'"{model}"', classifier_name=f'"{next(REAL_MODEL.glob("*.tflite")).stem}"', labels_file="null",
                                 min_confidence=0.1, workers=4, chunk_size=6)
        else:
            cfg += birdnet_block(min_confidence=0.25, workers=4, chunk_size=6)
        cfg += "processing:\n  min_confidence: 0.3\n  drop_outside_deployment: false\n"
        (base / "config" / "config.yml").write_text(cfg, encoding="utf-8")
        return
    clips = sorted(p for p in CLIPS.iterdir() if p.suffix in (".wav", ".flac"))
    if name == "bandpass":
        # birdnet 0.2.16 writes 3 x 6522 junk rows (confidence 0, end before start) for this
        # 2.2 s file with overlap 0.3 in a batch of 30 s files; kept out, see the report
        clips = [c for c in clips if c.name != "w48_2.2s.wav"]
    for i, c in enumerate(clips):
        grid = "G0059" if i % 2 == 0 else "G0110"
        dest = std / grid / f"{grid}_20260405_06{i:02d}00{c.suffix}"
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(c, dest)
    kw = {}
    if name == "overlap_topk":
        kw = dict(overlap_s=1.5, top_k=3, sigmoid_sensitivity=1.25, workers=3, chunk_size=5)
    elif name == "bandpass":
        kw = dict(overlap_s=0.3, bandpass_fmin=500, bandpass_fmax=12000, min_confidence=0.2)
    elif name == "one_worker":
        kw = dict(workers=1, chunk_size=100, min_confidence=0.5)
    elif name == "no_model":
        kw = dict(model_dir='"models/nowhere"')
    elif name == "bad_labels":
        (base / "labels10.txt").write_text("\n".join(f"Species {i}_Bird {i}" for i in range(10)) + "\n", encoding="utf-8")
        kw = dict(labels_file='"labels10.txt"')
    elif name == "filtered_missing":
        kw = dict(input='"filtered"')
    cfg = ('paths:\n  project_root: "."\nfilenames:\n  timezone: "Asia/Kolkata"\n' + birdnet_block(**kw))
    if name == "default":
        # so that Process (run on both outputs afterwards) keeps events to compare
        cfg += "processing:\n  min_confidence: 0.15\n  drop_outside_deployment: false\n"
    (base / "config" / "config.yml").write_text(cfg, encoding="utf-8")


def r_job(project: Path, job: dict):
    jf = WORK / "det_r_job.json"
    jf.write_text(json.dumps({**job, "project": str(project), "runtime": str(ENV_DIR)}), encoding="utf-8")
    return run("r", jf)


def after_scan(root: Path, name: str):
    """Every file reaches BirdNET; then break two of them."""
    mp = root / "metadata" / "audio_master.csv"
    text = mp.read_text(encoding="utf-8")
    rows = list(csv.reader(io.StringIO(text)))
    qc = rows[0].index("qc_pass")
    for r in rows[1:]:
        r[qc] = "TRUE"
    out = io.StringIO()
    csv.writer(out, lineterminator="\r\n").writerows(rows)
    mp.write_text(out.getvalue(), encoding="utf-8", newline="")
    if name in ("default", "overlap_topk"):
        files = sorted((root / "data" / "standardized").rglob("*.wav"))
        files[3].write_bytes(b"RIFF\x00\x00\x00\x00WAVEjunkjunkjunk" * 10)          # unreadable
        data = files[5].read_bytes()
        files[5].write_bytes(data[: len(data) // 3])                                  # cut short


def mask(text: str, root: Path) -> str:
    text = text.replace(root.as_posix(), "<ROOT>").replace(str(root).replace("\\", "\\\\"), "<ROOT>")
    text = re.sub(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d ", "<TIME> ", text, flags=re.M)
    text = re.sub(r"in \d+\.\d\d min", "in <N> min", text)
    text = re.sub(r"\| [0-9.Inf]+ files/h \| ETA [0-9NaInf-]+ min", "| <RATE>", text)
    text = re.sub(r"birdnet [^;]+;", "birdnet <VERSION>;", text)
    return text


def mask_log(text: str) -> str:
    # an error's explanation lines (no time stamp): R shows a Python traceback, Rust one line
    text = re.sub(r"(?m)^(?!<TIME> )(?!$).*(\r?\n(?!<TIME> ).+)*", "<explanation>", text)
    return text


def norm_events(ev, root):
    out = []
    for e in ev:
        if e["type"] == "started":
            continue
        # the explanation under an error: R shows the Python traceback, Rust one line
        if e["type"] == "log" and e.get("stage") == "" and out and (out[-1].get("level") == "ERROR" or out[-1].get("_cont")):
            if not out[-1].get("_cont"):
                out.append({"type": "log", "level": "INFO", "stage": "", "text": "<explanation>", "_cont": True})
            continue
        e = json.loads(mask(json.dumps(e), root))
        if e["type"] == "finished":
            e.pop("minutes", None)
        for r in e.get("rows") or []:
            r.pop("seconds", None)
        out.append(e)
    for e in out:
        e.pop("_cont", None)
    return out


def sample_rates(root: Path):
    rows = read_csv(root / "metadata" / "audio_master.csv")
    # rel = <grid folder>/<file>, wherever the standardized folder is
    return {"/".join(r["file_path"].split("/")[-2:]): r["sample_rate"] for r in rows}


def read_csv(path: Path):
    with open(path, encoding="utf-8", newline="") as f:
        return list(csv.DictReader(f))


def is_junk(r):
    """birdnet 0.2.16 now and then writes every species with confidence 0 for segments a
    short file does not have (end before start); Rust does not."""
    return float(r["end_s"]) < float(r["start_s"]) and float(r["confidence"]) == 0


def junk_rows(root: Path):
    out = {}
    for p in sorted((root / "data" / "detections" / "run01" / "batches").glob("batch_*.csv")):
        for r in read_csv(p):
            if is_junk(r):
                out[r["rel"]] = out.get(r["rel"], 0) + 1
    return out


def hide_counts(e):
    """Detection counts, for runs where R wrote junk rows."""
    e = json.loads(re.sub(r"[0-9]+ detections", "<N> detections", json.dumps(e)))
    e.pop("detections", None)
    e.pop("n_detections", None)
    for r in e.get("rows") or []:
        r.pop("n_detections", None)
    return e


def detections(root: Path):
    out = {}
    for p in sorted((root / "data" / "detections" / "run01" / "batches").glob("batch_*.csv")):
        for r in read_csv(p):
            if is_junk(r):
                continue
            key = (r["rel"], r["start_s"], r["end_s"], r["scientific_name"], r["common_name"])
            out[key] = (float(r["confidence"]), p.name[-8:])
    return out


def compare_detections(a, b, thr, rates, problems):
    same = close = 0
    worst = {True: 0.0, False: 0.0}
    for k in sorted(set(a) | set(b)):
        at48 = rates.get(k[0]) == "48000"
        tol = TOL if at48 else TOL_RESAMPLED
        if k in a and k in b:
            d = abs(a[k][0] - b[k][0])
            worst[at48] = max(worst[at48], d)
            if a[k][1] != b[k][1]:
                problems.append(f"detection in batch {a[k][1]} / {b[k][1]}: {k}")
            if d == 0:
                same += 1
            elif d <= tol:
                close += 1
            else:
                problems.append(f"confidence differs by {d:.2e}: {k} R={a[k][0]} Rust={b[k][0]}")
        else:
            side, c = ("R", a[k][0]) if k in a else ("Rust", b[k][0])
            if abs(c - thr) > tol:
                problems.append(f"only {side} (confidence {c}): {k}")
            else:
                print(f"       note: only {side}, at the threshold ({c}): {k}")
    return same, close, worst


def files_text(root: Path, rel: str):
    p = root / rel
    return p.read_text(encoding="utf-8") if p.exists() else None


def compare(name):
    base = WORK / f"det_base_{name}"
    if base.exists():
        shutil.rmtree(base)
    build(name, base)
    roots = {}
    for eng in ("r", "rust"):
        root = WORK / f"det_{name}_{eng}"
        if root.exists():
            shutil.rmtree(root)
        shutil.copytree(base, root)
        roots[eng] = root
        if name != "noscan":
            r_job(root, {"job": "scan"})
            after_scan(root, name)
    jobs = [{"job": "detect"}]
    if name == "default":
        jobs = [{"job": "detect"}, "drop_done", {"job": "detect"}, {"job": "detect"}]
    if name == "sample":
        jobs = [{"job": "detect", "sample_n": 5}, {"job": "detect", "sample_n": 5}]
    problems = []
    pairs = []
    for i, job in enumerate(jobs):
        res = {}
        for eng in (["r"] if R_ONLY else ["r", "rust"]):
            root = roots[eng]
            if job == "drop_done":
                done = root / "data" / "detections" / "run01" / "done.txt"
                lines = done.read_text(encoding="utf-8").splitlines(keepends=True)
                done.write_text("".join(lines[:-5]), encoding="utf-8", newline="")
                continue
            if eng == "r":
                code, ev, err = r_job(root, job)
            else:
                jf = WORK / "det_rust_job.json"
                jf.write_text(json.dumps({**job, "project": str(root)}), encoding="utf-8")
                code, ev, err = run("rust", jf)
            res[eng] = {"events": norm_events(ev, root), "code": code, "err": err}
        if job == "drop_done":
            continue
        label = f"#{i + 1} {job['job']}"
        if R_ONLY:
            print(f"--- {name} {label}: exit {res['r']['code']}")
            for e in res["r"]["events"]:
                print("    " + json.dumps(e)[:300])
            continue
        pairs.append((label, res["r"], res["rust"]))
    if R_ONLY:
        return 0
    junk = junk_rows(roots["r"])
    if junk:
        print(f"       note: birdnet's junk rows in R's output (left out of the comparison): {junk}")
    for label, r, s in pairs:
        if junk:
            r = {**r, "events": [hide_counts(e) for e in r["events"]]}
            s = {**s, "events": [hide_counts(e) for e in s["events"]]}
        if r["code"] != s["code"]:
            problems.append(f"{label}: exit {r['code']} / {s['code']} {s['err'][-300:]}")
        if len(r["events"]) != len(s["events"]):
            problems.append(f"{label}: {len(r['events'])} / {len(s['events'])} events")
            problems += [f"   R:    {json.dumps(e)[:240]}" for e in r["events"]]
            problems += [f"   Rust: {json.dumps(e)[:240]}" for e in s["events"]]
        else:
            for k, (a, b) in enumerate(zip(r["events"], s["events"])):
                for d in diff_json(a, b, f"{a['type']}."):
                    problems.append(f"{label} event {k + 1}: {d}")
    rr, rs = roots["r"], roots["rust"]
    run_dir = "data/detections/run01"
    for rel in (f"{run_dir}/done.txt", "logs/03_detect.log"):
        a, b = files_text(rr, rel), files_text(rs, rel)
        if (a is None) != (b is None):
            problems.append(f"{rel}: only {'R' if a is not None else 'Rust'} wrote it")
        elif a is not None:
            a, b = mask_log(mask(a, rr)), mask_log(mask(b, rs))
            if junk:
                a, b = re.sub(r"[0-9]+ detections", "<N> detections", a), re.sub(r"[0-9]+ detections", "<N> detections", b)
            if a != b:
                la, lb = a.splitlines(), b.splitlines()
                k = next((i for i, (x, y) in enumerate(zip(la, lb)) if x != y), min(len(la), len(lb)))
                problems.append(f"{rel} line {k + 1}:\n         R:    {la[k] if k < len(la) else '-'}\n         Rust: {lb[k] if k < len(lb) else '-'}")
    fr = [rr / run_dir / "file_results.csv", rs / run_dir / "file_results.csv"]
    if fr[0].exists() != fr[1].exists():
        problems.append("file_results.csv: only one side wrote it")
    elif fr[0].exists():
        a, b = read_csv(fr[0]), read_csv(fr[1])
        for x in a + b:
            x.pop("seconds", None)
        left = dict(junk)
        for x in a:
            # a file can be listed more than once (redone after a resume): only the run
            # that wrote the junk rows counts them
            n = left.get(x["rel"], 0)
            if n and int(x["n_detections"]) >= n:
                x["n_detections"] = str(int(x["n_detections"]) - n)
                left[x["rel"]] = 0
        if a != b:
            problems.append(f"file_results.csv differs:\n         R:    {a[:3]}\n         Rust: {b[:3]}")
    det_r, det_s = detections(rr), detections(rs)
    thr = 0.1
    m = re.search(r"min_confidence: ([0-9.]+)", (rr / "config" / "config.yml").read_text(encoding="utf-8"))
    if m:
        thr = float(m.group(1))
    same, close, worst = compare_detections(det_r, det_s, thr, sample_rates(rr), problems)
    bytes_same = sum(1 for p in (rr / run_dir / "batches").glob("batch_*.csv")
                     for q in (rs / run_dir / "batches").glob(f"batch_*{p.name[-8:]}") if p.read_bytes() == q.read_bytes())
    nb = len(list((rr / run_dir / "batches").glob("batch_*.csv"))) if (rr / run_dir / "batches").exists() else 0
    if name == "default" or name.startswith("real"):
        for eng in ("r", "rust"):
            jf = WORK / "det_proc_job.json"
            jf.write_text(json.dumps({"job": "process", "project": str(roots[eng])}), encoding="utf-8")
            run("rust" if eng == "rust" else "r", jf)
        a = files_text(rr, f"{run_dir}/processed/detections_clean.csv")
        b = files_text(rs, f"{run_dir}/processed/detections_clean.csv")
        if a is None or b is None:
            problems.append("Process did not write detections_clean.csv on both sides")
        else:
            ca = list(csv.DictReader(io.StringIO(a)))
            cb = list(csv.DictReader(io.StringIO(b)))
            conf = ("confidence", "mean_confidence")
            rest = [{k: v for k, v in x.items() if k not in conf} for x in ca] == [{k: v for k, v in x.items() if k not in conf} for x in cb]
            pworst = max((abs(float(x[c]) - float(y[c])) for x, y in zip(ca, cb) for c in conf), default=0.0)
            print(f"       process: {len(ca)} / {len(cb)} events; {'identical' if a == b else f'other columns equal: {rest}, confidences within {pworst:.1e}'}")
            if not rest or pworst > TOL_RESAMPLED:
                problems.append("detections_clean.csv differs beyond confidence rounding")
    print(f"{'ok  ' if not problems else 'DIFF'} {name}: {len(det_r)} / {len(det_s)} detections; {same} same confidence, "
          f"{close} within the tolerance (worst {worst[True]:.1e} at 48 kHz, {worst[False]:.1e} resampled); "
          f"{bytes_same}/{nb} batch files byte-identical")
    for p in problems[:30]:
        print("       " + p)
    return len(problems)


def main():
    WORK.mkdir(parents=True, exist_ok=True)
    names = ["default", "overlap_topk", "bandpass", "one_worker", "sample", "filtered_missing", "no_model", "bad_labels"]
    if REAL:
        names += ["real_custom", "real_global"]
    bad = sum(compare(n) for n in names if not ONLY or n == ONLY)
    print(f"\n{bad} difference(s)")


if __name__ == "__main__":
    main()
