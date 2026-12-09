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
