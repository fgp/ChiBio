// Overview page (O1–O3): one card per reactor, banners for problems, a summary.
import { html } from '../lib.js';
import { reactorList, experiment, val, health } from '../store.js';
import { Badge, Banner, Metric } from '../ui.js';
import { phase, controllers } from '../phase.js';
import { num, reactorName, words } from '../format.js';
import { href } from '../main.js';

const NEXT = {
  down: 'Check the reactor process (System)',
  absent: 'Plug the reactor in and rescan',
  faulted: 'Reset the fault (System)',
  waiting: 'Waiting for the reactor to come back',
  paused: 'Resume or check the cause',
  no_experiment: 'Start an experiment',
  not_added: 'Add to experiment',
  added: 'Calibrate OD',
  calibrating: 'Finish calibration',
  calibrated: 'Start cycle',
  regulating: '',
};

/** Tiny inline SVG polyline of variable `name` over the sample records. */
function Spark({ records, name, color }) {
  const names = Array.isArray(name) ? name : [name];
  const pts = [];
  for (const rec of records || []) {
    if (rec.kind !== 'sample') continue;
    const v = names.map((k) => rec.values?.[k]).find((x) => typeof x === 'number');
    if (typeof v === 'number' && Number.isFinite(v)) pts.push([rec.t_exp ?? pts.length, v]);
  }
  const W = 120, H = 30;
  if (pts.length < 2) return html`<svg class="spark" viewBox="0 0 ${W} ${H}" aria-hidden="true"></svg>`;
  const use = pts.slice(-200);
  const xs = use.map((p) => p[0]), ys = use.map((p) => p[1]);
  const x0 = Math.min(...xs), x1 = Math.max(...xs);
  let y0 = Math.min(...ys), y1 = Math.max(...ys);
  if (y1 - y0 < 1e-9) { y0 -= 0.5; y1 += 0.5; }
  const d = use.map(([x, y]) =>
    `${(x1 > x0 ? ((x - x0) / (x1 - x0)) * W : 0).toFixed(1)},${(H - 2 - ((y - y0) / (y1 - y0)) * (H - 4)).toFixed(1)}`).join(' ');
  return html`<svg class="spark" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true">
    <polyline points=${d} fill="none" stroke=${color} stroke-width="1.5" vector-effect="non-scaling-stroke" /></svg>`;
}

function ReactorCard({ r }) {
  const ph = phase(r, experiment.value);
  const next = NEXT[ph.key];
  const alerts = (r.status?.alerts || []).slice(-2);
  const ctl = controllers(r);
  const od = val(r, 'cycle.od'), ir = val(r, 'temp.ir'), gr = val(r, 'cycle.growth_rate');
  const tt = val(r, 'thermostat.target'), odt = val(r, 'cycle.od_target');
  return html`<a class="card ov-card ${ph.tone}" href=${ph.key === 'not_added' ? href('reactor', r.id, 'setup') : href('reactor', r.id)}>
    <header>
      <h3>${reactorName(r)} <span class="muted ov-slot">${r.entry?.slot || ''}</span></h3>
      <${Badge} tone=${ph.tone} title=${ph.detail}>${ph.label}<//>
    </header>
    <div class="card-body stack ov-body">
      ${(next || ph.detail) && html`<div class="ov-next">${next ? `Next: ${next}` : ''}${ph.detail ? html`<span class="muted"> ${next ? '· ' : ''}${words(ph.detail)}</span>` : ''}</div>`}
      ${r.status && html`
        <div class="row ov-metrics">
          ${od != null && html`<${Metric} label=${odt != null ? `OD (target ${num(odt)})` : 'OD'} value=${num(od, 3)} />`}
          ${ir != null && html`<${Metric} label=${tt != null ? `IR temp (target ${num(tt, 1)})` : 'IR temp'} value=${num(ir, 1)} unit="°C" />`}
          ${gr != null && html`<${Metric} label="Growth rate" value=${num(gr, 3)} unit="1/h" />`}
          ${od == null && ir == null && gr == null && html`<span class="muted">No measurements yet</span>`}
        </div>
        ${(r.records || []).some((x) => x.kind === 'sample') && html`<div class="ov-sparks">
          <div><${Spark} records=${r.records} name="cycle.od" color="var(--accent)" /><span class="muted">OD</span></div>
          <div><${Spark} records=${r.records} name=${['temp.ir', 'cycle.temp_ir']} color="var(--warn)" /><span class="muted">IR temp</span></div>
        </div>`}`}
      ${ctl.length > 0 && html`<div class="row ov-ctl">${ctl.map((c) => html`
        <span class="ov-dot-label" title=${c.failed ? (c.error || 'failed') : c.on ? 'on' : 'off'}>
          <span class="ov-dot ${c.failed ? 'failed' : c.on ? 'on' : ''}"></span>${c.name}</span>`)}</div>`}
      ${alerts.length > 0 && html`<ul class="ov-alerts">${alerts.map((a) => html`<li>${a}</li>`)}</ul>`}
    </div>
  </a>`;
}

export function Overview() {
  const list = reactorList.value;
  const exp = experiment.value;
  const banners = [];
  let regulating = 0;
  for (const r of list) {
    const ph = phase(r, exp);
    if (ph.key === 'regulating') regulating++;
    const n = reactorName(r);
    if (ph.key === 'paused') banners.push(['warn', html`<b>${n}</b> is paused${ph.detail ? ': ' + words(ph.detail) : ''}.`]);
    else if (ph.key === 'faulted') banners.push(['bad', html`<b>${n}</b> is faulted${ph.detail ? ' (' + words(ph.detail) + ')' : ''}. <a href=${href('system')}>System</a>`]);
    else if (ph.key === 'absent') banners.push(['bad', html`<b>${n}</b> is not plugged in.`]);
    else if (ph.key === 'down') banners.push(['bad', html`<b>${n}</b> is not responding${ph.detail ? ': ' + ph.detail : ''}. <a href=${href('system')}>System</a>`]);
    for (const c of controllers(r)) {
      if (c.failed) banners.push(['bad', html`<b>${n}</b>: script <b>${c.name}</b> failed${c.error ? ': ' + c.error : ''}.`]);
    }
  }
  const total = list.length;
  return html`<div class="stack">
    ${banners.map(([tone, body]) => html`<${Banner} tone=${tone}>${body}<//>`)}
    <div class="ov-summary muted">
      ${total === 0 ? 'No reactors' : `${total} reactor${total === 1 ? '' : 's'}, ${regulating} regulating`}
      ${!health.value?.hal && total > 0 ? ' · HAL down' : ''}
    </div>
    ${total === 0
      ? html`<div class="card"><div class="card-body ov-empty">
          <p><b>No reactors found.</b></p>
          <p class="muted">Plug a reactor in, then rescan the slots.</p>
          <a class="btn primary" href=${href('system')}>System → Rescan</a>
        </div></div>`
      : html`<div class="grid">${list.map((r) => html`<${ReactorCard} key=${r.id} r=${r} />`)}</div>`}
  </div>`;
}
