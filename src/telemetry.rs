//! Telemetry hub: the producers that do not need the SuperIO chip — GPUs,
//! drives, CPU power — each polled on its own thread and published with the
//! instant the reading was taken.
//!
//! The GUI and the daemon used to run their own sampling, on their own
//! clocks, and both funnelled every producer into one "data age". The oldest
//! producer then decided for all of them: a `smartctl` sweep taking 6-15
//! seconds declared the perfectly fresh CPU reading dead, and the fans jumped
//! to the safe duty 71 times in one log. Here every reading carries its own
//! stamp and [`crate::control`] judges each kind of source against its own
//! limit.
//!
//! A producer that fails a poll leaves its previous reading in place with its
//! *original* stamp. The reading then grows old at the real rate and is
//! declared dead exactly when its limit passes — not on the first hiccup, and
//! not never.
//!
//! Nothing in here touches the fan hardware. A poller that panics is caught,
//! reported, and keeps running: losing GPU telemetry must never cost the
//! control loop its temperature sources, and it must never be silent.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::gpu::{GpuReader, GpuSample, GpuSource};
use crate::nvme::{DriveInfo, StorageReader};
use crate::power::{CpuPower, CpuPowerSampler};

/// How often the tool-backed extended drive fields (life left, bytes
/// written) are refreshed when the temperatures themselves come from the
/// native path: they change over months, and `smartctl` costs seconds.
const DRIVE_EXT_INTERVAL: Duration = Duration::from_secs(60);

/// How often the CPU energy counters are differenced: they move by ~15 µJ
/// per unit, so a one-second window is plenty and costs two MSR reads.
const POWER_INTERVAL: Duration = Duration::from_secs(1);

/// Floor on a producer's cadence, so a reader that reports a zero interval
/// cannot spin a core.
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(250);

struct Stamped<T> {
    value: T,
    /// When this value was last *successfully* read. Kept across failed
    /// polls, which is the whole point: it is what makes a reading age out
    /// at the true rate.
    at: Instant,
}

#[derive(Default)]
struct State {
    gpus: Vec<Stamped<GpuSample>>,
    drives: Vec<Stamped<DriveInfo>>,
    cpu_power: CpuPower,
    cpu_power_at: Option<Instant>,
    cpu_name: String,
    gpu_source: GpuSource,
    storage_summary: String,
}

/// One consistent view of every producer, cheap enough to take every frame.
#[derive(Clone, Debug, Default)]
pub struct TelemetrySnapshot {
    /// `gpu:IDX` readings for the control pass: `(index, °C, age_ms)`.
    pub gpus: Vec<(usize, f32, Option<u128>)>,
    /// `nvme:IDX` readings for the control pass: `(index, °C, age_ms)`.
    pub drives: Vec<(usize, f32, Option<u128>)>,
    pub gpu_samples: Vec<GpuSample>,
    pub drive_infos: Vec<DriveInfo>,
    pub cpu_power: CpuPower,
    pub cpu_power_at: Option<Instant>,
    pub cpu_name: String,
    pub gpu_source: GpuSource,
    pub storage_summary: String,
}

type Log = Arc<dyn Fn(&str) + Send + Sync>;
type Shared = Arc<Mutex<State>>;

/// The pollers' shared state. `Clone` hands out another handle to the same
/// producers; the threads run until the process exits.
#[derive(Clone)]
pub struct Telemetry {
    state: Shared,
}

impl Default for Telemetry {
    /// A hub with no producers: everything reads as absent. What callers
    /// hold before the driver is open.
    fn default() -> Self {
        Telemetry {
            state: Arc::new(Mutex::new(State {
                gpu_source: GpuSource::None,
                ..State::default()
            })),
        }
    }
}

