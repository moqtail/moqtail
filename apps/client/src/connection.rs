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

use crate::cli::Transport;
use anyhow::Result;
use moqtail::model::control::constant::SUPPORTED_VERSIONS;
use moqtail::model::control::control_message::{ControlMessage, ControlMessageTrait};
use moqtail::model::control::goaway::GoAway;
use moqtail::model::error::TerminationCode;
use moqtail::model::{
  control::setup::{Setup, SetupSender},
  parameter::setup_option::SetupOption,
};
use moqtail::transport::connection::TransportConnection;
use moqtail::transport::control_stream_handler::ControlStreamHandler;
use moqtail::transport::qlog;
use moqtail::transport::qmux::tokio_tungstenite::tungstenite::client::IntoClientRequest;
use moqtail::transport::qmux::tokio_tungstenite::tungstenite::http::HeaderValue;
use moqtail::transport::qmux::{
  QmuxConfig, QmuxSession, Role, tokio_tungstenite, websocket_config,
};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tracing::{Instrument, debug, error, info, warn};
use wtransport::endpoint::ConnectOptions;
use wtransport::quinn;
use wtransport::quinn::TransportConfig;
use wtransport::quinn::congestion::BbrConfig;
use wtransport::{ClientConfig, Endpoint, tls};

const CLIENT_SUPPORTED_VERSIONS: &str = "moqt-22";
/// The QMux version this client speaks, as moq-dev puts it in front of the MoQ version.
const QMUX_PREFIX: &str = "qmux-02.";

pub struct MoqConnection {
  pub connection: Arc<TransportConnection>,
  /// How many filter ranges the server allows in one request: its
  /// MAX_FILTER_RANGES, or 0 when it sent none, which allows no Range Filter.
  pub peer_max_filter_ranges: u64,
}

