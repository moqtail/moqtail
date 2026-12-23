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

use bytes::{Buf, BufMut, BytesMut};
use tokio::time::{Duration, Instant, sleep_until};
use tracing::{debug, error, info, warn};

use crate::model::control::control_message::{ControlMessage, ControlMessageTrait};
use crate::model::control::setup::Setup;
use crate::model::error::{ParseError, TerminationCode};
use crate::transport::connection::{TransportReadError, TransportRecvStream, TransportSendStream};
use crate::transport::{observe, qlog};

const CONTROL_MESSAGE_TIMEOUT: Duration = Duration::from_secs(5);

const MTU_SIZE: usize = 1500; // Standard MTU size, max 2^16-1

/// Formats bytes as space-separated lowercase hex, for tracing raw control
/// messages on the wire (paste straight into tools/moq_decode.py).
fn to_hex(bytes: &[u8]) -> String {
  use std::fmt::Write;
  let mut s = String::with_capacity(bytes.len() * 3);
  for b in bytes {
    let _ = write!(s, "{b:02x} ");
  }
  s.pop();
  s
}

pub struct ControlStreamHandler {
  send: TransportSendStream,
  recv: TransportRecvStream,
  recv_bytes: BytesMut,
  recv_buf: Box<[u8; MTU_SIZE]>,
  partial_message_deadline: Option<Instant>,
  /// Whether the peer sent a message that failed to parse. `next_message` reports
  /// that and a clean FIN with the same code; a request stream must tell them apart.
  malformed: bool,
  /// Id of the peer connection on the other end of this stream, used to label
  /// control-message traces. `None` when the caller did not set one.
  peer_id: Option<usize>,
}

impl ControlStreamHandler {
  pub fn new(send: TransportSendStream, recv: TransportRecvStream) -> Self {
    Self {
      send,
      recv,
      recv_bytes: BytesMut::new(),
      recv_buf: Box::new([0; MTU_SIZE]),
      partial_message_deadline: None,
      malformed: false,
      peer_id: None,
    }
  }

  /// Whether `next_message` failed because the peer sent a message that does not
  /// parse, rather than because the stream ended.
  pub fn received_malformed_message(&self) -> bool {
    self.malformed
  }

  /// Associates the peer connection id with this stream so control-message
  /// traces can name the other endpoint. RX lines read as "received from" this
  /// peer, TX lines as "sending to" it.
  pub fn with_peer_id(mut self, peer_id: usize) -> Self {
    self.peer_id = Some(peer_id);
    self
  }

  /// The connection a qlog event belongs to. A client has one, so 0 when unset.
  fn qlog_conn(&self) -> usize {
    self.peer_id.unwrap_or(0)
  }

  /// Hands a control message sent or received on this stream to qlog and to the
  /// control observer.
  fn report(&self, stream_id: u64, sent: bool, message: &ControlMessage, raw: &[u8]) {
    qlog::control_message(self.qlog_conn(), stream_id, sent, message, raw);
    observe::control_message(self.qlog_conn(), stream_id, sent, message);
  }

  /// Renders the peer connection for trace lines, e.g. `conn 12` or `conn ?`.
  fn peer(&self) -> String {
    match self.peer_id {
      Some(id) => format!("conn {id}"),
      None => "conn ?".to_string(),
    }
  }

  pub async fn send(&mut self, message: &ControlMessage) -> Result<(), TerminationCode> {
    let bytes = message
      .serialize()
      .map_err(|_| TerminationCode::InternalError)?;
    if (self.send.write_all(&bytes).await).is_err() {
      warn!("Error sending message: {:?}", message);
      return Err(TerminationCode::InternalError);
    }
    self.report(self.send.id(), true, message, &bytes);
    Ok(())
  }

  /// Resets this request stream with an application error code (QUIC
  /// RESET_STREAM). Used to abort a request, e.g. a failed REQUEST_UPDATE.
  pub fn reset(&mut self, code: u64) {
    if let Err(e) = self.send.reset(code) {
      warn!("Error resetting request stream: {:?}", e);
    }
  }

