// Calibration tab: OD calibration (K1-K3, K4a), Start cycle (K4b).
// The calibration is the script `od_calibration` (UI-BACKEND.md B2): this tab
// only sets its options, activates / deactivates it and shows its exports.

import { html, useState, useEffect } from '../lib.js';
import { get, post, put, describe } from '../api.js';
import { Action, Badge, Banner, Card, KV, Metric, openDialog, toast } from '../ui.js';
import { val } from '../store.js';
import { num, dateTime, words } from '../format.js';
import { script, isActive } from '../phase.js';
import { href } from '../main.js';

const rid = (r) => encodeURIComponent(r.id);
const activate = (r, name) => post(`/reactors/${rid(r)}/scripts/${name}/activate`);
const deactivate = (r, name) => post(`/reactors/${rid(r)}/scripts/${name}/deactivate`);
const setVar = (r, name, value) => put(`/reactors/${rid(r)}/variables/${name}`, { value });

/** Thermostat on = script active and `thermostat.enabled`. */
function thermostatOn(r) {
  const s = script(r, 'thermostat');
  return !!s && isActive(s) && val(r, 'thermostat.enabled') !== false;
}

/** A dialog with a message and several choices: [{label, value, kind}]; resolves with the value. */
function choose(title, text, choices) {
  return openDialog(title, (close) => html`
    <p>${text}</p>
    <div class="actions">
      <button class="btn" onClick=${() => close(undefined)}>Cancel</button>
      ${choices.map((c) => html`<button class="btn ${c.kind || ''}" onClick=${() => close(c.value)}>${c.label}</button>`)}
    </div>`);
}

/** Switches the thermostat on if it is off, asking first. Returns false if the user cancelled. */
async function ensureThermostat(r, what) {
  if (thermostatOn(r)) return true;
  if (!script(r, 'thermostat')) return true; // no thermostat attached: nothing to offer
  const target = val(r, 'thermostat.target');
  const c = await choose('The thermostat is off',
    `${what} The medium should be at the culture temperature (${num(target, 1)} °C target). Switch the thermostat on?`,
    [{ label: 'Continue without', value: 'skip' }, { label: 'Switch it on', value: 'on', kind: 'primary' }]);
  if (c === undefined) return false;
  if (c === 'on') {
    await activate(r, 'thermostat');
    if (val(r, 'thermostat.enabled') === false) await setVar(r, 'thermostat.enabled', true);
  }
  return true;
}

// --- last calibration result ------------------------------------------------------

/** The most recent `od_calibration` result record (a sample record with od_calibration.zero / raw / true_od): {zero, raw, true_od, t_wall}. */
function resultOf(rec) {
  if (!rec || rec.source !== 'od_calibration') return null;
  const d = rec.values;
  if (typeof d?.['od_calibration.zero'] !== 'number') return null;
  return { zero: d['od_calibration.zero'], raw: d['od_calibration.raw'], true_od: d['od_calibration.true_od'], t_wall: rec.t_wall };
}

function useLastResult(r, calibrated) {
  const [res, setRes] = useState(null);
  const live = [...(r.records || [])].reverse().map(resultOf).find(Boolean);
  useEffect(() => {
    let dead = false;
    if (!calibrated) { setRes(null); return; }
    get(`/reactors/${rid(r)}/records?before_seq=0&limit=500&sources=od_calibration&kinds=sample`)
      .then((d) => { if (!dead) setRes((d.records || []).map(resultOf).find(Boolean) || null); })
      .catch(() => {});
    return () => { dead = true; };
  }, [r.id, calibrated, live?.t_wall]);
  return live || res;
}

// --- options ----------------------------------------------------------------------

const OPTIONS = [
  ['od_calibration.true_od', 'True OD of the medium', '', 'Fill the vial with a medium of known OD; 0 for a blank.'],
  ['od_calibration.rel_tol', 'Tolerance', 'rel', 'Relative tolerance of the settling test (standard error and drift).'],
  ['od_calibration.n_min', 'Readings that must agree', 'int', 'Size of the window of readings.'],
  ['od_calibration.interval_s', 'Interval', 's', 'Time between two measurements.'],
  ['thermostat.thermalized_tol', 'Temperature tolerance', '°C', 'How close the culture must be to the target.'],
  ['thermostat.thermalized_hold_s', 'Temperature hold time', 's', 'How long the temperature must stay within the tolerance.'],
];

