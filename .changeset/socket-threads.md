---
'relay': minor
---

`socket_threads` reads each of the `io_sockets` on a thread of its own, so with thousands of subscribers packets wait less before the relay handles them.
