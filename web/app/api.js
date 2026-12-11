// HTTP calls to /api/v2. Errors carry the server's `kind` and `message`
// ({"error": {"kind", "message", ...}}, crates/chibio-web/src/error.rs).

export const BASE = '/api/v2';

export class ApiError extends Error {
  constructor(status, body) {
    const e = (body && body.error) || {};
    super(e.message || `HTTP ${status}`);
    this.status = status;
    this.kind = e.kind || 'http';
    this.details = e;
  }
}

export async function api(method, path, body) {
  const opts = { method, headers: {} };
  if (body !== undefined) {
    opts.headers['content-type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  let resp;
  try {
    resp = await fetch(BASE + path, opts);
  } catch (e) {
    throw new ApiError(0, { error: { kind: 'network', message: 'The Chi.Bio does not answer (network).' } });
  }
  const text = await resp.text();
  let data = null;
  if (text) {
    try { data = JSON.parse(text); } catch { data = text; }
  }
  if (!resp.ok) throw new ApiError(resp.status, data);
  return data;
}

export const get = (p) => api('GET', p);
export const post = (p, b) => api('POST', p, b);
export const put = (p, b) => api('PUT', p, b);
export const del = (p) => api('DELETE', p);

/// A readable sentence for an error (the server's messages are already readable).
export function describe(err) {
  if (!err) return '';
  if (err instanceof ApiError) {
    const d = err.details;
    switch (err.kind) {
      case 'resource_busy': return `${d.resource} is controlled by ${d.owner}.`;
      case 'no_experiment': return 'No experiment is running: create one first.';
      case 'clock_unconfirmed': return 'The clock is not confirmed: confirm the time first (top bar).';
      case 'out_of_range': return err.message || `Value out of range (${d.min ?? '−∞'} … ${d.max ?? '∞'}).`;
      default: return err.message;
    }
  }
  return String(err.message || err);
}
