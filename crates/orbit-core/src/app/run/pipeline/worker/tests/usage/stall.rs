//! The memory stall monitor, driven against a fixture cgroup on an injected
//! clock, into a real store. Every reading is written by the test; nothing
//! uses memory.

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use orbit_store::contract::RunMemoryPressure;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

use crate::app::run::WorkerScopeCgroup;
use crate::app::run::pipeline::worker::usage::stall::MemoryStallMonitor;
use crate::runtime::Run;

struct Fixture {
    root: TempDir,
    runtime: Run,
    run_id: String,
    monitor: MemoryStallMonitor,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let (global, workspace) = (root.path().join("global"), root.path().join("repo/.orbit"));
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
        let run_id = runtime
            .stored()
            .stores()
            .jobs()
            .insert_job_run("memory-stall-fixture", 1, start(), None, None)
            .unwrap()
            .run_id;
        std::fs::create_dir_all(scope_dir(root.path(), &run_id)).unwrap();
        let monitor = monitor(&runtime, root.path(), &run_id);
        Self {
            root,
            runtime,
            run_id,
            monitor,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        scope_dir(self.root.path(), &self.run_id).join(name)
    }

    fn record(&self) -> Option<RunMemoryPressure> {
        let stores = self.runtime.stored().stores();
        stores
            .host_store()
            .read()
            .unwrap()
            .run_memory_pressure()
            .get(stores.jobs().workspace_id(), &self.run_id)
            .unwrap()
    }

    fn stalled_since(&self) -> Option<DateTime<Utc>> {
        self.record().and_then(|record| record.stalled_since)
    }

    /// Read `full avg300` as `percent` at each of `minutes`.
    fn read(&mut self, minutes: impl IntoIterator<Item = i64>, percent: f64) {
        std::fs::write(
            self.file("memory.pressure"),
            format!(
                "some avg10=99.00 avg60=99.00 avg300=99.00 total=9\n\
                 full avg10=99.00 avg60=99.00 avg300={percent:.2} total=9\n"
            ),
        )
        .unwrap();
        for minute in minutes {
            self.monitor.sample(at(minute));
        }
    }
}

fn scope_path(run_id: &str) -> String {
    format!("user.slice/app.slice/orbit-worker-{run_id}-0000abcd.scope")
}

fn scope_dir(root: &Path, run_id: &str) -> PathBuf {
    root.join(scope_path(run_id))
}

fn monitor(runtime: &Run, root: &Path, run_id: &str) -> MemoryStallMonitor {
    let scope = WorkerScopeCgroup::from_proc_cgroup(&format!("0::/{}\n", scope_path(run_id)), root)
        .unwrap();
    MemoryStallMonitor::new(
        Arc::new(runtime.stored().sqlite_store().unwrap()),
        scope,
        runtime.stored().stores().jobs().workspace_id().to_string(),
        run_id.to_string(),
    )
}

fn start() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 21, 8, 0, 0).unwrap()
}

fn at(minutes: i64) -> DateTime<Utc> {
    start() + TimeDelta::minutes(minutes)
}

/// The stall state machine: raised only by ten minutes of unbroken readings at
/// 80 or more, held above 50, and ended by lower pressure, the run's end or a
/// new worker. High memory use, a spike and an unreadable file raise nothing.
#[test]
fn memory_stall_is_recorded_only_while_pressure_is_sustained() {
    let mut fixture = Fixture::new();

    // No pressure file, then unreadable ones.
    for minute in 0..20 {
        fixture.monitor.sample(at(minute));
    }
    for content in ["", "garbage\n", "full avg10=99.00 avg300=lots total=1\n"] {
        std::fs::write(fixture.file("memory.pressure"), content).unwrap();
        for minute in 20..40 {
            fixture.monitor.sample(at(minute));
        }
    }
    assert_eq!(fixture.record(), None, "no reading is no report");

    // Above `MemoryHigh`, and working.
    std::fs::write(fixture.file("memory.high"), "1000\n").unwrap();
    std::fs::write(fixture.file("memory.current"), "2000\n").unwrap();
    fixture.read(40..70, 20.0);
    assert_eq!(fixture.record(), None, "memory use alone is not a stall");

    // Two spikes with a lull between: neither lasts, and they do not add up.
    fixture.read(70..79, 95.0);
    fixture.read([79], 70.0);
    fixture.read(80..89, 95.0);
    fixture.read([89], 10.0);
    assert_eq!(fixture.record(), None, "a spike is not a stall");

    // The readings of the runs this was written for.
    fixture.read(100..110, 87.0);
    assert_eq!(fixture.record(), None, "ten minutes have not passed");
    fixture.read(110..=112, 94.0);
    let record = fixture.record().expect("a sustained stall is recorded");
    assert_eq!(record.stalled_since, Some(at(100)));
    assert_eq!(record.observed_at, Some(at(112)), "each reading renews it");
    fixture.read([113], 60.0);
    assert_eq!(
        fixture.stalled_since(),
        Some(at(100)),
        "still mostly stalled"
    );
    fixture.read([114], 49.0);
    assert_eq!(fixture.stalled_since(), None, "pressure ended");

    fixture.read(120..=130, 90.0);
    assert_eq!(fixture.stalled_since(), Some(at(120)));
    fixture.monitor.finish(at(131));
    assert_eq!(fixture.stalled_since(), None, "the run is over");

    // A worker that died left its stall recorded; the next one forgets it.
    fixture.read(140..=150, 90.0);
    assert_eq!(fixture.stalled_since(), Some(at(140)));
    monitor(&fixture.runtime, fixture.root.path(), &fixture.run_id).start(at(151));
    assert_eq!(fixture.stalled_since(), None, "a new worker starts afresh");
}
