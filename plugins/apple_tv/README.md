# Apple TV

This optional stdio plugin runs pyatv 0.17.0, the library used by Home
Assistant 2026.6.1. Use it on a trusted local network with an Apple TV
that supports AirPlay, Companion or MRP. Reserve the device's IPv4 address
and allow unicast mDNS and connections to the advertised service ports.

## Installation

Stop hars and set `HARS_CONFIG` to your destination configuration directory.
For migration, run `hars import` first. It retains the v1 entries, paired
service credentials and registry IDs. The report lists external plugins
as unsupported by the built-in integrations. Protect the configuration
and backups as you would the device credentials.

From the repository root with Python 3.11 or newer, run

```sh
hars plugin install ./plugins/apple_tv
python3 -m venv "$HARS_CONFIG/plugins/.data/apple_tv/.venv"
"$HARS_CONFIG/plugins/.data/apple_tv/.venv/bin/python3" -m pip install -r plugins/apple_tv/requirements.txt
```

Alternatively set `HARS_APPLE_TV_PYTHON` to an interpreter with pyatv installed.
Start hars. Imported entries connect automatically unless `start_off` is set.
For a new TV, open **Add integration → Apple TV**, enter its IPv4 address
and follow each on-screen PIN prompt. Each enabled protocol can request
its own code. Complete the sequence within five minutes. If the TV forgets
the pairing or changes address, remove the old entry before adding it again.

## Controls and checks on hardware

- The remote's **on/off** controls the connection. Use `remote.send_command`
  with `up`, `down`, `left`, `right`, `select`, `menu` or `home` to navigate.
  A hold of at least one second requests the device's hold action on
  supported keys. Sequences are limited to 256 commands and 25 seconds
  of delays. Use `wakeup` and `suspend` for device power.
- Use the media player for sleep/wake, playback, seeking, volume, shuffle
  and repeat. Select a source by app name to launch it. Availability depends
  on the advertised features. Use `play_media` with type
  `app` for bundle IDs or `url` for app links, including custom schemes.
  Use type `video` for HTTP(S) media when AirPlay playback is available.
  Playback continues asynchronously. A successful request confirms dispatch.
- Check PIN setup and restart, app launch, navigation and volume. Start a
  track on the TV and check the title, position and paused state. Disconnect
  and reconnect the TV to check recovery. Check that imported automations
  still target the original entities.

Setup skips password-protected services, legacy DMAP and disabled services.
There is no automatic address update, local file streaming, media browser,
artwork proxy, options editor or in-place reauthentication. The plugin
uses the saved identifiers to check the device before applying credentials.

Run `python3 -m unittest discover -s plugins/apple_tv` with the dependency
installed for the offline pairing test. The regular script suite uses a mock.