impl Telemetry {
    /// Start the pollers. `driver` goes to the power thread (a cheap handle
    /// clone); `with_power` is false for the daemon, which needs temperature
    /// sources only.
    pub fn spawn(driver: crate::driver::Driver, with_power: bool, log: Log) -> Telemetry {
        let hub = Telemetry::default();
        let spawn = |name: &str, body: Box<dyn FnOnce() + Send + 'static>| {
            if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(body) {
                log(&format!("cannot start the {name} thread: {e}"));
            }
        };
        {
            let (state, log) = (Arc::clone(&hub.state), Arc::clone(&log));
            spawn("gpu-poller", Box::new(move || gpu_loop(&state, &log)));
        }
        {
            let (state, log) = (Arc::clone(&hub.state), Arc::clone(&log));
            spawn("drive-poller", Box::new(move || drive_loop(&state, &log)));
        }
        if with_power {
            let (state, log) = (Arc::clone(&hub.state), Arc::clone(&log));
            spawn("power-poller", Box::new(move || power_loop(&state, driver, &log)));
        }
        hub
    }

    /// Everything the producers know, right now.
    pub fn snapshot(&self) -> TelemetrySnapshot {
        let s = lock(&self.state);
        let age = |at: Instant| Some(at.elapsed().as_millis());
        TelemetrySnapshot {
            gpus: s
                .gpus
                .iter()
                .filter_map(|g| g.value.temp_c.map(|t| (g.value.index, t, age(g.at))))
                .collect(),
            drives: s
                .drives
                .iter()
                .filter_map(|d| d.value.temp_c.map(|t| (d.value.index, t, age(d.at))))
                .collect(),
            gpu_samples: s.gpus.iter().map(|g| g.value.clone()).collect(),
            drive_infos: s.drives.iter().map(|d| d.value.clone()).collect(),
            cpu_power: s.cpu_power.clone(),
            cpu_power_at: s.cpu_power_at,
            cpu_name: s.cpu_name.clone(),
            gpu_source: s.gpu_source,
            storage_summary: s.storage_summary.clone(),
        }
    }
}

/// A poisoned lock still holds the last good readings; a panic in one poller
/// must not blank the others.
fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Run one poll; a panic is reported once per streak and the loop goes on.
fn poll<T>(what: &str, log: &Log, streak: &mut bool, f: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => {
            *streak = false;
            Some(v)
        }
        Err(payload) => {
            if !*streak {
                *streak = true;
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                log(&format!("{what} poller panicked (it keeps trying): {msg}"));
            }
            None
        }
    }
}

fn cadence(requested: Duration) -> Duration {
    requested.max(MIN_POLL_INTERVAL)
}

fn sleep(until_last: Instant, interval: Duration) {
    let gone = until_last.elapsed();
    if gone < interval {
        std::thread::sleep(interval - gone);
    }
}

fn gpu_loop(state: &Shared, log: &Log) {
    let mut reader = GpuReader::new();
    let mut streak = false;
    {
        let mut s = lock(state);
        s.gpu_source = reader.source();
    }
    loop {
        let started = Instant::now();
        let interval = cadence(reader.poll_interval());
        if let Some(samples) = poll("gpu", log, &mut streak, || reader.poll()) {
            lock(state).merge_gpus(samples, started);
        }
        sleep(started, interval);
    }
}

impl State {
    /// A sample without a temperature keeps the previous one — and its
    /// stamp, so it ages at the true rate instead of looking fresh.
    fn merge_gpus(&mut self, samples: Vec<GpuSample>, at: Instant) {
        for sample in samples {
            match self.gpus.iter_mut().find(|g| g.value.index == sample.index) {
                Some(slot) => {
                    if sample.temp_c.is_none() {
                        let kept = slot.value.temp_c;
                        slot.value = sample;
                        slot.value.temp_c = kept;
                    } else {
                        slot.value = sample;
                        slot.at = at;
                    }
                }
                None => self.gpus.push(Stamped { value: sample, at }),
            }
        }
        self.gpus.sort_by_key(|g| g.value.index);
    }