impl MoqConnection {
  /// Connects and runs SETUP. The receiver yields the first GOAWAY the server
  /// sends on the control stream.
  pub async fn establish(
    server: &str,
    no_cert_validation: bool,
    transport: Transport,
  ) -> Result<(Self, oneshot::Receiver<GoAway>)> {
    let mut setup_options = Vec::new();

    // moqt:// is the single input scheme; the transport is chosen separately.
    let url = MoqtUrl::parse(server)?;
    if let Some(fragment) = &url.fragment {
      // The fragment is processed locally and never sent to the server.
      info!(
        "moqt:// fragment (local-only): {}:{}",
        fragment.kind, fragment.value
      );
    }

    let connection = match transport {
      Transport::Quic => {
        // Native QUIC has no HTTP CONNECT to carry the authority/path, so
        // CLIENT_SETUP carries them instead. Sending AUTHORITY over WebTransport
        // is a protocol violation, so this only happens on the QUIC path.
        setup_options.push(
          SetupOption::new_authority(url.authority.clone())
            .try_into()
            .unwrap(),
        );
        setup_options.push(
          SetupOption::new_path(url.path_and_query())
            .try_into()
            .unwrap(),
        );
        Self::connect_quic(&url.authority, no_cert_validation).await?
      }
      Transport::WebTransport => {
        // WebTransport derives an https:// URI from the moqt:// URL; the CONNECT
        // request carries the authority/path, so no AUTHORITY/PATH setup options.
        Self::connect_webtransport(&url.to_https(), no_cert_validation).await?
      }
      Transport::WebSocket => {
        // Like WebTransport, the HTTP upgrade carries the authority and path.
        Self::connect_websocket(&url, no_cert_validation).await?
      }
    };

    info!("Connected! Connection ID: {}", connection.stable_id());
    let connection = Arc::new(connection);

    // The control plane is a pair of unidirectional streams. Open our send half
    // and write CLIENT_SETUP first so it goes out without waiting on the
    // server's stream, then accept the server's half.
    info!("Opening control stream and sending SETUP...");
    let mut send_stream = connection.open_uni().await?;
    let client_setup = Setup::new(setup_options);
    let setup_bytes = client_setup
      .serialize()
      .map_err(|e| anyhow::anyhow!("Failed to serialize CLIENT_SETUP: {e:?}"))?;
    send_stream
      .write_all(&setup_bytes)
      .await
      .map_err(|e| anyhow::anyhow!("Failed to send CLIENT_SETUP: {e:?}"))?;
    if qlog::enabled() {
      let msg = ControlMessage::Setup(Box::new(client_setup));
      qlog::control_message(0, send_stream.id(), true, &msg, &setup_bytes);
    }

    info!("Waiting for server control stream...");
    let recv_stream = connection.accept_uni().await?;
    let mut control_stream = ControlStreamHandler::new(send_stream, recv_stream);

    // Receive the server's SETUP, which must be the first message. If the server
    // does not support the requested version, the connection is terminated with
    // VersionNegotiationFailed rather than a SETUP arriving.
    info!("Waiting for SETUP...");
    let server_setup = match control_stream.read_setup().await {
      Ok(m) => {
        // AUTHORITY and PATH are client-only; a server sending either closes the
        // session.
        if let Err(code) = m.validate_incoming(SetupSender::Server, connection.kind()) {
          error!("Server sent a client-only setup option: {:?}", code);
          anyhow::bail!("Server sent a client-only setup option: {:?}", code);
        }
        info!("SETUP received: {:?}", m);
        m
      }
      Err(TerminationCode::VersionNegotiationFailed) => {
        anyhow::bail!(
          "Version negotiation failed: server does not support versions: {}",
          SUPPORTED_VERSIONS
        );
      }
      Err(TerminationCode::ProtocolViolation) => {
        anyhow::bail!("Server control stream did not begin with SETUP");
      }
      Err(e) => {
        error!("Failed to receive SETUP: {:?}", e);
        anyhow::bail!("Failed to receive SETUP: {:?}", e);
      }
    };

    let peer_max_filter_ranges = server_setup
      .setup_options
      .iter()
      .find_map(|kvp| match SetupOption::deserialize(kvp) {
        Ok(SetupOption::MaxFilterRanges { value }) => Some(value),
        _ => None,
      })
      .unwrap_or(0);
    info!("Server allows {peer_max_filter_ranges} filter ranges per request");

    let (goaway_tx, goaway_rx) = oneshot::channel();
    tokio::spawn(watch_control_stream(control_stream, goaway_tx).in_current_span());

    Ok((
      MoqConnection {
        connection,
        peer_max_filter_ranges,
      },
      goaway_rx,
    ))
  }

  /// Connects over WebTransport (HTTP/3). ALPN here is just `h3` (the default from
  /// `build_default_tls_config`) -- MOQT version negotiation happens via the
  /// `wt-available-protocols` header, not ALPN.
  async fn connect_webtransport(
    server: &str,
    no_cert_validation: bool,
  ) -> Result<TransportConnection> {
    let c = ClientConfig::builder().with_bind_default();

    let tls_config = if no_cert_validation {
      tls::client::build_default_tls_config(
        Arc::new(tls::rustls::RootCertStore::empty()),
        Some(Arc::new(tls::client::NoServerVerification::new())),
      )
    } else {
      tls::client::build_default_tls_config(Arc::new(tls::build_native_cert_store()), None)
    };

    info!("alpn protocols: {:?}", tls_config.alpn_protocols);

    let mut transport_config = TransportConfig::default();
    transport_config.congestion_controller_factory(Arc::new(BbrConfig::default()));

    let config = c
      .with_custom_tls_and_transport(tls_config, transport_config)
      .keep_alive_interval(Some(Duration::from_secs(3)))
      .max_idle_timeout(Some(Duration::from_secs(7)))
      .unwrap()
      .build();

    info!("Connecting via WebTransport to {}", server);
    let endpoint = Endpoint::client(config)?;
    // strings should be surrounded by quotes
    let wt_available_protocols: Vec<String> = CLIENT_SUPPORTED_VERSIONS
      .split(",")
      .map(|s| format!("\"{}\"", s))
      .collect();
    let wt_available_protocols_str = wt_available_protocols.join(", ");
    let options = ConnectOptions::builder(server)
      .add_header("wt-available-protocols", wt_available_protocols_str)
      .build();

    let connection = endpoint.connect(options).await?;
    Ok(TransportConnection::WebTransport(connection))
  }