function OptionField({ r, name, label, hint }) {
  const v = vars(r, name);
  const meta = v?.meta || {};
  const [text, setText] = useState(null);
  if (!v) return null;
  const shown = text ?? String(v.value);
  const save = async () => {
    if (text === null) return;
    const n = Number(text);
    setText(null);
    if (text.trim() === '' || Number.isNaN(n) || n === v.value) return;
    try { await setVar(r, name, n); } catch (e) { toast(describe(e), 'error'); }
  };
  const range = [meta.min, meta.max].some((x) => x != null)
    ? `${meta.min ?? ''} … ${meta.max ?? ''}` : '';
  return html`<label class="field cal-field" title=${meta.description || hint}>
    <span>${label}${meta.unit && meta.unit !== 'OD' ? ` (${meta.unit})` : ''}</span>
    <input type="number" step="any" min=${meta.min} max=${meta.max} value=${shown} 
      onInput=${(e) => setText(e.target.value)} onBlur=${save}
      onKeyDown=${(e) => e.key === 'Enter' && e.target.blur()} />
    <small class="muted">${hint}${range && ` (${range})`}</small>
  </label>`;
}

const vars = (r, name) => r.vars?.[name];

function Options({ r, locked }) {
  return html`<${Card} title="Settings">
    ${locked && html`<p class="muted">The calibration is running; it reads these settings as it goes, so changes apply at once.</p>`}
    <div class="cal-fields">
      ${OPTIONS.map(([name, label, , hint]) => html`<${OptionField} key=${name} r=${r} name=${name} label=${label} hint=${hint} />`)}
    </div>
  <//>`;
}

// --- state ------------------------------------------------------------------------

function Result({ r, res }) {
  const calibrated = val(r, 'od_calibration.calibrated') === true;
  if (!calibrated) {
    return html`<${Card} title="Calibration of this experiment">
      <p><${Badge} tone="warn">Not calibrated<//> The cycle cannot be started before the OD is calibrated.</p>
    <//>`;
  }
  const zero = val(r, 'od_calibration.zero');
  return html`<${Card} title="Calibration of this experiment">
    <p><${Badge} tone="ok">Calibrated<//></p>
    <${KV} rows=${[
      ['Zero (raw reading of the blank)', num(zero, 1)],
      res && ['Calibrated against', `OD ${num(res.true_od, 3)}`],
      res && ['Raw reading then', num(res.raw, 1)],
      res && ['When', dateTime(res.t_wall)],
    ]} />
  <//>`;
}

function Progress({ r }) {
  const status = val(r, 'od_calibration.status');
  const n = val(r, 'od_calibration.n_min');
  const readings = val(r, 'od_calibration.readings');
  const therm = val(r, 'thermostat.thermalized');
  const ir = val(r, 'temp.ir');
  const target = val(r, 'thermostat.target');
  const waiting = status === 'waiting_temperature';
  const hasStats = readings > 0;
  return html`<${Card} title="Calibration running" class="cal-running">
    <p><${Badge} tone="info">${words(status) || 'starting'}<//> ${val(r, 'od_calibration.message')}</p>
    ${waiting && html`<div class="cal-metrics">
      <${Metric} label="IR temperature" value=${num(ir, 1)} unit="°C" />
      <${Metric} label="target" value=${num(target, 1)} unit="°C" />
      <${Metric} label="difference" value=${num(ir - target, 1)} unit="°C" />
      <${Metric} label="thermalized" value=${therm ? 'yes' : 'no'} tone=${therm ? 'ok' : ''} />
    </div>`}
    ${waiting && !thermostatOn(r) && html`<${Banner} tone="warn">The thermostat is off, so the temperature is not regulated:
      the calibration only continues if the thermostat is switched on (or you cancel).<//>`}
    ${!waiting && html`<div class="cal-metrics">
      <${Metric} label="readings" value=${readings ?? 0} unit=${n ? ` (window ${n})` : ''} />
      ${hasStats && html`<${Metric} label="mean (raw)" value=${num(val(r, 'od_calibration.mean'), 1)} />
      <${Metric} label="standard error" value=${num(val(r, 'od_calibration.std_error'), 2)} />
      <${Metric} label="drift" value=${num(val(r, 'od_calibration.slope'), 2)} unit=" counts/min" />`}
    </div>`}
    <div class="actions">
      <${Action} kind="danger" run=${() => deactivate(r, 'od_calibration')}
        confirmText="The calibration stops; the previous zero (if any) is kept." confirmTitle="Cancel the calibration?"
        ok="Cancel the calibration">Cancel the calibration<//>
    </div>
  <//>`;
}

