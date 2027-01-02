# LG webOS TV

This optional media player plugin uses aiowebostv 0.7.5, the WebSocket
client in Home Assistant 2026.6.1. Use a trusted LAN and a reserved TV
address. The library tries TCP 3000 first and falls back to 3001 with
certificate verification disabled. The plugin checks the TV's advertised
UUID before sending a saved key. This catches address reuse but cannot
authenticate a malicious device.

## Install with Docker

hars's image has no Python, so the plugin runs beside it in its own container
on Linux. From a clone of this repository, with `HARS_CONFIG` set to your
configuration folder (`~/hars/config` with the installer):

```sh
mkdir -p "$HARS_CONFIG/plugins/webostv/translations"
cp plugins/webostv/plugin.sidecar.json "$HARS_CONFIG/plugins/webostv/plugin.json"
cp plugins/webostv/translations/en.json "$HARS_CONFIG/plugins/webostv/translations/"
docker build -t hars-webostv plugins/webostv
docker run -d --name hars-webostv --restart unless-stopped --network host \
  -v "$HARS_CONFIG/plugins/run:/config/plugins/run" hars-webostv
docker restart hars
```

If the files belong to root, put `sudo` before `mkdir` and `cp`. The host's
network lets Wake-on-LAN broadcasts reach the TV. Then add the TV as described
below. To migrate, run `hars import` before these steps.

## Install or migrate without Docker

Stop hars and set `HARS_CONFIG` to the destination configuration directory.
To migrate, run `hars import` first. It preserves v1 entries, client secrets,
source filters and registry IDs. Import reports external plugins as
unsupported by the built-in integrations. Protect your configuration
and backups.

From the repository root with Python 3.11 or newer, run

```sh
hars plugin install ./plugins/webostv
python3 -m venv "$HARS_CONFIG/plugins/.data/webostv/.venv"
"$HARS_CONFIG/plugins/.data/webostv/.venv/bin/python3" -m pip install -r plugins/webostv/requirements.txt
```

Alternatively set `HARS_WEBOSTV_PYTHON` to an interpreter with those
dependencies. Start hars. An imported entry connects automatically.
For a new entry, choose **Add integration → LG webOS TV**, enter the TV
host, submit the pairing step and approve the prompt on the TV.

For power on, optionally enter the TV's network MAC address during setup.
Enable network wake on the TV and allow local UDP broadcasts on port 9.
HA entries typically lack this extra field. Without it the player cannot
send a wake packet and shows unavailable when disconnected. The plugin
retries ten seconds after each disconnect or failed connection. If the
TV issues a replacement key, setup stops because the plugin cannot save
a new key to an existing entry. If the key changes or the TV moves,
remove the entry and pair again. **Removing an imported entry loses its
source filters.** Keep the original backup if you need to restore them.
New entries show all sources.

## Controls and hardware checks

Select apps and inputs by name. Use `play_media` with type `channel` and
a channel number or name. Next and previous change channels in Live TV,
and fast-forward and rewind in other apps. Volume capabilities follow
the sound output. Check HDMI and app switching, channel changes, play and
pause, physical remote volume updates, power off, wake and restart on
your model. Confirm that an imported player keeps its entity ID.

The player omits app artwork and clears the current source for unlisted
apps. Device details include the model when available but omit software
version and serial number.

This plugin covers the media player. It does not implement SSDP setup,
notification services, custom webOS actions, Home Assistant turn-on
automations or an options editor. Run the offline registration test with
`python3 -m unittest discover -s plugins/webostv` after installing dependencies.
