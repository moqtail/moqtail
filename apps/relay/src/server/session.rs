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

pub(crate) mod client;
pub(crate) mod client_manager;
pub(crate) mod request_stream;
pub(crate) mod session_context;

use crate::server::cluster;
use crate::server::config::AppConfig;
use crate::server::inspect;
use crate::server::ssts;
use anyhow::Result;
use moqtail::model::common::location::Location;
use moqtail::model::common::pair::KeyValuePair;
use moqtail::model::control::control_message::ControlMessageTrait;
use moqtail::model::data::full_track_name::FullTrackName;
use moqtail::model::parameter::setup_option::SetupOption;
use moqtail::model::{
  common::varint::BufVarIntExt,
  control::{
    constant::SUPPORTED_VERSIONS,
    control_message::ControlMessage,
    namespace_done::NamespaceDone,
    setup::{Setup, SetupSender},
  },
  data::datagram::Datagram,
  error::{ParseError, TerminationCode},
};
use moqtail::transport::{
  connection::{
    TransportConnection, TransportConnectionError, TransportRecvStream, TransportSendStream,
  },
  control_stream_handler::ControlStreamHandler,
  data_stream_handler::{DataStreamItem, HeaderInfo, RecvDataStream},
  qlog,
};
use std::{collections::HashMap, sync::Arc};
use tracing::{Instrument, debug, error, info, info_span, trace, warn};
use wtransport::endpoint::SessionRequest;
use wtransport::quinn;

use crate::server::{Server, stream_id::StreamId};

use super::{message_handlers, track::Track, utils};
use client::MOQTClient;
use session_context::{SessionContext, UpstreamFetchEvent};

pub struct Session {}

impl Session {
  /// Accepts a connection that the relay's ALPN demux (see `Server::accept_incoming`)
  /// has already identified as WebTransport (negotiated ALPN `h3`). Does the
  /// WebTransport-specific extended-CONNECT negotiation (path/headers/version-via-header),
  /// then hands off to `Session::start`, which is shared with the raw-QUIC path.
  pub async fn accept_webtransport(
    session_request: SessionRequest,
    server: Server,
  ) -> Result<Session> {
    let remote_addr = session_request.remote_address();
    let origin = session_request.origin();
    let authority = session_request.authority();
    let path = session_request.path();
    let user_agent = session_request.user_agent();
    let headers = session_request.headers();

    info!(
      "New session:
      Remote Address: '{:?}'
      Origin: '{:?}'
      Authority: '{}',
      Path: '{}'
      User-Agent: '{:?}'
      Headers: '{:?}'
      ",
      remote_addr, origin, authority, path, user_agent, headers
    );

    let client_protocols = Self::parse_available_protocols(headers);
    info!(
      "Relay supported protocols: {} - Client supported protocols: {:?}",
      SUPPORTED_VERSIONS, client_protocols
    );

    let selected_version = match Self::select_protocol(&client_protocols) {
      Some(v) => {
        info!("Selected protocol version: {}", v);
        v.to_string()
      }
      None => {
        session_request.forbidden().await;
        return Err(anyhow::anyhow!(
          "No mutually supported protocol version found"
        ));
      }
    };

    let mut response_headers: HashMap<String, String> = HashMap::new();
    response_headers.insert(
      "wt-protocol".to_string(),
      format!("\"{}\"", selected_version),
    );

    let connection = TransportConnection::WebTransport(
      session_request
        .accept_with_headers(response_headers)
        .await?,
    );
    Self::start(connection, server, None).await
  }

  /// Accepts a connection that the relay's ALPN demux (see `Server::accept_incoming`)
  /// has already identified as raw QUIC (negotiated ALPN is a MOQT version string).
  /// Raw QUIC has no headers/path/origin and the version was already pinned by ALPN
  /// during the demux, so there's nothing WebTransport-specific to do here.
  pub async fn accept_quic(connection: quinn::Connection, server: Server) -> Result<Session> {
    Self::start(TransportConnection::Quic(connection), server, None).await
  }