  /// Connects over a WebSocket (`wss://authority[/path]`) and runs QMux on it. The
  /// subprotocol names the MoQ version, in moq-dev's `qmux-02.moqt-22` form first and
  /// bare second, so either kind of relay accepts it.
  async fn connect_websocket(
    url: &MoqtUrl,
    no_cert_validation: bool,
  ) -> Result<TransportConnection> {
    let (host, port) = split_authority(&url.authority)?;
    let remote = resolve_host_port(host, port).await?;
    info!("Connecting via WebSocket to {}:{}", host, port);
    let tcp = tokio::net::TcpStream::connect(remote).await?;
    tcp.set_nodelay(true)?;

    let mut tls_config = if no_cert_validation {
      tls::client::build_default_tls_config(
        Arc::new(tls::rustls::RootCertStore::empty()),
        Some(Arc::new(tls::client::NoServerVerification::new())),
      )
    } else {
      tls::client::build_default_tls_config(Arc::new(tls::build_native_cert_store()), None)
    };
    tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let server_name = tls::rustls::pki_types::ServerName::try_from(host.to_string())?;
    let tls = tokio_rustls::TlsConnector::from(Arc::new(tls_config))
      .connect(server_name, tcp)
      .await?;

    let subprotocols: Vec<String> = CLIENT_SUPPORTED_VERSIONS
      .split(',')
      .map(str::trim)
      .flat_map(|v| [format!("{QMUX_PREFIX}{v}"), v.to_string()])
      .collect();
    let mut request =
      format!("wss://{}{}", url.authority, url.path_and_query()).into_client_request()?;
    request.headers_mut().insert(
      "sec-websocket-protocol",
      HeaderValue::from_str(&subprotocols.join(", "))?,
    );
    let (ws, response) =
      tokio_tungstenite::client_async_with_config(request, tls, Some(websocket_config())).await?;
    info!(
      "WebSocket subprotocol: {:?}",
      response.headers().get("sec-websocket-protocol")
    );
    let session = QmuxSession::new(ws, Role::Client, remote, QmuxConfig::default()).await?;
    Ok(TransportConnection::WebSocket(session))
  }

  /// Connects over raw QUIC (`moqt://authority[/path]`). ALPN here is
  /// the MOQT version string itself (no `h3`) -- that's what the relay's ALPN demux
  /// uses to route the connection to the raw-QUIC path instead of WebTransport.
  async fn connect_quic(authority: &str, no_cert_validation: bool) -> Result<TransportConnection> {
    let (host, port) = split_authority(authority)?;

    let mut tls_config = if no_cert_validation {
      tls::client::build_default_tls_config(
        Arc::new(tls::rustls::RootCertStore::empty()),
        Some(Arc::new(tls::client::NoServerVerification::new())),
      )
    } else {
      tls::client::build_default_tls_config(Arc::new(tls::build_native_cert_store()), None)
    };
    tls_config.alpn_protocols = CLIENT_SUPPORTED_VERSIONS
      .replace(" ", "")
      .split(",")
      .map(|version| version.as_bytes().to_vec())
      .collect();

    info!("alpn protocols: {:?}", tls_config.alpn_protocols);

    let quic_crypto_config = quinn::crypto::rustls::QuicClientConfig::try_from(tls_config)?;

    let mut transport_config = TransportConfig::default();
    transport_config.congestion_controller_factory(Arc::new(BbrConfig::default()));
    transport_config.keep_alive_interval(Some(Duration::from_secs(3)));
    transport_config.max_idle_timeout(Some(Duration::from_secs(7).try_into()?));

    let mut client_config = quinn::ClientConfig::new(Arc::new(quic_crypto_config));
    client_config.transport_config(Arc::new(transport_config));

    let bind_addr: SocketAddr = if host.parse::<std::net::Ipv6Addr>().is_ok() {
      "[::]:0".parse()?
    } else {
      "0.0.0.0:0".parse()?
    };
    let endpoint = quinn::Endpoint::client(bind_addr)?;

    info!("Connecting via raw QUIC to {}:{}", host, port);
    let remote_addr = resolve_host_port(host, port).await?;
    let connection = endpoint
      .connect_with(client_config, remote_addr, host)?
      .await?;
    Ok(TransportConnection::Quic(connection))
  }
}

