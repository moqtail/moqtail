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

//! A worker process: holds its share of the subscriber sessions, starting them no
//! faster than its share of the ramp, replacing those that end, and stopping the
//! newest when the target drops.

use crate::cli::{CliFilter, PerfArgs};
use crate::connection::MoqConnection;
use crate::perf::shm::Shared;
use crate::perf::{Recorder, WorkerStats};
use crate::run::subscriber::{self, SubscribeConfig};
use moqtail::model::control::constant::{GroupOrder, SwitchMode};
use moqtail::transport::connection::TransportConnection;
use nix::sys::signal::{SigHandler, Signal, signal};
use nix::unistd::{Pid, getppid};
use std::convert::Infallible;
use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::task::JoinHandle;
use tracing::{Instrument, Span, error, info_span, warn};

const TICK: Duration = Duration::from_millis(100);

/// How long a subscriber waits for its publisher to appear, so the first
/// sessions need not race the publishers' PUBLISH.
const RENDEZVOUS_MS: u64 = 3_000;

/// Seconds without an object after which a session counts as stalled, at least.
/// Longer than the rendezvous, so waiting for a publisher is not a stall.
const STALL_SECS: u64 = 5;

/// Runs worker `index` of `workers` until the parent stops it or goes away.
pub fn run(
  index: usize,
  workers: usize,
  args: &PerfArgs,
  shared: &'static Shared,
  parent: Pid,
  log: File,
) -> ! {
  // Ctrl-C reaches the whole process group; the parent says when workers stop.
  // SAFETY: ignoring a signal installs no handler.
  let _ = unsafe { signal(Signal::SIGINT, SigHandler::SigIgn) };
  super::init_logging(log, &shared.workers[index]);

  let runtime = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build();
  let code = match runtime {
    Ok(runtime) => {
      runtime.block_on(hold_sessions(
        index,
        workers,
        Arc::new(args.clone()),
        shared,
        parent,
      ));
      0
    }
    Err(e) => {
      error!("Worker {index} could not start a runtime: {e}");
      1
    }
  };
  std::process::exit(code)
}

async fn hold_sessions(
  index: usize,
  workers: usize,
  args: Arc<PerfArgs>,
  shared: &'static Shared,
  parent: Pid,
) {
  let stats = &shared.workers[index];
  let mut sessions: Vec<Session> = Vec::new();
  let mut started = 0u64;
  let mut budget = 0.0;
  let mut ticker = tokio::time::interval(TICK);

  loop {
    ticker.tick().await;
    if shared.stop.load(Ordering::Relaxed) || getppid() != parent {
      break;
    }

    sessions.retain(|session| !session.task.is_finished());
    let target = share(shared.target.load(Ordering::Relaxed), workers, index);
    while sessions.len() as u64 > target {
      sessions.pop().expect("above a target").stop();
    }

    let missing = target - sessions.len() as u64;
    let ramp = shared.ramp.load(Ordering::Relaxed) as f64 / workers as f64 * TICK.as_secs_f64();
    let starts = if ramp > 0.0 {
      // Unused starts carry over, but at most one tick's worth, so an idle worker
      // does not save up a burst.
      budget = (budget + ramp).min(ramp.max(1.0));
      let starts = missing.min(budget as u64);
      budget -= starts as f64;
      starts
    } else {
      missing
    };

    for _ in 0..starts {
      let track = (started * workers as u64 + index as u64) % u64::from(args.publishers);
      sessions.push(Session::start(index, started, track, args.clone(), stats));
      started += 1;
    }
    stats.active.store(sessions.len() as u64, Ordering::Relaxed);
  }

  for session in sessions {
    session.stop();
  }
  // Lets the CONNECTION_CLOSE frames leave before the process does.
  tokio::time::sleep(TICK).await;
}

/// Worker `index`'s share of `total`: an even split, the remainder going one
/// each to the first workers.
fn share(total: u64, workers: usize, index: usize) -> u64 {
  let workers = workers as u64;
  total / workers + u64::from((index as u64) < total % workers)
}

struct Session {
  span: Span,
  task: JoinHandle<()>,
  connection: Arc<OnceLock<Arc<TransportConnection>>>,
}

