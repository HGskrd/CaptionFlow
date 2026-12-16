//! Opt-in, local, text-free measurements for desktop smoke tests.
//! Next frame is an upper bound on the time until GPUI submits a render.
//! It does not measure a monitor's physical presentation timestamp.
use gpui::Window;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

#[derive(Default)]
struct Samples {
    pending: Option<Instant>,
    delays: Vec<u128>,
    locks: Vec<u128>,
}
static METRICS: LazyLock<Option<Mutex<Samples>>> = LazyLock::new(|| {
    (std::env::args().any(|a| a == "--smoke-test")
        && std::env::var_os("CAPTIONFLOW_FRAME_REPORT").is_some())
    .then(Mutex::default)
});

pub fn received() {
    if let Some(metrics) = METRICS.as_ref() {
        metrics
            .lock()
            .unwrap()
            .pending
            .get_or_insert_with(Instant::now);
    }
}
pub fn snapshot(window: &Window, locked: Instant) {
    if let Some(metrics) = METRICS.as_ref() {
        let start = {
            let mut s = metrics.lock().unwrap();
            s.locks.push(locked.elapsed().as_micros());
            s.pending.take()
        };
        if let Some(start) = start {
            window.on_next_frame(move |_, _| {
                metrics
                    .lock()
                    .unwrap()
                    .delays
                    .push(start.elapsed().as_micros());
            });
        }
    }
}
pub fn report() {
    if let Some(metrics) = METRICS.as_ref() {
        let mut s = metrics.lock().unwrap();
        let p95 = |values: &mut [u128]| {
            values.sort_unstable();
            values
                .get((values.len() * 95).div_ceil(100).saturating_sub(1))
                .copied()
        };
        let report = serde_json::json!({"frames":s.locks.len(), "updates":s.delays.len(),
            "event_to_next_frame_p95_us":p95(&mut s.delays),"live_lock_p95_us":p95(&mut s.locks)});
        eprintln!("CaptionFlow metrics {report}");
    }
}
