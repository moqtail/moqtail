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

use super::client::MOQTClient;
use moqtail::model::data::full_track_name::FullTrackName;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::{RwLock, watch};
use tracing::{info, trace};

#[derive(Clone)]
pub(crate) struct ClientManager {
  pub clients: Arc<RwLock<BTreeMap<usize, Arc<MOQTClient>>>>,
  /// Only the clients that published a Track or announced a namespace, so that finding a
  /// publisher does not mean checking every subscriber. When both locks are needed, take
  /// `clients` first to avoid a deadlock.
  publishers: Arc<RwLock<BTreeMap<usize, Arc<MOQTClient>>>>,
  /// Bumped when a publisher registers, waking SUBSCRIBEs waiting for one.
  registrations: Arc<watch::Sender<u64>>,
}

impl ClientManager {
  pub(crate) fn new() -> Self {
    ClientManager {
      clients: Arc::new(RwLock::new(BTreeMap::new())),
      publishers: Arc::new(RwLock::new(BTreeMap::new())),
      registrations: Arc::new(watch::channel(0).0),
    }
  }

  /// Call after a client publishes a Track or announces a namespace.
  pub(crate) async fn add_publisher(&self, client: &Arc<MOQTClient>) {
    {
      // A client that already disconnected is not added: nothing would remove it.
      let clients = self.clients.read().await;
      if clients.contains_key(&client.connection_id) {
        let mut publishers = self.publishers.write().await;
        publishers.insert(client.connection_id, client.clone());
      }
    }
    self.registrations.send_modify(|n| *n = n.wrapping_add(1));
  }

  /// The Track's publishers, waiting up to `timeout` for one to appear. Empty on timeout.
  pub(crate) async fn wait_for_publishers(
    &self,
    full_track_name: &FullTrackName,
    timeout: Duration,
  ) -> Vec<Arc<MOQTClient>> {
    // Subscribe before looking, so a registration in between is not missed.
    let mut changes = self.registrations.subscribe();
    let now = tokio::time::Instant::now();
    let deadline = now
      .checked_add(timeout)
      .unwrap_or(now + Duration::from_secs(86400));
    loop {
      let publishers = self.get_publishers_for_track(full_track_name).await;
      if !publishers.is_empty() {
        return publishers;
      }
      match tokio::time::timeout_at(deadline, changes.changed()).await {
        Ok(Ok(())) => continue,
        // Timed out, or the manager is gone.
        _ => return Vec::new(),
      }
    }
  }

  pub(crate) async fn add(&self, client: Arc<MOQTClient>) {
    let connection_id = client.connection_id;
    let transport_kind = client.transport_kind;
    let mut clients = self.clients.write().await;
    clients.insert(connection_id, client);
    info!(
      "Added client connection_id: {} transport: {}",
      connection_id, transport_kind
    );
  }

  pub(crate) async fn remove(&self, connection_id: usize) -> Option<Arc<MOQTClient>> {
    let mut clients = self.clients.write().await;
    self.publishers.write().await.remove(&connection_id);
    clients.remove(&connection_id)
  }

  pub(crate) async fn get(&self, connection_id: usize) -> Option<Arc<MOQTClient>> {
    let clients = self.clients.read().await;
    clients.get(&connection_id).cloned()
  }

  /// A copy, so that no lock is held while the publishers' own locks are waited for.
  async fn publishers(&self) -> Vec<Arc<MOQTClient>> {
    self.publishers.read().await.values().cloned().collect()
  }

  /// Every publisher a request for this Track must reach: those already publishing the
  /// exact Track, and those that announced a namespace the Track falls under. Both are
  /// matches, so this is their union rather than a preference between them, and a
  /// publisher matching in both ways is returned once.
  pub(crate) async fn get_publishers_for_track(
    &self,
    full_track_name: &FullTrackName,
  ) -> Vec<Arc<MOQTClient>> {
    let mut matched = Vec::new();

    for client in self.publishers().await {
      trace!("checking client: {:?}", client.connection_id);

      if client.is_track_malformed(full_track_name).await {
        continue;
      }

      let publishes_track = client
        .published_tracks
        .read()
        .await
        .values()
        .any(|n| n == full_track_name);

      let announced_namespace = !publishes_track && {
        let announced = client.announced_track_namespaces.read().await;
        trace!(
          "client announced track namespaces: {:?} track namespace: {:?}",
          announced, full_track_name.namespace
        );
        // Equal to, or a prefix of, the Track's namespace.
        announced
          .iter()
          .any(|ns| full_track_name.namespace.starts_with(ns))
      };

      if publishes_track || announced_namespace {
        matched.push(client);
      }
    }
    matched
  }

