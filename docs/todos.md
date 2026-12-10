# Todos

Future enhancements (not bugs; suspected bugs go to docs/openissues.md).

## Web UI: event log view
The new web UI has no events tab: the UI holds no business logic and does
not read records or event logs (CLAUDE.md, "Design assumptions"). A log
view of a reactor's non-sample records (events, script logs, warnings) is
wanted later. It needs a backend extension first: an API that serves the
log for display (server-side filters by event name and source, paging, live
tail, and the list of distinct names and sources per experiment), so the UI
only displays what it gets. (User, 2026-12-09.)

## Variable metadata: declaration order
The `variables` snapshot is sorted by name, so the UI takes the field order
from the library listing, which lists options before exports; groups then
come out in the wrong order (e.g. thermostat's "At target" before
"Temperature"). Add an `order` to `VarMeta`, or order groups by first
declaration across options and exports. (Web session, 2026-12-10.)

## Readable owner in `ResourceBusy` for manual sessions
The message reads "pump2 is controlled by manual:web-14eeb8-…". A wording for
people ("another browser page (manual control)") would be better for
display; keep `owner` as it is. (Web session, 2026-12-10.)

## Units for the fluorescence exports
`cycle.fpN_base`, `fpN_emit1` and `fpN_emit2` have no unit; "counts" and
"ratio to base" would help. (Web session, 2026-12-10.)

## Browser connection limit for the live stream
Each browser tab holds one SSE connection, and browsers allow 6 connections
per host over HTTP/1.1: with 6 or more tabs open on the device, further tabs
hang. Options: HTTP/2 (needs TLS in browsers), or one shared stream per
browser across its tabs (BroadcastChannel; note that B8 ties manual
sessions to a stream connection). Needs a decision. (Web session,
2026-12-10.)

## Simulated experiments from the web UI
Users who change a control script should be able to try it on a simulated
experiment in accelerated time and watch it in the web UI, and to act on the
simulated culture while it runs: inoculate, dilute and so on. Today the
simulator is a developer tool: it is chosen when the stack starts, and the
culture is changed only through `chibioctl sim …` (e.g. `sim inoculate`,
backed by `HalAdmin::sim_set_od`). Needs a decision on how a simulated
experiment is started next to (or instead of) the real hardware, how the UI
shows that it is simulated, and which culture controls it offers.
(User, 2026-12-10.)
