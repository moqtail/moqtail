---
'relay': patch
'moqtail-rs': minor
---

A subscriber that disconnects, stops a stream, cancels a fetch or idles out no longer logs at `ERROR`; each such event is logged once, at `DEBUG` or `INFO`. The accept loop of a connection now stops when the connection ends instead of retrying and logging until the session is torn down.

`moqtail-rs`: `TransportWriteError` has a `NotConnected` variant for a write on a connection that has ended, and `TransportWriteError::is_peer_gone()` tells such peer-side ends apart from real failures. A peer resetting a stream logs at `DEBUG`, and a clean close of a stream is logged at `DEBUG` and left to the caller.
