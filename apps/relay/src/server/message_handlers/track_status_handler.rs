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

use crate::server::cluster;
use crate::server::session::client::MOQTClient;
use crate::server::session::session_context::SessionContext;
use crate::server::track::TrackOrigin;
use core::result::Result;
use moqtail::model::error::{RequestErrorCode, TerminationCode};
use moqtail::model::{
  common::reason_phrase::ReasonPhrase,
  control::control_message::ControlMessage,
  control::request_error::RequestError,
  control::request_ok::RequestOk,
  control::track_status::TrackStatus,
  parameter::message_parameter::{MessageParameter, include_properties},
};
use moqtail::transport::control_stream_handler::ControlStreamHandler;
use std::sync::Arc;
use tracing::{error, info, trace, warn};

pub async fn handle(
  stream_handler: &mut ControlStreamHandler,
  msg: ControlMessage,
  context: Arc<SessionContext>,
) -> Result<(), TerminationCode> {
  match msg {
    ControlMessage::TrackStatus(m) => {
      info!("received TrackStatus message: {:?}", m);
      let status_req = *m;
      let track_namespace = status_req.track_namespace.clone();
      let request_id = status_req.request_id;
      let full_track_name = status_req.get_full_track_name();

      // B. Check Local Track Existence. A cache-only track has no publisher feeding it
      // and may be behind the publisher's Largest Object, so it does not answer: the
      // publisher is asked instead.
      let local_track = match context.track_manager.get_track(&full_track_name).await {
        Some(track_arc) if track_arc.origin() != TrackOrigin::CacheOnly => Some(track_arc),
        _ => None,
      };
      if let Some(track_arc) = local_track {
        info!("track found: {:?}", full_track_name);
        let track = &track_arc;
        let largest_location = track
          .largest_location
          .lock()
          .unwrap_or_else(|e| e.into_inner())
          .clone();

        let params = vec![MessageParameter::new_largest_object(largest_location)];
        let track_properties = if include_properties(&status_req.subscribe_parameters) {
          track.track_properties().await
        } else {
          Vec::new()
        };

        let ok_msg = RequestOk::new_track_status(params, track_properties);
        stream_handler
          .send(&ControlMessage::RequestOk(Box::new(ok_msg)))
          .await
          .unwrap();
        return Ok(());
      }

      // C. Find Upstream Publisher. One is enough: this asks for a track's status, and
      // any publisher serving it can answer, where a SUBSCRIBE must reach all of them.
      let publisher = {
        trace!("Finding publisher for TrackStatus...");
        let publishers = context
          .client_manager
          .get_publishers_for_track(&full_track_name)
          .await;
        match context.get_client().await {
          Some(requester) => {
            cluster::select(&context, &requester, &full_track_name, publishers).await
          }
          None => publishers,
        }
        .into_iter()
        .next()
      };

      let publisher = if let Some(p) = publisher {
        p.clone()
      } else {
        info!("No publisher found for {:?}", track_namespace);
        let err = RequestError::new(
          RequestErrorCode::DoesNotExist,
          0, //TODO: Maybe decide on another retry interval?
          ReasonPhrase::try_new("No publisher found".to_string()).unwrap(),
        );
        stream_handler.send_impl(&err).await.unwrap();
        return Ok(());
      };

      // D. Forward to the publisher on its own bidi stream and read the response
      // there, then deliver it to the downstream requester's request stream.
      let mut new_req = status_req.clone();
      new_req.request_id = publisher.next_request_id(&context.relay_next_request_id);

      let downstream = context.get_client().await;
      tokio::spawn(async move {
        forward_track_status_upstream(publisher, downstream, request_id, new_req, context).await;
      });

      Ok(())
    }

    _ => Ok(()),
  }
}

/// Forward a TRACK_STATUS to the publisher on its own bidirectional request
/// stream, read the response there, and deliver it to the downstream requester's
/// request stream.
async fn forward_track_status_upstream(
  publisher: Arc<MOQTClient>,
  downstream: Option<Arc<MOQTClient>>,
  downstream_request_id: u64,
  new_req: TrackStatus,
  _context: Arc<SessionContext>,
) {
  let (send, recv) = match publisher.connection.open_bi().await {
    Ok(streams) => streams,
    Err(e) => {
      error!("Failed to open upstream track-status stream: {:?}", e);
      return;
    }
  };
  let mut upstream = ControlStreamHandler::new(send, recv).with_peer_id(publisher.connection_id);
  if let Err(e) = upstream
    .send(&ControlMessage::TrackStatus(Box::new(new_req)))
    .await
  {
    error!("Failed to send upstream TRACK_STATUS: {:?}", e);
    return;
  }

  let response = match upstream.next_message().await {
    Ok(m @ ControlMessage::RequestOk(_)) => m,
    Ok(m @ ControlMessage::RequestError(_)) => m,
    Ok(ControlMessage::RequestUpdate(_)) => {
      super::close_on_unexpected_request_update(&publisher, "TRACK_STATUS");
      return;
    }
    Ok(other) => {
      warn!(
        "Unexpected {:?} on upstream track-status stream",
        other.get_type()
      );
      return;
    }
    Err(_) => {
      trace!("Upstream track-status stream closed");
      return;
    }
  };

  if let Some(downstream) = downstream
    && !downstream
      .send_response(downstream_request_id, response)
      .await
  {
    warn!(
      "no request stream for track-status requester {}",
      downstream_request_id
    );
  }
}
