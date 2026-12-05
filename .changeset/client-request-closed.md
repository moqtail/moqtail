---
'moqtail': minor
---

A request whose stream the peer closes or resets before answering rejects with the new `RequestClosedError`, and the session stays up. It closed the whole client. A protocol violation still ends the session.
