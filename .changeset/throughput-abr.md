---
'@moqtail/plugin-abr': minor
---

`@moqtail/plugin-abr/throughput` adds `throughputAbr()`, dash.js's default ABR for low-latency live. Each video group gives one sample, the bytes of its objects that arrived in bursts over the time those bursts took. Two moving averages with half-lives of 3 and 8 s give the estimate, the lower one times 0.9, and on every sample the controller goes to the highest rendition within it. dash.js's switch history rule caps a rendition it often dropped from. A large group that arrives in one read, too fast to time, moves up one rendition, which dash.js doesn't do.
