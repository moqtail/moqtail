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

use crate::perf::{Controls, Monitor, Point, SAMPLE, millis, percent};
use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style, Stylize};
use ratatui::symbols::Marker;
use ratatui::text::Line;
use ratatui::widgets::{
  Axis, Block, Chart, Dataset, GraphType, LegendPosition, Paragraph, Row, Table,
};
use std::time::{Duration, Instant};

const SUBSCRIBER_STEP: u64 = 10;
const SUBSCRIBER_PAGE: u64 = 100;
const RAMP_STEP: u64 = 10;
const BITRATE_FACTOR: f64 = 1.25;
/// Samples the charts show: five minutes.
const WINDOW: usize = 300;

/// Shows the run and takes keys until `q` or `--duration`.
pub fn run(monitor: &mut Monitor<'_>) -> Result<()> {
  let mut terminal = ratatui::init();
  let result = show(&mut terminal, monitor);
  ratatui::restore();
  result
}

fn show(terminal: &mut DefaultTerminal, monitor: &mut Monitor<'_>) -> Result<()> {
  let mut sampled = Instant::now();
  loop {
    terminal.draw(|frame| draw(frame, monitor))?;

    if event::poll(Duration::from_millis(100))?
      && let Event::Key(key) = event::read()?
      && key.kind == KeyEventKind::Press
    {
      let ctrl_c = key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
      if ctrl_c || matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
        return Ok(());
      }
      if let Some(controls) = adjust(monitor.controls, key.code) {
        monitor.set(controls);
      }
    }

    if sampled.elapsed() >= SAMPLE {
      sampled = Instant::now();
      monitor.tick();
    }
    if monitor.done() {
      return Ok(());
    }
  }
}

/// The controls after `key`, or `None` for a key that changes nothing.
fn adjust(controls: Controls, key: KeyCode) -> Option<Controls> {
  let Controls {
    subscribers,
    ramp,
    bitrate,
  } = controls;
  let changed = match key {
    KeyCode::Up => Controls {
      subscribers: subscribers + SUBSCRIBER_STEP,
      ..controls
    },
    KeyCode::Down => Controls {
      subscribers: subscribers.saturating_sub(SUBSCRIBER_STEP),
      ..controls
    },
    KeyCode::PageUp => Controls {
      subscribers: subscribers + SUBSCRIBER_PAGE,
      ..controls
    },
    KeyCode::PageDown => Controls {
      subscribers: subscribers.saturating_sub(SUBSCRIBER_PAGE),
      ..controls
    },
    KeyCode::Right => Controls {
      ramp: ramp + RAMP_STEP,
      ..controls
    },
    KeyCode::Left => Controls {
      ramp: ramp.saturating_sub(RAMP_STEP),
      ..controls
    },
    KeyCode::Char(']') => Controls {
      bitrate: (bitrate as f64 * BITRATE_FACTOR).round() as u64,
      ..controls
    },
    KeyCode::Char('[') => Controls {
      bitrate: ((bitrate as f64 / BITRATE_FACTOR).round() as u64).max(1),
      ..controls
    },
    _ => return None,
  };
  Some(changed)
}

fn draw(frame: &mut Frame, monitor: &Monitor<'_>) {
  let [header, controls, stats, charts, help] = Layout::vertical([
    Constraint::Length(3),
    Constraint::Length(3),
    Constraint::Length(13),
    Constraint::Min(10),
    Constraint::Length(1),
  ])
  .areas(frame.area());
  let args = monitor.args;

  let setup = format!(
    "{} over {:?}  ·  workers {}/{}  ·  {} publisher(s), {:?}, {} ms interval  ·  log {}",
    args.connect.server,
    args.connect.transport,
    monitor.workers_alive(),
    monitor.children.len(),
    args.publishers,
    args.delivery_mode,
    args.interval,
    monitor.log_path,
  );
  let title = Block::bordered().title(" MOQtail perf ");
  frame.render_widget(Paragraph::new(setup).block(title), header);

  let Controls {
    subscribers,
    ramp,
    bitrate,
  } = monitor.controls;
  let ramp = if ramp == 0 {
    "no limit".to_string()
  } else {
    format!("{ramp}/s")
  };
  let settings =
    format!("Subscribers {subscribers}    Ramp {ramp}    Bitrate {bitrate} kbps per track");
  let block = Block::bordered().title(" Controls ");
  frame.render_widget(Paragraph::new(settings.bold()).block(block), controls);

  let rows = stat_rows(monitor)
    .into_iter()
    .map(|(name, value)| Row::new([name.to_string(), value]));
  let table = Table::new(rows, [Constraint::Length(24), Constraint::Fill(1)])
    .block(Block::bordered().title(" Last second "));
  frame.render_widget(table, stats);

  let recent = &monitor.history[monitor.history.len().saturating_sub(WINDOW)..];
  let series = |value: fn(&Point) -> f64| -> Vec<(f64, f64)> {
    recent
      .iter()
      .map(|point| (point.seconds, value(point)))
      .collect()
  };
  let active = series(|point| point.active);
  let target = series(|point| point.target);
  let received = series(|point| point.received_mbps);
  let expected = series(|point| point.expected_mbps);
  let [left, right] = Layout::horizontal([Constraint::Fill(1); 2]).areas(charts);
  let subscribers = line_chart(" Subscribers ", ("active", &active), ("target", &target));
  frame.render_widget(subscribers, left);
  let throughput = line_chart(" Mbps ", ("received", &received), ("expected", &expected));
  frame.render_widget(throughput, right);

  let keys = "↑↓ subscribers ±10   PgUp/PgDn ±100   ←→ ramp ±10   [ ] bitrate ÷×1.25   q quit";
  frame.render_widget(Line::from(keys).style(Style::new().dim()), help);
}

