// Dashboard tab: key values and live charts.

import { html, useState, useEffect, useMemo, useRef } from '../lib.js';
import { get, describe } from '../api.js';
import { Metric, Banner, useTicker } from '../ui.js';
import { experiment, val, tExpNow } from '../store.js';
import { num, duration } from '../format.js';
import { Chart, noteSeen, resolveSeries } from './chart.js';

const CHARTS = [
  { title: 'Optical density', unit: 'OD', series: [
    { names: ['cycle.od', 'od'], label: 'OD' },
    { names: ['cycle.od_target'], label: 'target', color: '#c2571a', dash: true },
  ] },
  { title: 'Growth rate', unit: '1/h', series: [
    { names: ['cycle.growth_rate', 'growth_rate'], label: 'growth rate' },
  ] },
  { title: 'Temperatures', unit: '°C', series: [
    { names: ['hw.temp.ir'], label: 'IR (culture)' },
    { names: ['hw.temp.internal'], label: 'internal', color: '#2f8f46' },
    { names: ['hw.temp.external'], label: 'external', color: '#8a4fb0' },
    { names: ['thermostat.target'], label: 'target', color: '#c2571a', dash: true },
  ] },
  { title: 'Heater', unit: 'duty', series: [
    { names: ['hw.heater.duty'], label: 'heater duty' },
  ] },
  { title: 'Pumps', unit: 'rate', series: [
    { names: ['cycle.pump1', 'hw.pump1.rate'], label: 'pump 1' },
    { names: ['cycle.pump2', 'hw.pump2.rate'], label: 'pump 2', color: '#c2571a' },
  ] },
];

const NAMES = [...new Set(CHARTS.flatMap((c) => c.series.flatMap((x) => x.names)))];
const RANGES = [['1h', 'Last hour', 3600], ['6h', 'Last 6 h', 6 * 3600], ['24h', 'Last 24 h', 24 * 3600], ['all', 'Whole run', Infinity]];

/** Rows (t in hours): the history's bucket means, then the live updates
 *  after its `last_seq`. */
function buildRows(hist, updates, from, to) {
  const byT = new Map();
  for (const s of hist.series) {
    for (const p of s.points) {
      let row = byT.get(p.t_exp);
      if (!row) byT.set(p.t_exp, (row = { t: p.t_exp / 3600, values: {}, tent: false }));
      row.values[s.name] = p.mean;
      if (p.tentative || p.unresolved) row.tent = true;
    }
  }
  const rows = [...byT.values()].sort((x, y) => x.t - y.t);
  const want = new Set(NAMES);
  let row = null;
  for (const u of updates) {
    if (u.seq <= hist.last_seq || !want.has(u.name) || typeof u.value !== 'number') continue;
    if (u.t_exp < from || u.t_exp > to) continue;
    // Values recorded together (one sample record) share a row.
    if (!row || row.seq !== u.seq) rows.push((row = { t: u.t_exp / 3600, values: {}, tent: !!u.t_tentative, seq: u.seq }));
    row.values[u.name] = u.value;
  }
  return rows;
}

/** Current value of an exported variable (no fallback to records). */
function latest(r, name) {
  const v = val(r, name);
  return typeof v === 'number' ? v : undefined;
}

