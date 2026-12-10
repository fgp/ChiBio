// Manual tab: outputs (stirring, pumps, LEDs) and measurements
// (H1, H1a, H2, H3, G1-G3, G5). No heater, UV or laser controls (decided).

import { html, useState } from '../lib.js';
import { api, put, post, describe } from '../api.js';
import { Action, Badge, Card, KV, toast } from '../ui.js';
import { val, manualSession, manualHeld } from '../store.js';
import { num } from '../format.js';

const LEDS = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'];

// Raw variables are written through this page's manual session (B8).
const sess = () => {
  const s = manualSession.value;
  if (!s) throw new Error('No manual session: the live connection is not up');
  return s;
};
export const setVar = (id, name, value) =>
  put(`/reactors/${encodeURIComponent(id)}/manual/${name}`, { session: sess(), value });
const release = (id, ns) =>
  post(`/reactors/${encodeURIComponent(id)}/release/${ns}`, { session: sess() });

// --- helpers ------------------------------------------------------------------

const owner = (r, name) => r.vars?.[name]?.meta?.owner ?? 'none';
const scriptOf = (o) => (o.startsWith('script:') ? o.slice(7) : null);
const isMine = (o) => o.startsWith('manual:') && o === `manual:${manualSession.value}`;
const isOther = (o) => o.startsWith('manual:') && !isMine(o);

function Owner({ o }) {
  const s = scriptOf(o);
  if (s) return html`<${Badge} tone="info">controlled by ${s}<//>`;
  if (isMine(o)) return html`<${Badge} tone="warn">manual (this page)<//>`;
  if (isOther(o)) return html`<${Badge} tone="info">manual (another page)<//>`;
  return html`<${Badge} tone="off">free<//>`;
}

function ReleaseButton({ r, ns, o }) {
  if (!isMine(o)) return null;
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
  const locked = scriptOf(o) !== null || !manualSession.value;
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
    ${scriptOf(o) && html`<div class="muted">Controlled by ${scriptOf(o)}: switch it off on the Controllers tab first.</div>`}
  </div>`;
}

// --- pumps ---------------------------------------------------------------------

/** Plain on/off (decided: no timed runs). If this browser goes away, the
 *  backend's manual-session expiry (B8) switches the pump off. */
function Pump({ r, n, label }) {
  const ns = `pump${n}`;
  const name = `${ns}.rate`;
  const o = owner(r, name);
  const locked = scriptOf(o) !== null || !manualSession.value;
  const v = val(r, name);
  const dir = v > 0 ? 'forward' : v < 0 ? 'reverse' : 'stopped';
  const period = val(r, `${ns}.period`);
  const set = (x) => () => setVar(r.id, name, x);
  return html`<div class="rp-out">
    <div class="rp-out-head"><strong>${label || `Pump ${n}`}</strong> <${Owner} o=${o} />
      <span class="rp-val">${num(v, 2)} (${dir})</span>${v !== 0 && v != null && html` <${Badge} tone="warn">running<//>`}
      <${ReleaseButton} r=${r} ns=${ns} o=${o} /></div>
    <div class="row">
      <${Action} kind=${v === 1 ? 'primary' : ''} disabled=${locked} run=${set(1)}>Forward<//>
      <${Action} kind=${v === -1 ? 'primary' : ''} disabled=${locked} run=${set(-1)}>Reverse<//>
      <${Action} kind="danger" disabled=${locked} run=${set(0)}>Stop<//>
    </div>
    <details class="rp-adv"><summary>Continuous rate</summary>
      <${Slider} r=${r} name=${name} min=${-1} max=${1} step=${0.05} disabled=${locked} />
      <div class="muted">Below ±1 the pump is pulsed: it runs |rate| × period${period ? ` (${num(period, 0)} s)` : ''} of each period.</div>
    </details>
  </div>`;
}

// --- LEDs ----------------------------------------------------------------------

function Led({ r, id, label }) {
  const name = `${id}.level`;
  if (!r.vars[name]) return null;
  const o = owner(r, name);
  const locked = scriptOf(o) !== null || !manualSession.value;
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
    if (v.meta.kind === 'raw' && isMine(v.meta.owner)) set.add(name.split('.')[0]);
  }
  for (const n of manualHeld.value[r.id]?.held || []) set.add(n);
  return [...set];
}

function AllOff({ r }) {
  const ns = manualNamespaces(r);
  return html`<${Action} kind="danger" disabled=${!ns.length} title="Release everything controlled manually"
    run=${async () => {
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
    <${Action} run=${async () => setRes(await measure(r.id, { kind: 'od' }))}>Measure OD<//>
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
  if (!r.status) return html`<p class="muted">The reactor does not respond: controls are unavailable.</p>`;
  const ledV = r.vars['led_v.level'];
  const err = manualHeld.value[r.id]?.error;
  return html`
    <div class="rp-manual-top row">
      <p class="muted rp-note">Outputs written here belong to this page until released. Outputs controlled by a controller or by another page are locked.
        The reactor switches them off about 10 s after this page is closed or loses its connection.</p>
      <${AllOff} r=${r} />
    </div>
    ${!manualSession.value && html`<p class="muted">No live connection yet: manual controls are disabled.</p>`}
    ${err && html`<p class="muted">Manual session: ${typeof err === 'string' ? err : describe(err)}</p>`}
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
