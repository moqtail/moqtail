---
'relay': minor
---

`max_request_streams` is now 100 by default instead of 10000. The relay takes memory for the whole limit on every connection, so each one now needs about 700 KB less. Mesh peers may still open at least 10000. Set it higher for clients with more than 100 requests at once, such as publishers with many tracks: requests over the limit wait until an open one ends.
