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

//! A session is errored once it logs a warning or an error. Each session runs in
//! a `session` span, and this layer finds that span in the scope of every warning
//! and error and counts the session the first time.

use crate::perf::WorkerStats;
use std::sync::atomic::Ordering;
use tracing::span::{Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

/// The span name of a session; `info_span!` takes it only as a literal.
const SESSION: &str = "session";

pub struct ErrorCounter {
  stats: &'static WorkerStats,
}

/// A session span that has counted its error.
struct Errored;

/// A session span perf is closing: what it logs while it goes is not an error.
struct Stopping;

impl ErrorCounter {
  pub fn new(stats: &'static WorkerStats) -> Self {
    Self { stats }
  }
}

/// What the layer needs to see: session spans and warnings or worse. Used as its
/// filter, so info and debug logs stay disabled when nothing else wants them.
pub fn counted(metadata: &Metadata<'_>) -> bool {
  if metadata.is_span() {
    metadata.name() == SESSION
  } else {
    *metadata.level() <= Level::WARN
  }
}

impl<S> Layer<S> for ErrorCounter
where
  S: Subscriber + for<'a> LookupSpan<'a>,
{
  /// The one field recorded on a session span after it opens is `stopping`.
  fn on_record(&self, id: &Id, _values: &Record<'_>, ctx: Context<'_, S>) {
    if let Some(span) = ctx.span(id)
      && span.name() == SESSION
    {
      span.extensions_mut().replace(Stopping);
    }
  }

  fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
    if *event.metadata().level() > Level::WARN {
      return;
    }

    let session = ctx
      .event_scope(event)
      .and_then(|mut scope| scope.find(|span| span.name() == SESSION));
    let Some(session) = session else {
      self.stats.unattributed.fetch_add(1, Ordering::Relaxed);
      return;
    };

    let mut extensions = session.extensions_mut();
    if extensions.get_mut::<Stopping>().is_some() || extensions.replace(Errored).is_some() {
      return;
    }
    self.stats.errored.fetch_add(1, Ordering::Relaxed);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::perf::shm::Shared;
  use tracing::{error, info, info_span, warn};
  use tracing_subscriber::filter::filter_fn;
  use tracing_subscriber::layer::SubscriberExt;

  #[test]
  fn counts_a_session_once_and_ignores_a_stopping_one() {
    let shared = Shared::map().unwrap();
    let stats = &shared.workers[0];
    let subscriber =
      tracing_subscriber::registry().with(ErrorCounter::new(stats).with_filter(filter_fn(counted)));

    tracing::subscriber::with_default(subscriber, || {
      let session = info_span!("session", stopping = false);
      session.in_scope(|| {
        info!("fine");
        warn!("first");
        error!("second");
      });

      warn!("outside");

      let stopped = info_span!("session", stopping = false);
      stopped.record("stopping", true);
      stopped.in_scope(|| warn!("while closing"));
    });

    assert_eq!(stats.errored.load(Ordering::Relaxed), 1);
    assert_eq!(stats.unattributed.load(Ordering::Relaxed), 1);
  }
}
