//! SQLite storage of an experiment (docs/SQLITE-STORAGE-PLAN.md): one shared
//! database `experiments/<folder>/experiment.sqlite` per experiment, written
//! by the supervisor (experiment metadata, durability tick) and by every
//! reactor process (its own rows).

pub mod schema;