  /// Runs a session the relay dialed itself (a cluster peer), as the client side.
  /// Raw QUIC has no CONNECT request, so the `authority` and `path` dialed go in SETUP.
  pub async fn connect_quic(
    connection: quinn::Connection,
    server: Server,
    authority: String,
    path: String,
  ) -> Result<Session> {
    let dialed = Some((authority, path));
    Self::start(TransportConnection::Quic(connection), server, dialed).await
  }

  /// Shared session bootstrap once a connection has been accepted by either transport:
  /// build the `SessionContext` and spawn the long-lived control-stream/close-watcher tasks.
  async fn start(
    connection: TransportConnection,
    server: Server,
    dialed: Option<(String, String)>,
  ) -> Result<Session> {
    let client_manager = server.client_manager.clone();
    let track_manager = server.track_manager.clone();
    let server_config = server.app_config;
    let upstream_requests = server.upstream_requests.clone();
    let relay_next_request_id = server.relay_next_request_id.clone();
    let draining = server.draining.clone();

    let context = Arc::new(SessionContext::new(
      server_config,
      client_manager,
      track_manager,
      upstream_requests,
      connection,
      relay_next_request_id,
      server.active_request_streams.clone(),
      draining,
      server.cluster.clone(),
    ));

    info!(
      "New session: connection_id={} transport={} remote={}",
      context.connection_id,
      context.transport_kind,
      context.connection.remote_address()
    );

    tokio::spawn(Self::handle_connection_close(context.clone()));
    tokio::spawn(Self::accept_control_stream(context.clone(), dialed));

    Ok(Session {})
  }

  async fn accept_control_stream(
    context: Arc<SessionContext>,
    dialed: Option<(String, String)>,
  ) -> Result<()> {
    let outbound = dialed.is_some();
    // The control plane is a pair of unidirectional streams, each beginning with
    // SETUP. The dialing side writes its SETUP before waiting for the peer's
    // stream, since the accepting side opens its own only after reading it.
    let streams = async {
      if let Some((authority, path)) = dialed {
        let mut send_stream = context.connection.open_uni().await?;
        let mut setup = Self::relay_setup(context.server_config, None);
        setup.setup_options.extend([
          SetupOption::new_authority(authority).try_into().unwrap(),
          SetupOption::new_path(path).try_into().unwrap(),
        ]);
        let setup_bytes = setup.serialize().map_err(|e| anyhow::anyhow!("{e:?}"))?;
        send_stream
          .write_all(&setup_bytes)
          .await
          .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        qlog::control_message(
          context.connection_id,
          send_stream.id(),
          true,
          &ControlMessage::Setup(Box::new(setup)),
          &setup_bytes,
        );
        Ok::<_, anyhow::Error>((send_stream, context.connection.accept_uni().await?))
      } else {
        let recv_stream = context.connection.accept_uni().await?;
        Ok((context.connection.open_uni().await?, recv_stream))
      }
    }
    .await;
    match streams {
      Ok((send_stream, recv_stream)) => {
        let session_context = context.clone();
        let connection_id = session_context.connection_id;
        let transport = session_context.transport_kind;
        tokio::spawn(async move {
          if let Err(e) = Self::handle_control_messages(
            session_context.clone(),
            send_stream,
            recv_stream,
            outbound,
          )
          .instrument(info_span!(
            "handle_control_messages",
            connection_id,
            %transport
          ))
          .await
          {
            match e {
              TerminationCode::NoError => {
                info!(
                  "Control stream ended due to client disconnect (connection_id: {})",
                  connection_id
                );
                // Client has already disconnected, no need to close connection
                session_context
                  .is_connection_closed
                  .store(true, std::sync::atomic::Ordering::Relaxed);
              }
              _ => {
                error!("Error processing control messages: {:?}", e);
                Self::close_session(context.clone(), e, "Error in control stream handler");
              }
            }
          }
        });
        Ok(())
      }
      Err(e) => {
        error!("Failed to set up control streams: {:?}", e);
        Self::close_session(
          context.clone(),
          TerminationCode::InternalError,
          "Error in control stream handler",
        );
        Err(e)
      }
    }
  }

