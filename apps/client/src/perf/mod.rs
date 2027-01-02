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

//! Load testing a relay: publishers run in this process, and subscriber sessions in
//! forked worker processes, which report through shared memory.
//!
//! The publishers stamp each object with its send time in the LOC Timestamp
//! property. Latency is the receive time minus that stamp, which needs one clock:
//! the publishers and subscribers all run on this machine.

mod errors;
mod shm;
mod tui;
mod worker;

pub use shm::{MAX_WORKERS, WorkerStats};

use crate::cli::PerfArgs;
use crate::connection::MoqConnection;
use crate::run::publisher::{self, Content, PublishConfig};
use anyhow::Result;
use moqtail::model::common::pair::KeyValuePair;
use moqtail::model::property::constant::LOCPropertyId;
use moqtail::model::property::object_property::ObjectProperty;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid, fork, getpid};
use shm::{Shared, Totals, latency_between, percentile};
use std::fs::{File, OpenOptions};
use std::io::IsTerminal;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::level_filters::LevelFilter;
use tracing::{Instrument, info_span, warn};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

/// How often the counters are sampled.
const SAMPLE: Duration = Duration::from_secs(1);

/// Samples between two progress lines of a run without the UI.
const PROGRESS_EVERY: u64 = 5;

/// Microseconds since the Unix epoch on this machine's clock.
fn now_micros() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_micros() as u64)
    .unwrap_or(0)
}

/// The LOC Timestamp property carrying the send time.
pub fn send_timestamp() -> Option<ObjectProperty> {
  KeyValuePair::try_new_varint(LOCPropertyId::Timestamp as u64, now_micros())
    .and_then(ObjectProperty::deserialize)
    .ok()
}

/// Counts one session's objects into its worker's stats, and on its own, so the
/// worker can tell when the session has stalled.
#[derive(Clone)]
pub struct Recorder {
  stats: &'static WorkerStats,
  received: Arc<AtomicU64>,
}

impl Recorder {
  pub fn record(&self, payload_len: usize, properties: Option<&Vec<ObjectProperty>>, gap: bool) {
    self.received.fetch_add(1, Ordering::Relaxed);
    self.stats.record(payload_len, properties, gap);
  }
}

fn sent_at(properties: Option<&Vec<ObjectProperty>>) -> Option<u64> {
  properties?.iter().find_map(|p| match p {
    ObjectProperty::Unknown {
      kvp: KeyValuePair::VarInt { type_value, value },
    } if *type_value == LOCPropertyId::Timestamp as u64 => Some(*value),
    _ => None,
  })
}

/// What can change while a run goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
  pub subscribers: u64,
  pub ramp: u64,
  /// Each track's bitrate in kbps.
  pub bitrate: u64,
}

/// Forks the workers, runs the publishers and either the UI or a static run, then
/// stops the workers and reports.
pub fn main(args: PerfArgs) -> Result<()> {
  let workers = args.workers.map_or_else(default_workers, |w| w as usize);
  let log_path = args.log_file.clone().unwrap_or_else(|| {
    let name = format!("moqtail-perf-{}.log", std::process::id());
    std::env::temp_dir().join(name).display().to_string()
  });
  let log = OpenOptions::new()
    .create(true)
    .append(true)
    .open(&log_path)?;
  let shared = Shared::map()?;
  let parent = getpid();

  let mut children = Vec::new();
  for index in 0..workers {
    // SAFETY: this process has one thread: no runtime or logger has started yet.
    match unsafe { fork() } {
      Ok(ForkResult::Child) => worker::run(index, workers, &args, shared, parent, log),
      Ok(ForkResult::Parent { child }) => children.push(child),
      Err(e) => {
        stop(shared, &children);
        return Err(e.into());
      }
    }
  }

  init_logging(log, &shared.publishers);
  let runtime = tokio::runtime::Runtime::new()?;
  let payload = Arc::new(AtomicUsize::new(payload_size(args.bitrate, args.interval)));
  for track in 0..u64::from(args.publishers) {
    let span = info_span!("session", publisher = track, stopping = false);
    runtime.spawn(publish(args.clone(), track, payload.clone(), shared).instrument(span));
  }

  let mut monitor = Monitor::new(&args, log_path, shared, children, payload);
  let result = if args.no_tui || !std::io::stdout().is_terminal() {
    runtime.block_on(run_static(&mut monitor));
    Ok(())
  } else {
    tui::run(&mut monitor)
  };

  let summary = monitor.summary();
  stop(shared, &monitor.children);
  runtime.shutdown_background();
  if let Some(path) = &args.report {
    std::fs::write(path, serde_json::to_string_pretty(&summary)?)?;
  }
  print_summary(&summary);
  result
}

