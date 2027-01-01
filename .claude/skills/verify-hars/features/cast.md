# Google Cast

A user adds Google Cast from **Settings > Devices & services > Add
integration** once; every Chromecast, Google Home speaker and speaker group on
the network then appears as a device with one `media_player` entity. It shows
what plays, and its controls and `media_player.play_media` act on the device.

## Sub-features

- `cast-add-ui` adds the integration (known hosts are optional) and shows each device found, without a restart.
- `cast-state` follows what a device plays: title, artist, app, position, volume, mute, and `off` when it shows nothing.
- `cast-control` pauses, plays, seeks, mutes, sets the volume and turns off from the dashboard or a service.
- `cast-play` plays a URL with `media_player.play_media`.
- `cast-reconnect` marks a device `unavailable` when it goes away and brings it back.
- `cast-persist` finds the devices again after `$V stop && $V start`.
- `cast-delete` removes the entry, its devices and entities, and closes every connection.

## How to get to it (user POV)

- Settings > Devices & services (`/config/integrations/dashboard`) > `Add integration` > `Google Cast` > `Submit`.
- Overview > `Media players` (`/home/media-players`): one card per player; `Show more information` has the volume.
- `media_player.*` services from Developer tools, an automation, or REST.
- Settings > Devices & services > Google Cast > the entry's `Menu` > `Delete`.

## Driving it with hars-verify

Preconditions:

- **A debug build** (`cargo build --locked -p ha-server`, then `export HARS_BIN=<target dir>/debug/hars`) and `HARS_DEV_CAST` set before every `up` and `start`. Without them hars finds the real Cast devices on your network. A release build ignores `HARS_DEV_CAST`.
- The stand-ins, a TV and a group that has the TV in it: `python3 .claude/skills/verify-hars/scripts/cast-device.py 41353 41443 41008 &`, with `export HARS_DEV_CAST=mdns=41353,https=41443,http=41008 D=http://127.0.0.1:41008`. The TV takes port 8009 on 127.0.0.1.

- **Add it.** `$V browser .claude/skills/verify-hars/scripts/journeys/cast-add.mjs`; `cast-3-entry.png` shows `Downstairs` and `Living Room TV`.
- **Play something on the TV.** `curl -d '{"playerState":"PLAYING","media":{"contentId":"https://example.com/a.mp3","duration":240,"metadata":{"metadataType":3,"title":"A made-up song","artist":"Nobody"}}}' $D/media`, then `$V api GET /api/states/media_player.living_room_tv --until "made-up song"`.
- **Control it from the UI.** `$V browser .claude/skills/verify-hars/scripts/journeys/cast-control.mjs` pauses and mutes it; `curl $D/log` ends with the `PAUSE` and `SET_VOLUME` messages the TV got.
- **Services.** `$V api POST /api/services/media_player/play_media '{"entity_id":"media_player.living_room_tv","media_content_type":"music","media_content_id":"https://example.com/doorbell.mp3"}'` makes the TV get a `LAUNCH` of `CC1AD845` and a `LOAD` with that address. `volume_set`, `volume_mute`, `media_seek` and `turn_off` each show in `$D/log` and in the state.
- **Unanswered launches.** In a temporary copy of the TV stand-in, return
  `None, False` on `LAUNCH` while still handling `PING`. Issue 40 overlapping
  `play_media` calls to the idle TV. Check `$D/log` shows at most 32 launches.
  After timeout, allow replies again and verify a new call plays.
  `cargo test -p ha-integrations failed_browses_back_off` checks the
  discovery retry schedule without taking the host network down.
- **Away and back.** `curl -X POST $D/away`, then `--until unavailable`; `curl -X POST $D/back`, and within 10 s `--until '"state":"off"'`.
- **Restart.** `$V stop && $V start`; both players return.
- **Delete it.** `$V browser .claude/skills/verify-hars/scripts/journeys/cast-delete.mjs`; `/api/states` has no `media_player`, and `lsof -nP -iTCP:8009` no connection.

## Gotchas

- hars takes a device on any port but 8009 for a group, as Home Assistant does, so only one stand-in can be a TV.
- The stand-in only records what it is told to play: it fetches nothing. hars has no `/local/…` files yet, so such a path reaches the device as an address that answers 404.
- With `HARS_DEV_CAST` only 127.0.0.1 is asked or connected to, whatever the entry's known hosts say.
- The bar on a player's card is the position, not the volume.
- `media_player.play_media` returns HTTP 500 for the `youtube` app and for `media-source://`: hars doesn't have them yet.