impl Session {
  fn start(
    worker: usize,
    id: u64,
    track: u64,
    args: Arc<PerfArgs>,
    stats: &'static WorkerStats,
  ) -> Self {
    stats.started.fetch_add(1, Ordering::Relaxed);
    let span = info_span!("session", worker, id, track, stopping = false);
    let connection = Arc::new(OnceLock::new());
    let task =
      tokio::spawn(subscribe(args, track, stats, connection.clone()).instrument(span.clone()));
    Self {
      span,
      task,
      connection,
    }
  }

  /// Ends the session on perf's behalf, so nothing it logs while closing counts.
  fn stop(self) {
    self.span.record("stopping", true);
    self.task.abort();
    // The subscription's own tasks hold the connection open until it closes.
    if let Some(connection) = self.connection.get() {
      connection.close(0u32, b"perf stopped the session");
    }
  }
}

/// Connects and subscribes until the session ends. Running until perf stops it is
/// the only way it ends well, so every other end is logged as a warning.
async fn subscribe(
  args: Arc<PerfArgs>,
  track: u64,
  stats: &'static WorkerStats,
  opened: Arc<OnceLock<Arc<TransportConnection>>>,
) {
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
      stats.connect_failed.fetch_add(1, Ordering::Relaxed);
      warn!("Could not connect: {e:#}");
      return;
    }
  };
  stats.connected.fetch_add(1, Ordering::Relaxed);

  let connection = moq.connection.clone();
  opened.get_or_init(|| connection.clone());
  let recorder = Recorder {
    stats,
    received: Arc::new(AtomicU64::new(0)),
  };
  let received = recorder.received.clone();
  let result = tokio::select! {
    result = subscriber::run(moq, subscribe_config(&args, track, recorder)) => result,
    never = watch_for_stalls(&received, stall_secs(args.interval)) => match never {},
  };
  stats.ended.fetch_add(1, Ordering::Relaxed);
  connection.close(0u32, b"session ended");

  match result {
    Ok(()) => warn!("Session ended before perf stopped it"),
    Err(e) => warn!("Session failed: {e:#}"),
  }
}

/// How long a stream objects come `interval_ms` apart can go quiet: three missed
/// objects, and never less than `STALL_SECS`.
fn stall_secs(interval_ms: u64) -> u64 {
  STALL_SECS.max((3 * interval_ms).div_ceil(1000))
}

/// Logs a warning each time `received` stops growing for `stall` seconds.
async fn watch_for_stalls(received: &AtomicU64, stall: u64) -> Infallible {
  let mut ticker = tokio::time::interval(Duration::from_secs(1));
  let mut last = received.load(Ordering::Relaxed);
  let mut quiet = 0;
  loop {
    ticker.tick().await;
    let now = received.load(Ordering::Relaxed);
    quiet = if now == last { quiet + 1 } else { 0 };
    last = now;
    if quiet == stall {
      warn!("No objects for {stall} s");
    }
  }
}

/// A plain live subscription to perf track `track`, counted by `recorder`.
fn subscribe_config(args: &PerfArgs, track: u64, recorder: Recorder) -> SubscribeConfig {
  SubscribeConfig {
    namespace: args.namespace.clone(),
    track_name: super::track_name(track),
    delivery_mode: args.delivery_mode,
    duration: 0,
    subscriber_priority: 128,
    group_order: GroupOrder::Ascending,
    extra_track: None,
    forward: true,
    include_properties: true,
    rendezvous_timeout: RENDEZVOUS_MS,
    update_forward_after: 0,
    filter: CliFilter::NextObject,
    filter_start_group: 0,
    filter_start_object: 0,
    end_group_delta: 0,
    filter_end_object: 0,
    fill: false,
    fill_start_group: None,
    switch_after: 0,
    switch_track: None,
    switch_mode: SwitchMode::Hard,
    switch_publish_done: false,
    switch_start_group: 0,
    range_filters: Vec::new(),
    fill_range_filters: Vec::new(),
    update_filters_after: 0,
    update_range_filters: Vec::new(),
    ignore_filter_limit: false,
    perf: Some(recorder),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_slow_stream_gets_a_longer_stall_limit() {
    assert_eq!(stall_secs(33), STALL_SECS);
    assert_eq!(stall_secs(6_000), 18);
  }

  #[test]
  fn shares_split_the_total_and_add_up_to_it() {
    assert_eq!(
      (0..4).map(|i| share(10, 4, i)).collect::<Vec<_>>(),
      [3, 3, 2, 2]
    );
    assert_eq!((0..3).map(|i| share(9, 3, i)).sum::<u64>(), 9);
    assert_eq!(share(1, 8, 7), 0);
  }
}
