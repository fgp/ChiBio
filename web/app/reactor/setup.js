// Setup tab (docs/UI-REDESIGN.md §3.4): choose the scripts a reactor runs in
// the experiment and add it (once per experiment, UI-BACKEND.md B1).

import { html, useState } from '../lib.js';
import { post } from '../api.js';
import { Action, Badge, Banner, Card, KV, confirm, toast } from '../ui.js';
import { experiment } from '../store.js';
import { href } from '../main.js';

/** The script library (scripts/std): there is no listing endpoint, so this is static. */
export const LIBRARY = [
  { name: 'thermostat', path: 'std/thermostat.rhai', std: true, owns: ['heater'],
    title: 'Thermostat', note: 'Keeps the culture at the target temperature (heater).' },
  { name: 'od_calibration', path: 'std/od_calibration.rhai', std: true, owns: ['stir'],
    title: 'OD calibration', note: 'Measures the OD zero with medium in the vial. The cycle cannot be switched on before this has been done.' },
  { name: 'cycle', path: 'std/cycle.rhai', std: true, owns: ['stir', 'pump1', 'pump2'], needs: ['od_calibration'],
    title: 'Cycle', note: 'The experiment cycle every minute: OD measurement, turbidostat / chemostat regulation, pumps, stirring, fluorescence.' },
  { name: 'light', path: 'std/light.rhai', owns: ['led_a..led_g', 'laser'], needs: ['cycle'],
    title: 'Light', note: 'One chosen LED (or the laser) is on between the end of a measurement and the next cycle.' },
  { name: 'c1', path: 'std/custom/c1.rhai', owns: ['led_d', 'led_f'], needs: ['cycle'],
    title: 'C1: optogenetic control', note: 'Integral control of the FP1 emission with a green (LEDD) and a red (LEDF) LED. Needs FP1 enabled in the cycle.' },
  { name: 'c2', path: 'std/custom/c2.rhai', owns: ['uv'], needs: ['cycle'],
    title: 'C2: UV growth-rate control', note: 'UV integral control of the growth rate. Needs zigzag on in the cycle.' },
  { name: 'c3', path: 'std/custom/c3.rhai', owns: ['uv'], needs: ['cycle'],
    title: 'C3: UV growth-rate control (mark 2)', note: 'C2 plus a second integrator and an exponential output map. Needs zigzag on in the cycle.' },
  { name: 'c4', path: 'std/custom/c4.rhai', owns: ['uv'], needs: ['cycle'],
    title: 'C4: exponentially increasing UV', note: 'UV rises exponentially with the time since the program started.' },
  { name: 'c5', path: 'std/custom/c5.rhai', owns: ['uv'], needs: ['cycle'],
    title: 'C5: UV dosing, doubling dose', note: 'A UV dose every 300 cycles, doubling each time.' },
  { name: 'c6', path: 'std/custom/c6.rhai', owns: ['uv'], needs: ['cycle'],
    title: 'C6: UV dosing, constant dose', note: 'Like C5, but the dose stops doubling after the third doubling.' },
];

export const libraryEntry = (name) => LIBRARY.find((l) => l.name === name);

/** Problems with a selection: [{tone, text}]. */
function problems(sel) {
  const out = [];
  const has = (n) => sel.has(n);
  for (const l of LIBRARY) {
    if (!has(l.name)) continue;
    for (const n of l.needs || []) {
      if (!has(n)) out.push({ tone: 'bad', text: `${l.title} needs ${libraryEntry(n).title}.` });
    }
  }
  // Resource conflicts (two attached scripts owning the same thing).
  const owners = {};
  for (const l of LIBRARY) {
    if (!has(l.name)) continue;
    for (const o of l.owns) (owners[o] ||= []).push(l);
  }
  if (has('light') && has('c1')) {
    out.push({ tone: 'warn', text: 'Light and C1 both control LEDD and LEDF: only one of them can be switched on at a time.' });
  }
  const uv = (owners.uv || []).map((l) => l.name.toUpperCase());
  if (uv.length > 1) {
    out.push({ tone: 'warn', text: `${uv.join(', ')} all control the UV LED: only one of them can be switched on at a time.` });
  }
  return out;
}

