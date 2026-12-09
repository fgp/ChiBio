// Reactor page: header, tabs (docs/UI-REDESIGN.md §4.2).

import { html } from '../lib.js';
import { reactors, experiment } from '../store.js';
import { Badge, Banner, openDialog, toast } from '../ui.js';
import { put, describe } from '../api.js';
import { reactorName } from '../format.js';
import { phase } from '../phase.js';
import { href } from '../main.js';
import { Dashboard } from '../reactor/dashboard.js';
import { Manual } from '../reactor/manual.js';
import { Events } from '../reactor/events.js';

const TABS = [
  ['dashboard', 'Dashboard'],
  ['controllers', 'Controllers'],
  ['calibration', 'Calibration'],
  ['manual', 'Manual'],
  ['setup', 'Setup'],
  ['events', 'Events'],
];

function renameDialog(r) {
  return openDialog('Rename the reactor', (close) => {
    const save = async (name) => {
      try {
        await put(`/reactors/${encodeURIComponent(r.id)}/name`, { name: name.trim() || null });
        close(true);
      } catch (e) { toast(describe(e), 'error'); }
    };
    return html`<form onSubmit=${(e) => { e.preventDefault(); save(e.target.elements.name.value); }}>
      <label class="field"><span>Name (empty: use the slot)</span>
        <input name="name" type="text" maxlength="40" value=${r.entry?.name || ''} autofocus /></label>
      <div class="actions">
        <button type="button" class="btn" onClick=${() => close()}>Cancel</button>
        <button type="submit" class="btn primary">Save</button>
      </div></form>`;
  });
}

function Placeholder({ what }) {
  return html`<div class="card"><div class="card-body muted">${what} comes with the controller update.</div></div>`;
}

export function ReactorPage({ id, tab }) {
  const r = reactors.value[id];
  if (!r) {
    return html`<${Banner} tone="warn">No reactor with the ID ${id}. It may be unplugged or not detected yet.
      <a href="#/">Back to the overview</a><//>`;
  }
  const ph = phase(r, experiment.value);
  const t = TABS.some(([k]) => k === tab) ? tab : 'dashboard';
  let body;
  switch (t) {
    case 'dashboard': body = html`<${Dashboard} r=${r} />`; break;
    case 'manual': body = html`<${Manual} r=${r} />`; break;
    case 'events': body = html`<${Events} r=${r} />`; break;
    case 'controllers': body = html`<${Placeholder} what="The controllers page" />`; break;
    case 'calibration': body = html`<${Placeholder} what="Calibration" />`; break;
    default: body = html`<${Placeholder} what="Setup" />`;
  }
  return html`<div class="rp">
    <header class="rp-head">
      <h1>${reactorName(r)}</h1>
      <button class="btn small" onClick=${() => renameDialog(r)} title="Rename">Rename</button>
      ${r.entry?.slot && html`<${Badge} tone="off">${r.entry.slot}<//>`}
      <${Badge} tone=${ph.tone} title=${ph.detail}>${ph.label}<//>
      <span class="muted rp-id">${r.id}</span>
    </header>
    ${!r.status && html`<${Banner} tone="bad">The reactor process does not respond${r.status_error?.message ? `: ${r.status_error.message}` : ''}.<//>`}
    <nav class="rp-tabs">
      ${TABS.map(([k, label]) => html`<a class=${'rp-tab ' + (k === t ? 'active' : '')} href=${href('reactor', id, k)}>${label}</a>`)}
    </nav>
    <div class="rp-body stack">${body}</div>
  </div>`;
}
