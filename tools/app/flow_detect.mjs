// Click through the Detect screen of the running app: test on 5 files, then all files
// with Stop part way and Continue.
//   node tools/app/flow_detect.mjs <scratch folder> <unscanned project>
// The project (e.g. det_base_one_worker made by tools/compare/detect.py) is copied to
// <scratch>/detect_project; the engine scans it first.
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
const until = async (pred, what, ms = 120000, every = 300) => {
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

const root = path.join(scratch, 'detect_project').replace(/\\/g, '/');
fs.rmSync(root, { recursive: true, force: true });
fs.cpSync(source, root, { recursive: true });
const runDir = `${root}/data/detections/run01`;
const lines = (f) => (fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split(/\r?\n/).filter(Boolean) : []);

// ---- open it, go to Detect
js(`localStorage.setItem('pamflow-project-folder', ${JSON.stringify(root)}); location.reload()`);
await wait(4000);
click('Detect', 'button.step');
let t = await until((t) => /Step 5 · Detect/.test(t) && /Run settings/.test(t), 'the Detect screen');
check('screen opens', /Listening for calls/.test(t));
check('test on 5 offered', /Test on 5/.test(t) && /All files/.test(t));
check('no model warning', !/Model not found/.test(t));

// ---- test on 5 files (the engine scans first)
console.log(click('Start detection'));
t = await until((t) => /\nFinished\n/.test(t) || /Stopped with a problem/.test(t), 'the test run');
check('test run finished', /\nFinished\n/.test(t), t.match(/Stopped with a problem[^\n]*\n[^\n]*/)?.[0]);
const tested = lines(`${runDir}/done.txt`).length;
check('5 files done', tested === 5, `${tested}`);
const det = js(`[...document.querySelectorAll('.tile')].map(x => x.innerText.replace(/\\s+/g, ' ')).join(' | ')`);
console.log('tiles:', det);
check('detections counted', /^[1-9]\d* detections/.test(det), det);
check('rows show detections', /\d+ detections|no detections/.test(t));
const rows = js(`[...document.querySelectorAll('ul.rows li')].length`);
check('each file listed once', rows === '5', rows);

// ---- all files: Stop after the first batch, then Continue
await wait(500);
js(`(() => { const b = [...document.querySelectorAll('.pill, button')].find(b => b.innerText.trim() === 'All files'); b && b.click(); })()`);
await wait(300);
// as in the old app, "Continue" is offered after a stopped run (the test run finished)
const label = js(`[...document.querySelectorAll('button.btn.primary.lg')].map(b => b.innerText.trim()).join('|')`);
console.log('button after the test run:', label);
console.log(click(label.replace('▶ ', '')));
t = await until((t) => /batch 1 of/.test(t) || /\nFinished\n/.test(t), 'the first batch', 120000, 150);
let stopped = false;
if (!/\nFinished\n/.test(t)) {
  console.log(click('Stop'));
  t = await until((t) => /Stopped/.test(t) || /\nFinished\n/.test(t), 'the run to stop', 60000);
  stopped = /Stopped/.test(t);
}
const atStop = lines(`${runDir}/done.txt`).length;
console.log(`done at stop: ${atStop}${stopped ? '' : ' (finished before Stop)'}`);
if (stopped) {
  await wait(1500);
  const again = js(`[...document.querySelectorAll('button.btn.primary.lg')].map(b => b.innerText.trim()).join('|')`);
  check('button offers to continue after Stop', /Continue/.test(again), again);
  console.log(click('Continue'));
  t = await until((t) => /\nFinished\n/.test(t), 'the run to finish', 300000);
}
await wait(1000);
const master = lines(`${root}/metadata/audio_master.csv`);
const qc = master[0].split(',').indexOf('qc_pass');
const passed = master.slice(1).filter((l) => l.split(',')[qc] === 'TRUE').length;
const done = lines(`${runDir}/done.txt`);
check(`every file that passed the scan is done (${passed})`, new Set(done).size === passed && done.length === passed, `${done.length} lines`);
const batches = fs.readdirSync(`${runDir}/batches`).filter((f) => f.endsWith('.csv'));
check('batch files written, no .part left', batches.length > 0 && !fs.readdirSync(`${runDir}/batches`).some((f) => f.endsWith('.part')));
console.log(text().split('\n').filter((l) => l.trim()).slice(-16).join(' | ').slice(0, 600));
console.log(results.every(Boolean) ? '\nall ok' : '\nSOME CHECKS FAILED');