  async fn handle_control_messages(
    context: Arc<SessionContext>,
    send_stream: TransportSendStream,
    recv_stream: TransportRecvStream,
    outbound: bool,
  ) -> core::result::Result<(), TerminationCode> {
    info!("new control message stream");
    let mut control_stream_handler =
      ControlStreamHandler::new(send_stream, recv_stream).with_peer_id(context.connection_id);

    // Client-server negotiation
    let client = match Self::negotiate(context.clone(), &mut control_stream_handler, outbound)
      .instrument(info_span!(
        "negotiate",
        context.connection_id,
        transport = %context.transport_kind
      ))
      .await
    {
      Ok(client) => client,
      Err(e) => {
        Self::close_session(context.clone(), TerminationCode::NoError, "Setup failed");
        relay_hooks::reporter().connection_failed("setup");
        return Err(e);
      }
    };

    // Set the client in the context
    context.set_client(client.clone()).await;

    // A cluster peer gets every namespace this relay can route, over this link
    // whichever side dialed it.
    if client.peer_hop_id.is_some() {
      tokio::spawn(cluster::refresh_all(context.clone()));
      tokio::spawn(cluster::sync_tracks(context.clone()));
    }

    // start waiting for unistreams
    let session_context = context.clone();
    tokio::spawn(async move {
      let _ = Self::wait_for_streams(session_context).await;
    });

    // Message loop
    loop {
      // see if we have a message to receive from the client
      let msg: ControlMessage;
      let c = client.clone(); // this is the client that is connected to this session
      {
        tokio::select! {
          m = control_stream_handler.next_message() => {
            msg = match m {
              Ok(m) => {
                info!("received control message: {:?}", m);
                m
              },
              Err(TerminationCode::NoError) => {
                info!("Client disconnected, ending control message loop");
                // Client has already disconnected, no need to close connection
                return Err(TerminationCode::NoError);
              }
              Err(e) => {
                error!("failed to deserialize message: {:?}", e);
                return Err(e);
              }
            };
          },
          m = c.wait_for_next_message() => {
            msg = m;
            info!("new message for client: {:?}", msg);
            if let Err(e) = control_stream_handler.send(&msg).await {
              error!("Error sending message: {:?}", e);
              return Err(e);
            }
            continue;
          },
          else => {
            info!("no message received");
            continue;
          },
        } // end of tokio::select!
      }

      let message_type = msg.get_type();

      // Request-opening types must arrive on their own bidi request streams; the
      // control stream carries only session-level messages and responses.
      if message_type.is_first() {
        error!(
          "Request type {:?} received on the control stream",
          message_type
        );
        Self::close_session(
          context.clone(),
          TerminationCode::ProtocolViolation,
          "Request type received on the control stream",
        );
        return Err(TerminationCode::ProtocolViolation);
      }

      let handling_result = message_handlers::MessageHandler::handle(
        client.clone(),
        &mut control_stream_handler,
        msg,
        context.clone(),
        None,
      )
      .await;

      if let Err(termination_code) = handling_result {
        error!(
          "Error handling {} message: {:?}",
          termination_code, message_type
        );
        Self::close_session(
          context.clone(),
          termination_code,
          "Error handling PublishNamespace message",
        );
        return Err(termination_code);
      }
    } // end of loop
  }

  pub(crate) fn close_session(
    context: Arc<SessionContext>,
    error_code: TerminationCode,
    msg: &str,
  ) {
    // Closing again would replace the reason the peer gave, which `run_peer` reports.
    if context.connection.close_reason().is_some() {
      return;
    }
    context
      .connection
      .close(error_code.to_u32(), msg.as_bytes());
  }

  /// Ends the accept loop. These calls fail only once the connection has ended
  /// (closed, lost or idle timed out), and then fail at once on every retry, so
  /// looping again would spin; the connection's own close path cleans up.
  fn stop_accepting(context: &SessionContext, e: TransportConnectionError) -> Result<()> {
    info!(
      "Connection {} ended, stopping stream acceptance: {}",
      context.connection_id, e
    );
    Ok(())
  }

