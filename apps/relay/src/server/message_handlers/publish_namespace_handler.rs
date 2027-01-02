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
use crate::server::requests::DownstreamRequest;
use crate::server::session::client::MOQTClient;
use crate::server::session::session_context::SessionContext;
use crate::server::track::track_manager::SubscribeKind;
use core::result::Result;
use moqtail::model::common::reason_phrase::ReasonPhrase;
use moqtail::model::common::tuple::Tuple;
use moqtail::model::control::namespace::Namespace;
use moqtail::model::control::namespace_done::NamespaceDone;
use moqtail::model::control::request_error::RequestError;
use moqtail::model::control::{control_message::ControlMessage, request_ok::RequestOk};
use moqtail::model::error::{RequestErrorCode, StreamResetCode, TerminationCode};
use moqtail::model::parameter::message_parameter::{
  MessageParameter, apply_message_parameter_update,
};
use moqtail::transport::control_stream_handler::ControlStreamHandler;
use std::sync::Arc;
use tracing::{info, warn};

/// Sends one message per matching discovery subscriber, naming the namespace by the
/// suffix that subscriber's own prefix leaves. The announcer is skipped so it is never
/// told about its own namespace.
pub(crate) async fn announce_to_namespace_subscribers(
  context: &Arc<SessionContext>,
  namespace: &Tuple,
  announcer_connection_id: usize,
  message_for: impl Fn(Tuple) -> ControlMessage,
) {
  context
    .track_manager
    .announce_to_namespace_subscribers(namespace, announcer_connection_id, message_for)
    .await;
}

/// A namespace is announced for as long as its request stream is open, so closing that
/// stream withdraws it. Everything that named the publisher for this namespace is
/// dropped, and the subscribers that heard the announcement are told it is over.
pub async fn cancel(client: Arc<MOQTClient>, request_id: u64, context: &Arc<SessionContext>) {
  let namespace = {
    match client.downstream_requests.remove(request_id).await {
      Some(DownstreamRequest::PublishNamespace { message, .. }) => Some(message.track_namespace),
      _ => None,
    }
  };
  let Some(namespace) = namespace else {
    return;
  };

  client.remove_announced_track_namespace(&namespace).await;

  // A namespace another route still serves is not over, so no NAMESPACE_DONE.
  let last_route = context
    .track_manager
    .remove_announcement(&namespace, client.connection_id)
    .await;
  cluster::refresh(context, &namespace).await;
  if !last_route {
    return;
  }

  announce_to_namespace_subscribers(context, &namespace, client.connection_id, |s| {
    ControlMessage::NamespaceDone(Box::new(NamespaceDone::new(s)))
  })
  .await;
}

/// The cluster checks on a PUBLISH_NAMESPACE, or a REQUEST_UPDATE of one, from a
/// session that negotiated the extension: a path that already passed through this
/// relay is refused (discarded).
fn cluster_rejection(
  client: &MOQTClient,
  parameters: &[MessageParameter],
  own_hop: Option<u64>,
) -> Option<RequestError> {
  let (Some(own_hop), Some(_)) = (own_hop, client.peer_hop_id) else {
    return None;
  };
  match cluster::hop_path(parameters) {
    Some(hops) if cluster::loops_through(hops, own_hop) => {
      warn!("Discarding advertisement whose HOP_PATH {hops:?} loops through this relay");
      Some(RequestError::new(
        RequestErrorCode::DoesNotExist,
        0,
        ReasonPhrase::try_new("HOP_PATH loops through this relay".to_string()).unwrap(),
      ))
    }
    _ => None,
  }
}

/// A publisher that withdrew or reset its stream before the reply ends this request,
/// not the session: closing the stream already cleans the request up. Closing the
/// session instead would take every other route and subscription on it down too.
async fn reply(stream_handler: &mut ControlStreamHandler, message: ControlMessage) {
  if let Err(e) = stream_handler.send(&message).await {
    info!("Publisher left before the reply to its PUBLISH_NAMESPACE: {e:?}");
  }
}

