//! The one in-process timing method for Markkit speed evals.
//!
//! Decisions (benchmarks/README.md, "Timing"):
//! - Calibrate with one untimed call, then size a batch to about
//!   [`BATCH_TARGET`] of work (1..=[`MAX_BATCH`] calls), run [`WARMUP`] untimed
//!   batches and [`BATCHES`] timed ones; the result is the median per-call time
//!   over batches. Batching keeps sub-microsecond calls above timer resolution;
//!   the median drops scheduler noise. The Wasm timer
//!   (`benchmarks/study/wasm_timer.mjs`) implements the same rule.
//! - Metrics use the same names as the process method (`time_ms`,
//!   `time_ms_min`, `time_ms_max`, `timed_runs`) plus `batch_size`, so every
//!   suite's report reads the same way.
//! - Timing a debug build is meaningless: speed evals refuse it.

use std::time::{Duration, Instant};

use mira::Transcript;

pub const WARMUP: usize = 2;
pub const BATCHES: usize = 11;
pub const BATCH_TARGET: Duration = Duration::from_millis(20);
pub const MAX_BATCH: u32 = 1000;

/// Per-call timing in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timing {
    pub median_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub batches: usize,
    pub batch_size: u32,
}

impl Timing {
    pub fn record(&self, t: &mut Transcript) {
        t.timing.duration_ms = self.median_ms.round() as u64;
        t.record_metric("time_ms", self.median_ms);
        t.record_metric("time_ms_min", self.min_ms);
        t.record_metric("time_ms_max", self.max_ms);
        t.record_metric("timed_runs", self.batches as f64);
        t.record_metric("batch_size", f64::from(self.batch_size));
    }
}

/// Batch size that makes one batch take about [`BATCH_TARGET`] given one call's time.
pub fn batch_size(one_call: Duration) -> u32 {
    let per = one_call.as_nanos().max(1);
    (BATCH_TARGET.as_nanos() / per).clamp(1, u128::from(MAX_BATCH)) as u32
}

pub fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// Time `call` with the standard method. The first error stops timing.
pub fn time<E>(mut call: impl FnMut() -> Result<(), E>) -> Result<Timing, E> {
    let start = Instant::now();
    call()?;
    let n = batch_size(start.elapsed());
    let mut per_call = Vec::with_capacity(BATCHES);
    for i in 0..WARMUP + BATCHES {
        let start = Instant::now();
        for _ in 0..n {
            std::hint::black_box(call())?;
        }
        if i >= WARMUP {
            per_call.push(start.elapsed().as_secs_f64() * 1e3 / f64::from(n));
        }
    }
    let min_ms = per_call.iter().copied().fold(f64::INFINITY, f64::min);
    let max_ms = per_call.iter().copied().fold(0.0, f64::max);
    Ok(Timing {
        median_ms: median(per_call),
        min_ms,
        max_ms,
        batches: BATCHES,
        batch_size: n,
    })
}

/// Speed evals run only in release builds: `Some(infra error)` in a debug build.
pub fn debug_build_refused() -> Option<Transcript> {
    cfg!(debug_assertions).then(|| {
        Transcript::infra_error("speed evals need a release build (just bench builds one)")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_size_targets_twenty_ms() {
        assert_eq!(batch_size(Duration::from_millis(40)), 1);
        assert_eq!(batch_size(Duration::from_millis(2)), 10);
        assert_eq!(batch_size(Duration::from_nanos(1)), MAX_BATCH);
        assert_eq!(batch_size(Duration::ZERO), MAX_BATCH);
    }

    #[test]
    fn median_is_middle_value() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
    }

    #[test]
    fn time_counts_calls_and_stops_on_error() {
        let mut calls = 0u32;
        let t = time(|| {
            calls += 1;
            Ok::<_, ()>(())
        })
        .unwrap();
        assert_eq!(t.batches, BATCHES);
        assert_eq!(calls, 1 + t.batch_size * (WARMUP + BATCHES) as u32);
        assert!(t.min_ms <= t.median_ms && t.median_ms <= t.max_ms);
        let mut n = 0;
        assert_eq!(
            time(|| {
                n += 1;
                if n > 3 { Err("boom") } else { Ok(()) }
            }),
            Err("boom")
        );
    }
}