fn default_workers() -> usize {
  std::thread::available_parallelism()
    .map_or(1, |n| n.get())
    .min(MAX_WORKERS)
}

/// Logs to `log` at RUST_LOG's level (warn by default), and counts warnings and
/// errors into `stats`.
fn init_logging(log: File, stats: &'static WorkerStats) {
  let filter = EnvFilter::builder()
    .with_default_directive(LevelFilter::WARN.into())
    .from_env_lossy();
  let output = tracing_subscriber::fmt::layer()
    .with_writer(Arc::new(log))
    .with_ansi(false)
    .with_filter(filter);
  let counter = errors::ErrorCounter::new(stats).with_filter(filter_fn(errors::counted));
  tracing_subscriber::registry()
    .with(output)
    .with(counter)
    .init();

  // A panic is an error of the session it happens in, and goes to the log rather
  // than over the terminal.
  std::panic::set_hook(Box::new(|info| tracing::error!("{info}")));
}

fn track_name(track: u64) -> String {
  format!("perf-{track}")
}

/// Payload bytes per object that make `bitrate_kbps` at one object per `interval_ms`.
fn payload_size(bitrate_kbps: u64, interval_ms: u64) -> usize {
  (bitrate_kbps * interval_ms / 8).max(1) as usize
}

/// Publishes perf track `track` until the run ends; any end before that is logged
/// as a warning.
async fn publish(args: PerfArgs, track: u64, payload: Arc<AtomicUsize>, shared: &'static Shared) {
  shared.publishers.started.fetch_add(1, Ordering::Relaxed);
  let connect = &args.connect;
  let established = MoqConnection::establish(
    &connect.server,
    connect.no_cert_validation,
    connect.transport,
  )
  .await;
  let moq = match established {
    Ok((moq, _goaway)) => moq,
    Err(e) => {
      warn!("Publisher could not connect: {e:#}");
      return;
    }
  };
  shared.publishers.active.fetch_add(1, Ordering::Relaxed);

  let config = PublishConfig {
    namespace: args.namespace.clone(),
    track_name: track_name(track),
    delivery_mode: args.delivery_mode,
    group_count: u64::MAX,
    // Past every group of an earlier run on this track: a relay that still holds
    // that run's Objects delivers only what comes after them.
    first_group: now_micros(),
    pre_published_groups: 0,
    interval: args.interval,
    objects_per_group: args.objects_per_group,
    object_id_step: 1,
    group_id_step: 1,
    payload_size: payload.load(Ordering::Relaxed),
    track_alias: track,
    publisher_priority: 128,
    content: Content {
      subgroups_per_group: 1,
      timestamp: true,
      live_payload_size: Some(payload),
      ..Content::default()
    },
  };
  let result = publisher::run(moq, config).await;
  shared.publishers.active.fetch_sub(1, Ordering::Relaxed);
  match result {
    Ok(()) => warn!("Publisher ended before the run did"),
    Err(e) => warn!("Publisher failed: {e:#}"),
  }
}

/// Sets `stop`, which every worker polls, and waits for them to exit.
fn stop(shared: &Shared, children: &[Pid]) {
  shared.stop.store(true, Ordering::Relaxed);
  for child in children {
    // An error means the worker was already reaped.
    let _ = waitpid(*child, None);
  }
}