  async fn wait_for_streams(context: Arc<SessionContext>) -> Result<()> {
    info!(
      "wait_for_streams | connection id: {}",
      context.connection_id
    );
    loop {
      let session_context = context.clone();
      if session_context
        .is_connection_closed
        .load(std::sync::atomic::Ordering::Relaxed)
      {
        info!(
          "Connection closed, stopping stream acceptance for connection {}",
          session_context.connection_id
        );
        return Ok(());
      }
      tokio::select! {
        stream = context.connection.accept_bi() => {
          match stream {
            Ok((send, recv)) => {
              let ctx = context.clone();
              tokio::spawn(async move {
                request_stream::accept(ctx, send, recv).await;
              });
            }
            Err(e) => return Self::stop_accepting(&context, e),
          }
        }

        stream = context.connection.accept_uni() => {
          let stream = match stream {
            Ok(stream) => stream,
            Err(e) => return Self::stop_accepting(&context, e),
          };
          tokio::spawn(async move {
            Self::handle_uni_stream(
              session_context,
              stream,
            ).await.unwrap_or_else(|e| {
              error!("Error processing unidirectional stream: {:?}", e);
            });
          });
        }

        datagram_result = context.connection.receive_datagram() => {
          let connection_id = context.connection_id;
          let context_clone = Arc::clone(&context);
          let datagram_bytes = match datagram_result {
            Ok(bytes) => bytes,
            Err(e) => return Self::stop_accepting(&context, e),
          };

          tokio::spawn(async move {
            trace!("Received datagram from client {}", connection_id);

            // Parse the datagram
            let mut bytes = datagram_bytes.clone();
            match Datagram::deserialize(&mut bytes) {
              Ok(datagram_obj) => {
                trace!("Parsed datagram: track_alias={}, group_id={}, object_id={}",
                       datagram_obj.track_alias, datagram_obj.group_id, datagram_obj.object_id);

                if let Some(track) = context_clone.track_manager.get_track_by_alias(context_clone.connection_id, datagram_obj.track_alias).await {
                  if let Err(e) = track.new_datagram(&datagram_obj).await {
                    error!("Failed to process datagram: {:?}", e);
                  }
                } else {
                  trace!("Track not found for track_alias {}", datagram_obj.track_alias);
                }
              }
              Err(e @ ParseError::MalformedTrack { .. }) => {
                warn!("Malformed track in datagram from client {}: {:?}", connection_id, e);
                // The Track Alias follows the type and precedes the properties, so a
                // datagram that reached its properties names its track.
                let mut header = datagram_bytes;
                let alias = header.get_vi().and_then(|_| header.get_vi());
                if let (Some(client), Ok(alias)) = (context_clone.get_client().await, alias)
                  && let Some(track) =
                    context_clone.track_manager.get_track_by_alias(connection_id, alias).await
                {
                  Self::on_malformed_track(&context_clone, &client, &track).await;
                }
              }
              Err(e) => {
                error!("Failed to parse datagram: {:?}", e);
              }
            }
          });
        }
      }
    }
  }