pub async fn handle(
  client: Arc<MOQTClient>,
  stream_handler: &mut ControlStreamHandler,
  msg: ControlMessage,
  context: Arc<SessionContext>,
  opening_request_id: Option<u64>,
) -> Result<(), TerminationCode> {
  match msg {
    ControlMessage::PublishNamespace(m) => {
      // TODO: the namespace is already announced, return error
      info!("received PublishNamespace message");

      // Namespaces MUST NOT be published under a reserved namespace.
      if m.track_namespace.is_reserved_dot() || m.track_namespace.is_session_namespace() {
        info!("Rejecting PUBLISH_NAMESPACE for reserved namespace");
        let err = RequestError::new(
          RequestErrorCode::DoesNotExist,
          0,
          ReasonPhrase::try_new("reserved namespace cannot be published".to_string()).unwrap(),
        );
        reply(stream_handler, ControlMessage::RequestError(Box::new(err))).await;
        return Ok(());
      }

      // A cluster peer always says which path an advertisement took.
      if client.peer_hop_id.is_some() && cluster::hop_path(&m.parameters).is_none() {
        return Err(TerminationCode::ProtocolViolation);
      }
      if let Some(code) = cluster_rejection(&client, &m.parameters, context.server_config.hop_id) {
        reply(stream_handler, ControlMessage::RequestError(Box::new(code))).await;
        return Ok(());
      }

      // this is a publisher, add it to the client manager
      client
        .add_announced_track_namespace(m.track_namespace.clone())
        .await;
      context.client_manager.add_publisher(&client).await;

      // save the namespace among announcements
      // so we can forward it to clients who later come in with subscribe_namespace
      let first_route = context
        .track_manager
        .add_announcement(m.track_namespace.clone(), client.clone(), (*m).clone())
        .await;

      // Track in downstream_requests so a REQUEST_UPDATE on this request's stream can find it,
      // and so closing that stream can find the namespace to withdraw.
      {
        client
          .downstream_requests
          .insert(
            m.request_id,
            DownstreamRequest::PublishNamespace {
              client_connection_id: client.connection_id,
              original_request_id: m.request_id,
              message: (*m).clone(),
            },
          )
          .await;
      }

      // Subscribers already told of the namespace by an earlier route hear nothing new.
      if first_route {
        announce_to_namespace_subscribers(
          &context,
          &m.track_namespace,
          client.connection_id,
          |s| ControlMessage::Namespace(Box::new(Namespace::new(s))),
        )
        .await;
      }
      cluster::refresh(&context, &m.track_namespace).await;

      let request_ok = Box::new(RequestOk::new(vec![]));

      reply(stream_handler, ControlMessage::RequestOk(request_ok)).await;
      Ok(())
    }

    ControlMessage::RequestUpdate(m) => {
      let update_msg = *m;
      let Some(target_request_id) = opening_request_id else {
        return Err(TerminationCode::ProtocolViolation);
      };
      let existing_req_id = target_request_id;

      // A path through ourselves is refused, and the advertisement withdrawn here
      // rather than when the peer gets round to closing its side. FIN, not reset, so
      // the REQUEST_ERROR is not discarded before the peer reads it.
      if let Some(err) = cluster_rejection(
        &client,
        &update_msg.parameters,
        context.server_config.hop_id,
      ) {
        reply(stream_handler, ControlMessage::RequestError(Box::new(err))).await;
        cancel(client.clone(), existing_req_id, &context).await;
        stream_handler.finish().await;
        return Ok(());
      }

      let target_namespace = client
        .downstream_requests
        .update(existing_req_id, |request| match request {
          DownstreamRequest::PublishNamespace { message, .. } => {
            apply_message_parameter_update(&mut message.parameters, update_msg.parameters.clone());
            Some(message.track_namespace.clone())
          }
          _ => None,
        })
        .await;
      let Some(target_namespace) = target_namespace else {
        warn!(
          "REQUEST_UPDATE for PUBLISH_NAMESPACE request {} cannot be applied; closing the stream",
          existing_req_id
        );
        stream_handler.reset(StreamResetCode::Cancelled.to_u64());
        return Ok(());
      };

      info!(
        "Processing PUBLISH_NAMESPACE update for namespace: {:?}",
        target_namespace
      );

      context
        .track_manager
        .update_namespace_parameters(
          &target_namespace,
          client.connection_id,
          update_msg.parameters.clone(),
        )
        .await;
      cluster::refresh(&context, &target_namespace).await;

      let downstream_sessions = context
        .track_manager
        .get_namespace_subscribers(&target_namespace, SubscribeKind::Namespace)
        .await;

      // Cluster peers get updates through cluster::refresh.
      for (session, _) in downstream_sessions
        .into_iter()
        .filter(|(session, _)| session.peer_hop_id.is_none())
      {
        if let Some(downstream_req_id) = session.get_outbound_announce_id(&target_namespace).await {
          let relay_update_id = session.next_request_id(&context.relay_next_request_id);

          let fanout_msg = moqtail::model::control::request_update::RequestUpdate::new(
            relay_update_id,
            update_msg.parameters.clone(),
          );

          // Goes on the namespace subscription's own request stream, which is
          // what names the request being updated.
          session
            .send_response(
              downstream_req_id,
              ControlMessage::RequestUpdate(Box::new(fanout_msg)),
            )
            .await;
        } else {
          warn!(
            "Found downstream session {} for namespace {:?} but no outbound announce ID was tracked.",
            session.connection_id, target_namespace
          );
        }
      }

      let ok_msg = RequestOk::new(vec![]);
      reply(stream_handler, ControlMessage::RequestOk(Box::new(ok_msg))).await;

      Ok(())
    }
    _ => {
      // no-op
      Ok(())
    }
  }
}