function AddForm({ r }) {
  const [sel, setSel] = useState(() => new Set(LIBRARY.filter((l) => l.std).map((l) => l.name)));
  const toggle = (n) => {
    const s = new Set(sel);
    s.has(n) ? s.delete(n) : s.add(n);
    setSel(s);
  };
  const probs = problems(sel);
  const blocked = probs.some((p) => p.tone === 'bad') || sel.size === 0;
  const add = async () => {
    const names = LIBRARY.filter((l) => sel.has(l.name)).map((l) => l.name);
    const ok = await confirm('Add to the experiment',
      `Add ${r.entry?.slot || 'this reactor'} to the experiment "${experiment.value.name}" with: ${names.join(', ')}. ` +
      'This is done once per experiment: the set of scripts cannot be changed afterwards. All scripts start switched off.',
      { ok: 'Add to experiment' });
    if (!ok) return;
    const scripts = LIBRARY.filter((l) => sel.has(l.name)).map((l) => ({ name: l.name, source: { kind: 'library', path: l.path } }));
    await post(`/reactors/${encodeURIComponent(r.id)}/join`, { scripts });
    toast('Reactor added; all controllers are off', 'ok');
    location.hash = href('reactor', r.id, 'controllers');
  };
  const group = (title, items) => html`<div class="su-group"><h4>${title}</h4>
    ${items.map((l) => html`<label class="su-item">
      <input type="checkbox" checked=${sel.has(l.name)} onChange=${() => toggle(l.name)} />
      <span><b>${l.title}</b> <span class="muted su-name">${l.name}</span>
        <span class="su-note">${l.note}</span></span></label>`)}</div>`;
  return html`<${Card} title="Choose the scripts">
    <p class="muted">Each script is a controller that can be switched on and off later. The standard set is preselected.</p>
    ${group('Standard set', LIBRARY.filter((l) => l.std))}
    ${group('Light', LIBRARY.filter((l) => l.name === 'light'))}
    ${group('Custom programs', LIBRARY.filter((l) => /^c\d$/.test(l.name)))}
    ${probs.map((p) => html`<${Banner} tone=${p.tone}>${p.text}<//>`)}
    <div class="actions su-actions">
      <${Action} kind="primary" disabled=${blocked} run=${add}>Add to experiment<//>
    </div>
  <//>`;
}

export function Setup({ r }) {
  const exp = experiment.value;
  const st = r.status;
  if (!st) return html`<${Banner} tone="bad">The reactor process does not respond.<//>`;
  if (st.joined) {
    const cfg = st.run_config?.scripts || [];
    return html`<${Card} title="Setup of this experiment">
      <p>This reactor is part of ${exp ? html`the experiment <b>${exp.name}</b>` : 'the experiment'}. The set of scripts is fixed for this experiment.
        Switch them on and off on the <a href=${href('reactor', r.id, 'controllers')}>Controllers</a> tab.</p>
      <table class="su-table">
        <thead><tr><th>Script</th><th>Source</th></tr></thead>
        <tbody>${cfg.map((s) => html`<tr><td><b>${s.name}</b></td>
          <td class="muted">${s.source?.kind === 'library' ? s.source.path : JSON.stringify(s.source)}
            ${s.source?.kind === 'library' && html` <${Badge} tone="off">library<//>`}</td></tr>`)}</tbody>
      </table>
    <//>`;
  }
  if (!exp) {
    return html`<${Card} title="Setup">
      <p>There is no experiment yet. A reactor can only be added to a running experiment.</p>
      <a class="btn primary" href=${href('experiments')}>Go to Experiments</a>
    <//>`;
  }
  return html`<${AddForm} r=${r} />`;
}