/// The run's state as the UI and the static run see it: the controls, which it
/// passes on to the workers and publishers, and the counters, sampled each second.
pub struct Monitor<'a> {
  pub args: &'a PerfArgs,
  pub log_path: String,
  pub controls: Controls,
  pub sample: Sample,
  /// One point per sample, oldest first.
  pub history: Vec<Point>,
  shared: &'static Shared,
  children: Vec<Pid>,
  dead: Vec<bool>,
  payload: Arc<AtomicUsize>,
  previous: Totals,
  sampled: Instant,
  started: Instant,
}

/// What the UI plots of one sample.
pub struct Point {
  /// Since the run started.
  pub seconds: f64,
  pub active: f64,
  pub target: f64,
  pub received_mbps: f64,
  pub expected_mbps: f64,
}

/// One second of the run.
#[derive(Clone, Debug, Default)]
pub struct Sample {
  /// Counted since the run started.
  pub totals: Totals,
  pub publisher_issues: u64,
  pub objects_per_s: f64,
  pub received_mbps: f64,
  pub expected_mbps: f64,
  pub gaps_per_s: f64,
  /// p50, p95 and p99 of the objects of this second, in milliseconds.
  pub latency_ms: [Option<f64>; 3],
}

impl<'a> Monitor<'a> {
  fn new(
    args: &'a PerfArgs,
    log_path: String,
    shared: &'static Shared,
    children: Vec<Pid>,
    payload: Arc<AtomicUsize>,
  ) -> Self {
    let controls = Controls {
      subscribers: u64::from(args.subscribers),
      ramp: u64::from(args.ramp),
      bitrate: args.bitrate,
    };
    let dead = vec![false; children.len()];
    let monitor = Self {
      args,
      log_path,
      controls,
      sample: Sample::default(),
      history: Vec::new(),
      shared,
      children,
      dead,
      payload,
      previous: Totals::default(),
      sampled: Instant::now(),
      started: Instant::now(),
    };
    monitor.apply();
    monitor
  }

  pub fn set(&mut self, controls: Controls) {
    self.controls = controls;
    self.apply();
  }

  fn apply(&self) {
    let Controls {
      subscribers,
      ramp,
      bitrate,
    } = self.controls;
    self.shared.target.store(subscribers, Ordering::Relaxed);
    self.shared.ramp.store(ramp, Ordering::Relaxed);
    let payload = payload_size(bitrate, self.args.interval);
    self.payload.store(payload, Ordering::Relaxed);
  }

  pub fn workers_alive(&self) -> usize {
    self.dead.iter().filter(|dead| !**dead).count()
  }

  pub fn done(&self) -> bool {
    self.args.duration > 0 && self.started.elapsed().as_secs() >= self.args.duration
  }

  /// Reads the counters and works out the second since the last sample.
  pub fn tick(&mut self) {
    for (child, dead) in self.children.iter().zip(&mut self.dead) {
      if !*dead {
        let status = waitpid(*child, Some(WaitPidFlag::WNOHANG));
        *dead = !matches!(status, Ok(WaitStatus::StillAlive));
      }
    }

    let totals = self.shared.totals(&self.dead);
    let seconds = self.sampled.elapsed().as_secs_f64().max(f64::EPSILON);
    let latency = latency_between(&self.previous, &totals);
    let publishers = Totals::of(&self.shared.publishers);
    let received_mbps = (totals.bytes - self.previous.bytes) as f64 * 8.0 / seconds / 1e6;
    let expected_mbps = (self.controls.bitrate * totals.active) as f64 / 1e3;
    self.history.push(Point {
      seconds: self.started.elapsed().as_secs_f64(),
      active: totals.active as f64,
      target: self.controls.subscribers as f64,
      received_mbps,
      expected_mbps,
    });
    self.sample = Sample {
      publisher_issues: publishers.errored + publishers.unattributed,
      objects_per_s: (totals.objects - self.previous.objects) as f64 / seconds,
      received_mbps,
      expected_mbps,
      gaps_per_s: (totals.gaps - self.previous.gaps) as f64 / seconds,
      latency_ms: [0.50, 0.95, 0.99].map(|q| percentile(&latency, q).map(|us| us as f64 / 1e3)),
      totals: totals.clone(),
    };
    self.previous = totals;
    self.sampled = Instant::now();
  }

