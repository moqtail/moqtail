// Copyright 2025 The MOQtail Authors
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

use crate::cli::DeliveryMode;
use crate::connection::MoqConnection;
use crate::run::filter_spec::{FetchMarkerSpec, ObjectPropertySpec};
use crate::run::utils::should_log;
use anyhow::Result;
use bytes::Bytes;
use moqtail::model::common::location::Location;
use moqtail::model::common::pair::KeyValuePair;
use moqtail::model::common::reason_phrase::ReasonPhrase;
use moqtail::model::common::tuple::{Tuple, TupleField};
use moqtail::model::control::constant::{GroupOrder, PublishDoneStatusCode};
use moqtail::model::control::control_message::ControlMessage;
use moqtail::model::control::fetch::Fetch;
use moqtail::model::control::fetch_ok::FetchOk;
use moqtail::model::control::publish::Publish;
use moqtail::model::control::publish_done::PublishDone;
use moqtail::model::control::publish_namespace::PublishNamespace;
use moqtail::model::control::request_error::RequestError;
use moqtail::model::control::request_ok::RequestOk;
use moqtail::model::control::request_update::RequestUpdate;
use moqtail::model::control::subscribe_ok::SubscribeOk;
use moqtail::model::data::constant::{DEFAULT_PUBLISHER_PRIORITY, ObjectStatus};
use moqtail::model::data::datagram::Datagram;
use moqtail::model::data::fetch_header::FetchHeader;
use moqtail::model::data::object::Object;
use moqtail::model::data::subgroup_header::SubgroupHeader;
use moqtail::model::data::subgroup_object::SubgroupObject;
use moqtail::model::error::{ParseError, RequestErrorCode, StreamResetCode, TerminationCode};
use moqtail::model::parameter::message_parameter::{MessageParameter, include_properties};
use moqtail::model::property::object_property::ObjectProperty;
use moqtail::model::property::track_property::TrackProperty;
use moqtail::transport::connection::{TransportConnection, TransportSendStream};
use moqtail::transport::control_stream_handler::ControlStreamHandler;
use moqtail::transport::data_stream_handler::{HeaderInfo, SendDataStream};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, error, info};

pub struct PublishConfig {
  pub namespace: String,
  pub track_name: String,
  pub delivery_mode: DeliveryMode,
  pub group_count: u64,
  /// Where the track begins; no group before it ever existed.
  pub first_group: u64,
  pub pre_published_groups: u64,
  pub interval: u64,
  pub objects_per_group: u64,
  pub object_id_step: u64,
  pub group_id_step: u64,
  pub payload_size: usize,
  pub track_alias: u64,
  pub publisher_priority: u8,
  pub content: Content,
}

/// How the test content varies, so that Range Filters have something to select on.
#[derive(Clone, Debug, Default)]
pub struct Content {
  /// Each group's Objects are dealt out over this many subgroups in turn, each on
  /// its own stream.
  pub subgroups_per_group: u64,
  /// The Publisher Priority of each subgroup in turn; empty means every one takes
  /// the publisher priority.
  pub priorities: Vec<u8>,
  pub object_properties: Vec<ObjectPropertySpec>,
  pub track_properties: Vec<TrackProperty>,
  /// Spans of Objects that a FETCH response replaces with an End of Range marker.
  pub fetch_markers: Vec<FetchMarkerSpec>,
  /// Reset a FETCH response's stream after this many Objects; 0 never.
  pub fetch_reset_after: u64,
  /// Close each group with an End of Group object.
  pub end_of_group_objects: bool,
  /// Close the track with an End of Track object after the last group.
  pub end_of_track_object: bool,
  /// Objects whose stream is reset when the publisher reaches them.
  pub reset_streams_at: Vec<Location>,
  /// Objects whose datagram is not sent.
  pub dropped_datagrams: Vec<Location>,
  /// Signal the gaps that the ID steps leave with Prior Group and Object ID Gap
  /// properties.
  pub gap_properties: bool,
  /// Stamp each Object with its send time in the LOC Timestamp property.
  pub timestamp: bool,
  /// Payload size of each group's first Object, like a video keyframe; `None`
  /// gives it the same size as the rest.
  pub keyframe_size: Option<usize>,
  /// Payload size read as each Object is built, so a perf run can change the
  /// bitrate while publishing; `None` keeps the configured size.
  pub live_payload_size: Option<Arc<AtomicUsize>>,
}

pub struct PublishNamespaceConfig {
  pub namespace: String,
  pub withdraw_after: u64,
  pub delivery_mode: DeliveryMode,
  pub group_count: u64,
  pub pre_published_groups: u64,
  pub interval: u64,
  pub objects_per_group: u64,
  pub object_id_step: u64,
  pub group_id_step: u64,
  pub payload_size: usize,
  pub publisher_priority: u8,
  pub content: Content,
}

