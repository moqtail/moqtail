# MOQtail with Video.js for React on Preact

A minimal player on Preact 11, through `preact/compat`: `@videojs/react`'s `VideoPlayer` and `VideoSkin` around a `<video>` that a `MOQtailVideoAdapter` plays (`src/moqtail-video.tsx`). Pick the live or VOD stream on `relay.moqtail.dev`.

Build the libraries once from the repository root, then start the example:

```sh
npm --prefix libs/moqtail-ts run transpile
npm --prefix libs/plugin-abr run build
npm --prefix apps/videojs-preact run dev
```
