# VeSync

This optional plugin controls Levoit air purifiers through the VeSync cloud.
It uses `pyvesync` 3.4.2, the version pinned by Home Assistant 2026.6.1.

## What is supported

Every purifier that `pyvesync` 3.4.2 knows, such as the Core 200S, 300S,
400S and 600S, Vital 100S and 200S, and EverestAir:

- `fan`: on, off, the model's speeds and its modes (auto, sleep, turbo, pet)
- `sensor`: filter lifetime, air quality, PM1, PM2.5 and PM10
- `switch`: display and child lock

As in Home Assistant, a purifier gets the sensors and switches it has readings
for when the entry is set up. If it was offline then, reload the entry.

Readings are fetched every 60 seconds, Home Assistant's interval, which keeps
within VeSync's daily quota. A change made in the VeSync app can take that
long to show.

Not yet: night lights, firmware updates, and VeSync's other devices
(humidifiers, tower fans, bulbs, outlets, switches and air fryers).

## Install with Docker

hars's image has no Python, so the plugin runs beside it in its own container.
From a clone of this repository, with `HARS_CONFIG` set to your configuration
folder (`~/hars/config` with the installer):

```sh
mkdir -p "$HARS_CONFIG/plugins/vesync/translations"
cp plugins/vesync/plugin.sidecar.json "$HARS_CONFIG/plugins/vesync/plugin.json"
cp plugins/vesync/translations/en.json "$HARS_CONFIG/plugins/vesync/translations/"
docker build -t hars-vesync plugins/vesync
docker run -d --name hars-vesync --restart unless-stopped \
  -v "$HARS_CONFIG/plugins/run:/config/plugins/run" hars-vesync
docker restart hars
```

If the files belong to root, put `sudo` before `mkdir` and `cp`.

## Install without Docker

Stop hars, then install the plugin and its Python environment. It needs
Python 3.11 or later:

```sh
hars plugin install ./plugins/vesync
python3 -m venv "$HARS_CONFIG/plugins/.data/vesync/.venv"
"$HARS_CONFIG/plugins/.data/vesync/.venv/bin/python3" -m pip install -r plugins/vesync/requirements.txt
```

Or set `HARS_VESYNC_PYTHON` to an interpreter that has the requirements.

## Add your account

Add the purifier to the VeSync app first. Then open **Settings → Devices &
services → Add integration → VeSync** and enter the app's email and password.
Two-factor sign-in has to be off. As in Home Assistant, the password is kept
in `.storage/core.config_entries`.

A `vesync` entry imported from Home Assistant keeps its entity ids, and starts
once the plugin is installed. If your password changes, remove the entry and
add it again.

## Tests

`python3 -m unittest scripts/test_vesync.py` compares the plugin with results
from Home Assistant's own code (`scripts/vectors/vesync.py`). With the
requirements installed, `python -m unittest discover -s plugins/vesync` runs
the real `pyvesync` against a stand-in for VeSync's cloud.
