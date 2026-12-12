---
'moqtail': minor
---

The TypeScript client and player can send the SSTS switching-set assignment extension, with typed options per algorithm: `ssts({ algorithms: [{ algorithmId: 0xff04n, subscriberBufferMs: 400n }, { algorithmId: 0n }] })`.

Breaking: `SwitchingSetAssignment` is a union keyed by `algorithmId`, and `ssts({ algorithms })` and `SSTS_ALGORITHMS` take `SstsAlgorithm` objects instead of bigint ids.
