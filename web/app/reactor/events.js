// Events tab (E1, E2 basic): the reactor's non-sample records, newest first.

import { html, useState, useMemo } from '../lib.js';
import { Badge } from '../ui.js';
import { time, dateTime, words } from '../format.js';

const BAD = new Set(['script_error', 'script_failed', 'checkpoint_fallback', 'data_fallback']);

function kindOf(rec) { return rec.kind === 'event' ? rec.event : rec.kind; }

function details(rec) {
  const { seq, kind, source, slot, t_wall, t_exp, t_tentative, segment, event, data, ...rest } = rec;
  const body = kind === 'event' ? data : rest;
  if (body == null || (typeof body === 'object' && !Object.keys(body).length)) return '';
  return typeof body === 'string' ? body : JSON.stringify(body);
}

export function Events({ r }) {
  const [kind, setKind] = useState('');
  const [source, setSource] = useState('');
  const all = useMemo(() => r.records.filter((x) => x.kind !== 'sample'), [r.records]);
  const kinds = [...new Set(all.map(kindOf))].sort();
  const sources = [...new Set(all.map((x) => x.source))].sort();
  const rows = all.filter((x) => (!kind || kindOf(x) === kind) && (!source || x.source === source)).reverse();
  const sel = (v, set, opts, any) => html`<select value=${v} onChange=${(e) => set(e.target.value)}>
    <option value="">${any}</option>${opts.map((o) => html`<option value=${o}>${words(o)}</option>`)}</select>`;
  return html`<div class="card"><div class="card-body">
    <div class="row rp-filter">
      <label class="rp-secs">Kind ${sel(kind, setKind, kinds, 'all')}</label>
      <label class="rp-secs">Source ${sel(source, setSource, sources, 'all')}</label>
      <span class="muted">${rows.length} of ${all.length} (the latest ${r.records.length} records are kept in the browser)</span>
    </div>
    ${!rows.length ? html`<p class="muted">No events.</p>` : html`
    <div class="rp-scroll"><table class="table rp-events"><thead><tr><th>Time</th><th>Kind</th><th>Source</th><th>Details</th></tr></thead><tbody>
      ${rows.map((x) => {
        const k = kindOf(x);
        return html`<tr key=${x.seq} class=${BAD.has(k) ? 'rp-bad' : ''}>
          <td class="rp-nowrap" title=${dateTime(x.t_wall)}>${time(x.t_wall)}${x.t_tentative ? html` <${Badge} tone="warn" title="Clock unconfirmed">provisional<//>` : ''}</td>
          <td class="rp-nowrap">${BAD.has(k) ? html`<${Badge} tone="bad">${words(k)}<//>` : words(k)}</td>
          <td>${x.source}</td>
          <td class="rp-details">${details(x)}</td></tr>`;
      })}
    </tbody></table></div>`}
  </div></div>`;
}
