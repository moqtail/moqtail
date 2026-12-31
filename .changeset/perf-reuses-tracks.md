---
'client': patch
---

`perf` can run again on the same namespace against a relay that is still up. Its groups now start past those of any earlier run; they used to start at 0, so the relay delivered nothing until the new run had caught up with the old one.