pub async fn run_namespace(moq: MoqConnection, config: PublishNamespaceConfig) -> Result<()> {
  // Keep `moq` alive for the session; the control stream carries only SETUP now.
  let connection = moq.connection.clone();

  let ns = Tuple::from_utf8_path(&config.namespace);

  // Step 1: Announce namespace on its own request stream. The namespace is published
  // for exactly as long as that stream is open, so a publisher withdraws by resetting
  // it -- and keeps the announcement by simply holding it.
  let namespace_stream = publish_namespace(&connection, &ns).await?;
  let _namespace_stream = if config.withdraw_after > 0 {
    let after = config.withdraw_after;
    let namespace = config.namespace.clone();
    tokio::spawn(async move {
      tokio::time::sleep(Duration::from_secs(after)).await;
      info!("Withdrawing namespace '{namespace}' after {after}s; session stays open");
      namespace_stream.reset_and_stop(StreamResetCode::Cancelled.to_u64());
    });
    None
  } else {
    Some(namespace_stream)
  };

  let data_config = DataConfig {
    delivery_mode: config.delivery_mode,
    group_count: config.group_count,
    first_group: 0,
    pre_published_groups: config.pre_published_groups.min(config.group_count),
    interval: config.interval,
    objects_per_group: config.objects_per_group,
    object_id_step: config.object_id_step,
    group_id_step: config.group_id_step,
    payload_size: config.payload_size,
    publisher_priority: config.publisher_priority,
    content: config.content,
  };

  // Step 2: the relay sends each request on its own bidirectional stream.
  let published = Published::initial(&data_config).await;

  info!(
    "Waiting for request streams on namespace '{}'...",
    config.namespace
  );

  serve_request_streams(connection.clone(), data_config, published).await;

  // Keep connection alive briefly to ensure delivery
  info!("Waiting before closing connection...");
  tokio::time::sleep(Duration::from_secs(2)).await;

  info!("Closing connection...");
  connection.close(0u32, b"Done");

  Ok(())
}

/// Accepts request streams and answers what a publisher owes on them: SUBSCRIBE with
/// objects, FETCH from what has already been published, TRACK_STATUS and pushed PUBLISH
/// with an acknowledgement.
async fn serve_request_streams(
  connection: Arc<TransportConnection>,
  data_config: DataConfig,
  published: Published,
) {
  let track_alias_counter = Arc::new(std::sync::atomic::AtomicU64::new(1));

  loop {
    let (send, recv) = match connection.accept_bi().await {
      Ok(streams) => streams,
      Err(e) => {
        info!("Request stream accept ended: {:?}", e);
        break;
      }
    };

    let conn = connection.clone();
    let dc = data_config.clone();
    let counter = track_alias_counter.clone();
    let pub_state = published.clone();
    tokio::spawn(async move {
      let mut request_stream = ControlStreamHandler::new(send, recv);
      match request_stream.next_message().await {
        Ok(ControlMessage::Subscribe(m)) => {
          let track_alias = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
          info!(
            "Received Subscribe on request stream: request_id={}, track={:?}, assigning track_alias={}",
            m.request_id, m.track_name, track_alias
          );

          // This client allows no Range Filters (it sends no MAX_FILTER_RANGES), so a
          // request carrying one is refused rather than served unfiltered.
          if carries_range_filter(&m.subscribe_parameters) {
            refuse_filters(&mut request_stream, "SUBSCRIBE").await;
            return;
          }
          let ok = SubscribeOk::new(
            track_alias,
            largest_object(&pub_state).await.into_iter().collect(),
            properties_for(&m.subscribe_parameters, &dc.content.track_properties),
          );
          if let Err(e) = request_stream.send_impl(&ok).await {
            error!("Failed to send SubscribeOk: {:?}", e);
            return;
          }
          info!(
            "SubscribeOk sent for request_id={}, track_alias={}",
            m.request_id, track_alias
          );

          // Serve data, but stop if the subscriber cancels by resetting the stream.
          tokio::select! {
            res = send_data(&conn, track_alias, &dc, &pub_state) => {
              match res {
                Ok(()) => {
                  // Finished delivering; signal completion on the request stream.
                  send_publish_done(&mut request_stream, m.request_id, stream_count(&dc)).await;
                }
                Err(e) => error!("Data sending failed: {:?}", e),
              }
            }
            _ = answer_until_cancelled(&mut request_stream, &pub_state) => {
              info!("Subscriber cancelled; stopping data delivery");
            }
          }
          drop(request_stream);
        }
        Ok(ControlMessage::TrackStatus(m)) => {
          info!(
            "Received TrackStatus on request stream for track={:?}",
            m.track_name
          );
          let ok = RequestOk::new_track_status(
            vec![],
            properties_for(&m.subscribe_parameters, &dc.content.track_properties),
          );
          if let Err(e) = request_stream.send_impl(&ok).await {
            error!("Failed to send TrackStatus RequestOk: {:?}", e);
          }
          drop(request_stream);
        }
        Ok(ControlMessage::Fetch(m)) => {
          if carries_range_filter(&m.parameters) {
            refuse_filters(&mut request_stream, "FETCH").await;
            return;
          }
          serve_fetch(&conn, &mut request_stream, *m, &dc, &pub_state).await;
          drop(request_stream);
        }
        Ok(ControlMessage::Publish(m)) => {
          info!(
            "Received pushed Publish on request stream for track={:?}",
            m.track_name
          );
          let ok = RequestOk::new(vec![]);
          if let Err(e) = request_stream.send_impl(&ok).await {
            error!("Failed to send PublishOk: {:?}", e);
          }
          drop(request_stream);
        }
        Ok(other) => info!("Unexpected message on request stream: {:?}", other),
        Err(e) => info!("Request stream read error: {:?}", e),
      }
    });
  }
}

pub async fn run(moq: MoqConnection, config: PublishConfig) -> Result<()> {
  // Keep `moq` alive for the whole function: its control stream carries only
  // SETUP now, but must stay open for the session's lifetime. The PUBLISH request
  // uses its own bidi stream; objects go out on uni streams.
  let connection = moq.connection.clone();

  let ns = Tuple::from_utf8_path(&config.namespace);

  let data_config = DataConfig {
    delivery_mode: config.delivery_mode,
    group_count: config.group_count,
    first_group: config.first_group,
    pre_published_groups: config.pre_published_groups.min(config.group_count),
    interval: config.interval,
    objects_per_group: config.objects_per_group,
    object_id_step: config.object_id_step,
    group_id_step: config.group_id_step,
    payload_size: config.payload_size,
    publisher_priority: config.publisher_priority,
    content: config.content,
  };

  // A relay may FETCH a track it was pushed, so the request streams are served
  // alongside delivery rather than after it.
  let published = Published::initial(&data_config).await;
  let serving = tokio::spawn(serve_request_streams(
    connection.clone(),
    data_config.clone(),
    published.clone(),
  ));

  publish_track(
    &connection,
    &ns,
    &config.track_name,
    config.track_alias,
    &data_config,
    &published,
  )
  .await?;
  serving.abort();

  // Keep connection alive briefly to ensure delivery
  info!("Waiting before closing connection...");
  tokio::time::sleep(Duration::from_secs(2)).await;

  info!("Closing connection...");
  connection.close(0u32, b"Done");

  Ok(())
}

