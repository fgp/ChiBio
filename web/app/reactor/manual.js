// Manual tab: outputs (stirring, pumps, LEDs) and measurements
// (H1, H1a, H2, H3, G1-G3, G5). No heater, UV or laser controls (decided).

import { html, useState, useEffect } from '../lib.js';
import { api, put, post, describe, BASE } from '../api.js';
import { Action, Badge, Card, KV, toast } from '../ui.js';
import { val } from '../store.js';
import { num } from '../format.js';

const MAX_RUN_S = 30;
const LEDS = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'];

const vpath = (id, name) => `/reactors/${encodeURIComponent(id)}/variables/${name}`;
export const setVar = (id, name, value) => put(vpath(id, name), { value });
const release = (id, ns) => post(`/reactors/${encodeURIComponent(id)}/release/${ns}`);

// --- timed pump runs (client-side timers) -------------------------------------
// The API only has `pumpN.rate`; a timed run sets the rate and sets it back
// to 0 after N seconds. Runs are stopped when the tab is left, and a pending
// stop is sent when the page is closed.

const runs = new Map(); // `${id}/${ns}` → {timer, until}
const listeners = new Set();
const notify = () => listeners.forEach((f) => f());

async function stopRun(id, ns) {
  const k = `${id}/${ns}`;
  const run = runs.get(k);
  if (run) { clearTimeout(run.timer); runs.delete(k); notify(); }
  await setVar(id, `${ns}.rate`, 0);
}

async function startRun(id, ns, rate, seconds) {
  seconds = Math.min(MAX_RUN_S, Math.max(1, Number(seconds) || 0));
  const k = `${id}/${ns}`;
  if (runs.has(k)) clearTimeout(runs.get(k).timer);
  await setVar(id, `${ns}.rate`, rate);
  const timer = setTimeout(() => stopRun(id, ns).catch((e) => toast(`Stopping ${ns} failed: ${describe(e)}`, 'error')), seconds * 1000);
  runs.set(k, { timer, until: performance.now() + seconds * 1000 });
  notify();
}

function stopRunsOf(id) {
  for (const k of [...runs.keys()]) {
    if (k.startsWith(id + '/')) stopRun(id, k.slice(id.length + 1)).catch(() => {});
  }
}

window.addEventListener('pagehide', () => {
  for (const k of runs.keys()) {
    const [id, ns] = k.split('/');
    try {
      fetch(BASE + vpath(id, `${ns}.rate`), {
        method: 'PUT', keepalive: true,
        headers: { 'content-type': 'application/json' }, body: JSON.stringify({ value: 0 }),
      });
    } catch { /* best effort */ }
  }
});

function useRuns() {
  const [, set] = useState(0);
  useEffect(() => {
    const f = () => set((x) => x + 1);
    listeners.add(f);
    return () => listeners.delete(f);
  }, []);
}

// --- helpers ------------------------------------------------------------------

const owner = (r, name) => r.vars?.[name]?.meta?.owner ?? 'none';
const scriptOf = (o) => (o.startsWith('script:') ? o.slice(7) : null);

function Owner({ o }) {
  const s = scriptOf(o);
  if (s) return html`<${Badge} tone="info">controlled by ${s}<//>`;
  if (o === 'manual') return html`<${Badge} tone="warn">manual<//>`;
  return html`<${Badge} tone="off">free<//>`;
}

function ReleaseButton({ r, ns, o }) {
  if (o !== 'manual') return null;
  return html`<${Action} small run=${() => release(r.id, ns)} title="Give it back (safe state)">Release<//>`;
}

/** A slider that writes when released. */
function Slider({ r, name, min = 0, max = 1, step = 0.01, disabled }) {
  const v = val(r, name);
  const [drag, setDrag] = useState(null);
  const shown = drag ?? v ?? 0;
  const commit = async (x) => {
    try { await setVar(r.id, name, x); } catch (e) { toast(describe(e), 'error'); } finally { setDrag(null); }
  };
  return html`<input type="range" class="rp-slider" min=${min} max=${max} step=${step} value=${shown} disabled=${disabled}
    onInput=${(e) => setDrag(+e.target.value)} onChange=${(e) => commit(+e.target.value)} />`;
}

