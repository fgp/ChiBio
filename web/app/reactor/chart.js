// A uPlot line chart over rows [{t (h), values, seg, tent}], with series
// given as {names: [candidate variable names], label, color, dash}.
// The first candidate that has data is plotted.

import { html, useRef, useEffect, useMemo } from '../lib.js';
import uPlot from 'uplot';

export const COLORS = ['#2c6e8f', '#c2571a', '#2f8f46', '#8a4fb0', '#b3261e', '#6b7783'];

/** Resolves each series spec to the first candidate with data. */
export function resolveSeries(specs, rows) {
  const out = [];
  specs.forEach((s, i) => {
    const name = s.names.find((n) => rows.some((r) => typeof r.values[n] === 'number'));
    if (name) out.push({ ...s, name, color: s.color || COLORS[i % COLORS.length] });
  });
  return out;
}

function toData(series, rows) {
  const xs = rows.map((r) => r.t);
  return [xs, ...series.map((s) => rows.map((r) => {
    const v = r.values[s.name];
    return typeof v === 'number' && Number.isFinite(v) ? v : null;
  }))];
}

/** Vertical dashed lines where the segment (restart) changes. */
function segmentHook(rowsRef) {
  return (u) => {
    const rows = rowsRef.current;
    const ctx = u.ctx;
    ctx.save();
    ctx.strokeStyle = '#b0b8c0';
    ctx.setLineDash([4, 4]);
    for (let i = 1; i < rows.length; i++) {
      if (rows[i].seg !== rows[i - 1].seg) {
        const x = Math.round(u.valToPos(rows[i].t, 'x', true));
        ctx.beginPath();
        ctx.moveTo(x, u.bbox.top);
        ctx.lineTo(x, u.bbox.top + u.bbox.height);
        ctx.stroke();
      }
    }
    ctx.restore();
  };
}

export function Chart({ title, unit, series, rows, height = 220 }) {
  const el = useRef();
  const plot = useRef();
  const rowsRef = useRef(rows);
  rowsRef.current = rows;
  const key = series.map((s) => s.name).join('|');
  const data = useMemo(() => toData(series, rows), [key, rows]);
  const dataRef = useRef(data);
  dataRef.current = data;

  useEffect(() => {
    const box = el.current;
    if (!box) return;
    const opts = {
      width: Math.max(box.clientWidth, 200),
      height,
      scales: { x: { time: false } },
      legend: { live: true },
      cursor: { drag: { x: true, y: false } },
      axes: [
        { label: 'experiment time (h)', stroke: '#687684', grid: { stroke: '#eceff2' } },
        { label: unit, stroke: '#687684', grid: { stroke: '#eceff2' }, size: 56 },
      ],
      series: [
        {},
        ...series.map((s) => ({
          label: s.label, stroke: s.color, width: 2, spanGaps: true, points: { show: false },
          dash: s.dash ? [6, 4] : undefined,
        })),
      ],
      hooks: { draw: [segmentHook(rowsRef)] },
    };
    const u = new uPlot(opts, dataRef.current, box);
    plot.current = u;
    const ro = new ResizeObserver(() => {
      const w = Math.max(box.clientWidth, 200);
      if (w !== u.width) u.setSize({ width: w, height });
    });
    ro.observe(box);
    return () => { ro.disconnect(); u.destroy(); plot.current = null; };
  }, [key, unit, height]);

  useEffect(() => { plot.current?.setData(data); }, [data]);

  return html`<section class="card rp-chart">
    <header><h3>${title}</h3></header>
    <div class="card-body"><div ref=${el} class="rp-chart-box"></div></div>
  </section>`;
}
