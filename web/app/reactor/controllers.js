// Controllers tab (docs/UI-REDESIGN.md §3.5): one panel per attached script
// with an on/off switch and its settings. Settings are options / writable
// exports of the script, written with PUT /variables/{name}; the backend
// accepts changes while a script is on or off, so they are allowed anytime
// (a running script picks them up at its next run).

import { html, useState } from '../lib.js';
import { post, put, describe } from '../api.js';
import { Action, Badge, Banner, KV, toast } from '../ui.js';
import { val } from '../store.js';
import { isActive } from '../phase.js';
import { href } from '../main.js';
import { num } from '../format.js';
import { libraryEntry } from './setup.js';

const rid = (r) => encodeURIComponent(r.id);

// --- one setting -----------------------------------------------------------------

const meta = (r, name) => r.vars?.[name]?.meta;

/** An input for variable `name`, from its metadata; writes on change. */
function Field({ r, name, label, choices, hint }) {
  const [draft, setDraft] = useState(null); // hooks before any early return
  const m = meta(r, name);
  if (!m) return null;
  const v = val(r, name);
  const write = async (x) => {
    try { await put(`/reactors/${rid(r)}/variables/${name}`, { value: x }); }
    catch (e) {
      toast(e.kind === 'out_of_range' ? `${label || name}: ${x} is out of range (${m.min} … ${m.max})` : `${label || name}: ${describe(e)}`, 'error');
    }
    finally { setDraft(null); }
  };
  const lab = label || name.split('.').slice(1).join('.').replaceAll('_', ' ');
  const unit = m.unit ? html`<span class="muted ct-unit">${m.unit}</span>` : null;
  const range = m.min != null && m.max != null ? `${m.min} … ${m.max}` : '';
  const help = hint || m.description || '';
  const dis = m.writable === false;
  let input;
  if (m.type === 'bool') {
    input = html`<input type="checkbox" checked=${!!v} disabled=${dis} onChange=${(e) => write(e.target.checked)} />`;
  } else if (choices) {
    input = html`<select disabled=${dis} value=${v} onChange=${(e) => write(e.target.value)}>
      ${(choices.includes(v) ? choices : [v, ...choices]).map((c) => html`<option value=${c}>${c}</option>`)}</select>`;
  } else if (m.type === 'int' || m.type === 'float') {
    const commit = (e) => {
      const raw = e.target.value;
      const x = Number(raw);
      if (raw === '' || !Number.isFinite(x)) { setDraft(null); return; }
      if (x !== v) write(m.type === 'int' ? Math.round(x) : x); else setDraft(null);
    };
    input = html`<input type="number" class="ct-num" disabled=${dis} value=${draft ?? v ?? ''} min=${m.min} max=${m.max}
      step=${m.type === 'int' ? 1 : 'any'} onInput=${(e) => setDraft(e.target.value)} onChange=${commit}
      onKeyDown=${(e) => e.key === 'Enter' && e.target.blur()} />`;
  } else {
    input = html`<input type="text" disabled=${dis} value=${draft ?? v ?? ''} onInput=${(e) => setDraft(e.target.value)}
      onBlur=${() => draft != null && (draft !== v ? write(draft) : setDraft(null))}
      onKeyDown=${(e) => e.key === 'Enter' && e.target.blur()} />`;
  }
  return html`<label class="ct-field" title=${help}>
    <span class="ct-label">${lab}</span>
    <span class="ct-input">${input}${unit}</span>
    <span class="ct-help muted">${[range && `range ${range}`, help].filter(Boolean).join(' · ')}</span>
  </label>`;
}

/** Names of the writable variables owned by script `s` that are not in `shown`. */
function restOf(r, s, shown) {
  return Object.values(r.vars || {})
    .map((x) => x.meta)
    .filter((m) => m.owner === `script:${s}` && m.writable && !shown.includes(m.name))
    .map((m) => m.name)
    .sort();
}

function Fields({ r, names, spec = {} }) {
  return html`<div class="ct-fields">${names.map((n) => html`<${Field} key=${n} r=${r} name=${n} ...${spec[n] || {}} />`)}</div>`;
}

