---
'moqtail': minor
'@moqtail/plugin-abr': minor
---

Move the ABR controller to a new package, `@moqtail/plugin-abr`. `abr`, `MlAbrController`, `Action` and their types are no longer exported from `moqtail/player`: import them from `@moqtail/plugin-abr`. Its root entry exports every controller and `abr()`, the default controller, which can change between releases. `@moqtail/plugin-abr/ml` exports `mlAbr()`, the neural network controller that `abr()` is today. `moqtail` lists the package as a peer dependency, and `<moqtail-video>` still installs `abr()` by default.
