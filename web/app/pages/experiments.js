// Experiments page (X1–X4). Notes (X6) wait for backend B7.
import { html, useState, useEffect, useCallback } from '../lib.js';
import { get, post, put, describe, BASE } from '../api.js';
import { Action, Badge, Banner, Card, KV, openDialog, confirm, toast, useTicker } from '../ui.js';
import { reactorList, reactors, experiment, timeStatus, deviceNow } from '../store.js';
import { dateTime, duration, reactorName } from '../format.js';
import { href } from '../main.js';

const TRUST = {
  synced: 'synchronised (NTP)',
  user_confirmed: 'confirmed by a user',
  unconfirmed: 'not confirmed (times are tentative)',
};

/** The name to show for a device in an experiment. */
function deviceLabel(exp, id) {
  const live = reactors.value[id];
  return exp?.reactor_names?.[id] || (live ? reactorName(live) : `Reactor …${id.slice(-4)}`);
}

function csvUrl(folder, device, includeUnresolved) {
  const q = new URLSearchParams({ device });
  if (includeUnresolved) q.set('include_unresolved', 'true');
  return `${BASE}/experiments/${encodeURIComponent(folder)}/export.csv?${q}`;
}

// --- X1: create ------------------------------------------------------------------

export function newExperimentDialog() {
  return openDialog('New experiment', (close) => html`<${NewExperimentForm} close=${close} />`);
}

function NewExperimentForm({ close }) {
  {
    const [name, setName] = useState('');
    useTicker(1000);
    const unconfirmed = timeStatus.value?.trust === 'unconfirmed';
    const trimmed = name.trim();
    const valid = trimmed.length >= 1 && trimmed.length <= 200;
    const browser = Date.now();
    const device = deviceNow();
    const diff = (browser - device) / 1000;
    const create = async () => {
      await post('/experiments', { name: trimmed, confirm_time: unconfirmed ? Date.now() : null });
      toast(`Experiment "${trimmed}" created`, 'ok');
      close(true);
      location.hash = href();
    };
    return html`
      <label class="field"><span>Name (1–200 characters)</span>
        <input type="text" value=${name} maxlength="200" autofocus placeholder="e.g. Growth curve, strain A"
          onInput=${(e) => setName(e.target.value)}
          onKeyDown=${(e) => { if (e.key === 'Enter' && valid) e.target.closest('.dialog').querySelector('.btn.primary')?.click(); }} />
      </label>
      ${unconfirmed
        ? html`<${Banner} tone="warn">The device clock is not confirmed. Creating the experiment
            confirms this browser's time as the device time.<//>
          <${KV} rows=${[
            ['This browser', new Date(browser).toLocaleString()],
            ['Device', new Date(device).toLocaleString()],
            ['Difference', Math.abs(diff) < 1 ? 'less than a second' : duration(Math.abs(diff)) + (diff > 0 ? ' (device behind)' : ' (device ahead)')],
          ]} />`
        : html`<p class="muted">Clock: ${TRUST[timeStatus.value?.trust] || 'unknown'}.</p>`}
      <div class="actions">
        <button class="btn" onClick=${() => close()}>Cancel</button>
        <${Action} kind="primary" disabled=${!valid} run=${create}>${unconfirmed ? "Confirm time and create" : 'Create'}<//>
      </div>`;
  }
}

// --- X2: end -----------------------------------------------------------------------