    /// Same rule for drives. Identity and rating are refreshed on every poll
    /// (they are not time series); temperature, source and its stamp only move
    /// on a successful read. A failed `smartctl` sweep can still return a
    /// drive with `temp_c = None` (and `TempSource::None`), so a None here
    /// must NOT re-stamp it or overwrite the last known source: the control
    /// loop judges freshness by this stamp, and re-stamping a stale
    /// temperature would keep the safe-duty fallback from ever firing.
    fn merge_drives(&mut self, drives: Vec<DriveInfo>, at: Instant) {
        for drive in drives {
            match self.drives.iter_mut().find(|d| d.value.index == drive.index) {
                Some(slot) => {
                    if let Some(t) = drive.temp_c {
                        slot.value.temp_c = Some(t);
                        slot.at = at;
                        slot.value.temp_source = drive.temp_source;
                    }
                    slot.value.rated_max_power_w = drive.rated_max_power_w;
                    if !drive.sensors_c.is_empty() {
                        slot.value.sensors_c = drive.sensors_c;
                    }
                    if !drive.ext.is_empty() {
                        slot.value.ext = drive.ext;
                    }
                }
                None => self.drives.push(Stamped { value: drive, at }),
            }
        }
        self.drives.sort_by_key(|d| d.value.index);
    }
}

fn drive_loop(state: &Shared, log: &Log) {
    let mut reader = StorageReader::new();
    let mut streak = false;
    {
        let mut s = lock(state);
        s.storage_summary = reader.summary();
    }
    let mut last_ext = Instant::now() - DRIVE_EXT_INTERVAL;
    loop {
        let started = Instant::now();
        let interval = cadence(reader.poll_interval());
        if let Some(drives) = poll("drive", log, &mut streak, || reader.poll()) {
            // Take the stamp *after* the slow smartctl sweep finishes, not at
            // its start, so the reported age never reads shorter than the
            // time the temperature actually took to arrive.
            let at = Instant::now();
            lock(state).merge_drives(drives, at);
        }
        if started.duration_since(last_ext) >= DRIVE_EXT_INTERVAL {
            last_ext = started;
            // poll_ext's native temperatures are *cached* (the fast `poll`
            // above measured them), so stamping when its smartctl sweep
            // finishes would make every native reading look up to one sweep
            // younger than it actually is. Stamp at the sweep's start: native
            // ages stay honest, and the smartctl fields measured *inside*
            // the sweep only read slightly older than they are — the safe
            // direction for a freshness check.
            let at = Instant::now();
            if let Some(drives) = poll("drive-ext", log, &mut streak, || reader.poll_ext()) {
                lock(state).merge_drives(drives, at);
                let summary = reader.summary();
                lock(state).storage_summary = summary;
            }
        }
        sleep(started, interval);
    }
}

