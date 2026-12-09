//! `impl ReactorControl for Coordinator` (REFACTORING.md §5.4.9).
//!
//! Read-only calls are served from memory (status cell, store snapshot,
//! sink) without the lifecycle lock; writes go straight to the store;
//! manual measurements run on the calling thread directly against the HAL.
//! Nothing here waits for a script thread.

use std::collections::BTreeMap;

use chibio_api::control::{
    CalibrateOd, ControlError, ControlResult, ExperimentRef, History, HistoryQuery, MeasureRequest,
    MeasureResult, OdCalibration, PingInfo, ReactorControl, ReactorStatus, RecordPage, RecordQuery,
    RunConfig,
};
use chibio_api::data::events;
use chibio_api::vars::{Owner, Value, VarName, VarSnapshot};
use serde_json::json;

use super::Coordinator;
use crate::storage::db::DbReader;
use crate::store::Writer;

impl Coordinator {
    fn record_manual(&self, values: BTreeMap<String, Value>) {
        self.inner.sink.sample("manual", values);
    }
}

impl ReactorControl for Coordinator {
    fn ping(&self) -> ControlResult<PingInfo> {
        let i = &self.inner;
        Ok(PingInfo {
            device_id: Some(i.device.clone()),
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            uptime_s: i
                .clock
                .now()
                .saturating_duration_since(i.started)
                .as_secs_f64(),
        })
    }

    fn status(&self) -> ControlResult<ReactorStatus> {
        let i = &self.inner;
        // `Inner.status` is a leaf lock: everything that needs another lock
        // is collected first, and the cell is only cloned from
        // (CONCURRENCY-REVIEW.md C1).
        let adapter_epoch = i.adapters.status().boot_epoch;
        let scripts = i.host.status();
        let now = i.sink.now();
        let last_flushed_seq = i.sink.last_flushed_seq();
        let alerts = i.sink.alerts();
        let st = i.status.read().unwrap_or_else(|e| e.into_inner());
        let info = st.info.as_ref();
        Ok(ReactorStatus {
            device_id: i.device.clone(),
            name: st.name.clone(),
            slot: info.and_then(|x| x.slot),
            hal_state: info.map(|x| x.state.clone()),
            led_version: info.and_then(|x| x.led_version),
            boot_epoch: adapter_epoch
                .or(info.map(|x| x.boot_epoch))
                .unwrap_or(0),
            heater_lock: info.and_then(|x| x.heater_lock.clone()),
            run_state: st.run_state.clone(),
            experiment: st.experiment.clone(),
            joined: st.joined,
            run_config: st.run_config.clone(),
            scripts,
            t_exp: now.map(|n| n.1),
            segment: now.map(|n| n.3),
            t_tentative: now.is_some_and(|n| n.2),
            last_checkpoint: st.last_checkpoint.clone(),
            last_flushed_seq,
            alerts,
        })
    }

    fn variables(&self) -> ControlResult<VarSnapshot> {
        Ok(self.inner.store.snapshot())
    }

    fn set_variable(&self, name: &VarName, value: Value) -> ControlResult<Value> {
        let i = &self.inner;
        let old = i.store.get(name.as_str()).ok();
        let stored = i.store.write(name.as_str(), value, Writer::Api)?;
        i.sink.event(
            "manual",
            events::VARIABLE_SET,
            json!({"name": name, "value": stored, "old": old}),
        );
        i.sink.mark_dirty();
        Ok(stored)
    }

    fn release_manual(&self, resource: &str) -> ControlResult<()> {
        if !chibio_api::RAW_RESOURCES
            .iter()
            .any(|(n, _)| *n == resource)
        {
            return Err(ControlError::InvalidArgument {
                message: format!("{resource:?} is not a raw resource"),
            });
        }
        if self.inner.store.release(resource, &Owner::Manual) {
            self.inner.sink.mark_dirty();
        }
        Ok(())
    }

    fn script_state(
        &self,
        script: &str,
    ) -> ControlResult<serde_json::Map<String, serde_json::Value>> {
        self.inner.host.script_state(script)
    }

    fn join(&self, config: RunConfig) -> ControlResult<()> {
        self.inner.join_run(config)
    }

    fn activate_script(&self, name: &str) -> ControlResult<()> {
        self.inner.activate(name)
    }

    fn deactivate_script(&self, name: &str) -> ControlResult<()> {
        self.inner.deactivate(Some(name))
    }

    fn deactivate_all(&self) -> ControlResult<()> {
        self.inner.deactivate(None)
    }

    fn history(&self, query: HistoryQuery) -> ControlResult<History> {
        let mut points = self.inner.sink.history();
        if let Some(t) = query.since_t_exp {
            points.retain(|p| p.t_exp > t);
        }
        if let Some(names) = &query.names {
            for p in &mut points {
                p.values.retain(|k, _| names.contains(k));
            }
            points.retain(|p| !p.values.is_empty());
        }
        Ok(History { points })
    }