  async fn handle_connection_close(context: Arc<SessionContext>) -> Result<()> {
    let track_manager_cleanup = context.track_manager.clone();

    trace!(
      "handle_connection_close | waiting ({})",
      context.connection_id
    );
    context.connection.closed().await;
    inspect::report_closed(&context).await;
    if qlog::enabled() {
      let close = inspect::close_info(&context.connection);
      qlog::connection_closed(context.connection_id, &close.by, close.code, &close.reason);
    }
    qlog::close(context.connection_id);

    // set the connection closed flag
    {
      context
        .is_connection_closed
        .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    info!(
      "handle_connection_close | connection closed ({})",
      context.connection_id
    );

    // The tracks this client subscribed to or published; a client that never got
    // through SETUP has none.
    let cleanup_tracks = match context.get_client().await {
      Some(client) => client.cleanup_tracks().await,
      None => Vec::new(),
    };

    // Remove the disconnecting publisher from the tracks it was publishing.
    // remove_publisher() internally notifies subscribers when the last publisher leaves.
    // Collect full track names for tracks that have no publishers left.
    let tracks_with_no_publishers = track_manager_cleanup
      .remove_publisher(context.connection_id, &cleanup_tracks)
      .await;

    // Tracks no publisher serves any more stay only if they hold cached Objects.
    for full_track_name in &tracks_with_no_publishers {
      track_manager_cleanup.retire_track(full_track_name).await;
      info!(
        "No publishers left for {:?} after publisher {} disconnect",
        full_track_name, context.connection_id
      );
    }

    // Remove announcements for the disconnecting publisher. Losing the publisher ends
    // its namespaces just as closing the request stream would, so subscribers are told
    // the same way.
    let withdrawn = track_manager_cleanup
      .remove_announcements_by_connection(context.connection_id)
      .await;
    for namespace in &withdrawn {
      message_handlers::publish_namespace_handler::announce_to_namespace_subscribers(
        &context,
        namespace,
        context.connection_id,
        |s| ControlMessage::NamespaceDone(Box::new(NamespaceDone::new(s))),
      )
      .await;
    }

    // Remove the disconnecting client from namespace_subscribers
    track_manager_cleanup
      .remove_namespace_subscriber(context.connection_id)
      .await;

    // Remove client from client_manager
    {
      context.client_manager.remove(context.connection_id).await;
    }
    trace!(
      "handle_connection_close | removed client {} from client manager",
      context.connection_id
    );

    // Remove client from the tracks it may still subscribe to
    track_manager_cleanup
      .remove_subscriber(context.connection_id, &cleanup_tracks)
      .await;

    // Routes through this session, and copies it kept warm, are gone.
    cluster::refresh_after_close(&context, &cleanup_tracks).await;

    info!(
      "handle_connection_close | cleanup done ({})",
      context.connection_id
    );
    Ok(())
  }

  async fn handle_uni_stream(
    context: Arc<SessionContext>,
    stream: TransportRecvStream,
  ) -> Result<()> {
    trace!("accepted unidirectional stream");
    if let Some(c) = inspect::counters() {
      c.streams_accepted.add(1);
    }
    let client = context.get_client().await;
    let client = match client {
      Some(c) => c,
      None => return Err(TerminationCode::InternalError.into()),
    };

    trace!("client is {}", client.connection_id);

    let mut stream_handler = &RecvDataStream::new(stream, client.outgoing_fetch_requests.clone())
      .with_peer_id(client.connection_id);

    let mut first_object = true;
    let mut track_alias = 0u64;
    // The track named by the upstream FETCH this stream answers, when nothing waits on
    // that FETCH any more: its Objects are still worth caching.
    let mut fetch_track_name: Option<FullTrackName> = None;
    let mut stream_id: Option<StreamId> = None;
    let mut current_track: Option<Arc<Track>> = None;
    // Only subgroup streams count toward the Stream Count a publisher reports in
    // PUBLISH_DONE; a fetch stream answers a request of the relay's own.
    let mut is_subgroup_stream = false;
    // Used if this stream is a response to an upstream fetch the relay issued.
    let mut upstream_sender: Option<tokio::sync::mpsc::Sender<UpstreamFetchEvent>> = None;

    let mut object_count = 0;
    // The last Object a subgroup stream carried.
    let mut last_location: Option<Location> = None;

    loop {
      let next = stream_handler.next_item().await;

      match next {
        // Only a fetch stream carries these. The relay passes them on to whatever
        // waits on the FETCH it sent.
        (handler, Some(DataStreamItem::EndOfRange { kind, location })) => {
          stream_handler = handler;
          if upstream_sender.is_none() {
            upstream_sender = Self::upstream_fetch_sender(&context, handler).await;
          }
          if let Some(ref sender) = upstream_sender {
            let _ = sender
              .send(UpstreamFetchEvent::EndOfRange { kind, location })
              .await;
          }
        }
        (handler, Some(DataStreamItem::Object(object))) => {
          // Handle the object
          stream_handler = handler;

          // An answer to a FETCH the relay sent goes to that FETCH, which caches it
          // into the track it holds, so it is not looked up here.
          if first_object && upstream_sender.is_none() {
            upstream_sender = Self::upstream_fetch_sender(&context, handler).await;
          }
          if let Some(ref sender) = upstream_sender {
            if let Ok(fetch_object) = object.try_into_fetch() {
              let _ = sender.send(UpstreamFetchEvent::Object(fetch_object)).await;
            }
            continue;
          }

          let header_info = if first_object {
            // trace!("First object received, processing header info");
            let header = handler.get_header_info().await;
            if header.is_none() {
              error!("no header info found, terminating session");
              return Err(anyhow::Error::msg(TerminationCode::InternalError.to_json()));
            }

            // Unwrap the header info
            let header_info = header.unwrap();

            match header_info {
              HeaderInfo::Subgroup { header } => {
                trace!("received Subgroup header: {:?}", header);
                track_alias = header.track_alias;
                is_subgroup_stream = true;
              }
              HeaderInfo::Fetch {
                header,
                fetch_request: _,
              } => {
                trace!("received Fetch header: {:?}", header);
                let fetch_request_id = header.request_id;
                // A fetch answers a request the relay made, which names the track.
                // The publisher may have no alias for it: the relay can fetch a track
                // nothing subscribes to.
                if let Some(req) = client
                  .outgoing_fetch_requests
                  .read()
                  .await
                  .get(&fetch_request_id)
                {
                  track_alias = req.track_alias;
                  fetch_track_name = Some(req.fetch_request.get_full_track_name());
                }
              }
            }

            // A data stream can outrun the control message that establishes its alias,
            // so wait briefly for it. An alias that never arrives is not a session
            // error: the stream is abandoned and the session carries on.
            current_track = match fetch_track_name.take() {
              Some(full_track_name) => context.track_manager.get_track(&full_track_name).await,
              None => {
                trace!("looking for track with alias: {:?}", track_alias);
                context
                  .track_manager
                  .resolve_track_by_alias(
                    client.connection_id,
                    track_alias,
                    context.server_config.track_alias_resolution_timeout,
                  )
                  .await
              }
            };

            let relay_track_id = match current_track.as_ref() {
              Some(t) => t.relay_track_id,
              None => {
                warn!(
                  "Abandoning data stream for unresolved track alias {} after {:?}",
                  track_alias, context.server_config.track_alias_resolution_timeout
                );
                return Ok(());
              }
            };
            stream_id = Some(utils::build_stream_id(relay_track_id, &header_info));
            Some(header_info)
          } else {
            None
          };

          let track = &current_track.as_ref().unwrap();

          // What a fetch brings in is history, for the cache alone: subscribers get the
          // live feed.
          if !is_subgroup_stream {
            track.cache_fetched_object(&object).await;
          } else if let Err(e) = track
            .new_subgroup_object(
              &stream_id.clone().unwrap().clone(),
              &object,
              header_info.as_ref(),
            )
            .await
          {
            warn!(
              "Failed to process object track: alias: {:?} track name: {:?} error: {:?}",
              track_alias, &track.full_track_name, e
            );
          }

          object_count += 1;
          last_location = Some(object.location.clone());
          first_object = false; // reset the first object flag after processing the header
        }
        (handler, None) => {
          // error!("Failed to receive object: {:?}", e);
          debug!(
            "no more objects in the stream client: {} track: {} stream_id: {:?} objects: {}",
            context.connection_id,
            track_alias,
            stream_id.clone(),
            object_count
          );

          // Resolve an empty FETCH stream's sender from its parsed header.
          if upstream_sender.is_none() {
            upstream_sender = Self::upstream_fetch_sender(&context, handler).await;
          }

          // A relay-initiated fetch ends when its stream does. Without this the loop
          // waiting on those Objects has nothing to end it but its own timeout.
          if let Some(ref sender) = upstream_sender {
            let event = if handler.is_malformed_track() {
              UpstreamFetchEvent::MalformedTrack
            } else if handler.was_aborted() {
              // Not all of the range arrived, so this is not the end of it.
              UpstreamFetchEvent::Error("fetch stream ended without its FIN".to_string())
            } else {
              UpstreamFetchEvent::StreamClosed
            };
            let _ = sender.send(event).await;
          }

          // A subgroup stream that carried no object never resolved its track above,
          // yet its publisher still counts it. Resolve it from the header so the
          // count a PUBLISH_DONE is waiting on can reach the number it names.
          if current_track.is_none()
            && let Some(HeaderInfo::Subgroup { header }) = handler.get_header_info().await
          {
            is_subgroup_stream = true;
            track_alias = header.track_alias;
            current_track = context
              .track_manager
              .resolve_track_by_alias(
                context.connection_id,
                track_alias,
                context.server_config.track_alias_resolution_timeout,
              )
              .await;
          }

          // A FETCH the relay sent learns of this through its own sender above.
          if handler.is_malformed_track()
            && upstream_sender.is_none()
            && let Some(track) = &current_track
          {
            Self::on_malformed_track(&context, &client, track).await;
          }

          // Close the stream for all subscribers
          if let Some(track_lock) = &current_track {
            let track = &track_lock;
            if is_subgroup_stream {
              track
                .publisher_stream_progress
                .stream_closed(context.connection_id)
                .await;
              // A FIN on a stream that holds the end of its group means it carried the
              // group's last Object.
              if !handler.was_aborted()
                && let Some(HeaderInfo::Subgroup { header }) = handler.get_header_info().await
                && header.header_type.contains_end_of_group()
                && let Some(last) = &last_location
              {
                track.group_ended_after(last);
              }
            }
            if let Some(stream_id) = &stream_id {
              return track.stream_closed(stream_id).await;
            }
          }
          break;
        }
      }
    }

    Ok(())
  }

  /// The channel to whatever waits on the upstream FETCH a fetch stream answers, if
  /// the stream is one.
  async fn upstream_fetch_sender(
    context: &Arc<SessionContext>,
    handler: &RecvDataStream,
  ) -> Option<tokio::sync::mpsc::Sender<UpstreamFetchEvent>> {
    let Some(HeaderInfo::Fetch { header, .. }) = handler.get_header_info().await else {
      return None;
    };
    context.upstream_requests.get_fetch(header.request_id).await
  }

  /// Drops `publisher`'s copy of a track it sent a malformed Object for, unless another
  /// stream or datagram of the track already did.
  async fn on_malformed_track(
    context: &Arc<SessionContext>,
    publisher: &MOQTClient,
    track: &Arc<Track>,
  ) {
    if !message_handlers::malformed_track::handle_malformed_track(context, track, publisher).await {
      return;
    }
    warn!(
      "Publisher {} sent a malformed Object for {:?}; ended its track",
      publisher.connection_id, track.full_track_name
    );
    // A track the relay subscribed to was cancelled above; one pushed with PUBLISH is
    // cancelled here. Its namespace was a route this relay advertises to cluster peers,
    // so the adverts are redone, as after a PUBLISH_DONE.
    if publisher.cancel_publishes_of(&track.full_track_name).await {
      cluster::refresh(context, &track.full_track_name.namespace).await;
    }
  }

  fn parse_available_protocols(headers: &HashMap<String, String>) -> Vec<String> {
    headers
      .get("wt-available-protocols")
      .map(|s| s.split(',').map(|p| p.trim().to_string()).collect())
      .unwrap_or_default()
  }

  fn select_protocol(client_protocols: &[String]) -> Option<&'static str> {
    // wt available protocols are surrounded by quotes
    SUPPORTED_VERSIONS.split(',').find(|v| {
      client_protocols
        .iter()
        .any(|p| p.as_str() == format!("\"{}\"", v))
    })
  }

