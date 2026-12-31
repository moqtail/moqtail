---
'relay': minor
---

Relays in a mesh can prove who they are with certificates. `peer_ca_file` names the CA that vouches for mesh relays: a connection that declares a Hop ID without a client certificate from it is closed. `peer_cert_file` and `peer_key_file` are what a relay presents to the peers it dials. Without `peer_ca_file`, a Hop ID alone still makes a connection a peer. The relay then warns at startup that a later release will refuse to start, unless `allow_insecure_mesh: true` says the mesh is open on purpose.

`RELAY_COST` from a client that is not a peer is now ignored, so it can no longer make its routes look cheaper than others.
