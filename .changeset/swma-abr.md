---
'@moqtail/plugin-abr': minor
'moqtail': minor
---

`@moqtail/plugin-abr/swma` adds `swmaAbr()`, a throughput ABR controller. It samples the link on each group's keyframe, averages the last two samples, and moves when three estimates within 5 s, or more with groups over 1 s, clear its bands (`up` 1.8, `down` 1.2). A down falls to the lowest rendition when no lower one fits, and the 15 s cool-off after a switch holds only ups. A large keyframe that arrives in one read, too fast to time, counts as a high signal and moves up one rendition at a time. An incoming object event now carries `spread`: when the read with its first bytes came, and how many of its bytes came in later reads.
