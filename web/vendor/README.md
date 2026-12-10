# Vendored frontend libraries

Unmodified ES-module builds from the npm registry (only `sourceMappingURL`
comments removed), checked against the registry's `sha512` integrity of
each tarball. Licenses in `licenses/`. No build step: `web/index.html` maps
the bare imports with an import map.

| File | Package | Version | From the tarball |
|---|---|---|---|
| `preact.mjs` | preact | 11.3.0 | `dist/preact.mjs` |
| `preact-hooks.mjs` | preact | 11.3.0 | `hooks/dist/hooks.mjs` |
| `signals-core.mjs` | @preact/signals-core | 1.14.5 | `dist/signals-core.mjs` |
| `signals.mjs` | @preact/signals | 2.11.4 | `dist/signals.mjs` |
| `htm.mjs` | htm | 3.1.1 | `dist/htm.mjs` |
| `uPlot.esm.js`, `uPlot.min.css` | uplot | 1.6.32 | `dist/` |

To update: download the new tarball
(`https://registry.npmjs.org/<pkg>/-/<name>-<version>.tgz`), compare its
`sha512` with `dist.integrity` from `https://registry.npmjs.org/<pkg>/<version>`,
copy the same files, update this table.