// --- curated panels ---------------------------------------------------------------

const BANDS = ['CLEAR', 'nm405', 'nm425', 'nm445', 'nm470', 'nm510', 'nm550', 'nm583', 'nm620', 'nm670', 'NIR', 'OFF'];
const LEDS = ['LEDA', 'LEDB', 'LEDC', 'LEDD', 'LEDE', 'LEDF', 'LEDG'];

const PANELS = {
  thermostat: {
    main: ['thermostat.target', 'thermostat.enabled'],
    spec: {
      'thermostat.target': { label: 'Target temperature' },
      'thermostat.enabled': { label: 'Heater enabled', hint: 'off: the heater stays off while the thermostat is on' },
    },
    readouts: (r) => [
      ['IR temperature', val(r, 'temp.ir') != null && `${num(val(r, 'temp.ir'), 1)} °C`],
      ['Heater duty', val(r, 'heater.duty') != null && num(val(r, 'heater.duty'), 2)],
      ['At target', val(r, 'thermostat.thermalized') != null && (val(r, 'thermostat.thermalized') ? 'yes' : 'no')],
    ],
  },
  cycle: {
    main: ['cycle.od_target', 'cycle.mode', 'cycle.chemostat_p1', 'cycle.volume_ml', 'cycle.zigzag', 'cycle.zigzag_width',
      'cycle.stir_on', 'cycle.stir_level', 'cycle.min_mix_s'],
    spec: {
      'cycle.od_target': { label: 'OD target' },
      'cycle.mode': { label: 'Mode', choices: ['turbidostat', 'chemostat', 'off'] },
      'cycle.chemostat_p1': { label: 'Chemostat pump 1 rate' },
      'cycle.volume_ml': { label: 'Culture volume' },
      'cycle.zigzag': { label: 'Zigzag' },
      'cycle.zigzag_width': { label: 'Zigzag width' },
      'cycle.stir_on': { label: 'Stirring' },
      'cycle.stir_level': { label: 'Stirring level' },
      'cycle.min_mix_s': { label: 'Minimum mixing time' },
    },
    groups: [1, 2, 3].map((i) => ({
      title: `Fluorescence FP${i}`,
      names: ['enabled', 'led', 'base_band', 'emit1_band', 'emit2_band', 'gain'].map((k) => `cycle.fp${i}_${k}`),
      spec: { [`cycle.fp${i}_led`]: { choices: LEDS },
        ...Object.fromEntries(['base', 'emit1', 'emit2'].map((k) => [`cycle.fp${i}_${k}_band`, { choices: BANDS }])) },
    })),
    readouts: (r) => [
      ['OD', val(r, 'cycle.od') != null && num(val(r, 'cycle.od'), 3)],
      ['Growth rate', val(r, 'cycle.growth_rate') != null && `${num(val(r, 'cycle.growth_rate'), 3)} 1/h`],
      ['Cycles', val(r, 'cycle.cycles') != null && String(val(r, 'cycle.cycles'))],
    ],
  },
  light: {
    main: ['light.enabled', 'light.led', 'light.level'],
    spec: {
      'light.enabled': { label: 'Light enabled' },
      'light.led': { label: 'LED', choices: [...LEDS, 'LASER650'] },
      'light.level': { label: 'Intensity' },
    },
    readouts: (r) => [['LED on now', val(r, 'light.active') != null && (val(r, 'light.active') ? 'yes' : 'no')]],
  },
};

// --- panel ----------------------------------------------------------------------------

function Switch({ on, busy, onChange, label }) {
  return html`<button class="ct-switch ${on ? 'on' : ''}" role="switch" aria-checked=${on} aria-label=${label}
    disabled=${busy} onClick=${() => onChange(!on)}><span class="ct-knob"></span></button>`;
}

function StateBadge({ s }) {
  const st = s.state?.state;
  if (st === 'failed') return html`<${Badge} tone="bad">failed<//>`;
  if (isActive(s)) return html`<${Badge} tone="ok">on<//>`;
  return html`<${Badge} tone="off">off<//>`;
}