export function Dashboard({ r }) {
  useTicker(1000);
  const exp = experiment.value;
  const expKey = exp ? exp.folder || exp.name : '';
  const [rangeKey, setRangeKey] = useState('6h');
  const [zoom, setZoom] = useState(null); // [from, to] in s, or null
  const [hist, setHist] = useState(null); // HistoryRange + {from, to, follow, key}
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
  const loaded = hist && !hist.error ? hist : null;
  const stale = follow
    ? !loaded || loaded.follow !== true || loaded.key !== rangeKey || from - loaded.from > 0.05 * span || to - loaded.to > 0.05 * span
    : !loaded || loaded.from !== from || loaded.to !== to;
  // A new updates epoch: the live values restarted, reload the history.
  const reqKey = `${r.id}|${expKey}|${rangeKey}|${zoom ? zoom.join(',') : ''}|${r.updatesEpoch}`;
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
    // A little more than the window, so that the lines run to its edges.
    const pad = Math.max(0.05 * (w.to - w.from), 120);
    const lo = Math.max(0, w.from - pad), hi = w.to + pad;
    const pts = Math.min(1000, Math.max(100, Math.round(width.current)));
    // Following: no `to`, the backend answers up to its newest value.
    const q = `/experiments/current/history?device=${encodeURIComponent(r.id)}&names=${NAMES.join(',')}&from=${lo}${w.follow ? '' : `&to=${hi}`}&points=${pts}`;
    if (!exp) { setErr(null); setHist({ error: true, series: [], last_seq: 0 }); return; }
    get(q)
      .then((h) => { if (id === pending.current) { setErr(null); setHist({ ...h, from: w.from, to: w.to, lo, hi, follow: w.follow, key: rangeKey }); } })
      .catch((e) => { if (id === pending.current) { setErr(describe(e)); setHist({ error: true, series: [], last_seq: 0 }); } });
  }, [needLoad, reqKey]);

  const rows = useMemo(() => {
    if (!hist || hist.error) return [];
    return buildRows(hist, r.updates, hist.lo, follow ? Infinity : hist.hi);
  }, [hist, r.updates]);
  const xRange = useMemo(() => [from / 3600, to / 3600], [Math.round(from), Math.round(to)]);
  // A chart that had data stays when the window moves to where it has none.
  const seen = useRef({});
  const seenKey = `${r.id}|${expKey}`;
  if (seen.current.key !== seenKey) seen.current = { key: seenKey, names: new Set() };
  noteSeen(seen.current.names, rows);
  const charts = CHARTS.map((c) => ({ ...c, resolved: resolveSeries(c.series, seen.current.names) })).filter((c) => c.resolved.length);
  const tentative = rows.some((x) => x.tent);
  const onZoom = (a, b) => { if (b - a > 1 / 3600) setZoom([a * 3600, b * 3600]); };

  const od = latest(r, 'cycle.od');
  const odT = latest(r, 'cycle.od_target');
  const gr = latest(r, 'cycle.growth_rate');
  const ir = latest(r, 'hw.temp.ir');
  const ti = latest(r, 'hw.temp.internal');
  const te = latest(r, 'hw.temp.external');
  const tt = latest(r, 'thermostat.target');
  const stir = val(r, 'hw.stir.level');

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
    ${tentative && html`<${Banner} tone="warn">Some times are provisional: the clock was not confirmed. They are corrected once it is.<//>`}
    <div class="row rp-range">
      ${RANGES.map(([k, label]) => html`<button key=${k} class=${'btn' + (k === rangeKey ? ' primary' : '')} onClick=${() => { setRangeKey(k); setZoom(null); }}>${label}</button>`)}
      ${zoom && html`<button class="btn" onClick=${() => setZoom(null)}>Reset zoom</button>`}
      <span class="muted">${zoom ? 'Zoomed: ' : ''}${duration(from)} – ${duration(to)}${follow ? ' (following)' : ''}. Drag on a chart to zoom.</span>
    </div>
    ${err && html`<${Banner} tone="warn">History not available: ${err}<//>`}
    ${hist === null && html`<p class="muted">Loading history…</p>`}
    ${hist !== null && !charts.length && html`<p class="muted">No recorded data in this range. Charts appear when the reactor has recorded samples.</p>`}
    <div class="rp-charts" ref=${(el) => { if (el && el.clientWidth) width.current = el.clientWidth / 2; }}>
      ${charts.map((c) => html`<${Chart} key=${c.title} title=${c.title} unit=${c.unit} series=${c.resolved} rows=${rows} xRange=${xRange} onZoom=${onZoom} />`)}
    </div>`;
}
