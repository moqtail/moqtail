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

use crate::perf::{Controls, Monitor, SAMPLE, millis, percent};
use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Style, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph, Row, Sparkline, Table};
use std::time::{Duration, Instant};

const SUBSCRIBER_STEP: u64 = 10;
const SUBSCRIBER_PAGE: u64 = 100;
const RAMP_STEP: u64 = 10;
const BITRATE_FACTOR: f64 = 1.25;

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
  let [header, controls, stats, chart, help] = Layout::vertical([
    Constraint::Length(3),
    Constraint::Length(3),
    Constraint::Min(14),
    Constraint::Length(8),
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

  let width = chart.width.saturating_sub(2) as usize;
  let recent = &monitor.history[monitor.history.len().saturating_sub(width)..];
  let block = Block::bordered().title(" Received Mbps ");
  frame.render_widget(Sparkline::default().block(block).data(recent), chart);

  let keys = "↑↓ subscribers ±10   PgUp/PgDn ±100   ←→ ramp ±10   [ ] bitrate ÷×1.25   q quit";
  frame.render_widget(Line::from(keys).style(Style::new().dim()), help);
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
