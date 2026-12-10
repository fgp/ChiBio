// Number, time and name formatting.

export function num(v, digits = 2) {
  if (v === null || v === undefined || Number.isNaN(v)) return '–';
  if (typeof v !== 'number') return String(v);
  return v.toFixed(digits);
}

/** "3 h 12 min", "45 s", "2 d 4 h". */
export function duration(s) {
  if (s === null || s === undefined) return '–';
  s = Math.max(0, Math.floor(s));
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  if (d) return `${d} d ${h} h`;
  if (h) return `${h} h ${m} min`;
  if (m) return `${m} min ${s % 60} s`;
  return `${s} s`;
}

/** Local date and time of an epoch ms. */
export function dateTime(ms) {
  if (!ms) return '–';
  return new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

export function time(ms) {
  if (!ms) return '–';
  return new Date(ms).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

/** "5 s ago", "3 min ago". */
export function ago(ms, now = Date.now()) {
  if (!ms) return 'never';
  const s = (now - ms) / 1000;
  return s < 1 ? 'just now' : `${duration(s)} ago`;
}

/** A reactor's display name: its name, else the slot, else the ID tail. */
export function reactorName(r) {
  return r.entry?.name || r.status?.name || (r.entry?.slot ? `Reactor ${r.entry.slot}` : `Reactor …${r.id.slice(-4)}`);
}

/** Tagged enum (`{state: "x", ...}`) as a word. */
export function words(s) {
  return String(s || '').replaceAll('_', ' ');
}
