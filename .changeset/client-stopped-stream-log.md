---
'moqtail': patch
---

A data stream the client stops reading, on `unsubscribe()` or a player teardown, ends as a reset at debug level. It logged `RecvStream closed with incomplete data` as an error.
