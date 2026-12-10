// Overview page: one card per reactor, banners for problems, a summary.
import { html } from '../lib.js';
import { reactorList, experiment, val, health } from '../store.js';
import { Badge, Banner, Metric } from '../ui.js';
import { StateBadges, scriptStates } from '../states.js';
import { num, reactorName, words } from '../format.js';
import { href } from '../main.js';

/** Tiny inline SVG polyline of the first of `name` that has recent values. */
function Spark({ updates, name, color }) {
  const names = Array.isArray(name) ? name : [name];
  const has = (k) => (updates || []).some((u) => u.name === k && typeof u.value === 'number');
  const k = names.find(has);
  const pts = [];
  for (const u of updates || []) {
    if (u.name === k && typeof u.value === 'number' && Number.isFinite(u.value)) pts.push([u.t_exp, u.value]);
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
  const alerts = (r.status?.alerts || []).slice(-2);
  const ctl = scriptStates(r);
  const calStatus = val(r, 'od_calibration.status');
  const od = val(r, 'cycle.od'), ir = val(r, 'hw.temp.ir'), gr = val(r, 'cycle.growth_rate');
  const tt = val(r, 'thermostat.target'), odt = val(r, 'cycle.od_target');
  return html`<a class="card ov-card" href=${r.status && !r.status.joined ? href('reactor', r.id, 'setup') : href('reactor', r.id)}>
    <header>
      <h3>${reactorName(r)} <span class="muted ov-slot">${r.entry?.slot || ''}</span></h3>
      <span class="ov-states"><${StateBadges} r=${r} /></span>
    </header>
    <div class="card-body stack ov-body">
      ${r.status && !r.status.joined && html`<div class="muted">Not in the experiment</div>`}
      ${r.status && html`
        <div class="row ov-metrics">
          ${od != null && html`<${Metric} label=${odt != null ? `OD (target ${num(odt)})` : 'OD'} value=${num(od, 3)} />`}
          ${ir != null && html`<${Metric} label=${tt != null ? `IR temp (target ${num(tt, 1)})` : 'IR temp'} value=${num(ir, 1)} unit="°C" />`}
          ${gr != null && html`<${Metric} label="Growth rate" value=${num(gr, 3)} unit="1/h" />`}
          ${od == null && ir == null && gr == null && html`<span class="muted">No measurements yet</span>`}
        </div>
        ${(r.updates || []).length > 0 && html`<div class="ov-sparks">
          <div><${Spark} updates=${r.updates} name="cycle.od" color="var(--accent)" /><span class="muted">OD</span></div>
          <div><${Spark} updates=${r.updates} name="hw.temp.ir" color="var(--warn)" /><span class="muted">IR temp</span></div>
        </div>`}`}
      ${ctl.length > 0 && html`<div class="row ov-ctl">${ctl.map((c) => html`
        <span class="ov-dot-label" title=${c.lastRunFailed ? ('last run failed: ' + (c.error || '')) : words(c.state || '')}>
          <span class="ov-dot ${c.lastRunFailed ? 'errored' : c.on ? 'on' : ''}"></span>${c.name}${c.name === 'od_calibration' && calStatus
            ? html`<span class="muted">: ${words(String(calStatus))}</span>` : ''}</span>`)}</div>`}
      ${alerts.length > 0 && html`<ul class="ov-alerts">${alerts.map((a) => html`<li>${a}</li>`)}</ul>`}
    </div>
  </a>`;
}

export function Overview() {
  const list = reactorList.value;
  const exp = experiment.value;
  const banners = [];
  for (const r of list) {
    const n = reactorName(r);
    const hal = r.entry?.hal_state;
    const rs = r.status?.run_state;
    if (!r.status) banners.push(['bad', html`<b>${n}</b>: the reactor process is not responding${r.status_error?.message ? ': ' + r.status_error.message : ''}. <a href=${href('system')}>System</a>`]);
    else if (hal?.state === 'faulted') banners.push(['bad', html`<b>${n}</b>: device faulted${hal.reason?.kind ? ' (' + words(hal.reason.kind) + ')' : ''}. <a href=${href('system')}>System</a>`]);
    else if (hal?.state === 'absent') banners.push(['bad', html`<b>${n}</b>: device absent.`]);
    else if (rs?.state === 'paused') banners.push(['warn', html`<b>${n}</b>: paused${rs.reason ? ': ' + rs.reason : ''}.`]);
    for (const c of scriptStates(r)) {
      if (c.lastRunFailed) banners.push(['warn', html`<b>${n}</b>: the last run of script <b>${c.name}</b> failed${c.error ? ': ' + c.error : ''}.`]);
    }
  }
  const total = list.length;
  return html`<div class="stack">
    ${banners.map(([tone, body]) => html`<${Banner} tone=${tone}>${body}<//>`)}
    <div class="ov-summary muted">
      ${total === 0 ? 'No reactors' : `${total} reactor${total === 1 ? '' : 's'}`}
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