  /// Resolves with the peer's code once it stops the send half of this request stream
  /// (STOP_SENDING), or with `None` once it no longer can. A peer that has sent its FIN
  /// cancels the request this way.
  pub async fn stopped(&mut self) -> Option<u64> {
    self.send.stopped().await
  }

  /// Ends this request stream cleanly: FIN on the send half, so everything already
  /// written is delivered. Dropping the handler instead resets the send stream, and
  /// a reset discards bytes the peer has not read yet — which loses the last message
  /// written, PUBLISH_DONE being the one that ends a request.
  pub async fn finish(&mut self) {
    if let Err(e) = self.send.finish().await {
      debug!("Error finishing request stream: {:?}", e);
    }
  }

  /// Aborts this bidirectional request stream in both directions with the same
  /// application error code: RESET_STREAM on the send half and STOP_SENDING on
  /// the recv half. Consumes the handler, since stopping the recv half takes
  /// ownership. Prefer this over `reset` when cancelling a bidi request, so the
  /// peer observes a coherent code on both halves instead of a STOP_SENDING(0)
  /// (InternalError) emitted when the handler is later dropped.
  pub fn reset_and_stop(mut self, code: u64) {
    if let Err(e) = self.send.reset(code) {
      warn!("Error resetting request stream: {:?}", e);
    }
    self.recv.stop(code);
  }

  // TODO: refactor here, implement Serializable trait for ControlMessage
  pub async fn send_impl(
    &mut self,
    message: &impl ControlMessageTrait,
  ) -> Result<(), TerminationCode> {
    let bytes = message
      .serialize()
      .map_err(|_| TerminationCode::InternalError)?;
    if (self.send.write_all(&bytes).await).is_err() {
      warn!("Error sending (send_impl) message: {:?}", message);
      return Err(TerminationCode::InternalError);
    }
    // Only the enum form can be reported, so reparse; costs nothing when nobody
    // records control messages.
    if (qlog::enabled() || observe::installed())
      && let Ok(msg) = ControlMessage::deserialize(&mut bytes.clone())
    {
      self.report(self.send.id(), true, &msg, &bytes);
    }
    Ok(())
  }

  /// Reads the first message on a control stream, which must be SETUP. Any other
  /// first message closes the session with PROTOCOL_VIOLATION.
  pub async fn read_setup(&mut self) -> Result<Setup, TerminationCode> {
    match self.next_message().await? {
      ControlMessage::Setup(setup) => Ok(*setup),
      other => {
        warn!(
          "Control stream did not begin with SETUP, got {:?}",
          other.get_type()
        );
        Err(TerminationCode::ProtocolViolation)
      }
    }
  }

  pub async fn next_message(&mut self) -> Result<ControlMessage, TerminationCode> {
    loop {
      if !self.recv_bytes.is_empty() {
        let mut bytes = self.recv_bytes.clone().freeze();
        let original_remaining = bytes.remaining();

        match ControlMessage::deserialize(&mut bytes) {
          Ok(msg) => {
            let consumed = original_remaining - bytes.remaining();
            let raw = self.recv_bytes.split_to(consumed);
            self.report(self.recv.id(), false, &msg, &raw);
            self.partial_message_deadline = None;

            return Ok(msg);
          }
          Err(ParseError::ProtocolViolation { .. }) => {
            qlog::parse_error(self.qlog_conn(), self.recv.id(), &self.recv_bytes);
            observe::parse_error(self.qlog_conn(), self.recv.id());
            self.malformed = true;
            warn!(
              "control message received from {} failed to parse ({} bytes): {}",
              self.peer(),
              self.recv_bytes.len(),
              to_hex(&self.recv_bytes)
            );
            return Err(TerminationCode::ProtocolViolation);
          }

          Err(ParseError::NotEnoughBytes { .. }) if self.partial_message_deadline.is_none() => {
            self.partial_message_deadline = Some(Instant::now() + CONTROL_MESSAGE_TIMEOUT);
          }
          _ => {}
        }
      }

      // Read more data, either with or without deadline
      self.read_more_data().await?;
    }
  }