/// Announce a namespace on its own bidi request stream. Returns the stream, which
/// the caller keeps open for the announcement's lifetime.
async fn publish_namespace(
  connection: &Arc<TransportConnection>,
  namespace: &Tuple,
) -> Result<ControlStreamHandler> {
  info!("Publishing namespace...");
  let publish_namespace = PublishNamespace::new(0, namespace.clone(), &[]);

  let (send, recv) = connection.open_bi().await?;
  let mut request_stream = ControlStreamHandler::new(send, recv);
  request_stream
    .send(&ControlMessage::PublishNamespace(Box::new(
      publish_namespace,
    )))
    .await
    .map_err(|e| anyhow::anyhow!("Failed to send PUBLISH_NAMESPACE: {:?}", e))?;

  // The response returns on this same request stream, so it needs no request id.
  match request_stream.next_message().await {
    Ok(ControlMessage::RequestOk(_)) => {
      info!("Namespace published successfully");
      Ok(request_stream)
    }
    Ok(m) => anyhow::bail!("Expected RequestOk, got {:?}", m),
    Err(e) => anyhow::bail!("Failed waiting for RequestOk: {:?}", e),
  }
}

#[derive(Clone)]
struct DataConfig {
  delivery_mode: DeliveryMode,
  group_count: u64,
  /// Where the track begins; no group before it ever existed.
  first_group: u64,
  /// How many groups from there were published before the session started: live
  /// delivery starts after them, and a FETCH can have them at once.
  pre_published_groups: u64,
  interval: u64,
  objects_per_group: u64,
  object_id_step: u64,
  group_id_step: u64,
  payload_size: usize,
  publisher_priority: u8,
  content: Content,
}

impl DataConfig {
  /// The groups delivered live.
  fn live_groups(&self) -> Range<u64> {
    self.first_group + self.pre_published_groups..self.group_count
  }

  /// The status that closes group `g` once its last Object is out, if any: End of
  /// Track after the last group, which ends the group as well, or End of Group.
  fn closing_status(&self, g: u64) -> Option<ObjectStatus> {
    if self.objects_per_group == 0 {
      return None;
    }
    if self.content.end_of_track_object && g + 1 == self.group_count {
      Some(ObjectStatus::EndOfTrack)
    } else if self.content.end_of_group_objects {
      Some(ObjectStatus::EndOfGroup)
    } else {
      None
    }
  }

  /// The Object ID a group's closing status takes: one past its last Object.
  fn closing_object_id(&self) -> u64 {
    (self.objects_per_group - 1) * self.object_id_step + 1
  }

  /// The last Object of the groups published before the session started, if any.
  fn last_pre_published(&self) -> Option<Location> {
    if self.pre_published_groups == 0 || self.objects_per_group == 0 {
      return None;
    }
    Some(Location::new(
      (self.live_groups().start - 1) * self.group_id_step,
      (self.objects_per_group - 1) * self.object_id_step,
    ))
  }

  /// The payload size of the `i`th Object of a group.
  fn payload_size_of(&self, i: u64) -> usize {
    match (self.content.keyframe_size, &self.content.live_payload_size) {
      (Some(size), _) if i == 0 => size,
      (_, Some(live)) => live.load(Ordering::Relaxed),
      _ => self.payload_size,
    }
  }

  /// The subgroup the `i`th Object of a group goes to.
  fn subgroup_of(&self, i: u64) -> u64 {
    i % self.content.subgroups_per_group.max(1)
  }

  /// How many subgroups a group has Objects in.
  fn subgroups_used(&self) -> u64 {
    self
      .content
      .subgroups_per_group
      .max(1)
      .min(self.objects_per_group.max(1))
  }

  fn priority_of(&self, subgroup: u64) -> u8 {
    let priorities = &self.content.priorities;
    if priorities.is_empty() {
      self.publisher_priority
    } else {
      priorities[(subgroup % priorities.len() as u64) as usize]
    }
  }

  /// The Properties the `i`th Object of group `g` carries: its Prior Group and
  /// Object ID Gaps, when the IDs skip, and those --object-property asks for.
  fn object_properties(&self, g: u64, i: u64) -> Vec<ObjectProperty> {
    let group_id = g * self.group_id_step;
    let object_id = i * self.object_id_step;
    let mut properties = Vec::new();
    if self.content.gap_properties && g > 0 && i == 0 && self.group_id_step > 1 {
      properties.push(ObjectProperty::PriorGroupIdGap {
        gap: self.group_id_step - 1,
      });
    }
    if self.content.gap_properties && i > 0 && self.object_id_step > 1 {
      properties.push(ObjectProperty::PriorObjectIdGap {
        gap: self.object_id_step - 1,
      });
    }
    // Built just before the Object is written, so the stamp is its send time.
    if self.content.timestamp
      && let Some(stamp) = crate::perf::send_timestamp()
    {
      properties.push(stamp);
    }
    for spec in &self.content.object_properties {
      let value = spec.source.value(group_id, object_id, self.subgroup_of(i));
      // Sent as asked even when a receiver must reject it, so a peer's handling can be tested.
      let property = KeyValuePair::try_new_varint(spec.property_type, value).and_then(|kvp| {
        ObjectProperty::deserialize(kvp.clone()).or_else(|e| match e {
          ParseError::MalformedTrack { .. } => Ok(ObjectProperty::Unknown { kvp }),
          _ => Err(e),
        })
      });
      match property {
        Ok(property) => properties.push(property),
        Err(e) => error!(
          "Cannot set Object Property {:#x}: {e:?}",
          spec.property_type
        ),
      }
    }
    properties
  }
}

