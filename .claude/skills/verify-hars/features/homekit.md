# HomeKit Device

Build with `--features homekit`; a default build doesn't have the
integration. The stand-in is a HomeKit bridge on 127.0.0.1 that is already
paired with the entry it writes. It needs HAP-python 5.0.0 in a virtual
environment. An entry has hars look for accessories on the network (mDNS):
use a debug build with `HARS_DEV_HOMEKIT=9`, and it asks nobody.

```sh
mkdir -p "$SEED"
mkfifo "$SEED.in"; exec 9<>"$SEED.in"
python .claude/skills/verify-hars/scripts/homekit-accessory.py 19950 "$SEED" < "$SEED.in" &
export HARS_DEV_HOMEKIT=9 HARS_BIN=target/debug/hars
$V up --seed "$SEED"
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

Pairing needs a debug build, which looks for accessories at a stand-in for
the mDNS group on 127.0.0.1 with `HARS_DEV_HOMEKIT`:

```sh
python .claude/skills/verify-hars/scripts/homekit-accessory.py 19950 "$STATE" 19951 &
export HARS_DEV_HOMEKIT=19951 HARS_BIN=target/debug/hars   # before $V up
```

1. Add integration > HomeKit Device lists "Stand-in Bridge (Bridge)". Type
   a wrong code: "Incorrect HomeKit code". Then 031-45-154: the entry has 7
   devices, and its entities work.
2. Start the stand-in again on another port with the same `$STATE`: the
   entities work within a minute, and `AccessoryPort` in
   `core.config_entries` is the new one.
3. With the entry there, stop the stand-in, delete its `accessory.state` and
   start it: it can be paired again, and the new entry replaces the old.
4. With the entry there, write `more` to the stand-in: `switch.second_plug`
   appears at once and works, and the other entities keep their states. Write
   `less`: the switch goes, and its device can be deleted on its page.

# HomeKit Bridge

The stand-in for Apple Home is `homekit-controller.py`, on aiohomekit 3.2.20
in a virtual environment. A release build listens on the network and
announces itself there: use a debug build with `HARS_DEV_HOMEKIT=9`, whose
bridge listens on 127.0.0.1 only.

The entities it serves are those of the paired stand-in above: start
`homekit-accessory.py 19950 "$SEED"` first.

```sh
C=.claude/skills/verify-hars/scripts/homekit-controller.py
python $C seed "$SEED" 21964
export HARS_DEV_HOMEKIT=9 HARS_BIN=target/debug/hars
$V up --seed "$SEED"
mkfifo "$SEED.in"; exec 9<>"$SEED.in"
python $C run 21964 < "$SEED.in" > "$SEED.out" &
```

1. Notifications in the sidebar has "HomeKit Pairing" with a code. Settings
   shows a HomeKit Bridge entry.
2. `echo "pair 111-22-333" >&9`: refused. `echo "pair CODE" >&9` with the
   code shown: `$SEED.out` lists the bridge, Plug, Lamp, Blind, Heating and
   three sensors, and the notification goes away.
3. `echo "set Plug 25 true" >&9`: `switch.plug` is `on`. Switch it off
   in the UI: `$SEED.out` has `told` with the new value at once. `echo "set
   Blind 7C 40" >&9`: `cover.blind` is at 40%. `echo "set Heating 35 23" >&9`:
   the stand-in accessory prints 23, as nobody sees it on a thermostat that
   is off.
4. Restart hars and `echo list >&9`: the same accessories with the same
   numbers, without pairing again.
5. `$V api POST /api/services/homekit/reset_accessory
   '{"entity_id":"switch.plug"}'`: `echo list >&9` has no Plug for 10
   seconds, then the same one with the same numbers.
   `homekit.unpair` with the bridge's device id: a code is shown again, and
   the stand-in is no longer let in. Pair it with the new code.
6. `echo unpair >&9`: a code is shown again. Delete the entry: the port is
   closed, and `.storage` has no `homekit.*` file left.

A bridge added in Settings: `$V browser` with
`scripts/journeys/homekit-bridge.mjs` adds one with the usual domains, shows
its QR code among the notifications and opens its options. It listens on
the first free port from 21064: `python $C run 21064` pairs with it, with the
code of its own notification.
