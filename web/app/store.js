// The live state, fed by /api/v2/stream (crates/chibio-web/src/stream.rs).
//
// `reactors.value` maps device ID → reactor:
//   { id, entry, status, status_error, vars: {name: {meta, value, updated}},
//     varsVersion, updates: [{seq, t_exp, t_tentative, name, value}], lastSeq,
//     updatesEpoch, t_exp }
// `updates` are the recorded values after a history's `last_seq` (B9);
// `updatesEpoch` changes when they start again (then reload the history).
// Each change replaces the reactor object (and the map), so components that
// read a signal re-render.

import { signal, computed, batch } from './lib.js';
import { BASE } from './api.js';

/** 'connecting' | 'live' | 'lost' */
export const conn = signal('connecting');
export const health = signal(null);
export const healthError = signal(null);
export const reactors = signal({});
/** Device time (epoch ms) at `nowAt` (performance.now()). */
export const clock = signal({ now: null, at: 0 });
/** Seconds since the last stream message. */
export const lastMessageAt = signal(0);

/** This stream connection's manual-control session id (null until the
 *  `session` event; a reconnect gets a new one). */
export const manualSession = signal(null);
/** Device ID → { held: [namespace], error } from the `manual` events. */
export const manualHeld = signal({});

/** Variable updates kept per reactor in the browser. */
const KEEP_UPDATES = 5000;

export const experiment = computed(() => health.value?.experiment ?? null);
export const timeStatus = computed(() => health.value?.time ?? null);

/** Reactors ordered by slot (absent ones last). */
export const reactorList = computed(() =>
  Object.values(reactors.value).sort((a, b) =>
    (a.entry.slot || 'Z').localeCompare(b.entry.slot || 'Z') || a.id.localeCompare(b.id)));

function varsMap(snapshot) {
  const m = {};
  for (const v of snapshot?.vars || []) m[v.meta.name] = v;
  return m;
}

let epochs = 0;

function fromSnap(id, r) {
  return {
    id,
    entry: r.entry,
    status: r.status,
    status_error: r.status_error,
    vars: varsMap(r.vars),
    varsVersion: r.vars?.version ?? 0,
    updates: r.updates || [],
    lastSeq: r.last_seq || 0,
    // A snapshot (or resync) may follow a gap: a new epoch, reload histories.
    updatesEpoch: ++epochs,
    t_exp: r.status?.t_exp ?? null,
    t_exp_at: performance.now(),
  };
}

function update(id, f) {
  const cur = reactors.value[id];
  if (!cur) return;
  reactors.value = { ...reactors.value, [id]: f(cur) };
}

const handlers = {
  session(d) {
    batch(() => {
      manualSession.value = d.session;
      manualHeld.value = {};
    });
  },
  manual(d) {
    manualHeld.value = { ...manualHeld.value, [d.device]: { held: d.held || [], error: d.error || null } };
  },
  snapshot(d) {
    const rs = {};
    for (const [id, r] of Object.entries(d.reactors || {})) rs[id] = fromSnap(id, r);
    batch(() => {
      health.value = d.health;
      healthError.value = d.health_error;
      reactors.value = rs;
      if (d.health?.time?.now) clock.value = { now: d.health.time.now, at: performance.now() };
      conn.value = 'live';
    });
  },
  system(d) {
    batch(() => {
      health.value = d.health;
      healthError.value = d.error;
    });
  },
  reactor(d) {
    const cur = reactors.value[d.device];
    const base = cur || fromSnap(d.device, { entry: d.entry });
    reactors.value = {
      ...reactors.value,
      [d.device]: { ...base, entry: d.entry, status: d.status, status_error: d.status_error },
    };
  },
  vars(d) {
    update(d.device, (r) => ({ ...r, vars: varsMap(d.vars), varsVersion: d.vars.version }));
  },
  values(d) {
    update(d.device, (r) => {
      const vars = { ...r.vars };
      for (const [name, v] of Object.entries(d.values)) {
        if (vars[name]) vars[name] = { ...vars[name], value: v.value, updated: v.updated };
      }
      return { ...r, vars, varsVersion: d.version };
    });
  },
  updates(d) {
    update(d.device, (r) => {
      const old = d.reset ? [] : r.updates;
      const updates = old.concat(d.updates).slice(-KEEP_UPDATES);
      return { ...r, updates, lastSeq: d.last_seq, updatesEpoch: d.reset ? ++epochs : r.updatesEpoch };
    });
  },
  gone(d) {
    const { [d.device]: _, ...rest } = reactors.value;
    reactors.value = rest;
  },
  clock(d) {
    const at = performance.now();
    batch(() => {
      if (d.now) clock.value = { now: d.now, at };
      let changed = false;
      const rs = { ...reactors.value };
      for (const [id, t] of Object.entries(d.t_exp || {})) {
        if (rs[id] && rs[id].t_exp !== t) {
          rs[id] = { ...rs[id], t_exp: t, t_exp_at: at };
          changed = true;
        }
      }
      if (changed) reactors.value = rs;
    });
  },
};

let source = null;

/** Opens the stream (EventSource reconnects by itself). */
export function connect() {
  if (source) return;
  source = new EventSource(BASE + '/stream');
  for (const [name, f] of Object.entries(handlers)) {
    source.addEventListener(name, (ev) => {
      lastMessageAt.value = performance.now();
      try {
        f(JSON.parse(ev.data));
      } catch (e) {
        console.error('stream event', name, e);
      }
    });
  }
  source.onerror = () => {
    conn.value = 'lost';
    manualSession.value = null;
  };
}

/** Device time now (ms), extrapolated from the last clock event. */
export function deviceNow() {
  const c = clock.peek();
  return c.now == null ? Date.now() : c.now + (performance.now() - c.at);
}

/** A reactor's experiment time now (s), extrapolated while it is in the experiment. */
export function tExpNow(r) {
  if (r.t_exp == null) return null;
  const rs = r.status?.run_state?.state;
  return rs === 'joined' || rs === 'paused' ? r.t_exp + (performance.now() - r.t_exp_at) / 1000 : r.t_exp;
}

/** The value of variable `name` of reactor `r`, or undefined. */
export function val(r, name) {
  return r?.vars?.[name]?.value;
}