  /// Read more data from the stream, handling deadlines if set
  async fn read_more_data(&mut self) -> Result<(), TerminationCode> {
    // Check if we've timed out on a partial message
    if let Some(deadline) = self.partial_message_deadline {
      if Instant::now() >= deadline {
        self.partial_message_deadline = None;
        self.recv_bytes.clear();
        return Err(TerminationCode::ControlMessageTimeout);
      }

      tokio::select! {
        biased;

        _ = sleep_until(deadline) => {
          info!("Control message timeout reached");
          self.partial_message_deadline = None;
          self.recv_bytes.clear();
          Err(TerminationCode::ControlMessageTimeout)
        }

        res = self.recv.read(&mut self.recv_buf[..]) => {
          self.handle_read_result(res, true)
        }
      }
    } else {
      // No partial message deadline is set, so just wait for any data.
      let res = self.recv.read(&mut self.recv_buf[..]).await;
      self.handle_read_result(res, false)
    }
  }

  /// Handle the result of a stream read operation
  fn handle_read_result(
    &mut self,
    res: Result<Option<usize>, TransportReadError>,
    is_partial_message: bool,
  ) -> Result<(), TerminationCode> {
    match res {
      Ok(Some(n)) => {
        if n > 0 {
          // Successfully read some new data. Append it and loop back to try parsing again.
          self.recv_bytes.put_slice(&self.recv_buf[..n]);
        }
        // If n == 0, reading 0 bytes might indicate a stream state change, but often
        // it's benign. We simply loop back and try parsing/reading again.
        // If the stream *was* closed, the next read attempt should yield Ok(None) or Err.
        Ok(())
      }
      Ok(None) => {
        // A peer that closes the control stream mid-session commits a protocol
        // violation. On a request stream a clean close is instead the ordinary
        // cancellation, and those callers act on the close rather than this code.
        // This handler serves both, so the caller decides how loudly to log it.
        debug!(
          "Stream closed cleanly while waiting for {}",
          if is_partial_message {
            "partial message"
          } else {
            "data"
          }
        );
        Err(TerminationCode::ProtocolViolation)
      }
      Err(e) => {
        match e {
          TransportReadError::NotConnected => {
            info!("Client disconnected while reading control stream");
            // Client has disconnected - this is not an error, return NoError
            // so the caller knows not to try closing the connection
            Err(TerminationCode::NoError)
          }
          TransportReadError::Reset(code) => {
            // Resetting a stream is the peer's choice, not a fault here.
            debug!("Stream reset by the peer with code {:#x}", code);
            Err(TerminationCode::InternalError)
          }
          TransportReadError::Other(_) => {
            if is_partial_message {
              info!("Error reading from stream: {:?}", e);
            } else {
              error!("Error reading from stream: {:?}", e);
            }
            Err(TerminationCode::InternalError)
          }
        }
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::model::common::location::Location;
  use crate::model::common::pair::KeyValuePair;
  use crate::model::common::tuple::{Tuple, TupleField};
  use crate::model::common::varint::BufMutVarIntExt;
  use crate::model::control::constant::{ControlMessageType, GroupOrder};
  use crate::model::control::publish_namespace::PublishNamespace;
  use crate::model::control::request_ok::RequestOk;
  use crate::model::control::setup::Setup;
  use crate::model::control::subscribe::Subscribe;
  use crate::model::control::subscribe_ok::SubscribeOk;
  use crate::model::parameter::authorization_token::AuthorizationToken;
  use crate::model::parameter::location_filter::LocationFilter;
  use crate::model::parameter::message_parameter::MessageParameter;
  use bytes::Bytes;
  use std::error::Error;
  use std::sync::Arc;
  use tokio::sync::Mutex;
  use tokio::time::sleep;
  use wtransport::endpoint::IntoConnectOptions;
  use wtransport::{ClientConfig, Connection, Endpoint, Identity, SendStream};

  struct TestSetup {
    client: Connection,
    server: Connection,
  }

  impl TestSetup {
    async fn new() -> Result<Self, Box<dyn Error>> {
      // Create server identity (self-signed certificate)
      let server_identity = Identity::self_signed(std::iter::once("localhost"))
        .map_err(|e| format!("Failed to create server identity: {e}"))?;

      // Get the certificate hash from the server identity
      let server_cert_hash = server_identity.certificate_chain().as_slice()[0].hash();

      // Create server configuration with the identity
      let server_config = wtransport::ServerConfig::builder()
        .with_bind_address(
          "127.0.0.1:0"
            .parse()
            .map_err(|e| format!("Failed to parse bind address: {e}"))?,
        )
        .with_identity(server_identity)
        .build();

      // Create and start the server endpoint
      let server_endpoint = Endpoint::server(server_config)
        .map_err(|e| format!("Failed to create server endpoint: {e}"))?;
      let server_addr = server_endpoint
        .local_addr()
        .map_err(|e| format!("Failed to get server local address: {e}"))?;

      // Create a channel to get the server connection from the spawned task
      let (tx, rx) = tokio::sync::oneshot::channel();

      // Spawn a task to handle the server connection acceptance
      tokio::spawn(async move {
        let result = async {
          // Accept an incoming connection
          let incoming = server_endpoint.accept().await;

          // Await the session request
          let session_request = incoming
            .await
            .map_err(|e| format!("Failed to await session request: {e}"))
            .unwrap();

          let server = session_request.accept().await.unwrap();
          Ok::<_, Box<dyn Error + Send>>(server)
        }
        .await;

        // Send result back through the channel, log errors if sending fails
        if tx.send(result).is_err() {
          eprintln!("Failed to send server connection result back through the channel");
        }
      });

      // Create client configuration with server's certificate hash for verification
      let client_config = ClientConfig::builder()
        .with_bind_default()
        .with_server_certificate_hashes(vec![server_cert_hash])
        .build();

      let client_endpoint = Endpoint::client(client_config)
        .map_err(|e| format!("Failed to create client endpoint: {e}"))?;

      // Start client connection concurrently while server is accepting
      let client = client_endpoint
        .connect(
          format!("https://{}:{}", server_addr.ip(), server_addr.port())
            .as_str()
            .into_options(),
        )
        .await
        .map_err(|e| format!("Client connection failed: {e}"))?;

      // Wait for the server connection from the spawned task
      let server = rx
        .await
        .map_err(|_| "Server task failed to send connection back")?
        .map_err(|e| format!("Server connection error: {e}"))?;

      Ok(Self { client, server })
    }

    async fn create_control_plane(
      &self,
    ) -> Result<(ControlStreamHandler, SendStream), Box<dyn Error>> {
      let (client_send, client_recv) = match self.client.open_bi().await {
        Ok(stream_fut) => match stream_fut.await {
          Ok((send, recv)) => (send, recv),
          Err(e) => return Err(format!("Failed to await client stream: {e}").into()),
        },
        Err(e) => return Err(format!("Failed to open client stream: {e}").into()),
      };

      let (server_send, _) = self
        .server
        .accept_bi()
        .await
        .map_err(|e| format!("Failed to accept server stream: {e}"))?;

      // Set control stream to max priority
      server_send.set_priority(i32::MAX);

      let plane = ControlStreamHandler::new(
        TransportSendStream::WebTransport(client_send),
        TransportRecvStream::WebTransport(client_recv),
      );
      Ok((plane, server_send))
    }
  }

  fn create_test_publish_namespace() -> PublishNamespace {
    let request_id = 12345;
    let track_namespace = Tuple::from_utf8_path("god/dayyum");
    let parameters = vec![MessageParameter::new_authorization_token(
      AuthorizationToken::new_use_value(0, Bytes::from_static(b"test-token")),
    )];
    PublishNamespace {
      request_id,
      track_namespace,
      parameters,
    }
  }

  fn create_test_announce_ok() -> RequestOk {
    RequestOk::new(vec![])
  }

  fn create_test_subscribe() -> Subscribe {
    let request_id = 128242;
    let track_namespace = Tuple::from_utf8_path("nein/nein/nein");
    let track_name = TupleField::from_utf8("track_42");
    let start_location = Location {
      group: 81,
      object: 81,
    };
    let mut subscribe = Subscribe::new_with_location_filter(
      request_id,
      track_namespace,
      track_name,
      LocationFilter::AbsoluteStartGroupEnd {
        start: start_location,
        end_group: 100,
      },
      vec![
        MessageParameter::new_subscriber_priority(31),
        MessageParameter::new_group_order(GroupOrder::Original),
        MessageParameter::new_forward(true),
      ],
    );
    // Wire encoding canonicalizes parameter order ascending by type (delta-encoding requirement).
    subscribe
      .subscribe_parameters
      .sort_by_key(|p| p.type_value());
    subscribe
  }

  fn create_test_subscribe_ok() -> SubscribeOk {
    use crate::model::parameter::message_parameter::MessageParameter;
    use crate::model::property::track_property::TrackProperty;
    let mut subscribe_ok = SubscribeOk::new(
      999,
      vec![
        MessageParameter::new_expires(16),
        MessageParameter::new_largest_object(Location {
          group: 34,
          object: 0,
        }),
        MessageParameter::new_expires(100),
      ],
      vec![TrackProperty::ObjectDeliveryTimeout { timeout_ms: 5000 }],
    );
    // Wire encoding canonicalizes parameter order ascending by type (delta-encoding requirement).
    subscribe_ok
      .subscribe_parameters
      .sort_by_key(|p| p.type_value());
    subscribe_ok
  }

  fn create_test_client_setup() -> Setup {
    let setup_options = vec![
      KeyValuePair::try_new_varint(0, 10).unwrap(),
      KeyValuePair::try_new_bytes(1, Bytes::from_static(b"Set me up!")).unwrap(),
    ];
    Setup { setup_options }
  }

  fn create_test_server_setup() -> Setup {
    let setup_options = vec![
      KeyValuePair::try_new_varint(0, 10).unwrap(),
      KeyValuePair::try_new_bytes(1, Bytes::from_static(b"Set me up!")).unwrap(),
    ];
    Setup { setup_options }
  }

  #[tokio::test]
  async fn test_connection_setup() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;

    // Test that we can create a bidirectional stream
    let (client_send, _) = setup
      .client
      .open_bi()
      .await?
      .await
      .map_err(|e| format!("Failed to open bidirectional stream: {e}"))?;

    let mut client_send = client_send;
    let (_, mut server_recv) = setup
      .server
      .accept_bi()
      .await
      .map_err(|e| format!("Failed to accept bidirectional stream: {e}"))?;

    // Test basic data transfer
    client_send.write_all(&[1, 2, 3, 4]).await?;
    let mut buf = [0; 4];
    server_recv.read_exact(&mut buf).await?;

    assert_eq!(buf, [1, 2, 3, 4]);

    Ok(())
  }

  /// A peer that has sent its FIN cancels the request with STOP_SENDING: `next_message`
  /// reports the FIN, and `stopped` the cancel with the peer's code.
  #[tokio::test]
  async fn a_fin_then_stop_sending_reads_as_fin_then_stopped() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;
    let (mut client_send, client_recv) = setup.client.open_bi().await?.await?;
    // The peer only sees the stream once something is sent on it.
    client_send.write_all(&[0]).await?;
    let (mut server_send, server_recv) = setup.server.accept_bi().await?;
    let mut requester = ControlStreamHandler::new(
      TransportSendStream::WebTransport(client_send),
      TransportRecvStream::WebTransport(client_recv),
    );

    server_send.finish().await?;
    assert_eq!(
      requester.next_message().await,
      Err(TerminationCode::ProtocolViolation)
    );
    assert!(!requester.received_malformed_message());

    server_recv.stop(wtransport::VarInt::from_u32(0x5));
    assert_eq!(requester.stopped().await, Some(0x5));
    Ok(())
  }

  /// The control plane is a pair of uni streams, each beginning with SETUP.
  /// Drive the full client<->server handshake and assert both sides read SETUP
  /// as the first message.
  #[tokio::test]
  async fn test_setup_handshake_over_two_uni_streams() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;

    // Client opens its control send stream and writes CLIENT_SETUP first.
    let mut client_send = setup.client.open_uni().await?.await?;
    let client_setup = create_test_client_setup();
    client_send.write_all(&client_setup.serialize()?).await?;

    // Server accepts the client's control stream and opens its own, SETUP first.
    let server_recv = setup.server.accept_uni().await?;
    let mut server_send = setup.server.open_uni().await?.await?;
    let server_setup = create_test_server_setup();
    server_send.write_all(&server_setup.serialize()?).await?;

    let client_recv = setup.client.accept_uni().await?;

    let mut server_plane = ControlStreamHandler::new(
      TransportSendStream::WebTransport(server_send),
      TransportRecvStream::WebTransport(server_recv),
    );
    let mut client_plane = ControlStreamHandler::new(
      TransportSendStream::WebTransport(client_send),
      TransportRecvStream::WebTransport(client_recv),
    );

    // Each direction's first message is SETUP.
    assert_eq!(server_plane.read_setup().await.unwrap(), client_setup);
    assert_eq!(client_plane.read_setup().await.unwrap(), server_setup);

    Ok(())
  }