/// The groups, by index, that exist and whose IDs fall between `start` and `end`. Only
/// those: a perf publisher's group count is unbounded, and its first group is far from 0.
fn fetch_groups(config: &DataConfig, start: &Location, end: &Location) -> Range<u64> {
  let step = config.group_id_step.max(1);
  let last = (end.group / step).saturating_add(1).min(config.group_count);
  start.group.div_ceil(step).max(config.first_group)..last
}

/// Spaces Objects an interval apart from when the first was due, so the time spent
/// sending each one does not slow the rate down.
struct Pacer {
  interval: Duration,
  next: tokio::time::Instant,
}

impl Pacer {
  fn new(interval: Duration) -> Self {
    Self {
      interval,
      next: tokio::time::Instant::now(),
    }
  }

  async fn wait(&mut self) {
    // A late Object is not made up for with a burst.
    self.next = (self.next + self.interval).max(tokio::time::Instant::now());
    tokio::time::sleep_until(self.next).await;
  }
}

/// The largest Location actually sent so far, shared with whatever is answering a
/// FETCH. Delivery is paced, so what has been published trails what is configured, and
/// a FETCH must be answered from the former.
#[derive(Clone, Default)]
struct Published(Arc<Mutex<Option<Location>>>);

impl Published {
  /// What has been published before anything is sent: the groups the configuration
  /// counts as already out.
  async fn initial(config: &DataConfig) -> Self {
    let published = Self::default();
    if let Some(last) = config.last_pre_published() {
      published.record(last.group, last.object).await;
    }
    published
  }

  async fn record(&self, group_id: u64, object_id: u64) {
    let location = Location::new(group_id, object_id);
    let mut largest = self.0.lock().await;
    if largest.as_ref().is_none_or(|current| *current < location) {
      *largest = Some(location);
    }
  }

  async fn largest(&self) -> Option<Location> {
    self.0.lock().await.clone()
  }
}

/// Answers a standalone FETCH from what has already been published.
///
/// The End Location is the requested one unless it runs past the last Object sent, in
/// which case it is clamped to that -- a publisher answers for what exists, not for what
/// it intends to send later. Objects then go out on their own unidirectional stream,
/// which is closed when the range is done.
async fn serve_fetch(
  connection: &Arc<TransportConnection>,
  request_stream: &mut ControlStreamHandler,
  fetch: Fetch,
  config: &DataConfig,
  published: &Published,
) {
  let filter = fetch.get_location_filter();
  let Some((start, end)) = filter.fetch_range(published.largest().await) else {
    info!(
      "FETCH {} for {:?} selects nothing published: {:?}",
      fetch.request_id, fetch.track_name, filter
    );
    reject_fetch(
      request_stream,
      RequestErrorCode::InvalidRange,
      "nothing published in the requested range",
    )
    .await;
    return;
  };

  info!(
    "Serving FETCH {} for {:?}: {:?} answered as {:?} through {:?}",
    fetch.request_id, fetch.track_name, filter, start, end
  );

  let ok = FetchOk::new(
    false,
    end.clone(),
    vec![],
    properties_for(&fetch.parameters, &config.content.track_properties),
  );
  if let Err(e) = request_stream.send_impl(&ok).await {
    error!("Failed to send FetchOk: {:?}", e);
    return;
  }

  let descending = fetch.group_order() == GroupOrder::Descending;
  let (first, last) = objects_to_send(&start, &end, descending);
  if let Err(e) = send_fetch_objects(connection, &fetch, &first, &last, config).await {
    error!("Failed to serve FETCH objects: {:?}", e);
  }
}

/// The LARGEST_OBJECT parameter for what has been published so far, if anything has.
async fn largest_object(published: &Published) -> Option<MessageParameter> {
  published
    .largest()
    .await
    .map(MessageParameter::new_largest_object)
}

/// The first and last Objects a FETCH of `start..=end` sends. A descending FETCH that
/// spans groups starts each group at its first Object, the start group included; the
/// end group still stops at the End Location.
fn objects_to_send(start: &Location, end: &Location, descending: bool) -> (Location, Location) {
  if descending && start.group != end.group {
    (Location::new(start.group, 0), end.clone())
  } else {
    (start.clone(), end.clone())
  }
}

/// The Track Properties a response carries: all of them, or none when the request set
/// INCLUDE_PROPERTIES to 0.
fn properties_for(
  request: &[MessageParameter],
  properties: &[TrackProperty],
) -> Vec<TrackProperty> {
  if include_properties(request) {
    properties.to_vec()
  } else {
    Vec::new()
  }
}

fn carries_range_filter(parameters: &[MessageParameter]) -> bool {
  parameters.iter().any(|p| match p {
    MessageParameter::RangeFilter { .. } => true,
    MessageParameter::FillParameters { parameters } => carries_range_filter(parameters),
    _ => false,
  })
}

async fn refuse_filters(request_stream: &mut ControlStreamHandler, request: &str) {
  info!("Refusing a {request} with Range Filters: this client allows none");
  if let Err(e) = request_stream.send_impl(&filters_refused()).await {
    error!("Failed to send RequestError: {:?}", e);
  }
}

fn filters_refused() -> RequestError {
  let reason = ReasonPhrase::try_new("range filters are not allowed".to_string())
    .expect("reason within length limit");
  RequestError::new(RequestErrorCode::InvalidFilter, 0, reason)
}

