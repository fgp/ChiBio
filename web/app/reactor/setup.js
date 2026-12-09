// Setup tab (docs/UI-REDESIGN.md §3.4): choose the scripts a reactor runs in
// the experiment and add it (once per experiment, UI-BACKEND.md B1).

import { html, useState, useEffect } from '../lib.js';
import { get, post, describe } from '../api.js';
import { Action, Badge, Banner, Card, KV, confirm, toast } from '../ui.js';
import { experiment, reactors } from '../store.js';
import { href } from '../main.js';

const libCache = new Map(); // reactor id -> Promise of the library listing

/** The script library of a reactor (GET /library), fetched once per reactor. */
export function loadLibrary(id) {
  if (!libCache.has(id)) {
    const p = get(`/reactors/${encodeURIComponent(id)}/library`);
    p.catch(() => libCache.delete(id));
    libCache.set(id, p);
  }
  return libCache.get(id);
}

/** `{lib, error}`: lib is null until loaded. */
export function useLibrary(r) {
  const [st, setSt] = useState({ lib: null, error: null });
  useEffect(() => {
    let live = true;
    loadLibrary(r.id).then((lib) => live && setSt({ lib, error: null }),
      (error) => live && setSt({ lib: null, error }));
    return () => { live = false; };
  }, [r.id]);
  return st;
}

const configOf = (lib, sel) => ({
  scripts: lib.filter((l) => sel.has(l.name)).map((l) => ({ name: l.name, source: { kind: 'library', path: l.path } })),
});

/** Validation of the selection by the backend (debounced): {errors, warnings} or null. */
function useValidation(r, lib, sel) {
  const [res, setRes] = useState(null);
  const [fail, setFail] = useState(null);
  useEffect(() => {
    let live = true;
    const t = setTimeout(async () => {
      try {
        const v = await post(`/reactors/${encodeURIComponent(r.id)}/validate`, configOf(lib, sel));
        if (live) { setRes(v); setFail(null); }
      } catch (e) { if (live) { setRes(null); setFail(describe(e)); } }
    }, 250);
    return () => { live = false; clearTimeout(t); };
  }, [r.id, lib, sel]);
  return { res, fail };
}

const msg = (p) => (p.script ? `${p.script}: ${p.message}` : p.message);

function AddForm({ r, lib }) {
  const [sel, setSel] = useState(() => new Set(lib.filter((l) => l.standard).map((l) => l.name)));
  const toggle = (n) => {
    const s = new Set(sel);
    s.has(n) ? s.delete(n) : s.add(n);
    setSel(s);
  };
  const { res, fail } = useValidation(r, lib, sel);
  const errors = res?.errors || [];
  const warnings = res?.warnings || [];
  const blocked = !res || errors.length > 0;
  const add = async () => {
    const config = configOf(lib, sel);
    const ok = await confirm('Add to the experiment',
      `Add ${r.entry?.slot || 'this reactor'} to the experiment "${experiment.value.name}" with: ${config.scripts.map((s) => s.name).join(', ')}. ` +
      'This is done once per experiment: the set of scripts cannot be changed afterwards. All scripts start switched off.',
      { ok: 'Add to experiment' });
    if (!ok) return;
    await post(`/reactors/${encodeURIComponent(r.id)}/join`, config);
    toast('Reactor added; all controllers are off', 'ok');
    // Switch tabs once the stream shows it (at most a few seconds), so the
    // Controllers tab does not first show the old "not added" state.
    for (let i = 0; i < 50 && !reactors.value[r.id]?.status?.joined; i++) await new Promise((ok) => setTimeout(ok, 100));
    location.hash = href('reactor', r.id, 'controllers');
  };
  const item = (l) => html`<label class="su-item">
    <input type="checkbox" checked=${sel.has(l.name)} disabled=${!!l.error} onChange=${() => toggle(l.name)} />
    <span><b>${l.title || l.name}</b> <span class="muted su-name">${l.name}</span>
      ${l.description && html`<span class="su-note">${l.description}</span>`}
      ${l.error && html`<span class="su-note su-error">Does not load: ${l.error}</span>`}</span></label>`;
  const std = lib.filter((l) => l.standard);
  const other = lib.filter((l) => !l.standard);
  return html`<${Card} title="Choose the scripts">
    <p class="muted">Each script is a controller that can be switched on and off later. The standard set is preselected.</p>
    <div class="su-group"><h4>Standard set</h4>${std.map(item)}</div>
    ${other.length > 0 && html`<div class="su-group"><h4>More scripts</h4>${other.map(item)}</div>`}
    ${fail && html`<${Banner} tone="bad">${fail}<//>`}
    ${errors.map((p) => html`<${Banner} tone="bad">${msg(p)}<//>`)}
    ${warnings.map((p) => html`<${Banner} tone="warn">${msg(p)}<//>`)}
    <div class="actions su-actions">
      <${Action} kind="primary" disabled=${blocked} run=${add}>Add to experiment<//>
    </div>
  <//>`;
}

function AddSection({ r }) {
  const { lib, error } = useLibrary(r);
  if (error) return html`<${Banner} tone="bad">Script library: ${describe(error)}<//>`;
  if (!lib) return html`<p class="muted">Loading the script library…</p>`;
  return html`<${AddForm} r=${r} lib=${lib} />`;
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
  return html`<${AddSection} r=${r} />`;
}