/// A chart of a measured line against the line it should follow.
fn line_chart<'a>(
  title: &'a str,
  measured: (&'a str, &'a [(f64, f64)]),
  wanted: (&'a str, &'a [(f64, f64)]),
) -> Chart<'a> {
  let line = |(name, data): (&'a str, &'a [(f64, f64)]), color| {
    Dataset::default()
      .name(name)
      .marker(Marker::Braille)
      .graph_type(GraphType::Line)
      .style(Style::new().fg(color))
      .data(data)
  };
  let start = measured.1.first().map_or(0.0, |point| point.0);
  let end = measured
    .1
    .last()
    .map_or(0.0, |point| point.0)
    .max(start + 1.0);
  // Headroom keeps a flat line off the top border.
  let top = measured
    .1
    .iter()
    .chain(wanted.1)
    .map(|point| point.1)
    .fold(1.0, f64::max)
    * 1.1;
  let x_labels = [start, end].map(|seconds| format!("{seconds:.0}s"));
  let y_labels = [0.0, top / 2.0, top].map(|value| format!("{value:.0}"));
  Chart::new(vec![
    line(wanted, Color::DarkGray),
    line(measured, Color::Cyan),
  ])
  .block(Block::bordered().title(title))
  .x_axis(Axis::default().bounds([start, end]).labels(x_labels))
  .y_axis(Axis::default().bounds([0.0, top]).labels(y_labels))
  // The lines start low and end high, so the top left stays clear.
  .legend_position(Some(LegendPosition::TopLeft))
}

fn stat_rows(monitor: &Monitor<'_>) -> Vec<(&'static str, String)> {
  let sample = &monitor.sample;
  let totals = &sample.totals;
  let [p50, p95, p99] = sample.latency_ms;
  vec![
    (
      "Subscribers",
      format!(
        "{} active of {}",
        totals.active, monitor.controls.subscribers
      ),
    ),
    (
      "Started",
      format!("{} ({} connected)", totals.started, totals.connected),
    ),
    ("Connect failed", totals.connect_failed.to_string()),
    (
      "Errored",
      format!("{} ({})", totals.errored, percent(totals.error_rate())),
    ),
    ("Ended early", totals.ended.to_string()),
    ("Unattributed warnings", totals.unattributed.to_string()),
    ("Publisher issues", sample.publisher_issues.to_string()),
    ("Objects/s", format!("{:.0}", sample.objects_per_s)),
    (
      "Received",
      format!(
        "{:.2} Mbps of {:.2} expected",
        sample.received_mbps, sample.expected_mbps
      ),
    ),
    ("Gaps/s", format!("{:.1}", sample.gaps_per_s)),
    (
      "Latency p50/p95/p99",
      format!("{} / {} / {}", millis(p50), millis(p95), millis(p99)),
    ),
  ]
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn keys_change_one_control_each() {
    let controls = Controls {
      subscribers: 5,
      ramp: 5,
      bitrate: 1000,
    };
    assert_eq!(adjust(controls, KeyCode::Up).unwrap().subscribers, 15);
    assert_eq!(adjust(controls, KeyCode::Down).unwrap().subscribers, 0);
    assert_eq!(adjust(controls, KeyCode::Left).unwrap().ramp, 0);
    assert_eq!(adjust(controls, KeyCode::Char(']')).unwrap().bitrate, 1250);
    assert_eq!(adjust(controls, KeyCode::Char('[')).unwrap().bitrate, 800);
    assert_eq!(adjust(controls, KeyCode::Char('x')), None);
  }
}