// --- actions ----------------------------------------------------------------------

async function startCalibration(r) {
  if (isActive(script(r, 'cycle'))) {
    toast('The cycle is running; it owns the stirrer. Switch it off first (Controllers tab).', 'error');
    return;
  }
  if (!(await ensureThermostat(r, 'The calibration first waits until the temperature has settled.'))) return;
  await activate(r, 'od_calibration');
}

async function startCycle(r) {
  if (isActive(script(r, 'od_calibration'))) {
    const c = await choose('The calibration is still running',
      'The cycle needs the stirrer, which the calibration owns. Cancel the calibration first?',
      [{ label: 'Cancel the calibration and start the cycle', value: 'go', kind: 'danger' }]);
    if (c !== 'go') return;
    await deactivate(r, 'od_calibration');
  }
  if (!(await ensureThermostat(r, 'The cycle regulates at the culture temperature.'))) return;
  await activate(r, 'cycle');
}

function StartCycle({ r, calibrated }) {
  const cycle = script(r, 'cycle');
  if (!cycle) return null;
  if (isActive(cycle)) {
    return html`<${Card} title="Cycle"><p><${Badge} tone="ok">Running<//> The cycle is on; see the Dashboard.</p><//>`;
  }
  const calOn = isActive(script(r, 'od_calibration'));
  return html`<${Card} title="Cycle" class=${calibrated && !calOn ? 'cal-go' : ''}>
    <p class="muted">${calibrated
      ? 'Inoculate the vial, then start the cycle.'
      : 'The cycle refuses to start before the OD is calibrated; the server says so if you try.'}</p>
    <div class="actions">
      <${Action} kind=${calibrated && !calOn ? 'primary big' : ''} run=${() => startCycle(r)} done="Cycle started">Start cycle<//>
    </div>
  <//>`;
}

function MeasureNow({ r, calibrated }) {
  const [res, setRes] = useState(null);
  const run = async () => setRes(await post(`/reactors/${rid(r)}/measure`, { kind: 'od', n: 4 }));
  return html`<${Card} title="Measure now">
    <div class="row"><${Action} run=${run} title="One OD measurement (laser)">Measure OD now<//>
      ${res && html`<span>raw <strong>${num(res.raw, 1)}</strong>, OD <strong>${res.od == null ? 'not calibrated' : num(res.od, 3)}</strong></span>`}</div>
  <//>`;
}

// --- tab --------------------------------------------------------------------------

export function Calibration({ r }) {
  const cal = script(r, 'od_calibration');
  const calibrated = val(r, 'od_calibration.calibrated') === true;
  const res = useLastResult(r, calibrated);
  if (!r.status) return html`<${Banner} tone="bad">The reactor does not respond; nothing to calibrate.<//>`;
  if (!r.status.joined) {
    return html`<${Banner} tone="warn">This reactor is not in the experiment yet.
      <a href=${href('reactor', r.id, 'setup')}>Add it on the Setup tab</a> first.<//>`;
  }
  if (!cal) {
    return html`<${Banner} tone="warn">No <code>od_calibration</code> script is attached to this reactor.
      Scripts are fixed when the reactor joins; see the Setup tab.<//>`;
  }
  const failed = cal.state?.state === 'failed';
  const active = isActive(cal);
  return html`<div class="cal stack">
    ${failed && html`<${Banner} tone="bad">The calibration script failed${cal.last_error?.message ? `: ${cal.last_error.message}` : ''}.
      Starting it again clears the failure.<//>`}
    ${active ? html`<${Progress} r=${r} />` : html`<${Result} r=${r} res=${res} />`}
    ${active && html`<${Result} r=${r} res=${res} />`}
    ${!active && html`<${Card} title=${calibrated ? 'Recalibrate' : 'Calibrate'}>
      <p class="muted">Fill the vial with the medium of known OD, set up the thermostat, then start. The script waits for
        the temperature, measures until the readings have settled and switches itself off.</p>
      <div class="actions"><${Action} kind=${calibrated ? '' : 'primary'} run=${() => startCalibration(r)}>
        ${calibrated ? 'Start new calibration' : 'Start calibration'}<//></div>
    <//>`}
    <${StartCycle} r=${r} calibrated=${calibrated} />
    <${Options} r=${r} locked=${active} />
    <${MeasureNow} r=${r} calibrated=${calibrated} />
  </div>`;
}
