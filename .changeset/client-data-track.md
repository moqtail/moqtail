---
'moqtail': minor
---

`client.openDataTrack(fullTrackName, { priority, datagrams })` publishes a track you feed one payload at a time. Each `send()` is a new group with one object, on a stream or as a datagram, and `close()` ends the track with PUBLISH_DONE.