// --- stirring ------------------------------------------------------------------

function Stirring({ r }) {
  const name = 'stir.level';
  const o = owner(r, name);
  const locked = scriptOf(o) !== null;
  const v = val(r, name);
  const set = (x) => () => setVar(r.id, name, x);
  return html`<div class="rp-out">
    <div class="rp-out-head"><strong>Stirring</strong> <${Owner} o=${o} /> <span class="rp-val">${num(v, 2)}</span>
      <${ReleaseButton} r=${r} ns="stir" o=${o} /></div>
    <div class="row">
      <${Action} kind=${v > 0 ? '' : 'primary'} disabled=${locked} run=${set(0)}>Off<//>
      <${Action} kind=${v === 0.5 ? 'primary' : ''} disabled=${locked} run=${set(0.5)}>On (0.5)<//>
    </div>
    ${html`<details class="rp-adv"><summary>Other level</summary>
      <${Slider} r=${r} name=${name} disabled=${locked} step=${0.05} />
      <div class="muted">Normal use is 0.5; the stirrer spins up first.</div></details>`}
    ${locked && html`<div class="muted">Controlled by ${scriptOf(o)}: release it there first.</div>`}
  </div>`;
}

// --- pumps ---------------------------------------------------------------------

function Pump({ r, n, label }) {
  useRuns();
  const ns = `pump${n}`;
  const name = `${ns}.rate`;
  const o = owner(r, name);
  const locked = scriptOf(o) !== null;
  const v = val(r, name);
  const [secs, setSecs] = useState(5);
  const run = runs.get(`${r.id}/${ns}`);
  const left = run ? Math.max(0, Math.ceil((run.until - performance.now()) / 1000)) : 0;
  const dir = v > 0 ? 'forward' : v < 0 ? 'reverse' : 'stopped';
  const period = val(r, `${ns}.period`);
  return html`<div class="rp-out">
    <div class="rp-out-head"><strong>${label || `Pump ${n}`}</strong> <${Owner} o=${o} />
      <span class="rp-val">${num(v, 2)} (${dir})</span>${run && html` <${Badge} tone="warn">running, ${left} s left<//>`}
      <${ReleaseButton} r=${r} ns=${ns} o=${o} /></div>
    <div class="row">
      <label class="rp-secs">Run for <input type="number" min="1" max=${MAX_RUN_S} step="1" value=${secs}
        onInput=${(e) => setSecs(Math.min(MAX_RUN_S, +e.target.value))} /> s</label>
      <${Action} disabled=${locked} run=${() => startRun(r.id, ns, 1, secs)}>Forward<//>
      <${Action} disabled=${locked} run=${() => startRun(r.id, ns, -1, secs)}>Reverse<//>
      <${Action} kind="danger" run=${() => stopRun(r.id, ns)}>Stop<//>
    </div>
    <details class="rp-adv"><summary>Continuous rate</summary>
      <${Slider} r=${r} name=${name} min=${-1} max=${1} step=${0.05} disabled=${locked} />
      <div class="muted">Below ±1 the pump is pulsed: it runs |rate| × period${period ? ` (${num(period, 0)} s)` : ''} of each period. Use Stop to end it.</div>
    </details>
  </div>`;
}

// --- LEDs ----------------------------------------------------------------------

function Led({ r, id, label }) {
  const name = `${id}.level`;
  if (!r.vars[name]) return null;
  const o = owner(r, name);
  const locked = scriptOf(o) !== null;
  const v = val(r, name);
  return html`<div class="rp-led">
    <div class="rp-out-head"><strong>${label}</strong> <span class="rp-val">${num(v, 2)}</span><${Owner} o=${o} />
      <${ReleaseButton} r=${r} ns=${id} o=${o} /></div>
    <${Slider} r=${r} name=${name} disabled=${locked} />
  </div>`;
}

// --- all off -------------------------------------------------------------------

function manualNamespaces(r) {
  const set = new Set();
  for (const [name, v] of Object.entries(r.vars || {})) {
    if (v.meta.kind === 'raw' && v.meta.owner === 'manual') set.add(name.split('.')[0]);
  }
  return [...set];
}

function AllOff({ r }) {
  const ns = manualNamespaces(r);
  return html`<${Action} kind="danger" disabled=${!ns.length} title="Release everything controlled manually"
    run=${async () => {
      for (const k of [...runs.keys()]) if (k.startsWith(r.id + '/')) { clearTimeout(runs.get(k).timer); runs.delete(k); }
      notify();
      const failed = [];
      for (const n of ns) { try { await release(r.id, n); } catch (e) { failed.push(`${n}: ${describe(e)}`); } }
      if (failed.length) throw new Error(failed.join('; '));
    }} done="All manual outputs released">All off${ns.length ? ` (${ns.length})` : ''}<//>`;
}

