---
'relay': minor
'relay-hooks': minor
---

Custom logic can be compiled into the relay: implement `relay_hooks::plugin::Plugin` and install it with `install_plugin` before the server starts. A plugin can refuse any request with `UNAUTHORIZED`, including tracks about to be pushed to a SUBSCRIBE_TRACKS subscriber, learns when tracks are created and removed, and sees every live object that arrives.
