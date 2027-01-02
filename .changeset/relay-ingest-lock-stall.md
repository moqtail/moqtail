---
'relay': patch
---

A relay with tens of thousands of subscribers on a track no longer stalls when two of the track's objects arrive together. Objects queued behind an async lock that was granted to a task still waiting to be scheduled, so they could get through at half the rate they arrived and never catch up. A client slow to read its `TRACK_STATUS` answer no longer holds the track up either.
