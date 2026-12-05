---
'moqtail': patch
---

`<moqtail-video>.crossOrigin` reads as a string, and `null` without the attribute, as on `<video>`. It read `false`, which made Video.js throw when it attached.
