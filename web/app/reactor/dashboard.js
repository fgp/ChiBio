// Dashboard tab: key values and live charts (D1, D5).

import { html, useState, useEffect, useMemo } from '../lib.js';
import { get, describe } from '../api.js';
import { Metric, Banner, useTicker } from '../ui.js';
import { experiment, val, tExpNow } from '../store.js';
import { num, duration } from '../format.js';
import { Chart, resolveSeries } from './chart.js';

const CHARTS = [
  { title: 'Optical density', unit: 'OD', series: [
    { names: ['cycle.od', 'od'], label: 'OD' },
    { names: ['cycle.od_target'], label: 'target', color: '#c2571a', dash: true },
  ] },
  { title: 'Growth rate', unit: '1/h', series: [
    { names: ['cycle.growth_rate', 'growth_rate'], label: 'growth rate' },
  ] },
  { title: 'Temperatures', unit: '°C', series: [
    { names: ['temp.ir', 'cycle.temp_ir'], label: 'IR (culture)' },
    { names: ['temp.internal', 'cycle.temp_internal'], label: 'internal', color: '#2f8f46' },
    { names: ['temp.external', 'cycle.temp_external'], label: 'external', color: '#8a4fb0' },
    { names: ['thermostat.target'], label: 'target', color: '#c2571a', dash: true },
  ] },
  { title: 'Pumps', unit: 'rate', series: [
    { names: ['cycle.pump1', 'pump1.rate'], label: 'pump 1' },
    { names: ['cycle.pump2', 'pump2.rate'], label: 'pump 2', color: '#c2571a' },
  ] },
];

function numeric(values) {
  const o = {};
  for (const [k, v] of Object.entries(values || {})) if (typeof v === 'number') o[k] = v;
  return o;
}

/** History points + live sample records → rows with t in hours. */
function buildRows(points, records) {
  const rows = (points || []).map((p) => ({
    t: p.t_exp / 3600, values: p.values || {}, seg: p.segment, tent: !!p.t_tentative,
  }));
  let last = rows.length ? rows[rows.length - 1].t : -Infinity;
  for (const r of records) {
    if (r.kind !== 'sample' || typeof r.t_exp !== 'number') continue;
    const t = r.t_exp / 3600;
    if (t <= last) continue;
    rows.push({ t, values: numeric(r.values), seg: r.segment, tent: !!r.t_tentative });
    last = t;
  }
  return rows;
}

function latest(r, ...names) {
  for (const n of names) {
    const v = val(r, n);
    if (typeof v === 'number') return v;
  }
  for (let i = r.records.length - 1; i >= 0; i--) {
    const rec = r.records[i];
    if (rec.kind !== 'sample') continue;
    for (const n of names) if (typeof rec.values?.[n] === 'number') return rec.values[n];
  }
  return undefined;
}

export function Dashboard({ r }) {
  useTicker(1000);
  const exp = experiment.value;
  const expKey = exp ? exp.folder || exp.name : '';
  const [points, setPoints] = useState(null);
  const [err, setErr] = useState(null);
  useEffect(() => {
    let live = true;
    setPoints(null);
    setErr(null);
    get(`/reactors/${encodeURIComponent(r.id)}/history`)
      .then((h) => live && setPoints(h.points || []))
      .catch((e) => live && (setErr(describe(e)), setPoints([])));
    return () => { live = false; };
  }, [r.id, expKey]);

  const rows = useMemo(() => buildRows(points, r.records), [points, r.records]);
  const charts = CHARTS.map((c) => ({ ...c, resolved: resolveSeries(c.series, rows) })).filter((c) => c.resolved.length);
  const tentative = rows.some((x) => x.tent);
  const t = tExpNow(r);

  const od = latest(r, 'cycle.od', 'od');
  const odT = latest(r, 'cycle.od_target');
  const gr = latest(r, 'cycle.growth_rate');
  const ir = latest(r, 'temp.ir');
  const ti = latest(r, 'temp.internal');
  const te = latest(r, 'temp.external');
  const tt = latest(r, 'thermostat.target');
  const stir = val(r, 'stir.level');

  return html`
    <div class="rp-metrics card"><div class="card-body row">
      <${Metric} label="OD" value=${num(od, 3)} />
      ${odT !== undefined && html`<${Metric} label="OD target" value=${num(odT, 3)} />`}
      ${gr !== undefined && html`<${Metric} label="Growth rate" value=${num(gr, 3)} unit="1/h" />`}
      <${Metric} label="IR (culture)" value=${num(ir, 2)} unit="°C" />
      <${Metric} label="Internal" value=${num(ti, 2)} unit="°C" />
      <${Metric} label="External" value=${num(te, 2)} unit="°C" />
      ${tt !== undefined && html`<${Metric} label="Temp. target" value=${num(tt, 1)} unit="°C" />`}
      <${Metric} label="Stirring" value=${num(stir, 2)} />
      <${Metric} label="Experiment time" value=${t == null ? '–' : duration(t)} />
    </div></div>
    ${tentative && html`<${Banner} tone="warn">Some times are provisional: the clock was not confirmed. They are corrected once it is. Dashed lines mark restarts.<//>`}
    ${err && html`<${Banner} tone="warn">History not available: ${err}<//>`}
    ${points === null && html`<p class="muted">Loading history…</p>`}
    ${points !== null && !charts.length && html`<p class="muted">No recorded data yet. Charts appear when the reactor has recorded samples.</p>`}
    <div class="rp-charts">
      ${charts.map((c) => html`<${Chart} key=${c.title} title=${c.title} unit=${c.unit} series=${c.resolved} rows=${rows} />`)}
    </div>`;
}
