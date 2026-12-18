---
'client': patch
---

The test client answers a REQUEST_UPDATE on its PUBLISH, or on a SUBSCRIBE it serves, with REQUEST_OK carrying the Largest Object, or with REQUEST_ERROR when the update adds Range Filters. Before, it ignored the update, so a relay that holds its subscribers until the publisher answers, such as moqx, never sent them SUBSCRIBE_OK, and `perf` received no objects. Delivery still runs through the update.
