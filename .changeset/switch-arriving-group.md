---
'moqtail': patch
---

A live rendition switch no longer drops a group that is already arriving. The switch point used to follow the last object written to the sink, so a switch asked for as a group's first bytes came in, before they reached the sink, cut the old track there and requested that group again on the new track. The buffer then drained for about a second and playback could stall. A switch up now plays out the next group once its data stream has opened, and no later one. A switch down still leaves at once: the track it leaves is arriving too slowly.
