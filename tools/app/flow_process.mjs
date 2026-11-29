// Click through the Process screen of the running app: no results yet, clean, the
// funnel and species, clean again, then a broken rule and its failure message.
//   node tools/app/flow_process.mjs <scratch folder> <scanned project with detection batches>
// The project (e.g. one made by tools/compare/process.py) is copied to <scratch>/process_project
// and its old cleaning output removed.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const [scratch, source] = process.argv.slice(2);
const cdp = (cmd, arg) => execFileSync('node', ['tools/app/cdp.mjs', cmd, arg], { encoding: 'utf8' }).trim();
const js = (code) => cdp('eval', code);
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const text = () => cdp('text');
const click = (label, selector = 'button') =>
  js(`(() => { const b = [...document.querySelectorAll(${JSON.stringify(selector)})].find(b => b.innerText.trim().includes(${JSON.stringify(label)})); if (!b) return 'no button ' + ${JSON.stringify(label)}; if (b.disabled) return 'disabled ' + ${JSON.stringify(label)}; b.click(); return 'clicked'; })()`);
const until = async (pred, what, ms = 60000, every = 300) => {
  const t0 = Date.now();
  while (Date.now() - t0 < ms) {
    const t = text();
    if (pred(t)) return t;
    await wait(every);
  }
  throw new Error('timed out waiting for ' + what + '\n' + text().slice(0, 900));
};
const results = [];
const check = (name, ok, detail = '') => {
  results.push(ok);
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ': ' + detail : ''}`);
};

// ---- a copy of the project, pinned to itself, without earlier cleaning output
const root = path.join(scratch, 'process_project').replace(/\\/g, '/');
fs.rmSync(root, { recursive: true, force: true });
fs.cpSync(source, root, { recursive: true });
const cfgPath = `${root}/config/config.yml`;
const cfg = fs.readFileSync(cfgPath, 'utf8').replace(/^(\s*project_root:\s*)"[^"]*"/m, `$1"${root}"`);
fs.writeFileSync(cfgPath, cfg);
// the recording table names the files by their full path: point it at the copy
const masterPath = `${root}/metadata/audio_master.csv`;
fs.writeFileSync(masterPath, fs.readFileSync(masterPath, 'utf8').split(source.split(String.fromCharCode(92)).join('/')).join(root));
fs.rmSync(`${root}/data/detections/run01/processed`, { recursive: true, force: true });
fs.rmSync(`${root}/data/detections/run01/detections.csv`, { force: true });

// ---- open it, go to Process
js(`localStorage.setItem('pamflow-project-folder', ${JSON.stringify(root)}); location.reload()`);
await wait(4000);
click('Process', 'button.step');
let t = await until((t) => /Step 6 · Process/.test(t) && /Not cleaned yet/.test(t) && /Minimum confidence/.test(t), 'the Process screen');
check('screen opens with no results', /Not cleaned yet/.test(t));
check('rules from config.yml', /Minimum confidence\n0\.4/.test(t) && /Join windows closer than\n1\.5 s/.test(t), t.match(/Minimum confidence\n[^\n]*/)?.[0]);

// ---- clean
console.log(click('Clean detections'));
t = await until((t) => /events kept/.test(t), 'the results');
const steps = fs.readFileSync(`${root}/data/detections/run01/processed/processing_steps.csv`, 'utf8').trim().split(/\r?\n/).slice(1).map((l) => l.split(','));
const clean = fs.readFileSync(`${root}/data/detections/run01/processed/detections_clean.csv`, 'utf8').trim().split(/\r?\n/).length - 1;
const raw = Number(steps[0][1]);
const removed = steps.filter((s) => !s[0].startsWith('merged')).reduce((a, s) => a + Number(s[2]), 0);
console.log(t.split('\n').filter((l) => l.trim()).slice(-40).join(' | ').slice(0, 900));
check('raw count', new RegExp(`\\n${raw}\\nraw detections`).test(t), `${raw}`);
check('removed count', new RegExp(`\\n${removed}\\nremoved by rules`).test(t), `${removed}`);
check('events count', new RegExp(`\\n${clean}\\nevents kept`).test(t), `${clean}`);
check('funnel uses plain rule names', /Invalid confidence or time/.test(t) && /Joined into events/.test(t));
check('rules that removed nothing listed', /Removed nothing:\s*Outside deployment dates/.test(t));
check('species listed', /Most detected species/.test(t) && /Long-tailed Parakeet|Collared Scops Owl|Red-vented Bulbul/.test(t));
check('button now says Clean again', /Clean again/.test(t) && /Last cleaned \d{4}-\d\d-\d\d \d\d:\d\d/.test(t));

// ---- clean again
console.log(click('Clean again'));
t = await until((t) => /events kept/.test(t) && /Clean again/.test(t), 'the second run');
check('clean again works', new RegExp(`\\n${clean}\\nevents kept`).test(t));

// ---- a rule that cannot be read: the failure is shown, the old results stay
fs.writeFileSync(cfgPath, fs.readFileSync(cfgPath, 'utf8') + '  species_season_file: "metadata/nope.csv"\n');
console.log(click('Clean again'));
t = await until((t) => /failed/.test(t), 'the failure');
check('failure message', /Cleaning the detections failed; pamflow said: File not found: .*nope\.csv/.test(t), t.match(/Cleaning the detections failed[^\n]*/)?.[0]);
check('log tail shown', /stage FAILED/.test(t));
fs.writeFileSync(cfgPath, cfg);

console.log(results.every(Boolean) ? '\nall ok' : '\nSOME CHECKS FAILED');