function Panel({ r, s }) {
  const [busy, setBusy] = useState(false);
  const on = isActive(s);
  const lib = libraryEntry(s.name);
  const title = lib?.title || s.name;
  const panel = PANELS[s.name];
  const toggle = async (want) => {
    setBusy(true);
    try {
      await post(`/reactors/${rid(r)}/scripts/${s.name}/${want ? 'activate' : 'deactivate'}`);
    } catch (e) {
      toast(describe(e), 'error');
    } finally { setBusy(false); }
  };
  let body;
  if (s.name === 'od_calibration') {
    body = html`<p class="muted">Run from the Calibration tab; it switches itself on and off as needed.</p>
      <a class="btn small" href=${href('reactor', r.id, 'calibration')}>Open Calibration</a>`;
  } else if (panel) {
    const rows = panel.readouts ? panel.readouts(r).filter((x) => x[1] !== false && x[1] != null) : [];
    const shown = [...panel.main, ...(panel.groups || []).flatMap((g) => g.names)];
    const rest = restOf(r, s.name, shown);
    body = html`
      <${Fields} r=${r} names=${panel.main} spec=${panel.spec} />
      ${rows.length > 0 && html`<${KV} rows=${rows} />`}
      ${(panel.groups || []).map((g) => html`<details class="ct-adv"><summary>${g.title}</summary>
        <${Fields} r=${r} names=${g.names} spec=${g.spec} /></details>`)}
      ${rest.length > 0 && html`<details class="ct-adv"><summary>Other settings</summary><${Fields} r=${r} names=${rest} /></details>`}`;
  } else {
    // Generic: every writable variable the script owns (U6 generates this properly).
    const all = restOf(r, s.name, []);
    body = html`${lib?.note && html`<p class="muted">${lib.note}</p>`}
      ${all.length ? html`<${Fields} r=${r} names=${all} />` : html`<p class="muted">No settings.</p>`}`;
  }
  return html`<section class="card ct-panel ${on ? 'is-on' : ''} ${s.state?.state === 'failed' ? 'is-failed' : ''}">
    <header>
      <h3>${title} <span class="muted ct-name">${s.name}</span></h3>
      <div class="card-actions ct-state">
        <${StateBadge} s=${s} />
        ${s.name !== 'od_calibration' && html`<${Switch} on=${on} busy=${busy} onChange=${toggle} label=${`${title} on/off`} />`}
      </div>
    </header>
    <div class="card-body stack">
      ${s.state?.state === 'failed' && html`<${Banner} tone="bad">Failed${s.last_error?.message ? `: ${s.last_error.message}` : ''}. Switch it on again to retry.<//>`}
      ${s.state?.state !== 'failed' && s.last_error?.message && html`<div class="muted ct-lasterr">Last error: ${s.last_error.message}</div>`}
      ${body}
      ${!on && s.name !== 'od_calibration' && html`<div class="muted ct-note">Settings can be changed while this is off; they apply when it is switched on.</div>`}
    </div>
  </section>`;
}

export function Controllers({ r }) {
  if (!r.status) return html`<${Banner} tone="bad">The reactor process does not respond.<//>`;
  if (!r.status.joined) {
    return html`<${Banner} tone="info">This reactor has not been added to the experiment yet.
      <a href=${href('reactor', r.id, 'setup')}>Add it on the Setup tab</a>.<//>`;
  }
  const scripts = r.status.scripts || [];
  const anyOn = scripts.some((s) => isActive(s));
  return html`<div class="stack ct">
    <div class="ct-top">
      <${Action} kind="danger" run=${() => post(`/reactors/${rid(r)}/all_off`)} done="All controllers off"
        title="Switch all controllers off and put all outputs in their safe state">All off<//>
      <span class="muted">${anyOn ? 'Switches every controller off and the outputs to their safe state.' : 'Nothing is on.'}</span>
    </div>
    <div class="ct-grid">${scripts.map((s) => html`<${Panel} key=${s.name} r=${r} s=${s} />`)}</div>
  </div>`;
}