// --- measurements ----------------------------------------------------------------

const BANDS = ['nm410', 'nm440', 'nm470', 'nm510', 'nm550', 'nm583', 'nm620', 'nm670', 'CLEAR'];
const FP_BANDS = [...BANDS, 'OFF'];

const measure = (id, body) => api('POST', `/reactors/${encodeURIComponent(id)}/measure`, body);

function Result({ children }) { return html`<div class="rp-result">${children}</div>`; }

function Temperatures({ r }) {
  const [res, setRes] = useState(null);
  const t = res?.temperatures;
  return html`<div class="rp-meas">
    <${Action} run=${async () => setRes(await measure(r.id, { kind: 'temperatures' }))}>Temperatures<//>
    ${t && html`<${Result}><${KV} rows=${[['IR (culture)', `${num(t.ir)} °C${t.ir_glitch ? ' (glitch filtered)' : ''}`], ['Internal', `${num(t.internal)} °C`], ['External', `${num(t.external)} °C`]]} /><//>`}
  </div>`;
}

function Od({ r }) {
  const [res, setRes] = useState(null);
  return html`<div class="rp-meas">
    <${Action} run=${async () => setRes(await measure(r.id, { kind: 'od', n: 4 }))}>Measure OD (4 readings)<//>
    ${res && html`<${Result}><${KV} rows=${[['OD', num(res.od, 4)], ['Raw', num(res.raw, 1)]]} /><//>`}
  </div>`;
}

function Spectrum({ r }) {
  const [gain, setGain] = useState(1);
  const [steps, setSteps] = useState(255);
  const [res, setRes] = useState(null);
  const s = res?.spectrum;
  const max = s ? Math.max(1, ...s.readings.map((x) => x.counts)) : 1;
  return html`<div class="rp-meas">
    <div class="row">
      <label class="rp-secs">Gain <select value=${gain} onChange=${(e) => setGain(+e.target.value)}>
        ${[...Array(11).keys()].map((g) => html`<option value=${g}>${g}</option>`)}</select></label>
      <label class="rp-secs">Steps <input type="number" min="0" max="255" value=${steps} onInput=${(e) => setSteps(Math.min(255, Math.max(0, +e.target.value || 0)))} /></label>
      <${Action} run=${async () => setRes(await measure(r.id, { kind: 'spectrum', request: { bands: BANDS, gain, steps } }))}>Measure spectrum<//>
    </div>
    ${s && html`<${Result}>
      ${s.saturated && html`<${Badge} tone="warn">saturated: lower the gain<//>`}
      <div class="rp-bars">${s.readings.map((x) => html`<div class="rp-bar" title=${`${x.band}: ${x.counts}`}>
        <div class="rp-bar-fill" style=${{ height: `${(100 * x.counts) / max}%` }}></div>
        <div class="rp-bar-n">${x.counts}</div><div class="rp-bar-l">${x.band.replace('nm', '')}</div></div>`)}</div>
      <div class="muted">Counts at gain ${s.gain}, ${s.steps} steps, no illumination.</div><//>`}
  </div>`;
}

function Fp({ r }) {
  const [led, setLed] = useState('LEDD');
  const [base, setBase] = useState('nm510');
  const [e1, setE1] = useState('nm550');
  const [e2, setE2] = useState('OFF');
  const [gain, setGain] = useState(1);
  const [res, setRes] = useState(null);
  const sel = (v, set, opts) => html`<select value=${v} onChange=${(e) => set(e.target.value)}>${opts.map((o) => html`<option value=${o}>${o}</option>`)}</select>`;
  return html`<div class="rp-meas">
    <div class="row">
      <label class="rp-secs">LED ${sel(led, setLed, LEDS.map((l) => 'LED' + l.toUpperCase()))}</label>
      <label class="rp-secs">Base ${sel(base, setBase, BANDS)}</label>
      <label class="rp-secs">Emission 1 ${sel(e1, setE1, FP_BANDS)}</label>
      <label class="rp-secs">Emission 2 ${sel(e2, setE2, FP_BANDS)}</label>
      <label class="rp-secs">Gain <select value=${gain} onChange=${(e) => setGain(+e.target.value)}>
        ${[...Array(11).keys()].map((g) => html`<option value=${g}>${g}</option>`)}</select></label>
      <${Action} run=${async () => setRes(await measure(r.id, { kind: 'fp', led, bands: [base, e1, e2].filter((b) => b !== 'OFF'), gain }))}>Measure FP<//>
    </div>
    <div class="muted">Switches the LED on briefly (level 0.1).</div>
    ${res && html`<${Result}><${KV} rows=${[['Base counts', num(res.base, 1)], ...res.emit.map((x, i) => [`Emission ${i + 1} / base`, num(x, 4)])]} /><//>`}
  </div>`;
}

// --- tab ---------------------------------------------------------------------------

export function Manual({ r }) {
  useEffect(() => () => stopRunsOf(r.id), [r.id]);
  if (!r.status) return html`<p class="muted">The reactor does not respond: controls are unavailable.</p>`;
  const ledV = r.vars['led_v.level'];
  return html`
    <div class="rp-manual-top row">
      <p class="muted rp-note">Outputs written here are owned by "manual" until released. Outputs controlled by a controller are locked.</p>
      <${AllOff} r=${r} />
    </div>
    <${Card} title="Filling and cleaning" class="rp-prominent">
      <div class="rp-fill">
        <${Stirring} r=${r} />
        <${Pump} r=${r} n=${1} label="Pump 1 (feed)" />
        <${Pump} r=${r} n=${2} label="Pump 2 (waste)" />
      </div>
    <//>
    <div class="grid rp-grid">
      <${Card} title="Pumps 3 and 4">
        <${Pump} r=${r} n=${3} /><${Pump} r=${r} n=${4} />
      <//>
      <${Card} title="LEDs">
        <div class="rp-leds">
          ${ledV && html`<${Led} r=${r} id="led_v" label="White (virtual)" />`}
          ${LEDS.map((l) => html`<${Led} key=${l} r=${r} id=${'led_' + l} label=${'LED ' + l.toUpperCase()} />`)}
        </div>
      <//>
    </div>
    <${Card} title="Measurements">
      <h4>Temperatures</h4><${Temperatures} r=${r} />
      <h4>Optical density</h4><${Od} r=${r} />
      <h4>Spectrum</h4><${Spectrum} r=${r} />
      <h4>Fluorescence (FP)</h4><${Fp} r=${r} />
    <//>`;
}