fn power_loop(state: &Shared, driver: crate::driver::Driver, log: &Log) {
    let mut sampler = CpuPowerSampler::new();
    let mut streak = false;
    {
        let mut s = lock(state);
        s.cpu_name = sampler.cpu_name();
    }
    loop {
        let started = Instant::now();
        if let Some(p) = poll("power", log, &mut streak, || sampler.sample(&driver, started)) {
            let mut s = lock(state);
            // A completed sample is a fresh measurement even when the wattage
            // is unchanged — a stable (or empty) reading must not age
            // unboundedly and display as a dead telemetry source.
            s.cpu_power = p;
            s.cpu_power_at = Some(started);
        }
        sleep(started, POWER_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(index: usize, temp: Option<f32>) -> GpuSample {
        GpuSample {
            index,
            temp_c: temp,
            name: format!("GPU {index}"),
            ..GpuSample::default()
        }
    }

    fn drive(index: usize, temp: Option<f32>) -> DriveInfo {
        DriveInfo {
            index,
            temp_c: temp,
            ..DriveInfo::default()
        }
    }

    /// The rule the whole hub exists for: a failed poll keeps the previous
    /// reading *and its original stamp*, so the control pass sees it age out
    /// at the true rate rather than drop out on the first hiccup.
    #[test]
    fn a_failed_poll_keeps_the_old_reading_and_its_stamp() {
        let mut s = State::default();
        let t0 = Instant::now();
        s.merge_gpus(vec![gpu(0, Some(70.0))], t0);
        s.merge_drives(vec![drive(0, Some(41.0)), drive(1, Some(44.0))], t0);

        // One GPU and one drive fail their next poll.
        s.merge_gpus(vec![gpu(0, None)], t0 + Duration::from_secs(5));
        s.merge_drives(vec![drive(0, Some(42.0)), drive(1, None)], t0 + Duration::from_secs(5));

        assert_eq!(s.gpus[0].value.temp_c, Some(70.0));
        assert_eq!(s.gpus[0].at, t0, "the GPU stamp did not move");
        assert_eq!(s.drives[0].value.temp_c, Some(42.0));
        assert_eq!(s.drives[0].at, t0 + Duration::from_secs(5), "the drive that answered was re-stamped");
        assert_eq!(s.drives[1].value.temp_c, Some(44.0));
        assert_eq!(s.drives[1].at, t0, "the drive that did not was not");
    }

    /// A device that disappears from the poll output stays listed with its
    /// old stamp: a configured `gpu:1` must age out, not flicker to "missing"
    /// and back.
    #[test]
    fn a_vanished_device_ages_out_instead_of_vanishing() {
        let mut s = State::default();
        let t0 = Instant::now();
        s.merge_gpus(vec![gpu(0, Some(60.0)), gpu(1, Some(65.0))], t0);
        s.merge_gpus(vec![gpu(0, Some(61.0))], t0 + Duration::from_secs(10));
        let mut sorted: Vec<(usize, _)> = s.gpus.iter().map(|g| (g.value.index, g.at)).collect();
        sorted.sort();
        assert_eq!(sorted, vec![(0, t0 + Duration::from_secs(10)), (1, t0)]);
    }

    #[test]
    fn devices_come_out_sorted_by_index() {
        let mut s = State::default();
        s.merge_gpus(vec![gpu(2, Some(1.0)), gpu(0, Some(2.0))], Instant::now());
        s.merge_drives(vec![drive(1, Some(3.0)), drive(0, Some(4.0))], Instant::now());
        assert_eq!(s.gpus.iter().map(|g| g.value.index).collect::<Vec<_>>(), vec![0, 2]);
        assert_eq!(s.drives.iter().map(|d| d.value.index).collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn cadence_never_spins() {
        assert_eq!(cadence(Duration::ZERO), MIN_POLL_INTERVAL);
        assert_eq!(cadence(Duration::from_secs(5)), Duration::from_secs(5));
    }

    /// H6: a failed smartctl sweep returns the drive with `temp_c = None`.
    /// The previous temperature AND its original stamp must survive, so the
    /// control pass ages it out and reaches safe duty rather than seeing a
    /// permanently "fresh" stale temperature. The source label must survive
    /// too (it must not flip to `None` just because one sweep failed).
    #[test]
    fn a_drive_without_a_temperature_keeps_its_stamp_and_source() {
        let mut s = State::default();
        let t0 = Instant::now();
        let mut first = drive(0, Some(41.0));
        first.temp_source = crate::nvme::TempSource::Smartctl;
        s.merge_drives(vec![first], t0);
        let failed = drive(0, None); // smartctl failed, no temperature
        s.merge_drives(vec![failed], t0 + Duration::from_secs(30));
        assert_eq!(s.drives[0].value.temp_c, Some(41.0));
        assert_eq!(s.drives[0].at, t0, "the failed sweep must not re-stamp the drive");
        assert_eq!(s.drives[0].value.temp_source, crate::nvme::TempSource::Smartctl);
    }
}
