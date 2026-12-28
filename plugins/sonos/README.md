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
  This version supports standard media player queue operations. It does not
  register the custom Sonos play_queue, remove_from_queue or get_queue actions.
  Media URLs and artwork are visible in entity state. Avoid URLs containing
  credentials or private access tokens.

## Verification

Run `python3 -m unittest discover -s scripts -p test_sonos.py` from the
repository root. Also run `python -m unittest discover -s plugins/sonos`
with the plugin interpreter to check rejected subscriptions and renewals.
To regenerate the fixture, use an environment with HA
2026.6.1 and its Sonos, SSDP, Plex and Spotify requirements and run
`python -I scripts/vectors/sonos.py > scripts/vectors/sonos.json`.

On hardware, verify discovery and restart, a physical volume change, grouping
and ungrouping during playback, a favorite and queued URL, soundbar switches,
portable battery reporting and recovery after a speaker reboot.
