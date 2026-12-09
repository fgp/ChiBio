// A reactor's phase (docs/UI-REDESIGN.md §4.1), derived from its status,
// its controllers and the calibration exports. No backend state of its own.
//
// Works on today's lifecycle (run start/stop) and on the model of
// UI-BACKEND.md B1 (reactors join once; scripts active / inactive).

import { val } from './store.js';

/** The script status of `name`, if attached. */
export function script(r, name) {
  return r.status?.scripts?.find((s) => s.name === name);
}

/** Whether a script is switched on (runs handlers, owns its resources). */
export function isActive(s) {
  if (!s) return false;
  const st = s.state?.state;
  return st !== 'inactive' && st !== 'failed' && st !== 'loaded';
}

/**
 * {key, label, tone, detail}: key is one of
 * absent, down, no_experiment, not_added, added, calibrating, calibrated,
 * regulating, paused, waiting, faulted.
 */
export function phase(r, experiment) {
  const st = r.status;
  const hal = r.entry?.hal_state?.state;
  if (!st) return { key: 'down', label: 'Not responding', tone: 'bad', detail: r.status_error?.message };
  if (hal === 'faulted') return { key: 'faulted', label: 'Faulted', tone: 'bad', detail: r.entry.hal_state.reason?.kind || '' };
  if (hal === 'absent') return { key: 'absent', label: 'Absent', tone: 'bad', detail: 'not plugged in' };
  const rs = st.run_state?.state;
  if (rs === 'waiting_for_reactor') return { key: 'waiting', label: 'Waiting for reactor', tone: 'warn' };
  if (rs === 'paused') return { key: 'paused', label: 'Paused', tone: 'warn', detail: st.run_state.reason };
  if (!experiment) return { key: 'no_experiment', label: 'No experiment', tone: 'off' };
  if (!st.joined) return { key: 'not_added', label: 'Not added', tone: 'off' };
  const cycle = script(r, 'cycle');
  const cal = script(r, 'od_calibration');
  if (isActive(cycle) && (rs === 'running' || rs === undefined)) return { key: 'regulating', label: 'Regulating', tone: 'ok' };
  if (isActive(cal)) {
    const s = val(r, 'od_calibration.status');
    return { key: 'calibrating', label: 'Calibrating', tone: 'info', detail: s ? String(s).replaceAll('_', ' ') : '' };
  }
  if (val(r, 'od_calibration.calibrated') === true) return { key: 'calibrated', label: 'Calibrated', tone: 'info' };
  // Today's lifecycle: a run that is stopped.
  if (rs === 'idle' || rs === 'stopping') return { key: 'added', label: 'Stopped', tone: 'off' };
  return { key: 'added', label: 'Added', tone: 'info' };
}

/** Attached scripts as controller dots: [{name, on, failed}]. */
export function controllers(r) {
  const running = r.status?.run_state?.state === 'running';
  return (r.status?.scripts || []).map((s) => ({
    name: s.name,
    on: running && isActive(s),
    failed: s.state?.state === 'failed',
    error: s.last_error?.message,
  }));
}
