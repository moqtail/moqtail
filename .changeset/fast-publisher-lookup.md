---
'relay': patch
---

A request finds its publishers without checking every connected client. The lookup used to hold a lock that new connections need, so with thousands of subscribers new sessions could time out before the relay answered their SETUP.
