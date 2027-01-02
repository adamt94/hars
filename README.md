<h1 align="center">
  <img src="docs/assets/banner.svg" width="880" alt="hars: Home Assistant's core, rebuilt in Rust. Your whole smart home in about 11 MiB of memory.">
</h1>

hars runs your smart home on a Raspberry Pi, mini PC or NAS using the
official Home Assistant dashboard and iPhone app. On the same home,
[hars used 11 MiB of memory compared with Home Assistant’s 203 MiB](docs/perf/RESULTS.md#reference-install-again-2026-11-20).

**Already running Home Assistant?** [Try hars alongside it in shadow mode](docs/SHADOW.md)
or [move an existing setup](docs/MIGRATE.md) before installing.

## What works today

hars is early software for use on your home network. You can control
devices, view history, create automations in the browser or YAML, and
receive notifications on your iPhone. Use `iif` in a notification template
to choose a message based on a sensor reading. Use `if`, `then` and optional
`else` in YAML to choose which actions run.

### Integrations

- Use **Energy** to track consumption and cost, including
  [Octopus half-hour readings](docs/INTEGRATIONS.md#energy-dashboard).
  Hourly statistics survive history cleanup.

- Add **BTHome, ESPHome, Google Cast, Philips Hue, LIFX, Matter, MQTT, Octopus Energy UK, Shelly, SwitchBot Cloud, Tuya, VeSync and Z-Wave** in Settings. SwitchBot air conditioners show and accept temperatures in the home’s unit.
- With the `tplink` feature, add or import Kasa and Tapo plugs, switches, fans, dimmers, bulbs and strips over XOR, KLAP or SMART AES.
- [HomeKit Device](docs/INTEGRATIONS.md#homekit-device) and [HomeKit Bridge](docs/INTEGRATIONS.md#homekit-bridge) are included by default. Pair accessories directly or import them from Home Assistant. Add a bridge in Settings to control selected devices with Apple Home and Siri.
- Add or import online Shelly Gen1 single-relay switches and plugs for local control and metering.
- Add MQTT brokers with verified TLS in Settings or import a broker with a custom CA certificate.
- Set an MQTT thermostat's mode, power, temperature and fan speed, and see its current temperature and activity.
- Control MQTT lights that use the default, JSON or template schema, including brightness, colour, colour temperature and effects.
- Lock or unlock a door, move and tilt a cover, or control a fan's power, speed, preset, oscillation and direction through MQTT discovery.
- Trigger automations directly from MQTT topics and filter messages by text or JSON fields.
- Pair and control [Android TV Remote](plugins/androidtv_remote/README.md) devices with the optional local Python plugin.
- Pair [Apple TV](plugins/apple_tv/README.md) and control playback, apps and navigation with the optional local Python plugin.
- Control [DLNA renderers](plugins/dlna_dmr/README.md) with local playback commands and UPnP events.
- Pair [Samsung TVs](plugins/samsungtv/README.md) for local media controls, remote keys and Wake-on-LAN.
- Pair [LG webOS TVs](plugins/webostv/README.md) for local media controls, live state updates and optional Wake-on-LAN.
- Control [Sonos speakers](plugins/sonos/README.md), groups, favorites and queues with the optional local Python plugin.
- Monitor [Home Connect appliances](plugins/home_connect/README.md) after import. Pause, resume or stop programs and open supported doors.
- Control [SmartThings appliances, hub devices and scenes](plugins/smartthings/README.md) with SSE push or Personal Access Tokens via the optional Python plugin.
- Show a message in the sidebar's notification panel from an automation.
- Display still images from plugins on dashboards, including maps and snapshots.
- Trigger automations from MQTT, ESPHome and plugin event entities, including repeated presses of the same button.
- Run the actions an ESPHome device defines, send it the states it follows, and keep readings available during scheduled deep sleep.
- Change an ESPHome device's address, key, password and options without adding it again.
- Control an MQTT vacuum, send messages to a notification panel, and recover unexpired sensor readings after a restart.
- Use MQTT buttons and scenes, choose a device mode with a select, or set a number from a dashboard or automation.
- Read JSON sensor messages in automation templates with `from_json` and set a fallback for invalid messages.
- Group YAML automation steps with `sequence` to run them in order or disable the whole group.
- See what your Chromecasts, Google Home speakers and Android TVs are playing, control playback and volume, and play a sound file, radio station or playlist on them from an automation. Cast discovery retries if the network is down at startup.
- Control **Tuya** and Smart Life lights, thermostats, blinds, fans, vacuums, plugs and more, and see their sensors.
- Renew a refused Tuya login in Settings.
- Control **Levoit Core** air purifiers through VeSync, and see their air quality and filter life.
- Get local weather, sunrise and sunset times, and see who’s home.
- Format dates in reminders with `{{ now().day | ordinal }}` for days like “1st” and “23rd”.

[Check your devices and supported features](docs/INTEGRATIONS.md) before
switching. hars doesn’t support HACS, remote access, scripts, blueprints
or templated delays yet. Use `delay: 30` to wait 30 seconds.
The Android app is untested.

## Get started

Use a 64-bit computer that stays on. The installer runs hars in Docker
and can help install Docker if needed. Prefer to run without Docker?
[Build hars on Linux or macOS](docs/NATIVE.md).

**Linux or macOS** · Open Terminal

```sh
curl -fsSL https://raw.githubusercontent.com/adamt94/hars/main/install.sh | sh
```

**Windows** · Open PowerShell

```powershell
irm https://raw.githubusercontent.com/adamt94/hars/main/install.ps1 | iex
```

1. Open the address the installer prints, usually [localhost:8123](http://localhost:8123)
   on the same computer.
2. Create your account and set your home’s location.
3. Go to **Settings → Devices & services → Add integration**. On macOS
   and Windows, you may need to enter a LIFX bulb’s IP address.

Run the command again to update. Your settings stay in `~/hars/config`.
New installs use `stable`. Updates keep your existing image, including
`latest` (every build from `main`). [Choose a channel or pin a release](docs/INSTALL.md#install-a-specific-version).
For Apple Home and Siri, use host networking on Linux.

## Move from Home Assistant

hars can import logins, dashboards, supported devices and YAML automations
from **Home Assistant 2026.6 through 2026.11**. History starts fresh.
hars uses the 2026.6.1 interface, so newer dashboard cards and automations
may need changes.

**Use a copy of your configuration and stop Home Assistant before starting
hars.** Otherwise both systems could run the same automations.
[Follow the migration guide](docs/MIGRATE.md).

## Help and updates

[Installation and backups](docs/INSTALL.md) ·
[Troubleshooting](docs/INSTALL.md#troubleshooting) ·
[Releases](https://github.com/adamt94/hars/releases) ·
[Roadmap](docs/ROADMAP.md) ·
[Report a bug](https://github.com/adamt94/hars/issues/new/choose) ·
[Report a security issue](SECURITY.md)

hars is an independent [open source project](LICENSE), unaffiliated with
Home Assistant, the Open Home Foundation or Nabu Casa.
[Documentation](docs/README.md) · [Contributing](CONTRIBUTING.md) · [Notices](NOTICE)