/// Reads the server's control stream for the rest of the session and forwards the
/// first GOAWAY. Holding the stream keeps it open: closing it mid-session is a
/// protocol violation. Requests use their own bidi streams, so nothing else
/// arrives here that the client acts on.
async fn watch_control_stream(
  mut control_stream: ControlStreamHandler,
  goaway_tx: oneshot::Sender<GoAway>,
) {
  let mut goaway_tx = Some(goaway_tx);
  loop {
    match control_stream.next_message().await {
      Ok(ControlMessage::Goaway(goaway)) => {
        warn!(
          "GOAWAY received: new session URI {:?}, timeout {} ms",
          goaway.new_session_uri, goaway.timeout
        );
        if let Some(tx) = goaway_tx.take() {
          let _ = tx.send(*goaway);
        }
      }
      Ok(msg) => debug!("Ignoring control message: {:?}", msg),
      Err(e) => {
        debug!("Control stream ended: {:?}", e);
        return;
      }
    }
  }
}

/// `host[:port]`, port 443 when absent.
fn split_authority(authority: &str) -> Result<(&str, u16)> {
  Ok(match authority.rsplit_once(':') {
    Some((host, port)) => (
      host,
      port
        .parse::<u16>()
        .map_err(|_| anyhow::anyhow!("invalid port in moqt:// authority: {}", authority))?,
    ),
    None => (authority, 443u16),
  })
}

async fn resolve_host_port(host: &str, port: u16) -> Result<SocketAddr> {
  if let Ok(ip) = host.parse::<IpAddr>() {
    return Ok(SocketAddr::new(ip, port));
  }
  tokio::net::lookup_host((host, port))
    .await?
    .next()
    .ok_or_else(|| anyhow::anyhow!("DNS resolution failed for host: {}", host))
}

/// A local-only fragment, `#<type>:<value>`. Not transmitted to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MoqtFragment {
  kind: String,
  value: String,
}

/// A parsed `moqt://authority/path[?query][#fragment]` URI.
///
/// `moqt-URI = "moqt" "://" authority path-abempty [ "?" query ]`, with an
/// optional local-only fragment. `authority` is `host[:port]`; `path` keeps its
/// leading `/` (empty when absent); `query` excludes the `?`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MoqtUrl {
  authority: String,
  path: String,
  query: Option<String>,
  fragment: Option<MoqtFragment>,
}

impl MoqtUrl {
  fn parse(input: &str) -> Result<Self> {
    // URI schemes are case-insensitive (RFC 3986 §3.1, MSF 11.1).
    let rest = input
      .get(..7)
      .filter(|scheme| scheme.eq_ignore_ascii_case("moqt://"))
      .map(|_| &input[7..])
      .ok_or_else(|| anyhow::anyhow!("server URL must use the moqt:// scheme: {input}"))?;

    // The fragment is split off first; it never reaches authority/path/query.
    let (rest, fragment) = match rest.split_once('#') {
      Some((before, frag)) => (before, Some(parse_fragment(frag)?)),
      None => (rest, None),
    };

    // Then the query, then the path, leaving the authority.
    let (rest, query) = match rest.split_once('?') {
      Some((before, q)) => (before, Some(q.to_string())),
      None => (rest, None),
    };

    let (authority, path) = match rest.find('/') {
      Some(idx) => (&rest[..idx], rest[idx..].to_string()),
      None => (rest, String::new()),
    };

    if authority.is_empty() {
      anyhow::bail!("moqt:// URL has an empty authority: {input}");
    }

    Ok(Self {
      authority: authority.to_string(),
      path,
      query,
      fragment,
    })
  }

