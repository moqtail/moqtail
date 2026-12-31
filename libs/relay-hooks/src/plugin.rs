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

//! Custom logic compiled into the relay: deciding who may publish and subscribe,
//! and seeing every live object as it arrives.
//!
//! The core calls these on its own tasks, some while it holds a lock, so a plugin
//! must return at once: hand slow work, such as writing to disk, to a task of its own
//! through a bounded channel, and drop what does not fit rather than wait.
//!
//! Compare namespaces and names as values or with `TupleField::as_bytes`. Their text
//! form escapes every byte that is not a letter, a digit or `_`.

use moqtail::model::common::tuple::{Tuple, TupleField};
use moqtail::model::control::setup::Setup;
use moqtail::model::data::full_track_name::FullTrackName;
use moqtail::model::data::object::Object;
use moqtail::model::parameter::message_parameter::MessageParameter;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

/// Who sent a request.
#[derive(Debug, Clone, Copy)]
pub struct Peer<'a> {
  pub conn_id: u64,
  pub remote: SocketAddr,
  /// The peer says it is another relay of the cluster. It only claims so in its
  /// SETUP, so this alone is no reason to trust it.
  pub cluster_peer: bool,
  /// The peer's SETUP, with any authorization token it sent there.
  pub setup: &'a Setup,
}

/// What a peer asks to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
  Publish,
  /// Allowing it lets the peer publish any track under the namespace: the relay
  /// subscribes to those itself, so no [`Action::Publish`] follows.
  PublishNamespace,
  /// A SUBSCRIBE, or a track about to be pushed to a SUBSCRIBE_TRACKS subscriber.
  Subscribe,
  /// Allowing it reveals every namespace under the prefix.
  SubscribeNamespace,
  SubscribeTracks,
  Fetch,
  TrackStatus,
}

/// A request for a plugin to decide.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
  pub action: Action,
  /// The track's namespace, or the namespace or prefix the request names.
  pub namespace: &'a Tuple,
  /// The track's name; `None` when the request names no single track.
  pub name: Option<&'a TupleField>,
  /// The request's parameters, with any authorization token it carries. The relay
  /// keeps no tokens, so one sent as an alias arrives as the alias.
  pub parameters: &'a [MessageParameter],
}

/// Custom logic in the relay. Every method has a default that allows everything
/// and ignores everything.
pub trait Plugin: Send + Sync {
  /// Decides a request before the relay acts on it. `Err` refuses it with
  /// UNAUTHORIZED, and the text becomes the reason phrase.
  ///
  /// A prefix subscription is decided again when it moves to another prefix. No other
  /// update is, and a request that was allowed stays allowed until it ends.
  fn authorize(&self, _peer: &Peer, _request: &Request) -> Result<(), String> {
    Ok(())
  }

  /// The relay created a track, under the id [`Plugin::object_received`] names it by.
  fn track_created(&self, _track_id: u64, _name: &FullTrackName) {}

  /// The relay forgot a track. A stream still open may deliver a few more of its
  /// objects, so ignore ids that were removed. A later track with the same name gets a
  /// new id.
  fn track_removed(&self, _track_id: u64) {}

  /// A live object arrived from a publisher: called once per object however many
  /// subscribers get it, after duplicates are dropped. Objects the relay fetches from a
  /// publisher are not reported. A clone shares the payload's buffer.
  fn object_received(&self, _track_id: u64, _object: &Object) {}
}

static PLUGIN: OnceLock<Arc<dyn Plugin>> = OnceLock::new();

/// Installs the plugin, once, before the relay serves anything. Later calls are
/// ignored.
// shortcut: one plugin per relay, keep a list here once two independent plugins must coexist.
pub fn install_plugin(plugin: Arc<dyn Plugin>) {
  let _ = PLUGIN.set(plugin);
}

/// The installed plugin; `None` when there is none, and the core then skips the call.
pub fn plugin() -> Option<&'static dyn Plugin> {
  PLUGIN.get().map(|p| p.as_ref())
}
