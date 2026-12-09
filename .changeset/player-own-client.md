---
'moqtail': minor
---

`MOQtailPlayerOptions.client` takes a `MOQtailClient` you opened, so a page needs one session for the player and the rest of the app. The player uses it as it is and never disconnects or reconnects it, and fails with `SESSION_LOST` when its session ends. For the shared client, `client` takes every `MOQtailClient` option but `url`. `client.reconnectAttempts` moves to the top-level `reconnectAttempts` option.
