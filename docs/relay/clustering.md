---
description: Connect several relays into a mesh, so a subscriber on one relay gets tracks published on another.
---

# Build a relay mesh

Use a mesh when publishers and subscribers connect to different relays, for example one relay per region. Each relay tells its peers which namespaces it can serve, and sends a request on to the peer that has the best route to the publisher.

Every relay in the mesh needs a certificate. Relays reach each other over raw QUIC on their usual port, so that UDP port must be open between them.

## 1. Give each relay a Hop ID

Setting `hop_id` turns clustering on. Give every relay its own non-zero number:

```yaml
hop_id: 1
```

The relay declares its Hop ID when a session starts, and adds it to the path of every namespace it advertises. That is how a relay spots an advertisement that has already passed through it. Two relays with the same ID discard each other's advertisements as loops.

A relay that only accepts peers and dials none still needs a `hop_id`. Without one, it treats a peer like any other client.

## 2. List the peers

`peers` lists the relays to dial, as `moqt://host:port` URLs:

```yaml
peers: [moqt://relay-b.example.com:4433]
```

The relay dials each peer over raw QUIC at startup and keeps the link open, dialing again a second after it drops. One link carries advertisements both ways, so it is enough for one side to list the other. Two relays may also list each other. They then hold two links, which is fine.

`peers` without `hop_id` stops the relay at startup:

```
error: `peers` needs `hop_id`: without one the relay joins no mesh
```

## 3. Trust the peers' certificates

The relay checks a peer's certificate against the system's trusted roots, as a browser would. A certificate from a public CA, such as Let's Encrypt, works as it is.

For self-signed development certificates, skip the check:

```yaml
peer_no_cert_validation: true
```

::: warning
With the check off, anyone who can answer at a peer's address is taken for that peer. Use it only for development.
:::

## 4. Check who may join

Step 3 covers the relay you dial. For the other direction, give the relays a mesh CA: a small certificate authority of your own. Without one, any client that declares a Hop ID becomes a peer. It then sees every namespace and can draw requests to itself.

[Make the mesh CA and a certificate for each relay that dials](/relay/certificates#make-a-mesh-ca). On a relay that dials others, set the certificate it presents:

```yaml
peer_cert_file: /etc/moqtail/mesh-cert.pem
peer_key_file: /etc/moqtail/mesh-key.pem
```

On a relay that accepts peers, set the CA to check them against:

```yaml
peer_ca_file: /etc/moqtail/mesh-ca.pem
```

A connection that declares a Hop ID without a certificate from this CA is closed. Clients that declare no Hop ID connect as before. Every relay with a certificate is trusted equally: the certificate does not say which Hop ID it may use.

To turn this on in a running mesh, restart the relays in this order, so that no link is refused:

1. Upgrade every relay to a version that has these keys.
2. Set `peer_cert_file` and `peer_key_file` on the relays that dial.
3. Set `peer_ca_file` on every relay with a `hop_id`.

If only trusted clients can reach the relays, for example during development, you can leave the mesh open:

```yaml
allow_insecure_mesh: true
```

::: warning
A relay with a `hop_id` and neither `peer_ca_file` nor `allow_insecure_mesh: true` logs a warning at startup. A later release will refuse to start.
:::

## 5. Set relay costs

This step is optional. `relay_cost` is what this relay charges for its own egress. It declares the cost to its peers when a session starts:

```yaml
relay_cost: 10
```

A route's cost adds up the costs of the relays it passes through. A relay picks the cheapest route, then the shortest. A relay with no `relay_cost` counts as 1, so in a mesh without costs the route with the fewest hops wins. Give a relay a higher cost, for example one on metered bandwidth, to steer traffic around it.

## Example: two relays

`relay-a.example.com` dials `relay-b.example.com`. Relay A's `relay-a.yaml`:

```yaml
cert_file: /etc/moqtail/cert.pem
key_file: /etc/moqtail/key.pem
hop_id: 1
peers: [moqt://relay-b.example.com:4433]
peer_ca_file: /etc/moqtail/mesh-ca.pem
peer_cert_file: /etc/moqtail/mesh-cert.pem
peer_key_file: /etc/moqtail/mesh-key.pem
api:
  enable: true
```

Relay B's `relay-b.yaml` lists no peers, but still has a Hop ID:

```yaml
cert_file: /etc/moqtail/cert.pem
key_file: /etc/moqtail/key.pem
hop_id: 2
peer_ca_file: /etc/moqtail/mesh-ca.pem
api:
  enable: true
```

Start each one with its file:

```sh
relay --config relay-a.yaml
```

The `api` sections turn on the HTTP API on `127.0.0.1:4480`, which the next section uses to check the mesh. They are optional.

## Check that it works

When the link comes up, relay A logs:

```
Cluster peer moqt://relay-b.example.com:4433 connected to moqt://relay-b.example.com:4433
```

When the peer cannot be reached, it logs `Cluster peer <url> unreachable at <url>: <reason>` and tries again every second.

When relay B refuses relay A's mesh certificate, relay A logs `connected`, then `disconnected` with the reason, and tries again. The reason also shows in `last_error` below. `Hop ID without a mesh certificate` means that relay A presented none.

On either relay, `/api/v1/cluster` shows its Hop ID, each link it dials and each open peer session:

```sh
curl http://127.0.0.1:4480/api/v1/cluster
```

```json
{
  "hop_id": 1,
  "configured_peers": ["moqt://relay-b.example.com:4433"],
  "links": [
    {
      "url": "moqt://relay-b.example.com:4433",
      "up": true,
      "remote": "203.0.113.20:4433",
      "conn_id": 209615788,
      "since_ms": 1795200809493,
      "last_error": null
    }
  ],
  "peers": [
    {
      "conn_id": 209615788,
      "remote": "203.0.113.20:4433",
      "hop_id": 2,
      "relay_cost": 1,
      "adverts": [
        { "namespace": "meshtest", "source_conn_id": 209615790, "hop_path": [0, 1], "cost": 1, "generation": 0 }
      ]
    }
  ]
}
```

A link that is down has `"up": false` and the reason in `last_error`. `adverts` lists the namespaces this relay advertises to the peer, with the path each took. `/api/v1/upstreams` lists the peers among the sources the relay sends requests to, with their round-trip time and how their requests went.

To see a track cross the mesh, publish on relay A and subscribe on relay B with the Rust CLI client, from a checkout of the repository:

```sh
cargo run --bin client -- run publish-namespace -s moqt://relay-a.example.com:4433 -n meshtest
cargo run --bin client -- run subscribe -s moqt://relay-b.example.com:4433 -n meshtest
```

The subscriber logs each object it receives, and relay A logs `Advertising Tuple { fields: [meshtest] } to peer ...`.

## When a peer restarts

A relay that shuts down gracefully sends GOAWAY to its peers too. Each peer closes the link at once and withdraws the routes that went through it, so requests take other routes. A relay that dials the peer then dials again: at once if the GOAWAY named a new URI, otherwise after the GOAWAY's timeout, capped at 60 seconds. [Run the relay in production](/relay/production#shut-down-gracefully) covers the shutdown.

## More information

- [How the relay forwards](/guide/concepts/relay), including how the mesh picks routes
- [Set up TLS certificates](/relay/certificates), for the mesh CA
- [Configuration file](/relay/reference/config)
- [Monitor the relay](/relay/observability)