  /// The SETUP this relay sends, as server or, toward a dialed peer, as client.
  /// As server (`peer` is the client's SETUP), SSTS and HOP_ID/RELAY_COST are
  /// only sent back when the client sent them; as client, they are always offered.
  fn relay_setup(config: &AppConfig, peer: Option<&Setup>) -> Setup {
    let mut setup_options = vec![
      SetupOption::new_max_filter_ranges(config.max_filter_ranges)
        .try_into()
        .unwrap(),
      SetupOption::new_moqt_implementation(env!("MOQTAIL_VERSION").to_string())
        .try_into()
        .unwrap(),
      SetupOption::new_max_request_updates(0u64)
        .try_into()
        .unwrap(),
    ];

    if config.ssts_enable && peer.is_none_or(|s| !ssts::advertised_algorithms(s).is_empty()) {
      setup_options.push(
        SetupOption::new_ssts_algorithms(config.ssts_algorithms.clone())
          .try_into()
          .unwrap(),
      );
    }

    if let Some(hop_id) = config.hop_id
      && peer.is_none_or(|s| cluster::setup_varint(s, cluster::HOP_ID).is_some())
    {
      setup_options.push(KeyValuePair::VarInt {
        type_value: cluster::HOP_ID,
        value: hop_id,
      });
      if let Some(cost) = config.relay_cost {
        setup_options.push(KeyValuePair::VarInt {
          type_value: cluster::RELAY_COST,
          value: cost,
        });
      }
    }
    Setup::new(setup_options)
  }