/// The one REQUEST_OK or REQUEST_ERROR a REQUEST_UPDATE is owed. REQUEST_OK carries the
/// Largest Object: a relay that resumes a paused track answers its waiting subscribers'
/// SUBSCRIBE_OK from it.
fn update_answer(update: &RequestUpdate, largest: Option<Location>) -> ControlMessage {
  if carries_range_filter(&update.parameters) {
    return ControlMessage::RequestError(Box::new(filters_refused()));
  }
  let parameters = largest
    .map(MessageParameter::new_largest_object)
    .into_iter()
    .collect();
  ControlMessage::RequestOk(Box::new(RequestOk::new(parameters)))
}

async fn reject_fetch(
  request_stream: &mut ControlStreamHandler,
  code: RequestErrorCode,
  reason: &str,
) {
  let reason = ReasonPhrase::try_new(reason.to_string()).expect("reason within length limit");
  let err = RequestError::new(code, 0, reason);
  if let Err(e) = request_stream.send_impl(&err).await {
    error!("Failed to send FETCH RequestError: {:?}", e);
  }
}

/// Regenerates the Objects in `[start, end]` onto a fetch stream. The payloads are
/// synthetic and reproducible, so a fetch returns the same bytes the live delivery did.
async fn send_fetch_objects(
  connection: &Arc<TransportConnection>,
  fetch: &Fetch,
  start: &Location,
  end: &Location,
  config: &DataConfig,
) -> Result<()> {
  let stream = connection.open_uni().await?;
  let header_info = HeaderInfo::Fetch {
    header: FetchHeader::new(fetch.request_id),
    fetch_request: Some(fetch.clone()),
  };
  let stream = Arc::new(Mutex::new(stream));
  let mut handler = SendDataStream::new(stream.clone(), header_info).await?;

  // Groups go out in the order the FETCH asked for; the Objects within each group
  // ascend either way.
  let groups = fetch_groups(config, start, end);
  let descending = fetch.group_order() == GroupOrder::Descending;

  let mut sent = 0u64;
  // A span's marker goes out in place of its first Object, and the rest are skipped.
  let mut marked = vec![false; config.content.fetch_markers.len()];
  for n in 0..groups.end.saturating_sub(groups.start) {
    let g = if descending {
      groups.end - 1 - n
    } else {
      groups.start + n
    };
    let group_id = g * config.group_id_step;
    if group_id < start.group || group_id > end.group {
      continue;
    }
    for i in 0..config.objects_per_group {
      let object_id = i * config.object_id_step;
      let location = Location::new(group_id, object_id);
      if location < *start || location > *end {
        continue;
      }
      if let Some(i) = config
        .content
        .fetch_markers
        .iter()
        .position(|marker| marker.covers(&location))
      {
        if !marked[i] {
          marked[i] = true;
          let marker = &config.content.fetch_markers[i];
          info!(
            "FETCH {}: marking {:?}..={:?} {:?}",
            fetch.request_id, marker.from, marker.to, marker.kind
          );
          handler.send_end_of_range(marker.kind, &marker.to).await?;
        }
        continue;
      }

      let subgroup = config.subgroup_of(i);
      let subgroup_obj = SubgroupObject {
        object_id,
        properties: Some(config.object_properties(g, i)),
        object_status: None,
        payload: Some(Bytes::from(generate_payload(config.payload_size_of(i)))),
      };
      let object = Object::try_from_subgroup(
        subgroup_obj,
        fetch.request_id,
        group_id,
        Some(subgroup),
        Some(config.priority_of(subgroup)),
        DEFAULT_PUBLISHER_PRIORITY,
      )?;
      handler.send_object(&object, None).await?;
      sent += 1;
      if sent == config.content.fetch_reset_after {
        info!(
          "Resetting the stream of FETCH {} after {} objects",
          fetch.request_id, sent
        );
        // A reset drops whatever is still unsent, so the Objects get a moment to
        // leave first: the point is a response cut short, not one never sent.
        handler.flush().await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        stream.lock().await.reset(0)?;
        return Ok(());
      }
    }
  }

  stream.lock().await.finish().await?;
  info!("Served {} objects for FETCH {}", sent, fetch.request_id);
  Ok(())
}

/// Resolves once the peer cancels the request served on `request_stream`, or the session
/// ends. Each REQUEST_UPDATE is answered, other messages are logged and left alone, and a
/// FIN only says the peer sends nothing more: none of them cancels the request.
async fn answer_until_cancelled(request_stream: &mut ControlStreamHandler, published: &Published) {
  loop {
    match request_stream.next_message().await {
      Ok(ControlMessage::RequestUpdate(update)) => {
        info!("Answering REQUEST_UPDATE {:?}", update.parameters);
        let answer = update_answer(&update, published.largest().await);
        if let Err(e) = request_stream.send(&answer).await {
          error!("Failed to answer REQUEST_UPDATE: {:?}", e);
        }
      }
      Ok(m) => info!("Ignoring {:?} on a request stream", m.get_type()),
      // How the handler reports a FIN, as opposed to a malformed message. Past its FIN
      // the peer can only cancel with STOP_SENDING on our half.
      Err(TerminationCode::ProtocolViolation) if !request_stream.received_malformed_message() => {
        debug!("Request stream FIN received; watching for STOP_SENDING");
        match request_stream.stopped().await {
          Some(code) => debug!("Request stream stopped with code {code:#x}"),
          None => std::future::pending().await,
        }
        return;
      }
      Err(e) => {
        debug!("Request stream read failed: {e:?}");
        return;
      }
    }
  }
}