    fn records(&self, query: RecordQuery) -> ControlResult<RecordPage> {
        let invalid = |message: String| ControlError::InvalidArgument { message };
        if !(1..=1000).contains(&query.limit) {
            return Err(invalid(format!("limit {} not in 1..=1000", query.limit)));
        }
        query.filter.validate().map_err(invalid)?;
        if query.before_seq.is_some() && query.after_seq != 0 {
            return Err(invalid("before_seq and after_seq cannot be combined".into()));
        }
        let i = &self.inner;
        let limit = query.limit as usize;
        let filter = &query.filter;
        let last_seq = i.sink.last_seq();
        // The database part (older than the in-memory tail) is read through
        // a read-only connection, safe while the writer works.
        let db_reader = || {
            let folder = i
                .status
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .experiment
                .as_ref()
                .map(|e| e.folder.clone());
            folder
                .map(|f| DbReader::open(&i.exps.db_path(&f)).map_err(super::io_error))
                .transpose()
        };
        if let Some(before) = query.before_seq {
            // Newest first: the tail, then the database below it.
            let before = if before == 0 { u64::MAX } else { before };
            let (mut records, tail_first) = i.sink.tail_before(before, limit, filter);
            let bound = before.min(tail_first.unwrap_or(u64::MAX));
            if records.len() < limit && bound > 1 {
                if let Some(r) = db_reader()? {
                    let rest = limit - records.len();
                    records.extend(
                        r.query_records(&i.device, 0, Some(bound), filter, rest)
                            .map_err(super::io_error)?,
                    );
                }
            }
            return Ok(RecordPage { records, last_seq });
        }
        if let Some(records) = i.sink.tail_after(query.after_seq, limit, filter) {
            return Ok(RecordPage { records, last_seq });
        }
        // Older than the in-memory tail: the database, then the newer
        // records from memory.
        let Some(reader) = db_reader()? else {
            return Ok(RecordPage {
                records: Vec::new(),
                last_seq,
            });
        };
        let mut records = reader
            .query_records(&i.device, query.after_seq, None, filter, limit)
            .map_err(super::io_error)?;
        if records.len() < limit {
            let after = records.last().map(|r| r.seq).unwrap_or(query.after_seq);
            records.extend(
                i.sink
                    .tail_newer(after)
                    .into_iter()
                    .filter(|r| filter.matches(r))
                    .take(limit - records.len()),
            );
        }
        Ok(RecordPage { records, last_seq })
    }

    fn measure(&self, request: MeasureRequest) -> ControlResult<MeasureResult> {
        let i = &self.inner;
        let m = &i.hw.measure;
        let mut rec = BTreeMap::new();
        let res = match request {
            MeasureRequest::Temperatures => {
                let t = i.adapters.read_temperatures()?;
                for (k, v) in [
                    ("temp.internal", t.internal),
                    ("temp.external", t.external),
                    ("temp.ir", t.ir),
                ] {
                    if let Some(v) = v {
                        rec.insert(k.to_string(), Value::Float(v));
                    }
                }
                MeasureResult::Temperatures { temperatures: t }
            }
            MeasureRequest::Spectrum { request } => {
                let s = m.measure_spectrum(
                    &request.bands,
                    request.gain,
                    request.steps,
                    &request.illumination,
                )?;
                for r in &s.readings {
                    rec.insert(
                        format!("manual.{}", r.band.name()),
                        Value::Int(i64::from(r.counts)),
                    );
                }
                MeasureResult::Spectrum { spectrum: s }
            }
            MeasureRequest::Od { n } => {
                let o = m.measure_od(n)?;
                rec.insert("manual.od".into(), Value::Float(o.od));
                rec.insert("manual.od_raw".into(), Value::Float(o.raw));
                MeasureResult::Od {
                    od: o.od,
                    raw: o.raw,
                }
            }
            MeasureRequest::Fp { led, bands, gain } => {
                let f = m.measure_fp(led, &bands, gain, None)?;
                rec.insert("manual.fp_base".into(), Value::Float(f.base));
                for (k, e) in f.emit.iter().enumerate() {
                    rec.insert(format!("manual.fp_emit{}", k + 1), Value::Float(*e));
                }
                MeasureResult::Fp {
                    base: f.base,
                    emit: f.emit,
                }
            }
        };
        self.record_manual(rec);
        Ok(res)
    }

    fn calibrate_od(&self, request: CalibrateOd) -> ControlResult<OdCalibration> {
        let i = &self.inner;
        let c = i.hw.measure.calibrate_od(&request)?;
        i.sink.event(
            "manual",
            events::OD_CALIBRATED,
            json!({"raw": c.raw, "actual_od": request.actual_od, "od_zero": c.od_zero}),
        );
        i.sink.mark_dirty();
        Ok(c)
    }

    fn join_experiment(&self, experiment: ExperimentRef) -> ControlResult<()> {
        self.inner.join(experiment)
    }

    fn leave_experiment(&self) -> ControlResult<()> {
        self.inner.leave()
    }
}
