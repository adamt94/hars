# Home Connect

This optional plugin reads an imported Home Assistant 2026.6.1 Home Connect
entry. It uses one cloud event stream per account. It reports connectivity
for every appliance and exposes the binary sensors the appliance supports,
including remote start permission, charging state and refrigerator doors.
Status sensors include operation and door states, camera and map selection,
battery level, coffee counters and oven temperature. Supported appliances
also report program progress and estimated finish time. These readings
are available during delayed start, running, pause and finished states.
Event sensors such as door alarms and program completion start disabled.
Enable them in the entity registry and reload the entry to receive updates.

## Buttons

Use the device page or call `button.press` on the entity. Home Connect
reports whether an appliance supports Open door, Partly open door, Pause
program and Resume program. Resume can also appear when a program pauses.
Appliances with program support have a Stop program button.

Commands require the application's control permissions. Pressing a door
button can physically open the appliance. If a command times out, check
the appliance before pressing again. The plugin does not retry writes.

## Installation

Stop hars and import the Home Assistant configuration first. Set
`HARS_CONFIG` to the imported directory. Use Python 3.13 or newer.

```sh
hars plugin install ./plugins/home_connect
data="$HARS_CONFIG/plugins/.data/home_connect"
mkdir -p "$data"
python3 -m venv "$data/.venv"
"$data/.venv/bin/python" -m pip install -r plugins/home_connect/requirements.txt
```

Create `oauth.json` under that data directory with permissions `0600`.
Use the imported entry's `data.auth_implementation` as the outer key
and the credentials of the application that issued its token. Add a key
for each application. Omit `client_secret` for a public client.

```json
{
  "<auth_implementation>": {
    "client_id": "<application ID>",
    "client_secret": "<application secret>"
  }
}
```

Restart hars. The plugin saves refreshed tokens to private files in the
same directory. Protect it with the same care as the imported config.
Allow at least 15 seconds for shutdown so an exchange can finish.
Reimporting a new token supersedes the old cache.

## Current scope

This version supports imported v1 entries, sensors, binary sensors and
command buttons. Browser authorization, other controls and custom services
are still pending. A depaired appliance becomes unavailable. Its registry
rows remain until removed by the user. Tests use simulated appliances.

Run `python3 -m unittest discover -s scripts -p test_home_connect.py` for
offline parity tests. Run `"$data/.venv/bin/python" -m unittest discover -s plugins/home_connect`
for the SDK tests with an in-memory HTTP transport.