/// Send PUBLISH_DONE as the final message on a subscription's request stream to
/// signal the publisher is done sending objects for it.
async fn send_publish_done(
  request_stream: &mut ControlStreamHandler,
  request_id: u64,
  stream_count: u64,
) {
  let reason = ReasonPhrase::try_new("done".to_string()).expect("reason within length limit");
  let done = PublishDone::new(PublishDoneStatusCode::TrackEnded, stream_count, reason);
  if let Err(e) = request_stream
    .send(&ControlMessage::PublishDone(Box::new(done)))
    .await
  {
    error!("Failed to send PUBLISH_DONE: {:?}", e);
  } else {
    info!("Sent PUBLISH_DONE for request_id={}", request_id);
  }
}

async fn publish_track(
  connection: &Arc<TransportConnection>,
  namespace: &Tuple,
  track_name: &str,
  track_alias: u64,
  data_config: &DataConfig,
  published: &Published,
) -> Result<()> {
  info!("Publishing track: track_alias={}", track_alias);
  let mut parameters = vec![MessageParameter::Forward { forward: true }];
  parameters.extend(largest_object(published).await);
  let publish = Publish::new(
    0, // request_id
    namespace.clone(),
    TupleField::from_utf8(track_name),
    track_alias,
    parameters,
    data_config.content.track_properties.clone(),
  );

  // PUBLISH opens its own bidi request stream; the response returns on it.
  let (send, recv) = connection.open_bi().await?;
  let mut request_stream = ControlStreamHandler::new(send, recv);
  request_stream
    .send(&ControlMessage::Publish(Box::new(publish)))
    .await
    .map_err(|e| anyhow::anyhow!("Failed to send PUBLISH: {:?}", e))?;

  match request_stream.next_message().await {
    // PUBLISH is answered by REQUEST_OK (PUBLISH_OK); Track Properties must be empty.
    Ok(ControlMessage::RequestOk(m)) => {
      m.validate_track_properties(false)
        .map_err(|_| anyhow::anyhow!("PUBLISH_OK carried Track Properties"))?;
      info!("Track published");
    }
    Ok(m) => anyhow::bail!("Expected REQUEST_OK, got {:?}", m),
    Err(e) => anyhow::bail!("Failed waiting for REQUEST_OK: {:?}", e),
  }

  // Hold the request stream open while objects are delivered on uni streams, and stop
  // if the subscriber cancels the PUBLISH by resetting it. A REQUEST_UPDATE is answered
  // and leaves delivery running.
  let result = tokio::select! {
    result = send_data(connection, track_alias, data_config, published) => Some(result),
    _ = answer_until_cancelled(&mut request_stream, published) => {
      info!("PUBLISH cancelled; stopping data delivery");
      None
    }
  };

  // PUBLISH_DONE is the final message on the request stream once all objects are
  // delivered, so the peer learns the publisher is done rather than inferring it
  // from the stream closing.
  let Some(result) = result else {
    return Ok(());
  };
  if result.is_ok() {
    send_publish_done(&mut request_stream, 0, stream_count(data_config)).await;
  }

  drop(request_stream);
  result
}

/// Number of subgroup streams a run opens (one per group); datagram mode opens none.
fn stream_count(config: &DataConfig) -> u64 {
  match config.delivery_mode {
    // Only the groups delivered live open streams.
    DeliveryMode::Subgroup => {
      let groups = config.live_groups();
      (groups.end - groups.start) * config.subgroups_used()
    }
    DeliveryMode::Datagram => 0,
  }
}

async fn send_data(
  connection: &Arc<TransportConnection>,
  track_alias: u64,
  config: &DataConfig,
  published: &Published,
) -> Result<()> {
  match config.delivery_mode {
    DeliveryMode::Datagram => send_datagrams(connection, track_alias, config, published).await,
    DeliveryMode::Subgroup => send_via_streams(connection, track_alias, config, published).await,
  }
}

async fn send_datagrams(
  connection: &TransportConnection,
  track_alias: u64,
  config: &DataConfig,
  published: &Published,
) -> Result<()> {
  let mut pacer = Pacer::new(Duration::from_millis(config.interval));
  info!(
    "Sending datagrams: {} groups, {} objects/group, object-id step {}, group-id step {}, {} byte payloads",
    config.group_count,
    config.objects_per_group,
    config.object_id_step,
    config.group_id_step,
    config.payload_size
  );

  for g in config.live_groups() {
    let group_id = g * config.group_id_step;
    for i in 0..config.objects_per_group {
      let object_id = i * config.object_id_step;
      let payload = generate_payload(config.payload_size_of(i));
      // A datagram has no subgroup; it takes the priority of the one it would
      // have gone to.
      let priority = config.priority_of(config.subgroup_of(i));

      let datagram_obj = Datagram::new_payload(
        track_alias,
        group_id,
        object_id,
        Some(priority),
        Some(config.object_properties(g, i)),
        Bytes::from(payload),
        // The last Object of the group: no Object after it in the group exists.
        i + 1 == config.objects_per_group,
      );

      if config
        .content
        .dropped_datagrams
        .contains(&Location::new(group_id, object_id))
      {
        info!(
          "Dropping the datagram for group {} object {}",
          group_id, object_id
        );
        // Recorded as published: a FETCH can still have it.
        published.record(group_id, object_id).await;
        pacer.wait().await;
        continue;
      }

      let serialized = datagram_obj.serialize()?;

      match connection.send_datagram(serialized) {
        Ok(_) => {
          published.record(group_id, object_id).await;
          let total = g * config.objects_per_group + i;
          if should_log(total) {
            info!(
              "Sent datagram: group={}, object={}, priority={}, size={} bytes",
              group_id,
              object_id,
              priority,
              config.payload_size_of(i)
            );
          } else {
            debug!("Sent datagram: group={}, object={}", group_id, object_id);
          }
        }
        Err(e) => {
          error!(
            "Failed to send datagram: group={}, object={}, error={:?}",
            group_id, object_id, e
          );
        }
      }

      pacer.wait().await;
    }

    if let Some(status) = config.closing_status(g) {
      let priority = config.priority_of(config.subgroup_of(config.objects_per_group - 1));
      let datagram = Datagram::new_status(
        track_alias,
        group_id,
        config.closing_object_id(),
        Some(priority),
        None,
        status,
      );
      match connection.send_datagram(datagram.serialize()?) {
        Ok(_) => info!("Sent {:?} for group {}", status, group_id),
        Err(e) => error!(
          "Failed to send {:?} for group {}: {:?}",
          status, group_id, e
        ),
      }
    }
  }

  info!("All datagrams sent");
  Ok(())
}