  /// Diagnostic snapshot of every publisher's announced namespaces and published
  /// track names. Used to log what the relay had registered at the moment a
  /// SUBSCRIBE lookup missed, so the sent name/namespace can be compared against
  /// what actually exists.
  pub(crate) async fn dump_registrations(&self) -> String {
    let mut out = String::new();
    for client in self.publishers().await {
      let connection_id = client.connection_id;
      let announced = client.announced_track_namespaces.read().await;
      let published = client.published_tracks.read().await;
      out.push_str(&format!(
        "\n  client {connection_id}: announced_namespaces={:?} published_tracks={:?}",
        announced.iter().collect::<Vec<_>>(),
        published.values().collect::<Vec<_>>(),
      ));
    }
    if out.is_empty() {
      out.push_str(" <no publishers>");
    }
    out
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::server::config::AppConfig;
  use moqtail::model::{
    common::tuple::{Tuple, TupleField},
    control::setup::Setup,
  };
  use moqtail::transport::connection::TransportConnection;
  use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};

  /// A loopback connection; the endpoints are returned to keep it open.
  async fn connection() -> (Arc<TransportConnection>, impl Sized) {
    let identity = Identity::self_signed(["localhost"]).unwrap();
    let server = Endpoint::server(
      ServerConfig::builder()
        .with_bind_address("127.0.0.1:0".parse().unwrap())
        .with_identity(identity)
        .build(),
    )
    .unwrap();
    let url = format!("https://127.0.0.1:{}", server.local_addr().unwrap().port());
    let client = Endpoint::client(
      ClientConfig::builder()
        .with_bind_default()
        .with_no_cert_validation()
        .build(),
    )
    .unwrap();
    let (accepted, connected) = tokio::join!(
      async { server.accept().await.await.unwrap().accept().await.unwrap() },
      client.connect(url),
    );
    let connection = Arc::new(TransportConnection::WebTransport(accepted));
    (connection, (server, client, connected.unwrap()))
  }

  fn client(id: usize, connection: &Arc<TransportConnection>) -> Arc<MOQTClient> {
    let config = Box::leak(Box::new(AppConfig::default()));
    let setup = Arc::new(Setup::new(vec![]));
    Arc::new(MOQTClient::new(
      id,
      connection.clone(),
      setup,
      config,
      false,
    ))
  }

  fn track() -> FullTrackName {
    FullTrackName {
      namespace: Tuple::from_utf8_path("live"),
      name: TupleField::from_utf8("video"),
    }
  }

  async fn found(manager: &ClientManager) -> Vec<usize> {
    let publishers = manager.get_publishers_for_track(&track()).await;
    publishers.iter().map(|c| c.connection_id).collect()
  }

  #[tokio::test]
  async fn finds_publishers_until_they_disconnect() {
    let (connection, _open) = connection().await;
    let manager = ClientManager::new();
    let (announcer, publisher) = (client(1, &connection), client(2, &connection));
    for c in [&announcer, &publisher, &client(3, &connection)] {
      manager.add(c.clone()).await;
    }
    assert!(found(&manager).await.is_empty());

    announcer
      .add_announced_track_namespace(track().namespace)
      .await;
    manager.add_publisher(&announcer).await;
    publisher.add_published_track(0, track()).await;
    manager.add_publisher(&publisher).await;
    assert_eq!(found(&manager).await, [1, 2]);

    manager.remove(1).await;
    assert_eq!(found(&manager).await, [2]);

    // A publish still being handled when its client disconnects.
    manager.add_publisher(&announcer).await;
    assert_eq!(found(&manager).await, [2]);
  }

  #[tokio::test]
  async fn a_lookup_waiting_on_a_publisher_does_not_hold_up_new_clients() {
    let (connection, _open) = connection().await;
    let manager = ClientManager::new();
    let publisher = client(1, &connection);
    manager.add(publisher.clone()).await;
    publisher.add_published_track(0, track()).await;
    manager.add_publisher(&publisher).await;

    let busy = publisher.published_tracks.write().await;
    let lookup = tokio::spawn({
      let manager = manager.clone();
      async move { found(&manager).await }
    });
    tokio::task::yield_now().await;

    let newcomer = client(2, &connection);
    let joined = tokio::time::timeout(Duration::from_secs(1), async {
      manager.add(newcomer.clone()).await;
      manager.add_publisher(&newcomer).await;
    });
    assert!(joined.await.is_ok());

    drop(busy);
    assert_eq!(lookup.await.unwrap(), [1]);
  }
}
