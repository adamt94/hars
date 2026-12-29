# Sonos

This optional stdio plugin uses SoCo 0.31.1 on a trusted LAN. One config
entry manages the visible rooms of one Sonos household. The Python process
starts when you open setup or enable the entry. No cloud account is required.

## Install

With hars stopped, set `HARS_CONFIG` to the destination configuration
directory. For a migration, run `hars import` **before** installing the
plugin. Import preserves the Sonos entry and registry IDs. The report lists
Sonos as unsupported by the built-in integrations because plugins are
installed separately.

From the repository root with Python 3.11 or newer available, run

```sh
hars plugin install ./plugins/sonos
python3 -m venv "$HARS_CONFIG/plugins/.data/sonos/.venv"
"$HARS_CONFIG/plugins/.data/sonos/.venv/bin/python3" -m pip install -r plugins/sonos/requirements.txt
```

Alternatively, set `HARS_SONOS_PYTHON` to an interpreter with SoCo installed.
Start hars. An imported v1 entry starts automatically. For a fresh setup,
choose **Add integration → Sonos** and confirm discovery. Allow SSDP multicast
(UDP 1900), SOAP to the speakers (TCP 1400), and event callbacks from speakers
to the host (TCP 1400 or the next available port). Keep these ports private.
Bridged container networks may block discovery and callbacks.

## Controls

- Play, pause, stop, seek, skip, clear the queue, shuffle and repeat operate
  on the group coordinator. Volume, mute, bass, treble, loudness and supported
  soundbar controls affect the selected room. Crossfade follows the coordinator.
- Use `media_player.join` with the intended leader as target and a list of
  Sonos entity IDs in `group_members`. Use `media_player.unjoin` on the room
  to separate. Stereo satellites are hidden.
- Use `media_player.select_source` for TV, Line-in or an exact, unique favorite or Sonos playlist name.
  The source list contains physical inputs. Use `media_player.play_media`
  with type `favorite_item_id` and a Sonos favorite ID, or supply an absolute
  HTTP(S) media URL accessible to the speaker. URL enqueue modes are
  `replace`, `add`, `next` and `play`. Queueable favorites replace the queue.
- UPnP events trigger state reads. Portable battery levels also refresh every
  15 minutes. Rediscovery stays with the same household during a session. Subscription failures trigger rediscovery with backoff. If a
  firewall silently drops callbacks, fix connectivity and reload the entry.
- Media browsing, announcements, streaming-service share links, multiple
  households and manual network interface selection are outside this plugin.
  Media URLs and artwork are visible in entity state. Avoid URLs containing
  credentials or private access tokens.

## Queue actions

Use plugin 0.2.0 with a host that supports the `sonos_queue` capability.
Target a Sonos media player. Both write actions take an optional zero-based
`queue_position`, defaulting to the first track.

- `sonos.play_queue` starts playback at that position on the targeted player.
  For grouped playback target the coordinator.
- `sonos.remove_from_queue` removes that position from the coordinator's queue.
  Target only one player per group to avoid removing multiple tracks.
- `sonos.get_queue` requires a response. Each targeted player ID maps to its
  coordinator's ordered list of tracks, with `media_title`, `media_album_name`,
  `media_artist` and `media_content_id`. A queue or group change between pages
  fails the read. Retry once playback has settled. The host limits a request
  to 4 MiB of track metadata including a 128-byte allowance per track.
  Each player has a 30-second deadline and a 1,024-page limit. A track
  must fit one plugin frame. Oversized responses fail without partial data.

## Verification

Run `python3 -m unittest discover -s scripts -p test_sonos.py` from the
repository root. Also run `python -m unittest discover -s plugins/sonos`
with the plugin interpreter to check rejected subscriptions and renewals.
To regenerate the fixture, use an environment with HA
2026.6.1 and its Sonos, SSDP, Plex and Spotify requirements and run
`python -I scripts/vectors/sonos.py > scripts/vectors/sonos.json`.

On hardware, verify discovery and restart, a physical volume change, grouping
and ungrouping during playback, a favorite and queued URL, reading and playing a
disposable queue, removing a track, soundbar switches, portable battery reporting and recovery after a speaker reboot.
