// Copyright 2026 The MOQtail Authors
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! The memory a perf run's processes share. It takes no locks: the parent alone
//! writes the controls, and each worker alone writes its own `WorkerStats`, which
//! the parent only reads.

use moqtail::model::property::object_property::ObjectProperty;
use nix::sys::mman::{MapFlags, ProtFlags, mmap_anonymous};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const MAX_WORKERS: usize = 256;

/// Latency histogram buckets: the first four are exact microseconds, then four per
/// power of two, which reaches past an hour.
const BUCKETS: usize = 128;

/// One process's counters, written by that process alone. Cache-line aligned so
/// two workers never write to the same line.
#[repr(C, align(64))]
pub struct WorkerStats {
  /// Sessions running now: connecting or subscribed.
  pub active: AtomicU64,
  pub started: AtomicU64,
  pub connected: AtomicU64,
  pub connect_failed: AtomicU64,
  /// Sessions that logged a warning or an error.
  pub errored: AtomicU64,
  /// Sessions whose subscription ended before perf stopped them.
  pub ended: AtomicU64,
  pub objects: AtomicU64,
  pub bytes: AtomicU64,
  pub gaps: AtomicU64,
  /// Warnings and errors logged outside any session.
  pub unattributed: AtomicU64,
  /// End-to-end latency of the timestamped objects, by bucket.
  pub latency: [AtomicU64; BUCKETS],
}

#[repr(C)]
pub struct Shared {
  pub stop: AtomicBool,
  /// Subscriber sessions to hold across all workers.
  pub target: AtomicU64,
  /// Sessions started per second across all workers; 0 is no limit.
  pub ramp: AtomicU64,
  /// The parent's publishers.
  pub publishers: WorkerStats,
  pub workers: [WorkerStats; MAX_WORKERS],
}

impl Shared {
  /// Maps the shared memory. Mapped before forking, every process sees the same.
  pub fn map() -> nix::Result<&'static Self> {
    let len = NonZeroUsize::new(size_of::<Self>()).expect("Shared is not empty");
    let flags = MapFlags::MAP_SHARED;
    let protection = ProtFlags::PROT_READ | ProtFlags::PROT_WRITE;
    // SAFETY: a fresh anonymous mapping aliases nothing.
    let memory = unsafe { mmap_anonymous(None, len, protection, flags)? };
    // SAFETY: the mapping is page-aligned, zero-filled (a valid value for every
    // atomic in `Shared`) and never unmapped.
    Ok(unsafe { memory.cast::<Self>().as_ref() })
  }

  /// The subscriber counters summed over the first `dead.len()` workers.
  pub fn totals(&self, dead: &[bool]) -> Totals {
    let mut totals = Totals::default();
    for (stats, dead) in self.workers.iter().zip(dead) {
      let mut worker = Totals::of(stats);
      // shortcut: counts every session a dead worker held as errored, even one already
      // counted; track errored sessions per worker if workers start dying in practice.
      if *dead {
        worker.errored += worker.active;
        worker.active = 0;
      }
      totals.add(&worker);
    }
    totals
  }
}

impl WorkerStats {
  /// Counts one received object, and its latency when it carries a send time.
  pub fn record(&self, payload_len: usize, properties: Option<&Vec<ObjectProperty>>, gap: bool) {
    self.objects.fetch_add(1, Ordering::Relaxed);
    self.bytes.fetch_add(payload_len as u64, Ordering::Relaxed);
    if gap {
      self.gaps.fetch_add(1, Ordering::Relaxed);
    }
    if let Some(sent) = super::sent_at(properties) {
      let latency = super::now_micros().saturating_sub(sent);
      self.latency[bucket(latency)].fetch_add(1, Ordering::Relaxed);
    }
  }
}

/// A plain copy of counters, to sum and compare.
#[derive(Clone, Debug, Default)]
pub struct Totals {
  pub active: u64,
  pub started: u64,
  pub connected: u64,
  pub connect_failed: u64,
  pub errored: u64,
  pub ended: u64,
  pub objects: u64,
  pub bytes: u64,
  pub gaps: u64,
  pub unattributed: u64,
  pub latency: Vec<u64>,
}

impl Totals {
  pub fn of(stats: &WorkerStats) -> Self {
    let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
    Self {
      active: load(&stats.active),
      started: load(&stats.started),
      connected: load(&stats.connected),
      connect_failed: load(&stats.connect_failed),
      errored: load(&stats.errored),
      ended: load(&stats.ended),
      objects: load(&stats.objects),
      bytes: load(&stats.bytes),
      gaps: load(&stats.gaps),
      unattributed: load(&stats.unattributed),
      latency: stats.latency.iter().map(load).collect(),
    }
  }

