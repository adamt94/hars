# HomeKit Device

Build with `--features homekit`; a default build doesn't have the
integration. The stand-in is a HomeKit bridge on 127.0.0.1 that is already
paired with the entry it writes. It needs HAP-python 5.0.0 in a virtual
environment; nothing is sent to the network.

```sh
mkdir -p "$SEED"
mkfifo "$SEED.in"; exec 9<>"$SEED.in"
python .claude/skills/verify-hars/scripts/homekit-accessory.py 19950 "$SEED" < "$SEED.in" &
$V up --seed "$SEED"        # HARS_BIN: the binary with the feature
```

1. `GET /api/states`: `switch.plug` with `outlet_in_use`, `light.lamp`,
   `sensor.room_temperature`, `sensor.room_humidity`, `sensor.room_battery`
   `climate.heating`, `cover.blind`, `event.remote` and an identify button
   for each accessory.
2. In Settings > Devices & services, open HomeKit Device: a bridge, and
   six devices connected through it.
3. Switch the plug, dim the lamp and pick a colour: the stand-in prints
   what it was sent, and the states follow.
4. `echo 23.4 >&9`: the temperature follows at once, not at the next poll.
5. Set the thermostat to heat at 22.5 °C and the blind to 40%: both are
   printed, and the states follow. `echo press >&9`: `event.remote` has the
   time and `single_press`; again, and it has the new time.
6. Stop the stand-in: after three polls (some 3 to 4 minutes) everything is
   `unavailable`. Start it again: it is back within a minute.
7. Delete the entry: the stand-in is unpaired (its `accessory.state` has no
   `paired_clients`), and the entities are gone.
