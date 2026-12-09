// Dashboard tab: key values and live charts (D1, D5).

import { html, useState, useEffect, useMemo, useRef } from '../lib.js';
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

const NAMES = [...new Set(CHARTS.flatMap((c) => c.series.flatMap((x) => x.names)))];
const RANGES = [['1h', 'Last hour', 3600], ['6h', 'Last 6 h', 6 * 3600], ['24h', 'Last 24 h', 24 * 3600], ['all', 'Whole run', Infinity]];

/** Rows (t in hours) from the in-memory history path (fallback). */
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

/** Long-range history (bucket means) + live samples newer than the database. */
function buildRangeRows(hist, records, from, to) {
  const byT = new Map();
  for (const s of hist.series) {
    for (const p of s.points) {
      let row = byT.get(p.t_exp);
      if (!row) byT.set(p.t_exp, (row = { t: p.t_exp / 3600, values: {}, seg: 0, tent: false }));
      row.values[s.name] = p.mean;
      if (p.tentative || p.unresolved) row.tent = true;
    }
  }
  const rows = [...byT.values()].sort((x, y) => x.t - y.t);
  for (const r of records) {
    if (r.kind !== 'sample' || typeof r.t_exp !== 'number' || r.seq <= hist.db_last_seq) continue;
    if (r.t_exp < from || r.t_exp > to) continue;
    rows.push({ t: r.t_exp / 3600, values: numeric(r.values), seg: r.segment, tent: !!r.t_tentative });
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
  const [rangeKey, setRangeKey] = useState('6h');
  const [zoom, setZoom] = useState(null); // [from, to] in s, or null
  const [hist, setHist] = useState(null); // {from, to, series, db_last_seq} | {fallback: points}
  const [err, setErr] = useState(null);
  const width = useRef(800);
  const t = tExpNow(r);
  const spec = RANGES.find((x) => x[0] === rangeKey);

  // The visible window (s). Following = it ends at "now".
  const follow = !zoom;
  const to = zoom ? zoom[1] : (t ?? 0);
  const from = zoom ? zoom[0] : Math.max(0, to - spec[2]);
  const span = Math.max(to - from, spec[2] === Infinity ? 600 : spec[2]);

  // What the loaded data covers; reload when the window changes, or when a
  // following window has slid by more than 5 %.
  const loaded = hist && !hist.fallback ? hist : null;
  const stale = follow
    ? !loaded || loaded.follow !== true || loaded.key !== rangeKey || from - loaded.from > 0.05 * span || to - loaded.to > 0.05 * span
    : !loaded || loaded.from !== from || loaded.to !== to;
  const reqKey = `${r.id}|${expKey}|${rangeKey}|${zoom ? zoom.join(',') : ''}`;
  const lastReq = useRef('');
  const pending = useRef(0);
  const windowRef = useRef();
  windowRef.current = { from, to, follow };
  const needLoad = lastReq.current !== reqKey || (follow && loaded && stale);

  useEffect(() => {
    if (!needLoad) return;
    const w = windowRef.current;
    lastReq.current = reqKey;
    const id = ++pending.current;
    const pts = Math.min(1000, Math.max(100, Math.round(width.current)));
    const q = `/experiments/current/history?device=${encodeURIComponent(r.id)}&names=${NAMES.join(',')}&from=${w.from}&to=${w.to}&points=${pts}`;
    (exp ? get(q) : Promise.reject(new Error('no current experiment')))
      .then((h) => { if (id === pending.current) { setErr(null); setHist({ ...h, from: w.from, to: w.to, follow: w.follow, key: rangeKey }); } })
      .catch((e) => get(`/reactors/${encodeURIComponent(r.id)}/history`)
        .then((h) => { if (id === pending.current) { setErr(exp ? describe(e) : null); setHist({ fallback: h.points || [], key: expKey + rangeKey + String(zoom) }); } })
        .catch((e2) => { if (id === pending.current) { setErr(describe(e2)); setHist({ fallback: [], key: expKey + rangeKey + String(zoom) }); } }));
  }, [needLoad, reqKey]);

  const rows = useMemo(() => {
    if (!hist) return [];
    if (hist.fallback) return buildRows(hist.fallback, r.records);
    return buildRangeRows(hist, r.records, hist.from, follow ? Infinity : hist.to);
  }, [hist, r.records]);
  const xRange = useMemo(() => [from / 3600, to / 3600], [Math.round(from), Math.round(to)]);
  const charts = CHARTS.map((c) => ({ ...c, resolved: resolveSeries(c.series, rows) })).filter((c) => c.resolved.length);
  const tentative = rows.some((x) => x.tent);
  const onZoom = (a, b) => { if (b - a > 1 / 3600) setZoom([a * 3600, b * 3600]); };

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
    <div class="row rp-range">
      ${RANGES.map(([k, label]) => html`<button key=${k} class=${'btn' + (k === rangeKey ? ' primary' : '')} onClick=${() => { setRangeKey(k); setZoom(null); }}>${label}</button>`)}
      ${zoom && html`<button class="btn" onClick=${() => setZoom(null)}>Reset zoom</button>`}
      <span class="muted">${zoom ? 'Zoomed: ' : ''}${duration(from)} – ${duration(to)}${follow ? ' (following)' : ''}. Drag on a chart to zoom.</span>
    </div>
    ${err && html`<${Banner} tone="warn">${hist?.fallback ? 'Long-range history not available, showing the latest data kept in memory: ' : 'History not available: '}${err}<//>`}
    ${hist === null && html`<p class="muted">Loading history…</p>`}
    ${hist !== null && !charts.length && html`<p class="muted">No recorded data in this range. Charts appear when the reactor has recorded samples.</p>`}
    <div class="rp-charts" ref=${(el) => { if (el && el.clientWidth) width.current = el.clientWidth / 2; }}>
      ${charts.map((c) => html`<${Chart} key=${c.title} title=${c.title} unit=${c.unit} series=${c.resolved} rows=${rows} xRange=${xRange} onZoom=${onZoom} />`)}
    </div>`;
}