export async function endExperiment() {
  const exp = experiment.value;
  const joined = reactorList.value.filter((r) => r.status?.joined);
  const running = joined.filter((r) => r.status?.run_state?.state === 'running');
  const ok = await openDialog('End experiment', (close) => html`
    <p>End "<strong>${exp?.name ?? 'the current experiment'}</strong>"? This cannot be undone;
      data stays available for export.</p>
    ${joined.length > 0 && html`<p>Reactors that are part of it:</p>
      <ul>${joined.map((r) => html`<li>${reactorName(r)}${running.includes(r) && html` <${Badge} tone="warn">running, will be stopped<//>`}</li>`)}</ul>`}
    ${running.length > 0 && html`<p><strong>${running.length === 1 ? '1 reactor is' : `${running.length} reactors are`} running</strong>
      and will be stopped.</p>`}
    <div class="actions">
      <button class="btn" onClick=${() => close(false)}>Cancel</button>
      <${Action} kind="danger" run=${async () => { await post('/experiments/current/end'); close(true); }}>End experiment<//>
    </div>`);
  if (ok) toast('Experiment ended', 'ok');
}

// --- page ------------------------------------------------------------------------------

function RenameField({ exp, id, onSaved }) {
  const current = exp.reactor_names?.[id] || '';
  const [v, setV] = useState(current);
  useEffect(() => setV(current), [current]);
  const dirty = v.trim() !== current;
  const save = async () => { await put(`/reactors/${encodeURIComponent(id)}/name`, { name: v.trim() || null }); onSaved?.(); };
  return html`<div class="row">
    <input type="text" value=${v} maxlength="100" placeholder=${deviceLabel({}, id)} aria-label="Name"
      onInput=${(e) => setV(e.target.value)}
      onKeyDown=${(e) => { if (e.key === 'Enter' && dirty) e.target.nextElementSibling?.click(); }} />
    <${Action} small disabled=${!dirty} run=${save} done="Name saved">Save<//>
  </div>`;
}

function CsvLinks({ exp, unresolved }) {
  return html`<span class="csv-links">${exp.devices.map((d) =>
    html`<a class="btn small" href=${csvUrl(exp.folder, d, unresolved)} download>${deviceLabel(exp, d)} CSV</a>`)}</span>`;
}

function CurrentCard({ exp, reload }) {
  useTicker(10000);
  const [unresolved, setUnresolved] = useState(false);
  return html`<${Card} title=${exp.name} class="exp-current"
      actions=${html`<${Badge} tone="ok">current<//><button class="btn small" onClick=${endExperiment}>End experiment</button>`}>
    <${KV} rows=${[
      ['Created', dateTime(exp.created)],
      ['Age', duration((deviceNow() - exp.created) / 1000)],
      ['Folder', html`<code>${exp.folder}</code>`],
      ['Clock at creation', TRUST[exp.created_clock] || exp.created_clock],
    ]} />
    <h4>Reactors</h4>
    ${exp.devices.length === 0
      ? html`<p class="muted">No reactor has joined yet. Reactors join when they are started in this experiment.</p>`
      : html`<table class="table"><thead><tr><th>Reactor</th><th>Name in this experiment</th><th>Data</th></tr></thead><tbody>
          ${exp.devices.map((d) => html`<tr key=${d}>
            <td>${deviceLabel(exp, d)}<div class="muted small-id">${d}</div></td>
            <td><${RenameField} exp=${exp} id=${d} onSaved=${reload} /></td>
            <td><a class="btn small" href=${csvUrl(exp.folder, d, unresolved)} download>CSV</a></td>
          </tr>`)}
        </tbody></table>
        <label class="row check"><input type="checkbox" checked=${unresolved}
          onChange=${(e) => setUnresolved(e.target.checked)} />
          Include unresolved data (tentative timestamps that were not yet confirmed)</label>`}
  <//>`;
}

export function Experiments() {
  const [list, setList] = useState(null);
  const [error, setError] = useState(null);
  const cur = experiment.value;
  const reload = useCallback(async () => {
    try { setList(await get('/experiments')); setError(null); } catch (e) { setError(describe(e)); }
  }, []);
  // Reload when the current experiment changes (created, ended, renamed devices).
  const key = cur ? `${cur.folder ?? cur.name}|${cur.devices?.length ?? 0}` : '';
  useEffect(() => { reload(); }, [key, reload]);
  useEffect(() => { const t = setInterval(reload, 15000); return () => clearInterval(t); }, [reload]);

  const current = list?.find((e) => e.current);
  const past = (list || []).filter((e) => !e.current).sort((a, b) => b.created - a.created);

  return html`<div class="experiments stack">
    <div class="row page-head"><h1>Experiments</h1>
      ${!cur && html`<button class="btn primary" onClick=${newExperimentDialog}>New experiment</button>`}</div>
    ${error && html`<${Banner} tone="bad">Could not load experiments: ${error}<//>`}
    ${!list && !error && html`<p class="muted">Loading…</p>`}
    ${list && !current && html`<${Banner} tone="info">No experiment is running. Create one to start recording data.<//>`}
    ${current && html`<${CurrentCard} exp=${current} reload=${reload} />`}
    ${list && html`<${Card} title="Past experiments">
      ${past.length === 0 ? html`<p class="muted">None yet.</p>` : html`<div class="table-scroll"><table class="table">
        <thead><tr><th>Name</th><th>Created</th><th>Ended</th><th>Duration</th><th>Reactors</th><th>CSV</th></tr></thead>
        <tbody>${past.map((e) => html`<tr key=${e.folder}>
          <td title=${e.folder}>${e.name}</td>
          <td>${dateTime(e.created)}</td>
          <td>${e.ended ? dateTime(e.ended) : html`<span class="muted">not recorded</span>`}</td>
          <td>${e.ended ? duration((e.ended - e.created) / 1000) : '–'}</td>
          <td>${e.devices.length}</td>
          <td>${e.devices.length ? html`<${CsvLinks} exp=${e} unresolved=${false} />` : '–'}</td>
        </tr>`)}</tbody></table></div>`}
    <//>`}
  </div>`;
}