  /// The whole run, as `--report` writes it.
  fn summary(&self) -> serde_json::Value {
    let totals = self.shared.totals(&self.dead);
    let publishers = Totals::of(&self.shared.publishers);
    let elapsed = self.started.elapsed().as_secs_f64();
    let latency = |q| percentile(&totals.latency, q).map(|us| us as f64 / 1e3);
    serde_json::json!({
      "elapsed_s": elapsed,
      "subscribers": {
        "target": self.controls.subscribers,
        "active": totals.active,
        "started": totals.started,
        "connected": totals.connected,
        "connect_failed": totals.connect_failed,
        "errored": totals.errored,
        "ended_early": totals.ended,
        "error_rate": totals.error_rate(),
        "unattributed_warnings": totals.unattributed,
      },
      "publishers": {
        "count": self.args.publishers,
        "bitrate_kbps": self.controls.bitrate,
        "issues": publishers.errored + publishers.unattributed,
      },
      "workers": {
        "count": self.children.len(),
        "lost": self.children.len() - self.workers_alive(),
      },
      "objects": totals.objects,
      "bytes": totals.bytes,
      "objects_per_s": totals.objects as f64 / elapsed,
      "received_mbps": totals.bytes as f64 * 8.0 / elapsed / 1e6,
      "gaps": totals.gaps,
      "latency_ms": {
        "p50": latency(0.50),
        "p95": latency(0.95),
        "p99": latency(0.99),
      },
    })
  }
}

/// Holds the settings the flags gave until `--duration` passes or Ctrl-C, with a
/// progress line on stderr every few seconds.
async fn run_static(monitor: &mut Monitor<'_>) {
  let mut ticker = tokio::time::interval(SAMPLE);
  ticker.tick().await;

  for second in 1.. {
    tokio::select! {
      _ = ticker.tick() => {}
      _ = tokio::signal::ctrl_c() => return,
    }
    monitor.tick();
    if second % PROGRESS_EVERY == 0 {
      eprintln!("{}", progress_line(monitor));
    }
    if monitor.done() {
      return;
    }
  }
}

fn progress_line(monitor: &Monitor<'_>) -> String {
  let sample = &monitor.sample;
  let totals = &sample.totals;
  format!(
    "[{:>4}s] subscribers {}/{}  errored {} ({})  received {:.1}/{:.1} Mbps  p95 {}",
    monitor.started.elapsed().as_secs(),
    totals.active,
    monitor.controls.subscribers,
    totals.errored,
    percent(totals.error_rate()),
    sample.received_mbps,
    sample.expected_mbps,
    millis(sample.latency_ms[1]),
  )
}

fn percent(rate: Option<f64>) -> String {
  rate.map_or_else(|| "-".into(), |rate| format!("{:.2}%", rate * 100.0))
}

fn millis(ms: Option<f64>) -> String {
  ms.map_or_else(|| "-".into(), |ms| format!("{ms:.1} ms"))
}

/// Prints the summary as `section.key  value` lines.
fn print_summary(summary: &serde_json::Value) {
  println!("MOQtail perf summary");
  for (key, value) in summary.as_object().into_iter().flatten() {
    match value.as_object() {
      Some(section) => {
        for (field, value) in section {
          println!("  {:<34} {value}", format!("{key}.{field}"));
        }
      }
      None => println!("  {key:<34} {value}"),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn payload_size_makes_the_bitrate() {
    // 2000 kbps at one object per 33 ms is 8250 bytes an object.
    assert_eq!(payload_size(2000, 33), 8250);
    assert_eq!(payload_size(0, 33), 1);
  }
}
