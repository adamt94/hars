# Bluetooth and BTHome

A user with an ESPHome Bluetooth proxy adds a BTHome sensor or button from
Settings. hars has the proxy listen while the form looks, lists what it
heard, and from then on the sensor's readings are entities.

## Sub-features

- `look` The BTHome form listens for 10 s and lists the devices it heard.
- `readings` The sensor's temperature follows what it advertises.
- `press` A button press shows on the event entity.
- `idle` The proxy only sends advertisements while something needs them.
- `key` An encrypted device asks for its key.
- `restart` The last readings are there after a restart.

## How to get to it (user POV)

Settings > Devices & services > Add integration > ESPHome (the proxy), then
Add integration > BTHome. The scanning mode is in the ESPHome entry's
**Configure**.

## Driving it with hars-verify

Preconditions: A fresh run started with `$V up`. On loopback, run
`python3 .claude/skills/verify-hars/scripts/bluetooth-proxy.py`, which prints
what hars asks of it and takes commands on port 16054. Add an ESPHome entry
for `127.0.0.1`, port 16053.

- **idle** The stand-in prints no `subscribe` while there is no BTHome entry.
- **look** Pick BTHome in the Add integration dialog. The stand-in prints
  `subscribe` and `mode 0801` (active), and after 10 s the form lists
  `BTHome sensor 18B2`. Submit it.
- **readings** `echo 'temp 19.25' | nc 127.0.0.1 16054`, then
  `$V api GET /api/states/sensor.bthome_sensor_18b2_temperature --until 19.25`.
- **press** `echo press | nc 127.0.0.1 16054`, then
  `$V api GET /api/states/event.bthome_sensor_18b2_button --until '"event_type":"press"'`.
- **restart** `$V stop`, `echo silent | nc 127.0.0.1 16054`, `$V start`: the
  entity is there, unavailable until the sensor is heard again.
- **idle** Delete the BTHome entry: the stand-in prints `unsubscribe`.
- **key** Start the stand-in with
  `--key 231d39c1d7cc1ab1aee224cd096db932` (it needs `cryptography`) and add
  the sensor: a wrong key is refused on the form.

## Gotchas

- Nothing here uses the computer's own Bluetooth.
- A device that is silent becomes unavailable after up to 15 minutes, as in
  Home Assistant. `cargo test -p ha-integrations bluetooth` covers that with
  a simulated clock.
