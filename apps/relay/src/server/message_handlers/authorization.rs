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

//! Asks the installed plugin whether a peer may do what it requests.

use crate::server::session::client::MOQTClient;
use moqtail::model::common::reason_phrase::ReasonPhrase;
use moqtail::model::control::{control_message::ControlMessage, request_error::RequestError};
use moqtail::model::error::RequestErrorCode;
use moqtail::transport::control_stream_handler::ControlStreamHandler;
use relay_hooks::plugin::{Action, Peer, Request, plugin};
use tracing::info;

/// Answers `msg` with an error when it is a request the plugin refuses, and says whether
/// it did. A peer that closed the stream before the answer ends this request, not its
/// session.
pub(crate) async fn refuse(
  client: &MOQTClient,
  stream_handler: &mut ControlStreamHandler,
  msg: &ControlMessage,
) -> bool {
  let Some(err) = message_rejection(client, msg) else {
    return false;
  };

  if let Err(e) = stream_handler
    .send(&ControlMessage::RequestError(Box::new(err)))
    .await
  {
    info!("Peer left before its request was refused: {e:?}");
  }
  true
}

/// The error to answer a request message with, or `None` to let it through. A message
/// that opens no request is always let through.
fn message_rejection(client: &MOQTClient, msg: &ControlMessage) -> Option<RequestError> {
  let (action, namespace, name, parameters) = match msg {
    ControlMessage::Publish(m) => (
      Action::Publish,
      &m.track_namespace,
      Some(&m.track_name),
      &m.parameters,
    ),
    ControlMessage::PublishNamespace(m) => (
      Action::PublishNamespace,
      &m.track_namespace,
      None,
      &m.parameters,
    ),
    ControlMessage::Subscribe(m) => (
      Action::Subscribe,
      &m.track_namespace,
      Some(&m.track_name),
      &m.subscribe_parameters,
    ),
    ControlMessage::SubscribeNamespace(m) => (
      Action::SubscribeNamespace,
      &m.track_namespace_prefix,
      None,
      &m.parameters,
    ),
    ControlMessage::SubscribeTracks(m) => (
      Action::SubscribeTracks,
      &m.track_namespace_prefix,
      None,
      &m.parameters,
    ),
    ControlMessage::Fetch(m) => (
      Action::Fetch,
      &m.track_namespace,
      Some(&m.track_name),
      &m.parameters,
    ),
    ControlMessage::TrackStatus(m) => (
      Action::TrackStatus,
      &m.track_namespace,
      Some(&m.track_name),
      &m.subscribe_parameters,
    ),
    _ => return None,
  };

  rejection(
    client,
    &Request {
      action,
      namespace,
      name,
      parameters,
    },
  )
}

