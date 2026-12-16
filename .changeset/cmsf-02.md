---
'moqtail': minor
'client-js': patch
---

The player follows draft-ietf-moq-cmsf-02. A `cmaf` track needs the fields CMSF 3.7.2 requires: every one needs `initRef`, video also `codec`, `bitrate` and `framerate`, and audio `codec`, `bitrate`, `samplerate` and `channelConfig`. A catalog with a `cmaf` track that lacks them is rejected. The `streamMapping` key of `packagingMetadata` is now read on `cmaf` tracks, and both the `group` and `object` mappings play. A track's `emsg` catalog field is typed on `CatalogTrack`; the event message boxes in the media are not read. The publisher in the demo client sends `draft-02` catalogs.