  /// A control stream whose first message is not SETUP is a PROTOCOL_VIOLATION.
  #[tokio::test]
  async fn test_first_message_not_setup_is_protocol_violation() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;
    let (mut plane, mut server_send) = setup.create_control_plane().await?;

    // Send a non-SETUP message as the first message on the control stream.
    let announce = ControlMessage::PublishNamespace(Box::new(create_test_publish_namespace()));
    server_send.write_all(&announce.serialize()?).await?;

    match plane.read_setup().await {
      Err(TerminationCode::ProtocolViolation) => Ok(()),
      other => panic!("Expected ProtocolViolation, got {other:?}"),
    }
  }

  #[tokio::test]
  async fn test_message_timeout() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;
    let (mut plane, mut server_send) = setup.create_control_plane().await?;
    let mut bytes = BytesMut::new();
    bytes.put_vi(ControlMessageType::PublishNamespace)?;
    let bytes = bytes.freeze();
    // Send only the message type to cause a partial message
    server_send.write_all(&bytes).await?; // ANNOUNCE_CANCEL type

    // Should timeout after receiving partial message
    match plane.next_message().await {
      Err(TerminationCode::ControlMessageTimeout) => Ok(()),
      other => panic!("Expected timeout, got {other:?}"),
    }
  }

  #[tokio::test]
  async fn test_successful_message() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;
    let (mut plane, mut server_send) = setup.create_control_plane().await?;

    // Create and send a valid message using helper
    let announce = Box::new(create_test_publish_namespace());
    let msg = announce.clone(); // Clone announce for assertion

    let bytes = msg.serialize().unwrap();
    server_send.write_all(&bytes).await?;

    let received = plane.next_message().await.unwrap();

    // Assert based on the original created struct, not the enum variant
    match received {
      ControlMessage::PublishNamespace(rec_announce) => assert_eq!(rec_announce, announce),
      _ => panic!("Received incorrect message type"),
    }

    Ok(())
  }

  #[tokio::test]
  async fn test_partial_message_completion() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;
    let (mut plane, mut server_send) = setup.create_control_plane().await?;

    // Create a valid message using helper
    let announce = Box::new(create_test_publish_namespace());
    let msg = ControlMessage::PublishNamespace(announce.clone()); // Clone for assertion
    let bytes = msg.serialize().unwrap();

    // Send first half
    let half = bytes.len() / 2;
    server_send.write_all(&bytes[..half]).await?;

    // Send second half after a small delay
    let remaining_bytes = bytes[half..].to_vec();
    tokio::spawn(async move {
      sleep(Duration::from_millis(100)).await;
      server_send.write_all(&remaining_bytes).await.unwrap();
    });

    // Should successfully receive the complete message
    let received = plane.next_message().await.unwrap();
    match received {
      ControlMessage::PublishNamespace(rec) => assert_eq!(rec, announce),
      _ => panic!("Received incorrect message type"),
    }

    Ok(())
  }

  /// A PUBLISH_DONE written and immediately followed by the stream FIN (so the
  /// payload and the FIN arrive together) must still be delivered by
  /// `next_message()` before the FIN is reported on the following call. This is
  /// what lets the relay forward an upstream's final PUBLISH_DONE instead of
  /// losing it to the coalesced close.
  #[tokio::test]
  async fn test_publish_done_coalesced_with_fin_is_delivered() -> Result<(), Box<dyn Error>> {
    use crate::model::common::reason_phrase::ReasonPhrase;
    use crate::model::control::constant::PublishDoneStatusCode;
    use crate::model::control::publish_done::PublishDone;

    let setup = TestSetup::new().await?;
    let (mut plane, mut server_send) = setup.create_control_plane().await?;

    let done = PublishDone::new(
      PublishDoneStatusCode::TrackEnded,
      3,
      ReasonPhrase::try_new("bye".to_string()).unwrap(),
    );
    let msg = ControlMessage::PublishDone(Box::new(done.clone()));

    // Write the message, then FIN so the payload and the FIN are coalesced.
    server_send.write_all(&msg.serialize()?).await?;
    server_send.finish().await?;

    match plane.next_message().await {
      Ok(ControlMessage::PublishDone(rec)) => assert_eq!(*rec, done),
      other => panic!("Expected PublishDone, got {other:?}"),
    }

    // The FIN is only observed as an error on the following call.
    match plane.next_message().await {
      Err(_) => assert!(!plane.received_malformed_message()),
      Ok(m) => panic!("Expected error after FIN, got {m:?}"),
    }
    Ok(())
  }

  #[tokio::test]
  async fn test_unparsable_message_is_reported_as_malformed() -> Result<(), Box<dyn Error>> {
    use crate::model::control::request_update::RequestUpdate;

    let setup = TestSetup::new().await?;
    let (mut plane, mut server_send) = setup.create_control_plane().await?;

    // A REQUEST_UPDATE with no parameters ends in its count, 0. Swap that for one
    // parameter of type 0x3C, which no draft defines, and fix the 16-bit length.
    let mut bytes = ControlMessage::RequestUpdate(Box::new(RequestUpdate::new(1, vec![])))
      .serialize()?
      .to_vec();
    assert_eq!(bytes.pop(), Some(0));
    bytes.extend_from_slice(&[1, 0x3C, 1]);
    let length = (bytes.len() - 3) as u16;
    bytes[1..3].copy_from_slice(&length.to_be_bytes());
    server_send.write_all(&bytes).await?;

    match plane.next_message().await {
      Err(TerminationCode::ProtocolViolation) => assert!(plane.received_malformed_message()),
      other => panic!("Expected ProtocolViolation, got {other:?}"),
    }
    Ok(())
  }

  #[tokio::test]
  async fn test_multiple_messages() -> Result<(), Box<dyn Error>> {
    let setup = TestSetup::new().await?;
    let (mut plane, server_send) = setup.create_control_plane().await?;
    // Use Arc<Mutex<>> for SendStream to share it with the spawned task
    let server_send = Arc::new(Mutex::new(server_send));

    // Create messages using helpers
    let announce1 = Box::new(create_test_publish_namespace());
    let announce_ok1 = Box::new(create_test_announce_ok());
    let subscribe1 = Box::new(create_test_subscribe());
    let subscribe_ok1 = Box::new(create_test_subscribe_ok());
    let client_setup = Box::new(create_test_client_setup());
    let server_setup = Box::new(create_test_server_setup());

    let messages_to_send = vec![
      ControlMessage::Setup(client_setup),
      ControlMessage::Setup(server_setup),
      ControlMessage::PublishNamespace(announce1),
      ControlMessage::RequestOk(announce_ok1),
      ControlMessage::Subscribe(subscribe1),
      ControlMessage::SubscribeOk(subscribe_ok1),
    ];

    // Clone messages for sending task
    let messages_clone = messages_to_send.clone();
    let server_send_clone = Arc::clone(&server_send);

    // Spawn a task to send messages from the server side
    tokio::spawn(async move {
      let mut sender = server_send_clone.lock().await;
      for msg in messages_clone {
        let bytes = msg.serialize().unwrap();
        if sender.write_all(&bytes).await.is_err() {
          eprintln!("Error sending message in test task");
          return; // Stop sending if there's an error
        }
        // Small delay to simulate real-world conditions and prevent clumping
        sleep(Duration::from_millis(10)).await;
      }
      // Optionally close the stream or just drop the sender
      // sender.finish().await.ok();
    });

    // Receive messages on the client side and verify
    for expected_msg in messages_to_send {
      let received_msg = plane.next_message().await.unwrap();
      assert_eq!(
        received_msg, expected_msg,
        "Mismatch between sent and received message.\nExpected: {expected_msg:?}\nReceived: {received_msg:?}"
      );
    }

    Ok(())
  }
}
