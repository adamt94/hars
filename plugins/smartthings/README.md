# SmartThings

This optional stdio plugin uses `pysmartthings` 4.0.1 and `aiohttp` 3.13.5,
the versions pinned by Home Assistant 2026.6.1. It supports Samsung smart
appliances (air conditioners, washers, dryers, dishwashers, refrigerators,
ovens, hoods, Jet Bot vacuums, soundbars), SmartThings hub devices (lights,
switches, fans, covers, locks, button events, sensors) and SmartThings
scenes.

## Install or migrate

Stop `hars` and set `HARS_CONFIG` to your configuration directory. If
migrating from Home Assistant 2026.6–2026.11, run `hars import` first so v3
`smartthings` config entries, device rows and entity IDs are preserved. Then
install the plugin and its Python virtual environment:

```sh
hars plugin install ./plugins/smartthings
python3 -m venv "$HARS_CONFIG/plugins/.data/smartthings/.venv"
"$HARS_CONFIG/plugins/.data/smartthings/.venv/bin/python3" -m pip install -r plugins/smartthings/requirements.txt
```

Alternatively set `HARS_SMARTTHINGS_PYTHON` to a Python 3.11+ interpreter
with `pysmartthings==4.0.1` and `aiohttp==3.13.5` installed.

For an imported OAuth2 entry that needs automatic refresh-token rotation,
create `$HARS_CONFIG/plugins/.data/smartthings/oauth.json` (mode `0600`)
with your SmartThings OAuth2 application credentials:

```json
{
  "client_id": "<your-client-id>",
  "client_secret": "<your-client-secret>"
}
```

Or export `HARS_SMARTTHINGS_CLIENT_ID` and `HARS_SMARTTHINGS_CLIENT_SECRET`.
Rotated tokens and active SSE subscription IDs are persisted mode `0600`
under `$HARS_CONFIG/plugins/.data/smartthings/entries/`.

During unload or shutdown, the host allows SmartThings up to 13 seconds
to finish an in-flight token exchange (10 seconds), save the replacement
and clean up its subscription (2 seconds). Allow at least 15 seconds for
plugin shutdown when configuring an external process supervisor.

## Setup in the UI

Open **Settings → Devices & services → Add integration → SmartThings**:

- **SSE push (SmartApp / OAuth2):** supply `installed_app_id` with either an
  `access_token` or OAuth2 refresh credentials (`refresh_token`, `client_id`
  and `client_secret`; supplying refresh credentials validates and rotates
  tokens automatically). The plugin creates a real-time SSE subscription for
  the selected SmartThings location and deletes it cleanly on unload or
  shutdown.
- **Personal Access Token (PAT):** supply a token from
  `https://account.smartthings.com/tokens` without `installed_app_id`. The
  plugin refreshes device status and health every 60 seconds (`poll_interval`
  option, minimum 15 seconds) and suppresses unchanged state updates so an
  idle home causes no host state writes.
- If your account has multiple SmartThings locations, a second step lets you
  pick which location to add.

## Scope and tests

Supported entity domains: `climate` (air conditioners, thermostats and
`INDOOR` heat-pump zones), `switch`, `light` (bulbs and appliance lamps),
`select`, `number`, `button`, `fan` (fans and smart range hoods), `cover`,
`lock`, `vacuum`, `media_player`, `scene`, `event`, `sensor` and
`binary_sensor`. Platforms not yet in `PluginEntityStore` (`time`, `update`,
`valve`, `water_heater`) remain outside this plugin's scope. Climate and
temperature sensor entities convert between device units and the home's
configured unit system (`.storage/core.config`), and cross-origin HTTP
redirects (including `URI` headers and 307/308 POST redirects) are rejected so
SmartThings credentials are never forwarded to another origin.

Run the offline parity tests with `python3 -m unittest scripts/test_smartthings.py`
and the loopback `pysmartthings` transport tests with
`PYTHONPATH=plugins/smartthings python3 -m unittest discover -s plugins/smartthings`.