/// The UNAUTHORIZED error the plugin refuses `request` with, or `None` when it is
/// allowed or no plugin is installed.
pub(crate) fn rejection(client: &MOQTClient, request: &Request) -> Option<RequestError> {
  let plugin = plugin()?;
  let peer = Peer {
    conn_id: client.connection_id as u64,
    remote: client.connection.remote_address(),
    cluster_peer: client.peer_hop_id.is_some(),
    setup: &client.client_setup,
  };
  let reason = plugin.authorize(&peer, request).err()?;
  info!(
    "Plugin refused {:?} of {:?} from connection {}: {reason}",
    request.action, request.namespace, client.connection_id
  );

  // A reason too long for the wire must not end the session.
  let reason = ReasonPhrase::try_new(reason)
    .unwrap_or_else(|_| ReasonPhrase::try_new("unauthorized".to_string()).unwrap());
  Some(RequestError::new(RequestErrorCode::Unauthorized, 0, reason))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::server::config::{AppConfig, Cli};
  use crate::server::{
    Server, requests::UpstreamRequests, session::client_manager::ClientManager,
    track::track_manager::TrackManager,
  };
  use bytes::Bytes;
  use moqtail::model::common::tuple::{Tuple, TupleField};
  use moqtail::model::control::constant::SUPPORTED_VERSIONS;
  use moqtail::model::control::control_message::ControlMessageTrait;
  use moqtail::model::control::{
    fetch::Fetch, publish::Publish, publish_namespace::PublishNamespace,
    request_update::RequestUpdate, setup::Setup, subscribe::Subscribe,
    subscribe_namespace::SubscribeNamespace, subscribe_tracks::SubscribeTracks,
    track_status::TrackStatus,
  };
  use moqtail::model::data::{datagram::Datagram, full_track_name::FullTrackName, object::Object};
  use moqtail::model::parameter::authorization_token::AuthorizationToken;
  use moqtail::model::parameter::message_parameter::MessageParameter;
  use moqtail::transport::connection::TransportConnection;
  use relay_hooks::plugin::{Plugin, install_plugin};
  use std::net::SocketAddr;
  use std::sync::{Arc, Mutex};
  use std::time::Duration;
  use tokio::time::timeout;
  use wtransport::{Identity, quinn, tls};

  #[derive(Debug, PartialEq)]
  enum Event {
    Created(u64, FullTrackName),
    Object(u64, Bytes),
    Removed(u64),
  }

  static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

  /// Refuses the `no-entry` namespace, and the track `secret-cam` without the token
  /// `key`. The plugin is shared by every test of this binary, so it allows the rest.
  struct Doorman;

  impl Plugin for Doorman {
    fn authorize(&self, _peer: &Peer, request: &Request) -> Result<(), String> {
      let has_key = request.parameters.iter().any(|p| {
        matches!(p, MessageParameter::AuthorizationToken { token }
          if token.token_value.as_deref() == Some(b"key"))
      });
      let secret = request.name.is_some_and(|n| n.as_bytes() == b"secret-cam");

      if request.namespace.starts_with(&path("no-entry")) || (secret && !has_key) {
        return Err("no".to_string());
      }
      Ok(())
    }

    fn track_created(&self, track_id: u64, name: &FullTrackName) {
      let event = Event::Created(track_id, name.clone());
      EVENTS.lock().unwrap().push(event);
    }

    fn track_removed(&self, track_id: u64) {
      EVENTS.lock().unwrap().push(Event::Removed(track_id));
    }

    fn object_received(&self, track_id: u64, object: &Object) {
      if let Some(payload) = &object.payload {
        let event = Event::Object(track_id, payload.clone());
        EVENTS.lock().unwrap().push(event);
      }
    }
  }

  /// The id the plugin was told for a track of the `room` namespace.
  fn track_id(track: &str) -> u64 {
    let events = EVENTS.lock().unwrap();
    events
      .iter()
      .find_map(|e| match e {
        Event::Created(id, n) if n.namespace == path("room") && n.name == name(track) => Some(*id),
        _ => None,
      })
      .expect("the plugin was told of the track")
  }

  async fn wait_for(event: Event) {
    let seen = async {
      while !EVENTS.lock().unwrap().contains(&event) {
        tokio::time::sleep(Duration::from_millis(5)).await;
      }
    };
    timeout(Duration::from_secs(5), seen)
      .await
      .unwrap_or_else(|_| panic!("the plugin was not told {event:?}"));
  }

  fn path(path: &str) -> Tuple {
    Tuple::from_utf8_path(path)
  }

  fn name(name: &str) -> TupleField {
    TupleField::from_utf8(name)
  }

  /// A relay with the plugin installed, on a free local port.
  async fn start_relay(test: &str) -> SocketAddr {
    install_plugin(Arc::new(Doorman));

    let dir = std::env::temp_dir().join(format!("relay-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let identity = Identity::self_signed(["localhost"]).unwrap();
    identity
      .certificate_chain()
      .store_pemfile(&cert)
      .await
      .unwrap();
    identity
      .private_key()
      .store_secret_pemfile(&key)
      .await
      .unwrap();
    let app_config: &'static AppConfig = Box::leak(Box::new(
      AppConfig::from_cli(Cli {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        cert_file: Some(cert.to_str().unwrap().to_string()),
        key_file: Some(key.to_str().unwrap().to_string()),
        ..Default::default()
      })
      .unwrap(),
    ));
    let (mut endpoints, quic_config) = app_config.build_quic_endpoints().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let server = Server {
      client_manager: ClientManager::new(),
      track_manager: TrackManager::new(),
      upstream_requests: UpstreamRequests::default(),
      app_config,
      relay_next_request_id: Arc::default(),
      active_request_streams: Arc::default(),
      draining: Arc::default(),
      accepting: Arc::default(),
      started_at: std::time::SystemTime::now(),
      cluster: Arc::default(),
      redirect_uri: Arc::default(),
    };
    // Other tests share the plugin, and number their tracks from 0.
    for _ in 0..1000 {
      server.track_manager.generate_relay_track_id();
    }
    let endpoint = endpoints.remove(0);
    let addr = endpoint.local_addr().unwrap();
    tokio::spawn(async move {
      while let Some(incoming) = endpoint.accept().await {
        Server::accept_incoming(incoming, server.clone(), &quic_config)
          .await
          .unwrap();
      }
    });
    addr
  }

  struct Client {
    connection: TransportConnection,
    /// Closing it would end the session.
    _control: ControlStreamHandler,
  }

  impl Client {
    async fn connect(addr: SocketAddr) -> Self {
      let mut tls_config = tls::client::build_default_tls_config(
        Arc::new(tls::rustls::RootCertStore::empty()),
        Some(Arc::new(tls::client::NoServerVerification::new())),
      );
      tls_config.alpn_protocols = vec![SUPPORTED_VERSIONS.as_bytes().to_vec()];
      let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls_config).unwrap();
      let connection = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap())
        .unwrap()
        .connect_with(
          quinn::ClientConfig::new(Arc::new(crypto)),
          addr,
          "localhost",
        )
        .unwrap()
        .await
        .unwrap();

      let connection = TransportConnection::Quic(connection);
      let mut send = connection.open_uni().await.unwrap();
      send
        .write_all(&Setup::new(vec![]).serialize().unwrap())
        .await
        .unwrap();
      let mut control = ControlStreamHandler::new(send, connection.accept_uni().await.unwrap());
      control.read_setup().await.unwrap();
      Self {
        connection,
        _control: control,
      }
    }

    /// Sends `msg` on a request stream of its own, and returns the stream and the answer.
    async fn request(&self, msg: ControlMessage) -> (ControlStreamHandler, ControlMessage) {
      let (send, recv) = self.connection.open_bi().await.unwrap();
      let mut stream = ControlStreamHandler::new(send, recv);
      let answer = ask(&mut stream, msg).await;
      (stream, answer)
    }

    /// The next PUBLISH the relay pushes, and the stream it holds open.
    async fn pushed(&self) -> (ControlStreamHandler, TupleField) {
      let (send, recv) = self.connection.accept_bi().await.unwrap();
      let mut stream = ControlStreamHandler::new(send, recv);
      match stream.next_message().await.unwrap() {
        ControlMessage::Publish(m) => (stream, m.track_name),
        other => panic!("expected a PUBLISH, got {other:?}"),
      }
    }
  }

  async fn ask(stream: &mut ControlStreamHandler, msg: ControlMessage) -> ControlMessage {
    stream.send(&msg).await.unwrap();
    timeout(Duration::from_secs(5), stream.next_message())
      .await
      .expect("the relay answers")
      .unwrap()
  }

  #[track_caller]
  fn assert_refused(answer: &ControlMessage) {
    match answer {
      ControlMessage::RequestError(e) => {
        assert_eq!(e.error_code, RequestErrorCode::Unauthorized);
        assert_eq!(e.reason_phrase.as_str(), "no");
      }
      other => panic!("expected UNAUTHORIZED, got {other:?}"),
    }
  }

  #[track_caller]
  fn assert_ok(answer: &ControlMessage) {
    assert!(matches!(answer, ControlMessage::RequestOk(_)), "{answer:?}");
  }

  fn publish(id: u64, track: &str, parameters: Vec<MessageParameter>) -> ControlMessage {
    let publish = Publish::new(id, path("room"), name(track), id, parameters, vec![]);
    ControlMessage::Publish(Box::new(publish))
  }

  #[tokio::test]
  async fn a_refused_peer_gets_nothing_through_any_request() {
    let addr = start_relay("refused-requests").await;
    let client = Client::connect(addr).await;
    let (ns, cam) = (path("no-entry/a"), name("cam"));
    let subscribe = |id| {
      ControlMessage::Subscribe(Box::new(Subscribe::new(
        id,
        ns.clone(),
        cam.clone(),
        vec![],
      )))
    };

    for msg in [
      ControlMessage::Publish(Box::new(Publish::new(
        0,
        ns.clone(),
        cam.clone(),
        1,
        vec![],
        vec![],
      ))),
      ControlMessage::PublishNamespace(Box::new(PublishNamespace::new(2, ns.clone(), &[]))),
      subscribe(4),
      ControlMessage::SubscribeNamespace(Box::new(SubscribeNamespace::new(6, ns.clone(), vec![]))),
      ControlMessage::SubscribeTracks(Box::new(SubscribeTracks::new(8, ns.clone(), vec![]))),
      ControlMessage::Fetch(Box::new(Fetch::new(10, ns.clone(), cam.clone(), vec![]))),
      ControlMessage::TrackStatus(Box::new(TrackStatus::new(
        12,
        ns.clone(),
        cam.clone(),
        vec![],
      ))),
    ] {
      assert_refused(&client.request(msg).await.1);
    }

    // A peer that stops listening before the answer loses the request, not its session:
    // the requests below still get theirs.
    for id in (100..120).step_by(2) {
      let (send, mut recv) = client.connection.open_bi().await.unwrap();
      recv.stop_by_ref(0);
      let mut stream = ControlStreamHandler::new(send, recv);
      stream.send(&subscribe(id)).await.unwrap();
      tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Behind a request that was let through, on the same stream.
    let status = TrackStatus::new(14, path("room"), name("unknown"), vec![]);
    let (mut stream, _) = client
      .request(ControlMessage::TrackStatus(Box::new(status)))
      .await;
    assert_refused(&ask(&mut stream, subscribe(16)).await);

    // By moving a prefix subscription that was let through.
    let lobby = SubscribeNamespace::new(18, path("lobby"), vec![]);
    let (mut stream, answer) = client
      .request(ControlMessage::SubscribeNamespace(Box::new(lobby)))
      .await;
    assert_ok(&answer);
    let update = RequestUpdate::new(
      20,
      vec![MessageParameter::TrackNamespacePrefix { prefix: ns.clone() }],
    );
    assert_refused(&ask(&mut stream, ControlMessage::RequestUpdate(Box::new(update))).await);
  }

  #[tokio::test]
  async fn a_plugin_follows_tracks_and_keeps_a_refused_one_from_being_pushed() {
    let addr = start_relay("refused-push").await;
    let (publisher, subscriber) = (Client::connect(addr).await, Client::connect(addr).await);
    let key = AuthorizationToken::new_use_value(0, Bytes::from_static(b"key"));
    let token = MessageParameter::new_authorization_token(key);

    let tracks = SubscribeTracks::new(0, path("room"), vec![]);
    let (_tracks, answer) = subscriber
      .request(ControlMessage::SubscribeTracks(Box::new(tracks)))
      .await;
    assert_ok(&answer);

    // The publisher shows its token, the subscriber has none.
    let (_secret, answer) = publisher
      .request(publish(0, "secret-cam", vec![token]))
      .await;
    assert_ok(&answer);
    let (_open, answer) = publisher.request(publish(2, "open-cam", vec![])).await;
    assert_ok(&answer);

    let (_push, pushed) = timeout(Duration::from_secs(5), subscriber.pushed())
      .await
      .unwrap();
    assert_eq!(pushed, name("open-cam"));
    assert!(
      timeout(Duration::from_millis(300), subscriber.pushed())
        .await
        .is_err()
    );

    // `open-cam` is published under the alias 2.
    let frame = Bytes::from_static(b"frame");
    let datagram = Datagram::new_payload(2, 0, 0, Some(128), None, frame.clone(), false);
    publisher
      .connection
      .send_datagram(datagram.serialize().unwrap())
      .unwrap();
    wait_for(Event::Object(track_id("open-cam"), frame)).await;

    // Nothing of `secret-cam` is cached, so it goes with its publisher.
    publisher.connection.close(0, b"");
    wait_for(Event::Removed(track_id("secret-cam"))).await;
  }
}
