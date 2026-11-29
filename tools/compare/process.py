"""Run process and process_results through the R bridge and the Rust engine on copies of
the same projects and compare the events and every file they write.

    python tools/compare/process.py <pamflow-desktop folder> <work folder> [--r-only] [--only NAME]

Projects: the example project (scanned by R) with hand-made detection batches that hit every
cleaning rule: duplicates across batches, invalid confidence/times, files not in the table,
windows past the end of a recording, overlapping windows, species lists, a date range, seasons
and thresholds. Variants change the processing settings; `no_batches` has no detections at
all, `nothing_left` removes everything.
"""
import json
import random
import re
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from config_save import make_example, run  # noqa: E402
from filter import diff_json, files_under, mask, norm_events  # noqa: E402

WORK = Path(sys.argv[2])
ARGS = sys.argv[3:]
R_ONLY = "--r-only" in ARGS
ONLY = ARGS[ARGS.index("--only") + 1] if "--only" in ARGS else None

SPECIES = [("Psittacula longicauda", "Long-tailed Parakeet"), ("Otus bakkamoena", "Collared Scops Owl"),
           ("Pycnonotus cafer", "Red-vented Bulbul"), ("Corvus macrorhynchos", "Large-billed Crow"),
           ("Dicrurus paradiseus", "Greater Racket-tailed Drongo")]


def set_processing(project: Path, **settings):
    cfg = project / "config" / "config.yml"
    text = re.sub(r"(?m)^processing:\n(  .*\n)*", "", cfg.read_text(encoding="utf-8"))
    block = "processing:\n" + "".join(f"  {k}: {v}\n" for k, v in settings.items())
    cfg.write_text(text.rstrip("\n") + "\n" + block, encoding="utf-8")


def q(v):
    return f'"{v}"' if isinstance(v, str) else ("NA" if v is None else repr(v))


def write_batches(project: Path, seed: int, many=False):
    rels = sorted(p.relative_to(project / "data" / "standardized").as_posix()
                  for p in (project / "data" / "standardized").rglob("*.wav"))
    rnd = random.Random(seed)
    out = project / "data" / "detections" / "run01" / "batches"
    out.mkdir(parents=True, exist_ok=True)
    prev = []
    for b in range(3):
        rows = []
        for _ in range(60 if many else 14):
            rel = "G0059/not_in_table.wav" if rnd.random() < .08 else rnd.choice(rels)
            sci, com = rnd.choice(SPECIES)
            s = rnd.choice([0, 0, 1.5, 3, 4.5, 6, -1.5])
            e = s + rnd.choice([3, 3, 3, 2, 0, 5])
            conf = rnd.choice([0.92, 0.88, 0.5, 0.33, 0.77, 0.123456789, 0.65, 0.1, 0.9999, None])
            rows.append([rel, s, e, sci, com, conf])
        rows += prev[:3]  # a few rows repeated from the previous batch
        prev = rows
        lines = ['"rel","start_s","end_s","scientific_name","common_name","confidence"']
        lines += [",".join(q(x) for x in r) for r in rows]
        (out / f"batch_{b + 1:03d}.csv").write_text("\n".join(lines) + "\n", encoding="utf-8")
    (out / "notes.txt").write_text("not a batch", encoding="utf-8")


def build(name: str, base: Path):
    make_example(base)
    if name == "no_batches":
        (base / "data" / "detections" / "run01").mkdir(parents=True, exist_ok=True)
        return
    write_batches(base, 2 if name == "many" else 1, many=(name == "many"))
    meta = base / "metadata"
    if name == "default":
        set_processing(base, min_confidence=0.5, merge_gap_s=0)
    elif name == "many":
        set_processing(base, min_confidence=0.4, merge_gap_s=1.5, drop_outside_deployment="true")
    elif name == "lists":
        set_processing(base, min_confidence=0.3,
                       species_whitelist='["Psittacula longicauda", "red-vented bulbul", "Pycnonotus cafer_Red-vented Bulbul"]',
                       species_blacklist='["Corvus macrorhynchos"]', date_range='["2026-04-05", "2026-04-05"]')
    elif name == "thresholds":
        (meta / "thr.csv").write_text("scientific_name,threshold\nPsittacula longicauda,0.9\nOtus bakkamoena,0.2\n", encoding="utf-8")
        set_processing(base, min_confidence=0.6, species_thresholds_file='"metadata/thr.csv"')
    elif name == "seasons":
        (meta / "seasons.csv").write_text(
            "scientific_name,month_start,month_end\nPsittacula longicauda,4,4\nOtus bakkamoena,11,2\nPycnonotus cafer,5,9\n", encoding="utf-8")
        set_processing(base, min_confidence=0.2, species_season_file='"metadata/seasons.csv"')
    elif name == "outside_kept":
        set_processing(base, min_confidence=0.2, drop_outside_deployment="false", max_overrun_s=10, merge_gap_s=2)
    elif name == "nothing_left":
        set_processing(base, min_confidence=0.999999)
    elif name == "bad_thresholds":
        (meta / "thr.csv").write_text("species,thr\nx,0.1\n", encoding="utf-8")
        set_processing(base, species_thresholds_file='"metadata/thr.csv"')
    elif name == "missing_file":
        set_processing(base, species_season_file='"metadata/nope.csv"')
    elif name == "bad_dates":
        set_processing(base, date_range='["April", "May"]')


