# Android TV Remote

This optional stdio plugin uses androidtvremote2 0.3.1, the client in
Home Assistant 2026.6.1. It needs Android TV Remote Service v2 on the TV
and access to TCP 6467 (pairing) and 6466 (control) on a trusted LAN.
Reserve the TV's address. Discovery and automatic address changes are
outside this plugin. If the address changes, remove the old entry before
adding the TV at the new address.

## Install or migrate

Stop hars and set `HARS_CONFIG` to the destination configuration directory.
For a migration run `hars import` first. Import copies the v1 entries, entity
registry and the shared `.storage/androidtv_remote_cert.pem` and
`.storage/androidtv_remote_key.pem` files. The report lists external plugins
as unsupported by the built-in integrations. Protect the key and backups.
If one PEM is missing, restore the matching pair before setup. If first setup was interrupted and no TV has
ever paired, remove the single leftover PEM and start setup again.

From the repository root with Python 3.11 or newer, run

```sh
hars plugin install ./plugins/androidtv_remote
python3 -m venv "$HARS_CONFIG/plugins/.data/androidtv_remote/.venv"
"$HARS_CONFIG/plugins/.data/androidtv_remote/.venv/bin/python3" -m pip install -r plugins/androidtv_remote/requirements.txt
```

Alternatively set `HARS_ANDROIDTV_REMOTE_PYTHON` to an interpreter with
the dependency installed. Start hars. Imported entries connect automatically.
For a new TV, open **Add integration → Android TV Remote**, enter its host
and type the six characters shown on the TV within five minutes. The plugin
generates a shared client identity on first setup. If the TV forgets the
pairing, remove and add that entry again. Deleting the shared files
would require pairing all TVs again.

## Controls

- Use `remote.send_command` for Android keys such as `DPAD_UP`, `DPAD_CENTER`,
  `BACK` and `HOME`. Holds, delays and repeats are supported up to 256 keys
  and 25 seconds per request. Use `remote.turn_on` with an activity to launch
  a package, link or imported app name.
- Use the media player for power, play, pause, play/pause, stop, previous, next, volume
  steps and mute. Use `play_media` with `app`, `url` or a numeric `channel`.
  The Remote Service reports power and foreground app, without track
  metadata or a playing/paused timeline. Volume depends on the TV.
- Imported app labels and the `enable_ime` option are respected. Turning off
  IME can suppress foreground app updates. App browsing, options editing
  and in-place reauthentication are unavailable.

To verify on hardware, pair, restart hars, try the D-pad and an app launch,
change volume with the physical remote and disconnect and reconnect the TV.
Check that both entities recover and imported entity IDs remain unchanged.

Run the offline protocol test with the dependency installed using
`python3 -m unittest discover -s plugins/androidtv_remote`. The regular
script suite uses a stand-in client and needs no plugin dependencies.