/// One subgroup's stream within a group, and the last Object ID written to it,
/// which the next Object's ID is encoded against.
struct SubgroupStream {
  handler: SendDataStream,
  /// Kept to reset the stream with.
  stream: Arc<Mutex<TransportSendStream>>,
  prev_object_id: Option<u64>,
  /// Reset: nothing more goes on it.
  reset: bool,
}

async fn send_via_streams(
  connection: &TransportConnection,
  track_alias: u64,
  config: &DataConfig,
  published: &Published,
) -> Result<()> {
  let mut pacer = Pacer::new(Duration::from_millis(config.interval));
  info!(
    "Sending via streams: {} groups, {} objects/group in {} subgroups, object-id step {}, group-id step {}, {} byte payloads",
    config.group_count,
    config.objects_per_group,
    config.subgroups_used(),
    config.object_id_step,
    config.group_id_step,
    config.payload_size
  );
  // The last Object of a group is in this subgroup, whose stream is the one that
  // contains the end of the group.
  let last_subgroup = config.subgroup_of(config.objects_per_group.saturating_sub(1));

  for g in config.live_groups() {
    let group_id = g * config.group_id_step;
    // Each subgroup's stream opens with its first Object.
    let mut streams: Vec<Option<SubgroupStream>> =
      (0..config.subgroups_used()).map(|_| None).collect();

    for i in 0..config.objects_per_group {
      let object_id = i * config.object_id_step;
      let subgroup = config.subgroup_of(i);
      let priority = config.priority_of(subgroup);

      let slot = &mut streams[subgroup as usize];
      if slot.is_none() {
        info!(
          "Opening stream for group {} subgroup {} (priority {})",
          group_id, subgroup, priority
        );
        let stream = connection.open_uni().await?;
        let sub_header = SubgroupHeader::new_with_explicit_id(
          track_alias,
          group_id,
          subgroup,
          Some(priority),
          true,
          subgroup == last_subgroup,
          // A fresh stream is opened per subgroup, so its first object is the first
          // the publisher produced in it.
          true,
        );
        let header_info = HeaderInfo::Subgroup { header: sub_header };
        let stream = Arc::new(Mutex::new(stream));
        let handler = SendDataStream::new(stream.clone(), header_info).await?;
        *slot = Some(SubgroupStream {
          handler,
          stream,
          prev_object_id: None,
          reset: false,
        });
      }
      let stream = slot.as_mut().expect("opened above");
      if stream.reset {
        continue;
      }
      if config
        .content
        .reset_streams_at
        .contains(&Location::new(group_id, object_id))
      {
        info!(
          "Resetting the stream of group {} subgroup {} at object {}",
          group_id, subgroup, object_id
        );
        // Recorded as published: a FETCH can still have it.
        published.record(group_id, object_id).await;
        if let Err(e) = stream.stream.lock().await.reset(0) {
          error!("Failed to reset the stream: {:?}", e);
        }
        stream.reset = true;
        continue;
      }

      let subgroup_obj = SubgroupObject {
        object_id,
        properties: Some(config.object_properties(g, i)),
        object_status: None,
        payload: Some(Bytes::from(generate_payload(config.payload_size_of(i)))),
      };
      let object = Object::try_from_subgroup(
        subgroup_obj,
        track_alias,
        group_id,
        Some(subgroup),
        Some(priority),
        DEFAULT_PUBLISHER_PRIORITY,
      )?;

      match stream
        .handler
        .send_object(&object, stream.prev_object_id)
        .await
      {
        Ok(_) => {
          published.record(group_id, object_id).await;
          let total = g * config.objects_per_group + i;
          if should_log(total) {
            info!(
              "Sent object: group={}, subgroup={}, object={}, size={} bytes",
              group_id,
              subgroup,
              object_id,
              config.payload_size_of(i)
            );
          } else {
            debug!(
              "Sent object: group={}, subgroup={}, object={}",
              group_id, subgroup, object_id
            );
          }
        }
        Err(e) => {
          error!(
            "Failed to send object: group={}, object={}, error={:?}",
            group_id, object_id, e
          );
        }
      }
      stream.prev_object_id = Some(object_id);
      pacer.wait().await;
    }

    // The group's closing status goes on the stream that carries its last Object.
    if let Some(status) = config.closing_status(g)
      && let Some(stream) = streams[last_subgroup as usize]
        .as_mut()
        .filter(|stream| !stream.reset)
    {
      let closing = SubgroupObject {
        object_id: config.closing_object_id(),
        properties: Some(Vec::new()),
        object_status: Some(status),
        payload: None,
      };
      let object = Object::try_from_subgroup(
        closing,
        track_alias,
        group_id,
        Some(last_subgroup),
        Some(config.priority_of(last_subgroup)),
        DEFAULT_PUBLISHER_PRIORITY,
      )?;
      stream
        .handler
        .send_object(&object, stream.prev_object_id)
        .await?;
      info!("Sent {:?} for group {}", status, group_id);
    }

    for stream in streams.into_iter().flatten().filter(|stream| !stream.reset) {
      let mut handler = stream.handler;
      handler.flush().await?;
    }
    info!("Streams flushed for group {}", group_id);
  }

  info!("All streams sent");
  Ok(())
}