def read_text(path: Path, root: Path) -> str:
    return mask(path.read_text(encoding="utf-8"), root)


def first_diff(da, db):
    la, lb = da.splitlines(), db.splitlines()
    k = next((i for i, (x, y) in enumerate(zip(la, lb)) if x != y), min(len(la), len(lb)))
    return k + 1, la[k] if k < len(la) else "-", lb[k] if k < len(lb) else "-"


def compare(name):
    base = WORK / f"proc_base_{name}"
    if base.exists():
        shutil.rmtree(base)
    build(name, base)
    roots = {}
    for eng in ("r", "rust"):
        root = WORK / f"proc_{name}_{eng}"
        if root.exists():
            shutil.rmtree(root)
        shutil.copytree(base, root)
        cfg = root / "config" / "config.yml"
        cfg.write_text(re.sub(r'(?m)^(\s*project_root:\s*)"[^"]*"', lambda m: f'{m.group(1)}"{root.as_posix()}"',
                              cfg.read_text(encoding="utf-8"), count=1), encoding="utf-8")
        roots[eng] = root
        jf = WORK / "proc_scan.json"
        jf.write_text(json.dumps({"job": "scan", "project": str(root)}), encoding="utf-8")
        run("r", jf)
    problems = []
    for i, step in enumerate(["process", "process_results", "process"]):
        res = {}
        for eng in (["r"] if R_ONLY else ["r", "rust"]):
            jf = WORK / f"proc_job_{eng}.json"
            jf.write_text(json.dumps({"job": step, "project": str(roots[eng])}), encoding="utf-8")
            code, ev, err = run(eng, jf)
            events = norm_events(ev, roots[eng])
            for e in events:
                if e["type"] == "processed":
                    e.pop("updated", None)
            res[eng] = {"events": events, "code": code}
        label = f"#{i + 1} {step}"
        if R_ONLY:
            print(f"--- {name} {label}: exit {res['r']['code']}")
            for e in res["r"]["events"]:
                print("    " + json.dumps(e)[:400])
            continue
        r, s = res["r"], res["rust"]
        if r["code"] != s["code"]:
            problems.append(f"{label}: exit {r['code']} / {s['code']}")
        if len(r["events"]) != len(s["events"]):
            problems.append(f"{label}: {len(r['events'])} / {len(s['events'])} events")
            problems += [f"   R:    {json.dumps(e)[:220]}" for e in r["events"]]
            problems += [f"   Rust: {json.dumps(e)[:220]}" for e in s["events"]]
        else:
            for k, (a, b) in enumerate(zip(r["events"], s["events"])):
                for d in diff_json(a, b, f"{a['type']}."):
                    problems.append(f"{label} event {k + 1}: {d}")
    if R_ONLY:
        return 0
    rr, rs = roots["r"], roots["rust"]
    fa, fb = files_under(rr / "data" / "detections"), files_under(rs / "data" / "detections")
    for k, v in files_under(rr / "logs").items():
        if k.startswith(("03_", "04_")):
            fa["logs/" + k] = v
    for k, v in files_under(rs / "logs").items():
        if k.startswith(("03_", "04_")):
            fb["logs/" + k] = v
    if set(fa) != set(fb):
        problems.append(f"files: only R {sorted(set(fa) - set(fb))}; only Rust {sorted(set(fb) - set(fa))}")
    same = 0
    for rel in sorted(set(fa) & set(fb)):
        if rel.endswith(".log"):
            da, db = read_text(fa[rel], rr), read_text(fb[rel], rs)
        else:
            da, db = fa[rel].read_bytes().decode("utf-8", "replace"), fb[rel].read_bytes().decode("utf-8", "replace")
        if da == db:
            same += 1
        else:
            k, x, y = first_diff(da, db)
            problems.append(f"{rel} line {k}:\n         R:    {x}\n         Rust: {y}")
    print(f"{'ok  ' if not problems else 'DIFF'} {name}: {same} files identical")
    for p in problems[:30]:
        print("       " + p)
    return len(problems)


def main():
    WORK.mkdir(parents=True, exist_ok=True)
    names = ["default", "many", "lists", "thresholds", "seasons", "outside_kept", "nothing_left", "no_batches",
             "bad_thresholds", "missing_file", "bad_dates"]
    bad = sum(compare(n) for n in names if not ONLY or n == ONLY)
    print(f"\n{bad} difference(s)")


if __name__ == "__main__":
    main()
