// Events tab (E1, E2): the reactor's non-sample records, newest first, filtered
// and paged by the server; new live records are prepended.

import { html, useState, useEffect, useRef } from '../lib.js';
import { get, describe } from '../api.js';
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

const PAGE = 100;
const KINDS = ['event', 'clock_confirmed', 'clock_unresolved'];

function query(kind, event, source, before) {
  const p = new URLSearchParams({ before_seq: String(before), limit: String(PAGE) });
  // kind filter: a record kind, or (prefix "event:") an event name
  if (kind) p.set('kinds', kind); else p.set('kinds', KINDS.join(','));
  if (event) p.set('events', event);
  if (source) p.set('sources', source);
  return p.toString();
}

export function Events({ r }) {
  const [kind, setKind] = useState('');
  const [event, setEvent] = useState('');
  const [source, setSource] = useState('');
  const [rows, setRows] = useState(null);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState(null);
  // Option lists: everything seen so far, so filters stay selectable.
  const [seen, setSeen] = useState({ events: new Set(), sources: new Set() });
  const gen = useRef(0);
  const newest = useRef(0);

  const remember = (recs) => setSeen((s) => {
    const ev = new Set(s.events), so = new Set(s.sources);
    for (const x of recs) { if (x.kind === 'event') ev.add(x.event); so.add(x.source); }
    return { events: ev, sources: so };
  });

  useEffect(() => {
    const id = ++gen.current;
    setRows(null); setErr(null);
    get(`/reactors/${encodeURIComponent(r.id)}/records?${query(kind, event, source, 0)}`)
      .then((p) => {
        if (id !== gen.current) return;
        setRows(p.records); setMore(p.records.length >= PAGE);
        newest.current = p.records.length ? p.records[0].seq : p.last_seq || 0;
        remember(p.records);
      })
      .catch((e) => id === gen.current && (setErr(describe(e)), setRows([])));
  }, [r.id, kind, event, source]);

  // Live: records beyond the newest loaded one that match the filters.
  useEffect(() => {
    if (rows === null) return;
    const fresh = r.records.filter((x) => x.kind !== 'sample' && x.seq > newest.current
      && (!kind || x.kind === kind) && (!event || x.event === event) && (!source || x.source === source));
    const top = r.records.length ? r.records[r.records.length - 1].seq : 0;
    if (fresh.length) {
      newest.current = Math.max(newest.current, top);
      setRows((old) => fresh.slice().reverse().concat(old));
      remember(fresh);
    } else if (top > newest.current) newest.current = top;
  }, [r.records, rows === null]);

  const loadOlder = async () => {
    if (busy || !rows?.length) return;
    setBusy(true);
    const id = gen.current;
    try {
      const p = await get(`/reactors/${encodeURIComponent(r.id)}/records?${query(kind, event, source, rows[rows.length - 1].seq)}`);
      if (id !== gen.current) return;
      setRows((old) => old.concat(p.records)); setMore(p.records.length >= PAGE); remember(p.records);
    } catch (e) { setErr(describe(e)); } finally { setBusy(false); }
  };

  const sel = (v, set, opts, any, label = words) => html`<select value=${v} onChange=${(e) => set(e.target.value)}>
    <option value="">${any}</option>${opts.map((o) => html`<option value=${o}>${label(o)}</option>`)}</select>`;
  const list = rows || [];
  return html`<div class="card"><div class="card-body">
    <div class="row rp-filter">
      <label class="rp-secs">Kind ${sel(kind, setKind, KINDS, 'all')}</label>
      <label class="rp-secs">Event ${sel(event, setEvent, [...seen.events].sort(), 'all')}</label>
      <label class="rp-secs">Source ${sel(source, setSource, [...seen.sources].sort(), 'all', (x) => x)}</label>
      <span class="muted">${rows === null ? 'Loading…' : `${list.length} shown, newest first`}</span>
    </div>
    ${err && html`<p class="rp-bad">${err}</p>`}
    ${rows !== null && !list.length ? html`<p class="muted">No events.</p>` : html`
    <div class="rp-scroll"><table class="table rp-events"><thead><tr><th>Time</th><th>Kind</th><th>Source</th><th>Details</th></tr></thead><tbody>
      ${list.map((x) => {
        const k = kindOf(x);
        return html`<tr key=${x.seq} class=${BAD.has(k) ? 'rp-bad' : ''}>
          <td class="rp-nowrap" title=${dateTime(x.t_wall)}>${time(x.t_wall)}${x.t_tentative ? html` <${Badge} tone="warn" title="Clock unconfirmed">provisional<//>` : ''}</td>
          <td class="rp-nowrap">${BAD.has(k) ? html`<${Badge} tone="bad">${words(k)}<//>` : words(k)}</td>
          <td>${x.source}</td>
          <td class="rp-details">${details(x)}</td></tr>`;
      })}
    </tbody></table></div>`}
    ${more && html`<p><button class="btn" disabled=${busy} onClick=${loadOlder}>${busy ? 'Loading…' : 'Load older'}</button></p>`}
  </div></div>`;
}