fn generate_payload(size: usize) -> Vec<u8> {
  // Simple PRNG for reproducible test payloads
  let mut seed: u64 = 0x123456789abcdef0;
  (0..size)
    .map(|_| {
      seed ^= seed << 13;
      seed ^= seed >> 7;
      seed ^= seed << 17;
      (seed & 0xFF) as u8
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use super::{Content, DataConfig, ObjectStatus, fetch_groups, objects_to_send};
  use crate::cli::DeliveryMode;
  use moqtail::model::common::location::Location;

  fn config(pre_published_groups: u64) -> DataConfig {
    DataConfig {
      delivery_mode: DeliveryMode::Subgroup,
      group_count: 10,
      first_group: 0,
      pre_published_groups,
      interval: 0,
      objects_per_group: 4,
      object_id_step: 2,
      group_id_step: 3,
      payload_size: 1,
      publisher_priority: 128,
      content: Content::default(),
    }
  }

  #[test]
  fn gap_properties_can_be_left_out() {
    use moqtail::model::property::object_property::ObjectProperty;
    let mut c = config(0);
    c.content.gap_properties = true;
    // Object 1 of group 1, at Object ID 2 after 0: one ID skipped.
    assert!(
      c.object_properties(1, 1)
        .iter()
        .any(|p| matches!(p, ObjectProperty::PriorObjectIdGap { gap: 1 }))
    );
    c.content.gap_properties = false;
    assert!(c.object_properties(1, 1).is_empty());
  }

  #[test]
  fn each_group_is_closed_one_past_its_last_object_and_the_track_after_the_last() {
    let mut c = config(0);
    assert_eq!(c.closing_status(0), None);

    c.content.end_of_group_objects = true;
    c.content.end_of_track_object = true;
    assert_eq!(c.closing_status(0), Some(ObjectStatus::EndOfGroup));
    // The End of Track ends the last group too.
    assert_eq!(c.closing_status(9), Some(ObjectStatus::EndOfTrack));
    // Objects 0, 2, 4 and 6.
    assert_eq!(c.closing_object_id(), 7);
  }

  #[test]
  fn content_published_before_the_session_ends_at_the_last_object_of_its_last_group() {
    assert_eq!(config(0).last_pre_published(), None);
    // Groups 0, 3 and 6, each with Objects 0, 2, 4 and 6.
    assert_eq!(config(3).last_pre_published(), Some(loc(6, 6)));
  }

  fn loc(group: u64, object: u64) -> Location {
    Location::new(group, object)
  }

  #[test]
  fn a_fetch_lists_only_the_groups_its_range_holds() {
    // Group IDs 0, 3, 6 … 27: IDs 4 to 6 hold only group 2 (ID 6).
    assert_eq!(fetch_groups(&config(0), &loc(4, 0), &loc(6, 0)), 2..3);
    assert_eq!(fetch_groups(&config(0), &loc(0, 0), &loc(6, 0)), 0..3);
    // A range past the last group stops at it.
    assert_eq!(fetch_groups(&config(0), &loc(25, 0), &loc(100, 0)), 9..10);
  }

  #[test]
  fn a_track_that_begins_late_has_no_groups_before_its_first() {
    let mut c = config(0);
    c.group_id_step = 1;
    c.group_count = u64::MAX;
    c.first_group = 1_800_000_000_000_000;
    assert_eq!(c.last_pre_published(), None);
    assert_eq!(c.live_groups().start, c.first_group);

    let latest = loc(c.first_group + 2, 0);
    let fetched = fetch_groups(&c, &loc(0, 0), &latest);
    assert_eq!(fetched, c.first_group..c.first_group + 3);
    assert!(fetch_groups(&c, &loc(0, 0), &loc(5, 0)).is_empty());
  }

  #[test]
  fn an_ascending_fetch_sends_exactly_its_range() {
    assert_eq!(
      objects_to_send(&loc(5, 3), &loc(9, 2), false),
      (loc(5, 3), loc(9, 2))
    );
  }

  #[test]
  fn a_descending_fetch_across_groups_starts_each_at_its_first_object() {
    assert_eq!(
      objects_to_send(&loc(5, 3), &loc(9, 2), true),
      (loc(5, 0), loc(9, 2))
    );
  }

  #[test]
  fn a_request_update_gets_the_largest_object_or_is_refused_for_range_filters() {
    use super::{ControlMessage, MessageParameter, RequestUpdate, update_answer};
    use moqtail::model::parameter::range_filter::RangeFilterKind;

    let forward = RequestUpdate::new(1, vec![MessageParameter::new_forward(true)]);
    match update_answer(&forward, Some(loc(3, 2))) {
      ControlMessage::RequestOk(ok) => assert_eq!(
        ok.parameters,
        vec![MessageParameter::new_largest_object(loc(3, 2))]
      ),
      other => panic!("expected REQUEST_OK, got {other:?}"),
    }
    match update_answer(&forward, None) {
      ControlMessage::RequestOk(ok) => assert!(ok.parameters.is_empty()),
      other => panic!("expected REQUEST_OK, got {other:?}"),
    }

    let filtered = RequestUpdate::new(
      1,
      vec![MessageParameter::new_range_filter_removal(
        RangeFilterKind::Subgroup,
      )],
    );
    assert!(matches!(
      update_answer(&filtered, None),
      ControlMessage::RequestError(_)
    ));
  }

  #[test]
  fn a_descending_fetch_within_one_group_sends_exactly_its_range() {
    assert_eq!(
      objects_to_send(&loc(5, 3), &loc(5, 6), true),
      (loc(5, 3), loc(5, 6))
    );
  }
}
