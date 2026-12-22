# MQTT

A user adds their MQTT broker from **Settings > Devices & services > Add
integration > MQTT** by typing its address and port (and a user name and
password if the broker wants them). `hars` tests the connection the way Home
Assistant's `try_connection` does before it saves the entry, then connects,
subscribes to the discovery prefix and creates the entities devices announce
there (`sensor`, `binary_sensor`, `event`, `button`, `scene`, `select`, `number`, `lock`, `cover`, `fan`, `climate`, `vacuum`, `notify`, `switch`, basic, JSON or template `light`). Only one
broker can be added.

## Sub-features

- `mqtt-add-ui` adds a broker through the Add integration dialog; the entry shows on the MQTT page as loaded.
- `mqtt-credentials` sends the typed user name and password in the test `CONNECT` and keeps them in the entry.
- `mqtt-cannot-connect` shows `cannot_connect` when nothing listens or the broker refuses the credentials; the form then has no fields (Home Assistant's behaviour) and an empty submit brings them back.
- `mqtt-advanced` offers client ID, keepalive and broker certificate validation (Off or Auto).
- `mqtt-single` refuses a second MQTT flow: the reply is HA's abort (`reason: single_instance_allowed`, `translation_domain: homeassistant`). The pinned frontend only loads `mqtt`'s config translations for that dialog, so it shows the bare key `single_instance_allowed`, as it would on Home Assistant.
- `mqtt-climate` controls mode, power, target temperature and fan mode, and reports current temperature and action.
- `mqtt-template-lights` renders one command per light service call and reads power, brightness, colour, temperature and effect from one report.
- `mqtt-basic-lights` controls lights using separate power, brightness, colour and effect topics.
- `mqtt-actuators` locks a door, moves and tilts a cover (including position and tilt topics) and controls a fan (power, speed percentage, presets, oscillation and direction).
- `mqtt-controls` selects an option, sets a number and restores optimistic values on restart.
- `mqtt-vacuum` reports activity and sends cleaning, speed and custom commands.
- `mqtt-notify` publishes messages and restores the last send timestamp.
- `mqtt-recovery` restores unexpired sensor and binary sensor readings.
- `mqtt-reset` renders the last reset separately from a total sensor's value.
- `mqtt-trigger` listens on a wildcard topic and filters JSON before calling an action.
- `mqtt-events` shows live button events and ignores retained replays.
- `mqtt-tls` imports an encrypted broker connection and checks its certificate before sending MQTT packets.
- `mqtt-discovery` creates an entity from a retained discovery message published to the broker after the entry is added.

## How to get to it (user POV)

For `mqtt-trigger`, seed a loopback broker entry and the hall door automation
from `docs/INTEGRATIONS.md` in `automations.yaml` (include it from
`configuration.yaml`). Check the broker subscribes to `hall/+/state`.
Publish `{"door":"shut"}` then `{"door":"open"}` at QoS 1 on `hall/a/state`.
Only the second should update `last_triggered` and publish to `alerts/open`.
Save the automation state and broker packets. Turn the automation off and
back on through the REST services and verify unsubscribe, silence while off,
then resubscribe and one new publication. A server built without default
features should leave the automation unavailable and never connect.


- Settings > Devices & services (`/config/integrations/dashboard`) > `Add integration` > `MQTT`, then fill `Broker` and `Port` (and `Username`/`Password`), or tick `Advanced options` first.
- Settings > Devices & services > `MQTT` to see or delete the entry.
- Use the climate, light, lock, cover, fan, select and number controls on a dashboard or call their services in Developer Tools > Actions.
- Import a TLS broker with `hars import` from a Home Assistant copy.
- Config flow HTTP endpoints `/api/config/config_entries/flow` and `/api/config/config_entries/flow/<flow_id>`.

## Driving it with hars-verify

Preconditions:

- For a custom CA use the separate import run below. For the other checks use a fresh release run started with `$V up` and `$V doctor` OK. Then `eval "$($V env | grep -E '^(CONFIG|EVIDENCE)=')"`.
- A local broker on `127.0.0.1:<port>`: run the `Broker` class from `scripts/vectors/mqtt.py` (or `Refusing` from `scripts/vectors/mqtt_flow.py` to refuse credentials) under a Python with paho-mqtt 2.1.0. Never point a run at a real broker.

- **Add via UI.** Open `/config/integrations/dashboard` in `$V browser`, click `Add integration`, search/select `MQTT`, enter `127.0.0.1` and `<port>`, and submit. Capture screenshots before and after; the success dialog appears and `MQTT` is listed on `/config/integrations/dashboard`. `core.config_entries` holds an `mqtt` entry with `version: 2`, `minor_version: 1`, `data.protocol: "5"`.
- **Credentials.** Repeat on a fresh run with a user name and password; the broker's log shows them in the test `CONNECT` followed by a `DISCONNECT`, then the client's own `CONNECT`.
- **Cannot connect.** Submit a port nothing listens on: the dialog shows "Failed to connect" and no fields; press Submit once to get the fields back.
- **Advanced.** Tick `Advanced options` and submit: `Client ID` and `Keep alive (seconds)` appear. Leave **Broker certificate validation** at **Off** and submit with a client id. The entry stores the id without a certificate setting.
- **Auto TLS.** On a fresh run select **Auto** in the advanced form against a local test listener that closes after the first byte. Check that the listener receives a TLS handshake (0x16), the form shows "Failed to connect" and no entry is saved. There should be no plaintext retry.
- **One broker.** With an entry added, start the flow again (`POST /api/config/config_entries/flow {"handler":"mqtt"}`): it aborts with `single_instance_allowed`. The UI dialog shows that key untranslated (see above).
- **Discovery.** Publish a retained `homeassistant/sensor/test/config` message to the broker and check `$V api GET /api/states/sensor.<name> --until <state>`.

- **Climate.** Retain the hall config, availability and reports from
  `scenario_climate` in `scripts/vectors/mqtt.py`. Read `/api/states/climate.hall`
  with `$V api GET`. POST the scenario's four calls to `/api/services/climate/<service>`.
  Check the broker saw mode before temperature, then fan and both power
  payloads. The state should stay at heat until the broker sends feedback.
  Publish the new target, activity, fan mode and HVAC mode. Verify all four
  via REST and inspect the registry row with `config/entity_registry/get`.
  Switch to `us_customary` with `config/core/update`, then publish 20 on
  `hall/current`. Check for 68°F and limits of 50–86°F in state and the
  same limits in the registry. A request for 77°F should publish `250.0`
  (25°C in tenths) on `hall/target/set`.
- **Template lights.** Retain the initial `panel`, `desk` and `strip` configs
  and the first `panel/state` report from `scenario_template_lights` in
  `scripts/vectors/mqtt.py`. Check `$V api GET /api/states/light.panel` for
  4000 K and the wave effect. Run the panel's on and off calls from
  `template_lights.json`. Check both broker payloads and verify that the
  panel still shows its reported state. Run
  `$V api POST /api/services/light/turn_on '{"entity_id":"light.desk","brightness":100,"color_temp_kelvin":3500,"effect":"pulse"}'`.
  Expect `100:3500:pulse` on `desk/set`. Set `light.strip` to HS [30, 100]
  and brightness 128, then check its command for RGB [128, 64, 0].
  After `$V stop && $V start` check `$V api GET /api/states/light.desk --until pulse`
  and `$V api GET /api/states/light.strip --until 128` for the restored values.
- **Basic lights.** Use `scenario_basic_lights` in `scripts/vectors/mqtt.py`.
  Retain the discovery configs and wait for the broker to receive each
  state subscription before sending its first report. Call the listed
  `light.turn_on` and `light.turn_off` services. Check the order and payloads
  on the loopback broker against `basic_lights.json`. Check `light.shared`
  for the three attributes from one message. Restart the server while
  `light.desk` is on and check that its brightness and kelvin value return.
- **Vacuums and notifications.** Retain the initial robot and panel configs
  in `scenario_devices` and send `online` to `robot/online`. Send a cleaning
  report to `robot/status`. Check `vacuum.robot` via REST, call
  `vacuum.start`, `vacuum.set_fan_speed` and `vacuum.send_command` and check
  the three broker topics. Call `notify.send_message` on `notify.panel`,
  verify the `show=` prefix and check that the timestamp survives restart.
- **Recovery and reset.** Retain only discovery for the meter, door and
  energy sensor in `scenario_recovery`. Send the three readings without
  retain and check the energy reset offset. Restart hars and verify
  `sensor.meter` and `binary_sensor.door` recover their previous states.
- **Events.** Retain the discovery message for `event.remote` from
  `scenario_events` in `scripts/vectors/mqtt.py` and retain a `single`
  event on `remote/key`. Publish `{"event_type":"double","key":2}`
  twice on that topic without retain. After each, run
  `$V api GET /api/states/event.remote --until '"event_type":"double"'` and check
  that the timestamp advances. Restart with `$V stop && $V start` and
  verify that replaying the retained payload leaves the last time intact.

- **Buttons and scenes.** Publish the button and scene configs from
  `scenario_actions` in `scripts/vectors/mqtt.py` and send `online` to
  `panel/status`. Call `button.press` on `button.reset` and `scene.turn_on`
  on `scene.movie` through the REST API. Check both states are UTC
  timestamps and the broker received `PRESS` on `panel/reset` and
  `cinema` on `panel/scene` (QoS 1, retained). Take the button offline
  and online again and check it still shows the same time.

- **Locks, covers and fans.** On the local broker retain a discovery
  message for each of `lock.gate`, `cover.shade` and `fan.desk`. Use
  `homeassistant/<domain>/<name>/config` and
  `{"name":"<name>","cmd_t":"<name>/set"}`. Read each with
  `$V api GET /api/states/<entity_id>`. Expect unlocked, unknown and
  unknown respectively. Run
  `$V api POST /api/services/lock/lock '{"entity_id":"lock.gate"}'`,
  `$V api POST /api/services/cover/open_cover '{"entity_id":"cover.shade"}'`
  and `$V api POST /api/services/fan/turn_on '{"entity_id":"fan.desk"}'`.
  Check for `LOCK`, `OPEN` and `ON` on the three command topics and repeat
  the GETs for locked, open and on. After `$V stop` and `$V start` the
  retained discovery messages recreate the three initial states.

- **Select and number.** Retain the `speed` and `target` announcements from
  `scenario_controls` in `scripts/vectors/mqtt.py` on the local broker.
  Check `$V api GET /api/states/select.speed --until unknown` and
  `$V api GET /api/states/number.target --until unknown`. Run
  `$V api POST /api/services/select/select_last '{"entity_id":"select.speed"}'`
  and `$V api POST /api/services/number/set_value '{"entity_id":"number.target","value":7.5}'`.
  Check the broker received `fast` on `speed/set` and `7.5` on `target/set`.
  Repeat both GETs with `--until fast` and `--until 7.5`, then run `$V stop`
  and `$V start` and repeat the GETs again.

- **Imported TLS broker.** Use the `mqtt.py` virtual environment and OpenSSL 3
  or later. Follow [Import](import.md) through creating the synthetic
  `$SRC` with its verifier login. Before importing, run the following in
  that shell. Wait for `ready` in `broker.txt` before the import.

  ```sh
  python -I .claude/skills/verify-hars/scripts/mqtt-tls.py "$SRC" custom > "$EVIDENCE/broker.txt" &
  broker=$!
  ```

  Run `$V cli -- import "$SRC"`, then `$V start && $V doctor`.
  Check `$V api GET /api/states/sensor.tls_probe --until ready --save before`.
  Run `$V api POST /api/services/mqtt/publish '{"topic":"probe/state","payload":"received","qos":1}' --save publish`
  and `$V api GET /api/states/sensor.tls_probe --until received --save after`.
  The broker log should show two `TLS CONNECT 5` lines (upgrade test and
  session) and `probe/state received`. Run `$V down` and `kill "$broker"`.
  Repeat on fresh runs with `auto` (untrusted issuer) and `mismatch`
  (wrong host) instead of `custom`. After startup check
  `$V api GET /api/states/sensor.tls_probe --save missing` returns 404.
  Neither broker should receive a CONNECT. After cleanup check `hars.log`
  for the corresponding certificate error.

## Gotchas

- The test connection uses a random 22-character client id unless one is given, keepalive 60 and no will, exactly as paho's defaults in HA's `try_connection`.
- The **Advanced options** switch has no accessible name in the ARIA tree; find it by its label text, not by role.
- After a failed test the form really has no fields; that is Home Assistant 2026.6.1's behaviour, not a hars bug.
- WebSockets, client certificates and insecure TLS stop entry setup. An entry can be loaded while certificate verification prevents the broker connection.
