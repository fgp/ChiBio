/*
 * Chi.Bio OS additions to the legacy UI (WP 5.1, docs/UI-ADAPTER.md).
 *
 * Self-contained: loaded after HTMLScripts.js, builds its own DOM, and only
 * hooks `updateData` (to read the extra `Chibio` key of /getSysdata/) and
 * jQuery's global ajax error event. Without the `Chibio` key (the legacy
 * Flask server) it does nothing.
 *
 *  - clock-unconfirmed banner with "Confirm time" (pre-filled with Date.now())
 *  - create-experiment dialog (name + time confirmation), end experiment
 *  - fault / script-error / paused / waiting banners, recent reactor alerts
 *  - "clock unconfirmed" on the first start: asks for the time, then starts again
 *  - error toasts, e.g. "stir is controlled by script:cycle"
 */
(function () {
    'use strict';

    var current = null; // the last `Chibio` object

    // ---- tiny DOM helpers -------------------------------------------------

    function el(tag, attrs, kids) {
        var n = document.createElement(tag);
        Object.keys(attrs || {}).forEach(function (k) {
            if (k === 'text') { n.textContent = attrs[k]; }
            else if (k === 'class') { n.className = attrs[k]; }
            else if (k === 'style') { n.setAttribute('style', attrs[k]); }
            else if (k.indexOf('on') === 0) { n.addEventListener(k.slice(2), attrs[k]); }
            else { n.setAttribute(k, attrs[k]); }
        });
        (kids || []).forEach(function (c) { n.appendChild(typeof c === 'string' ? document.createTextNode(c) : c); });
        return n;
    }

    function pad(n) { return (n < 10 ? '0' : '') + n; }

    // Date -> value of <input type="datetime-local" step="1"> (browser local time)
    function toLocalInput(ms) {
        var d = new Date(ms);
        return d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate()) + 'T' +
            pad(d.getHours()) + ':' + pad(d.getMinutes()) + ':' + pad(d.getSeconds());
    }

    function fromLocalInput(v) {
        var t = new Date(v).getTime(); // "YYYY-MM-DDTHH:MM[:SS]" is parsed as local time
        return isNaN(t) ? null : t;
    }

    function errorText(xhr) {
        var e = xhr && xhr.responseJSON && xhr.responseJSON.error;
        if (e && e.message) { return e.message; }
        return (xhr && xhr.statusText) || 'request failed';
    }

    // ---- toasts -------------------------------------------------------------

    var toasts = null;

    function toast(text, level) {
        if (!toasts) {
            toasts = el('div', { style: 'position:fixed;right:12px;bottom:12px;z-index:2000;max-width:420px' });
            document.body.appendChild(toasts);
        }
        var t = el('div', { class: 'alert alert-' + (level || 'warning'), style: 'margin-bottom:6px;box-shadow:0 2px 6px rgba(0,0,0,.3)', text: text });
        toasts.appendChild(t);
        setTimeout(function () { if (t.parentNode) { t.parentNode.removeChild(t); } }, 9000);
    }

    // ---- dialog -------------------------------------------------------------

    function dialog(title, content, buttons) {
        var overlay = el('div', { style: 'position:fixed;left:0;top:0;right:0;bottom:0;background:rgba(0,0,0,.45);z-index:1500;display:flex;align-items:center;justify-content:center' });
        var box = el('div', { style: 'background:#fff;border-radius:6px;padding:20px;max-width:520px;width:92%;box-shadow:0 4px 18px rgba(0,0,0,.4)' });
        var err = el('div', { class: 'text-danger', style: 'min-height:1.4em;margin-top:6px' });
        var row = el('div', { style: 'margin-top:10px;text-align:right' });
        function close() { if (overlay.parentNode) { overlay.parentNode.removeChild(overlay); } }
        buttons.forEach(function (b) {
            row.appendChild(el('button', {
                class: 'btn ' + (b.primary ? 'btn-primary' : 'btn-secondary'), style: 'margin-left:8px', text: b.label,
                onclick: function () { b.run(close, function (m) { err.textContent = m; }); }
            }));
        });
        box.appendChild(el('h4', { text: title }));
        box.appendChild(content);
        box.appendChild(err);
        box.appendChild(row);
        overlay.appendChild(box);
        document.body.appendChild(overlay);
        return close;
    }

    // A time field pre-filled with the browser's clock; follows the clock until edited.
    function timeField() {
        var input = el('input', { type: 'datetime-local', step: '1', class: 'form-control' });
        var edited = false;
        input.value = toLocalInput(Date.now());
        input.addEventListener('input', function () { edited = true; });
        var timer = setInterval(function () {
            if (!document.body.contains(input)) { clearInterval(timer); return; }
            if (!edited) { input.value = toLocalInput(Date.now()); }
        }, 1000);
        return {
            node: input,
            // Epoch ms to send: the browser's current time unless the user edited the field.
            value: function () { return edited ? fromLocalInput(input.value) : Date.now(); }
        };
    }

    function post(url, body) {
        return $.ajax({ type: 'POST', url: url, contentType: 'application/json', data: JSON.stringify(body || {}), dataType: 'json' });
    }

    function refresh() { if (typeof getSysData === 'function') { getSysData(); } }

    // ---- actions ------------------------------------------------------------

    function confirmTimeDialog(afterConfirm) {
        var tf = timeField();
        var c = el('div', {}, [
            el('p', { text: 'The device clock has not been confirmed. Check that your computer shows the right time, then confirm. The device sets its clock to this time.' }),
            tf.node
        ]);
        dialog('Confirm time', c, [
            { label: 'Cancel', run: function (close) { close(); } },
            {
                label: 'Confirm time', primary: true, run: function (close, fail) {
                    var t = tf.value();
                    if (t === null) { fail('Invalid time'); return; }
                    post('/api/v1/time/confirm', { now: t })
                        .done(function () { close(); toast('Time confirmed.', 'success'); refresh(); })
                        .fail(function (x) { fail(errorText(x)); });
                }
            }
        ]);
    }

    function newExperimentDialog(afterCreate) {
        var unconfirmed = !!(current && current.clock && !current.clock.trusted);
        var name = el('input', { type: 'text', class: 'form-control', maxlength: '200', placeholder: 'Experiment name' });
        var kids = [el('label', { text: 'Name' }), name];
        var tf = null;
        if (unconfirmed) {
            tf = timeField();
            kids.push(el('p', { style: 'margin-top:12px', text: 'The device clock is not confirmed. Please confirm the time; it names the experiment folder.' }));
            kids.push(tf.node);
        }
        dialog('New experiment', el('div', {}, kids), [
            { label: 'Cancel', run: function (close) { close(); } },
            {
                label: 'Create', primary: true, run: function (close, fail) {
                    var n = name.value.trim();
                    if (!n) { fail('Please enter a name.'); return; }
                    var body = { name: n };
                    if (tf) {
                        body.confirm_time = tf.value();
                        if (body.confirm_time === null) { fail('Invalid time'); return; }
                    }
                    post('/api/v1/experiments', body)
                        .done(function () { close(); toast('Experiment created.', 'success'); refresh(); if (afterCreate) { afterCreate(); } })
                        .fail(function (x) { fail(errorText(x)); });
                }
            }
        ]);
        name.focus();
    }

    function endExperiment() {
        var n = current && current.experiment ? current.experiment.name : '';
        if (!window.confirm('End experiment "' + n + '"? All reactors stop and the data is finalised.')) { return; }
        post('/api/v1/experiments/current/end')
            .done(function () { toast('Experiment ended.', 'success'); refresh(); })
            .fail(function (x) { toast(errorText(x), 'danger'); });
    }

    // ---- rendering ----------------------------------------------------------

    var bannerBox = null, newBtn = null, endBtn = null, expLabel = null;

    function ensureDom() {
        if (bannerBox) { return; }
        bannerBox = el('div', { id: 'chibio-banners', style: 'margin:6px 10px' });
        document.body.insertBefore(bannerBox, document.body.firstChild);
        var anchor = document.getElementById('ExperimentRunningIndicator');
        newBtn = el('button', { class: 'btn btn-outline-primary btn-sm', style: 'margin:2px', text: 'New experiment', onclick: function () { newExperimentDialog(); } });
        endBtn = el('button', { class: 'btn btn-outline-danger btn-sm', style: 'margin:2px', text: 'End experiment', onclick: endExperiment });
        expLabel = el('div', { style: 'font-size:90%;margin-top:4px' });
        var holder = el('div', { id: 'chibio-experiment' }, [expLabel, newBtn, endBtn]);
        if (anchor && anchor.parentNode) { anchor.parentNode.insertBefore(holder, anchor.nextSibling); }
        else { document.body.insertBefore(holder, bannerBox.nextSibling); }
    }

    function fmt(ms) { return ms ? new Date(ms).toLocaleString() : '?'; }

    function render(c) {
        ensureDom();
        current = c;
        while (bannerBox.firstChild) { bannerBox.removeChild(bannerBox.firstChild); }
        if (c.clock && !c.clock.trusted) {
            bannerBox.appendChild(el('div', { class: 'alert alert-warning' }, [
                'Device clock not confirmed' + (c.clock.unconfirmed_since ? ' since ' + fmt(c.clock.unconfirmed_since) + ' (device time)' : '') +
                '; data timestamps are provisional. ',
                el('button', { class: 'btn btn-warning btn-sm', text: 'Confirm time', onclick: function () { confirmTimeDialog(); } })
            ]));
        }
        (c.banners || []).forEach(function (b) {
            bannerBox.appendChild(el('div', { class: 'alert alert-' + (b.level || 'warning'), text: b.text }));
        });
        var e = c.experiment;
        expLabel.textContent = e ? 'Experiment: ' + e.name + ' (' + e.created_text + ')' : 'No experiment';
        newBtn.disabled = !!e;
        endBtn.disabled = !e;
    }

    // ---- hooks --------------------------------------------------------------

    if (typeof window.updateData === 'function') {
        var original = window.updateData;
        window.updateData = function (data) {
            try { if (data && data.Chibio) { render(data.Chibio); } } catch (e) { console.error('chibio-ui', e); }
            return original(data);
        };
    }

    $(document).ajaxError(function (ev, xhr, settings) {
        var url = settings && settings.url || '';
        if (url.indexOf('/getSysdata/') === 0 || url.indexOf('/api/') === 0) { return; } // handled elsewhere
        var e = xhr.responseJSON && xhr.responseJSON.error;
        if (e && e.kind === 'no_experiment' && url.indexOf('/Experiment/1/') === 0) {
            // Starting needs an experiment: create one, then start again.
            newExperimentDialog(function () {
                $.ajax({ type: 'POST', url: url }).fail(function (x) { toast(errorText(x), 'danger'); }).always(refresh);
            });
            return;
        }
        if (e && e.kind === 'clock_unconfirmed' && url.indexOf('/Experiment/1/') === 0) {
            // The first start needs a trusted clock: ask for the time, then start again.
            confirmTimeDialog(function () {
                $.ajax({ type: 'POST', url: url }).fail(function (x) { toast(errorText(x), 'danger'); }).always(refresh);
            });
            return;
        }
        toast(errorText(xhr), e && e.kind === 'unsupported' ? 'info' : 'warning');
    });
})();