  fn add(&mut self, other: &Self) {
    self.active += other.active;
    self.started += other.started;
    self.connected += other.connected;
    self.connect_failed += other.connect_failed;
    self.errored += other.errored;
    self.ended += other.ended;
    self.objects += other.objects;
    self.bytes += other.bytes;
    self.gaps += other.gaps;
    self.unattributed += other.unattributed;
    self.latency.resize(BUCKETS, 0);
    for (sum, count) in self.latency.iter_mut().zip(&other.latency) {
      *sum += count;
    }
  }

  /// Errored sessions over started ones; `None` before any started.
  pub fn error_rate(&self) -> Option<f64> {
    (self.started > 0).then(|| self.errored as f64 / self.started as f64)
  }
}

/// The latency histogram of what arrived between `earlier` and `later`.
pub fn latency_between(earlier: &Totals, later: &Totals) -> Vec<u64> {
  later
    .latency
    .iter()
    .zip(earlier.latency.iter().chain(std::iter::repeat(&0)))
    .map(|(later, earlier)| later.saturating_sub(*earlier))
    .collect()
}

/// The nearest-rank percentile of a latency histogram, in microseconds, as the
/// upper bound of the bucket it falls in; `None` when it is empty.
pub fn percentile(histogram: &[u64], q: f64) -> Option<u64> {
  let count: u64 = histogram.iter().sum();
  if count == 0 {
    return None;
  }

  let rank = ((q * count as f64).ceil() as u64).clamp(1, count);
  let mut seen = 0;
  for (bucket, n) in histogram.iter().enumerate() {
    seen += n;
    if seen >= rank {
      return Some(bucket_floor(bucket + 1) - 1);
    }
  }
  None
}

fn bucket(micros: u64) -> usize {
  if micros < 4 {
    return micros as usize;
  }
  let log = 63 - micros.leading_zeros() as usize;
  let quarter = ((micros >> (log - 2)) & 3) as usize;
  ((log - 1) * 4 + quarter).min(BUCKETS - 1)
}

/// The smallest latency that falls in `bucket`.
fn bucket_floor(bucket: usize) -> u64 {
  if bucket < 4 {
    return bucket as u64;
  }
  let log = bucket / 4 + 1;
  (4 + (bucket % 4) as u64) << (log - 2)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn every_latency_falls_in_the_bucket_that_holds_it() {
    for micros in [0, 1, 3, 4, 7, 8, 9, 10, 15, 16, 999, 1_000, 65_535, 1 << 31] {
      let b = bucket(micros);
      assert!(
        bucket_floor(b) <= micros && micros < bucket_floor(b + 1),
        "{micros}"
      );
    }
  }

  #[test]
  fn percentile_uses_nearest_rank_over_buckets() {
    let mut histogram = vec![0; BUCKETS];
    histogram[bucket(1)] = 50;
    histogram[bucket(1_000)] = 49;
    histogram[bucket(100_000)] = 1;
    assert_eq!(percentile(&histogram, 0.50), Some(1));
    let p95 = percentile(&histogram, 0.95).unwrap();
    assert!((1_000..1_250).contains(&p95), "{p95}");
    assert!(percentile(&histogram, 1.0).unwrap() >= 100_000);
    assert_eq!(percentile(&[0; BUCKETS], 0.5), None);
  }

  #[test]
  fn records_latency_from_the_send_timestamp() {
    let shared = Shared::map().unwrap();
    let stats = &shared.workers[0];
    let stamped = vec![super::super::send_timestamp().unwrap()];
    stats.record(100, Some(&stamped), false);
    stats.record(50, None, true);

    let totals = shared.totals(&[false]);
    assert_eq!((totals.objects, totals.bytes, totals.gaps), (2, 150, 1));
    assert_eq!(totals.latency.iter().sum::<u64>(), 1);
  }

  #[test]
  fn a_dead_worker_counts_its_sessions_as_errored() {
    let shared = Shared::map().unwrap();
    shared.workers[1].active.store(3, Ordering::Relaxed);
    shared.workers[1].started.store(3, Ordering::Relaxed);

    let totals = shared.totals(&[false, true]);
    assert_eq!((totals.active, totals.errored), (0, 3));
    assert_eq!(totals.error_rate(), Some(1.0));
  }
}
