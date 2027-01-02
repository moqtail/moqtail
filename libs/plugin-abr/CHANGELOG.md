# @moqtail/plugin-abr

## 0.19.0

### Minor Changes

- [#528](https://github.com/moqtail/moqtail/pull/528) [`9275350`](https://github.com/moqtail/moqtail/commit/9275350854186c121a7be5768e5488e0e3ac6fa5) Thanks [@zafergurel](https://github.com/zafergurel)! - `@moqtail/plugin-abr/throughput` adds `throughputAbr()`, dash.js's default ABR for low-latency live. Each video group gives one sample, the bytes of its objects that arrived in bursts over the time those bursts took. Two moving averages with half-lives of 3 and 8 s give the estimate, the lower one times 0.9, and on every sample the controller goes to the highest rendition within it. dash.js's switch history rule caps a rendition it often dropped from. A large group that arrives in one read, too fast to time, moves up one rendition, which dash.js doesn't do.

### Patch Changes

- Updated dependencies []:
  - moqtail@0.19.0

## 0.18.1

### Patch Changes

- [`7375d61`](https://github.com/moqtail/moqtail/commit/7375d616402f2aea237ed4adecc54ea0b4e4d518) Thanks [@DenizUgur](https://github.com/DenizUgur)! - Published from CI with an npm provenance statement. 0.18.0 was published by hand and has none.

## 0.18.0

### Minor Changes

- [#516](https://github.com/moqtail/moqtail/pull/516) [`fdcd722`](https://github.com/moqtail/moqtail/commit/fdcd7223c1a0766eb7dfa7be9149e0517aa71bc5) Thanks [@DenizUgur](https://github.com/DenizUgur)! - Move the ABR controller to a new package, `@moqtail/plugin-abr`. `abr`, `MlAbrController`, `Action` and their types are no longer exported from `moqtail/player`: import them from `@moqtail/plugin-abr`. Its root entry exports every controller and `abr()`, the default controller, which can change between releases. `@moqtail/plugin-abr/ml` exports `mlAbr()`, the neural network controller that `abr()` is today. `moqtail` lists the package as a peer dependency, and `<moqtail-video>` still installs `abr()` by default.

- [#525](https://github.com/moqtail/moqtail/pull/525) [`e25d915`](https://github.com/moqtail/moqtail/commit/e25d91562094025ad356db51fad12f41ee9fccc1) Thanks [@zafergurel](https://github.com/zafergurel)! - `@moqtail/plugin-abr/swma` adds `swmaAbr()`, a throughput ABR controller. It samples the link on each group's keyframe, averages the last two samples, and moves when three estimates within 5 s, or more with groups over 1 s, clear its bands (`up` 1.8, `down` 1.2). A down falls to the lowest rendition when no lower one fits, and the 15 s cool-off after a switch holds only ups. A large keyframe that arrives in one read, too fast to time, counts as a high signal and moves up one rendition at a time. An incoming object event now carries `spread`: when the read with its first bytes came, and how many of its bytes came in later reads.

### Patch Changes

- Updated dependencies [[`51e404e`](https://github.com/moqtail/moqtail/commit/51e404e3f3c519c90b8bbd10b1c8a7d13e9b190c), [`fd841c8`](https://github.com/moqtail/moqtail/commit/fd841c85063476b93be08b3f8d8b60caf65d1978), [`cc92490`](https://github.com/moqtail/moqtail/commit/cc924907f9b7a9b5abf46e51d70f99aecfecd555), [`51e404e`](https://github.com/moqtail/moqtail/commit/51e404e3f3c519c90b8bbd10b1c8a7d13e9b190c), [`51e404e`](https://github.com/moqtail/moqtail/commit/51e404e3f3c519c90b8bbd10b1c8a7d13e9b190c), [`52a29bb`](https://github.com/moqtail/moqtail/commit/52a29bba2f1c2388d16b48f4a7249205e27c0d80), [`e9bb1ce`](https://github.com/moqtail/moqtail/commit/e9bb1ce5a3004542741f6a5bac03775fa7b4971f), [`e8ab3f9`](https://github.com/moqtail/moqtail/commit/e8ab3f9dd16373ae53b70ab88d37bc9475f24103), [`0cdff88`](https://github.com/moqtail/moqtail/commit/0cdff88f2bd87aaa18b5164b9f0527ab71c62507), [`587a808`](https://github.com/moqtail/moqtail/commit/587a8088c48a3c4d2af419c32f02ce639beebf75), [`6e6f0e5`](https://github.com/moqtail/moqtail/commit/6e6f0e5954d03d26c8140a272b15564fb4d0f3cc), [`926171a`](https://github.com/moqtail/moqtail/commit/926171a2356299d0455cae34001b0703910a1742), [`0fd056e`](https://github.com/moqtail/moqtail/commit/0fd056ebbc0c8be3a1087b5b7bb1844d4c7deb5a), [`51e404e`](https://github.com/moqtail/moqtail/commit/51e404e3f3c519c90b8bbd10b1c8a7d13e9b190c), [`65261cb`](https://github.com/moqtail/moqtail/commit/65261cbec2ae56677fc1a05d74fbcba1c10100ea), [`0910636`](https://github.com/moqtail/moqtail/commit/091063621ebbc4d897d16eec7765b72556e0b772), [`fd2f2e5`](https://github.com/moqtail/moqtail/commit/fd2f2e563b4761bd7727a23a1e05342b300fbfd0), [`8c4793f`](https://github.com/moqtail/moqtail/commit/8c4793fc03fe0f98cae44b8cf81006a9f963c988), [`d5ca91f`](https://github.com/moqtail/moqtail/commit/d5ca91f4c722e59e505ca8a5f1fe649191e4f69b), [`5b2a82a`](https://github.com/moqtail/moqtail/commit/5b2a82a518bd551ca3392397f7f1826da827b4de), [`c87a3a3`](https://github.com/moqtail/moqtail/commit/c87a3a3a965aeab22241e838510134d539efd433), [`963a45d`](https://github.com/moqtail/moqtail/commit/963a45da15aa27f92c33285b7da16070b2295581), [`f8ba3c5`](https://github.com/moqtail/moqtail/commit/f8ba3c511715cc6522151a75c947d6a1f070ca34), [`fdcd722`](https://github.com/moqtail/moqtail/commit/fdcd7223c1a0766eb7dfa7be9149e0517aa71bc5), [`786093c`](https://github.com/moqtail/moqtail/commit/786093c726dcc3beb5f3274290fc2d25308b7c28), [`f6c9997`](https://github.com/moqtail/moqtail/commit/f6c9997fa27c535f9d8df56471b24359437d78b2), [`932d564`](https://github.com/moqtail/moqtail/commit/932d5648b1b3794f0bc3c3de1f9f38a3fcf447aa), [`e25d915`](https://github.com/moqtail/moqtail/commit/e25d91562094025ad356db51fad12f41ee9fccc1), [`08ee5a5`](https://github.com/moqtail/moqtail/commit/08ee5a59bde2aee5f72d8d97c6f1155078efb899), [`3c233e4`](https://github.com/moqtail/moqtail/commit/3c233e457c08b7a98ed4e5a7411258733d59744e)]:
  - moqtail@0.18.0