  /// The `path[?query]` string carried in the PATH setup option on native QUIC.
  fn path_and_query(&self) -> String {
    match &self.query {
      Some(q) => format!("{}?{}", self.path, q),
      None => self.path.clone(),
    }
  }

  /// The equivalent `https://` URL for WebTransport, dropping the local fragment.
  fn to_https(&self) -> String {
    format!("https://{}{}", self.authority, self.path_and_query())
  }
}

/// Parses a fragment `<type>:<value>`. The type identifier must be ASCII
/// lowercase letters, digits, and hyphens; the value is opaque here.
fn parse_fragment(fragment: &str) -> Result<MoqtFragment> {
  let (kind, value) = fragment
    .split_once(':')
    .ok_or_else(|| anyhow::anyhow!("moqt:// fragment must be <type>:<value>, got #{fragment}"))?;
  if kind.is_empty()
    || !kind
      .bytes()
      .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
  {
    anyhow::bail!("moqt:// fragment type must be [a-z0-9-]+, got #{fragment}");
  }
  Ok(MoqtFragment {
    kind: kind.to_string(),
    value: value.to_string(),
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn parses_authority_only() {
    let url = MoqtUrl::parse("moqt://host:4433").unwrap();
    assert_eq!(url.authority, "host:4433");
    assert_eq!(url.path, "");
    assert_eq!(url.query, None);
    assert_eq!(url.fragment, None);
    assert_eq!(url.to_https(), "https://host:4433");
    assert_eq!(url.path_and_query(), "");
  }

  #[test]
  fn parses_path_and_query() {
    let url = MoqtUrl::parse("moqt://host:4433/moq-relay?a=1").unwrap();
    assert_eq!(url.authority, "host:4433");
    assert_eq!(url.path, "/moq-relay");
    assert_eq!(url.query.as_deref(), Some("a=1"));
    assert_eq!(url.path_and_query(), "/moq-relay?a=1");
    assert_eq!(url.to_https(), "https://host:4433/moq-relay?a=1");
  }

  #[test]
  fn fragment_is_parsed_and_stripped_from_https_and_path() {
    let url = MoqtUrl::parse("moqt://host/app?q=1#msf:abc").unwrap();
    assert_eq!(
      url.fragment,
      Some(MoqtFragment {
        kind: "msf".to_string(),
        value: "abc".to_string(),
      })
    );
    // The fragment never appears in the transmitted URL or path.
    assert_eq!(url.to_https(), "https://host/app?q=1");
    assert_eq!(url.path_and_query(), "/app?q=1");
  }

  #[test]
  fn fragment_value_may_contain_colons() {
    let url = MoqtUrl::parse("moqt://host#loc:a:b:c").unwrap();
    let f = url.fragment.unwrap();
    assert_eq!(f.kind, "loc");
    assert_eq!(f.value, "a:b:c");
  }

  #[test]
  fn scheme_is_case_insensitive() {
    assert_eq!(MoqtUrl::parse("MOQT://host/a").unwrap().path, "/a");
    assert_eq!(MoqtUrl::parse("Moqt://host").unwrap().authority, "host");
  }

  #[test]
  fn rejects_non_moqt_scheme() {
    assert!(MoqtUrl::parse("https://host:4433").is_err());
  }

  #[test]
  fn rejects_empty_authority() {
    assert!(MoqtUrl::parse("moqt:///path").is_err());
  }

  #[test]
  fn rejects_malformed_fragments() {
    // No colon.
    assert!(MoqtUrl::parse("moqt://host#nocolon").is_err());
    // Empty type.
    assert!(MoqtUrl::parse("moqt://host#:value").is_err());
    // Invalid type characters (uppercase).
    assert!(MoqtUrl::parse("moqt://host#MSF:abc").is_err());
  }
}