  async fn negotiate(
    context: Arc<SessionContext>,
    control_stream_handler: &mut ControlStreamHandler,
    outbound: bool,
  ) -> Result<Arc<MOQTClient>, TerminationCode> {
    trace!("Negotiating with client...");
    // The client's control stream MUST begin with SETUP.
    let client_setup = match control_stream_handler.read_setup().await {
      Ok(m) => m,
      Err(TerminationCode::NoError) => {
        info!("Client disconnected during negotiation");
        return Err(TerminationCode::NoError);
      }
      Err(e) => {
        error!("Client control stream did not begin with SETUP: {:?}", e);
        return Err(e);
      }
    };

    // AUTHORITY and PATH are for native QUIC only; over WebTransport the transport
    // carries them.
    let sender = if outbound {
      SetupSender::Server
    } else {
      SetupSender::Client
    };
    client_setup.validate_incoming(sender, context.transport_kind)?;

    utils::print_msg_bytes(&client_setup);

    let server_setup = Self::relay_setup(context.server_config, Some(&client_setup));

    trace!("client setup: {:?}", client_setup);
    trace!("server setup: {:?}", server_setup);

    // Check for authorization tokens and log them if token logging is enabled
    if context.server_config.enable_token_logging {
      // Import the necessary types
      use moqtail::model::parameter::constant::TokenAliasType;
      use moqtail::model::parameter::setup_option::SetupOption;

      // Iterate through setup parameters to find authorization tokens
      for param in &client_setup.setup_options {
        // Try to deserialize as a SetupOption
        if let Ok(setup_param) = SetupOption::deserialize(param) {
          // Check if it's an AuthorizationToken
          if let SetupOption::AuthorizationToken { token } = setup_param
            && token.alias_type == TokenAliasType::Register as u64
          {
            // Get client port number from the connection
            let client_port = context.connection.remote_address().port();

            info!(
              "Authorization token registered: {:?}, port: {:?}",
              token, client_port
            );

            // Log the token information
            if let Some(token_value) = token.token_value {
              crate::server::logging::token_logger::log_token_registration(
                &token_value,
                context.connection_id,
                client_port,
                &context.server_config.token_log_path,
              );
            }
          }
        }
      }
    }

    // A Hop ID is only a claim. The TLS handshake already refused a certificate the
    // mesh CA did not issue, so having one is the proof. A peer this relay dialed
    // proved itself with its server certificate.
    if !outbound
      && context.server_config.hop_id.is_some()
      && context.server_config.peer_ca_file.is_some()
      && cluster::setup_varint(&client_setup, cluster::HOP_ID).is_some()
      && !matches!(&context.connection, TransportConnection::Quic(c) if c.peer_identity().is_some())
    {
      warn!(
        "Refusing {}: it declared a Hop ID without a mesh certificate",
        context.connection.remote_address()
      );
      Self::close_session(
        context.clone(),
        TerminationCode::Unauthorized,
        "Hop ID without a mesh certificate",
      );
      return Err(TerminationCode::Unauthorized);
    }

    let client = MOQTClient::new(
      context.connection_id,
      Arc::new(context.connection.clone()),
      Arc::new(client_setup),
      context.server_config,
      outbound,
    );
    let client = Arc::new(client);
    if client.ssts_enabled() {
      client.clone().start_abr_controller();
    }
    context.client_manager.add(client.clone()).await;

    // A dialed session already sent its SETUP before the peer's arrived.
    if outbound {
      return Ok(client);
    }
    match control_stream_handler.send_impl(&server_setup).await {
      Ok(_) => {
        trace!("Sent server setup to client");
        Ok(client)
      }
      Err(e) => {
        error!("Failed to send server setup: {:?}", e);
        Err(TerminationCode::InternalError)
      }
    }
  }
}
