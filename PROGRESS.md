# Progress

## Done

- **Milestone 1, playback:** Navidrome / Subsonic client (salted-token auth, Psysonic's stream quality and format options), audio engine (Symphonia decode, gapless back-to-back playback, output reopened at each track's sample rate), ReplayGain modes like Psysonic's, `play` command with keyboard controls, `devices` command.
- **Milestone 2, hub player:** `run` command joins a Psysonic Hub as a player: hello with Psysonic-compatible server keys, state and queue window reporting, cover upload, all protocol commands (play, pause, toggle, next, prev, seek, volume, shuffle, repeat, shuffleQueue, shuffleUpcomingQueue, playIndex, playItem), yield (pause, save the queue on the server, confirm) and takeover (load the saved queue, resume at the hub's position), following the shared queue while idle, reconnect with backoff, a keepalive that reconnects when the hub goes silent (after sleep or a network change), SIGTERM shutdown.
- Checked end to end against a local hub and a fake Subsonic server: playback in real time with gapless changes, control from the hub web page, cover on the page, handoff between two headless players.
- **Streaming and every decoder:** playback starts once the first bytes arrive (a 90 MB hi-res FLAC took 13 s before); decoding ported from Psysonic with Symphonia 0.6 and every format plus Opus through bundled libopus, so Navidrome's transcodes (Opus/Ogg at a bitrate cap) play. Skipping to the already-loaded next track reuses it. Checked against the real Navidrome: a 320 kbps Opus transcode started in 60 ms.
- **Milestone 3, library:** answers the hub's library lookups (albums by sort with paging, artists, playlists, search, an album, an artist, a playlist) and artwork requests, with the desktop's page sizes and fields. Checked against the real Navidrome through a local hub with only this player on: every lookup answered in 10 to 80 ms, artwork in under 10 ms.
- **Ranged reads and starts at a position:** seeks and starts ahead of the download fetch that part with a Range request, and Ogg/AIFF stay seekable while probing (before, every seek on Navidrome's Opus transcodes failed and a handoff started at 0:00). A track starting at a position is positioned before it reaches the output. Checked with a handoff through a local hub into this player at 2:00 of a 320 kbps Opus stream: it resumed at 2:00, 0.3 s after the transfer.
- **Track cache** (`--cache original|streamed|off`, 256 MB by default): prefetches the next five tracks within the size limit and plays them from disk, with the desktop's rules for originals. Checked against the real Navidrome at a 320 kbps cap: the next two hi-res FLAC originals (90 and 103 MB) were prefetched while the first track streamed, and skipping to them started in 0 and 52 ms.
- **Milestone 5, packaging:** `curl | sh` installer, `install` / `update` / `uninstall`, systemd service as the `psysonic-headless` user, releases by semantic-release with native x86_64 and aarch64 builds. `tests/installer.sh` checks it on Debian 13 and Ubuntu 22.04 in Docker.
- **Milestone 4, scrobbling:** now playing and plays at 50% (`--scrobble-percent`), like Psysonic, to the server and straight to Last.fm. Last.fm sign-in through a link opened on any device (`install --lastfm`, `lastfm-login`), with the app's key built into release builds; failed Last.fm plays retried with backoff. Checked against the real Navidrome: now playing showed the player, the play count went up with the play's start time.
- **Following upstream:** `upstream/` maps each headless file to the Psysonic, hub client and hub code it follows, with the commit last synced; `scripts/upstream.sh` shows what changed since, and a weekly workflow keeps an `upstream` issue listing it (docs/upstream.md).
- **Shared queue owner (synced with ImAsra/psysonic feat/hub-poc 5fd1623b and the hub's main 7982557):** queue edits from other devices and the web remote (add in parts, remove, move one, move a block, clear, keep current, drop upcoming; undo/redo only answered) are applied and saved, then announced with `queue-changed`; a takeover starts on the track the hub reported; an idle player follows a cleared shared queue. Checked end to end against a local hub, a fake Subsonic server and a scripted desktop (14 steps).

- **Equalizer from the hub:** Psysonic's 10-band equalizer with pre-gain and presets, off by default, controlled from the hub's Equalizer card; the hub remembers it, so the player gets it back after a restart. Checked against a local hub: switched on and set to a preset from the web page, then restarted the player, which came back with that preset.
- **Salted server keys:** the server key is PBKDF2-HMAC-SHA256 salted with the hub token, as the hub (Psysonic/psysonic-hub #45) and Psysonic main now compute it; checked against the hub's test vector.

## Known issues

- Not yet tried on a real DAC, or in a handoff with the Psysonic desktop app.
- Last.fm scrobbling not yet checked against Last.fm itself (needs the app's key); plays not sent yet are lost on a restart.
- The equalizer is checked in unit tests (a boosted band, pre-gain, off = untouched) but not yet listened to on real playback.
- A queue edit in the last 10 seconds of a track can't change the next track any more (it is already queued in the engine).

## Next

- Port the hub's newer device features where they fit a headless player: grouped playback (`groupCapable`, `group-output`, `group-promote`, `group-stop`).
- Milestone 6: the other settings managed from the hub (the equalizer is done).
