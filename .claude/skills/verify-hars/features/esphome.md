# ESPHome

A user adds an ESPHome device from **Settings > Devices & services > Add
integration** by typing its host and port (and its Noise encryption key or API
password when required). `hars` connects over TCP, creates the device and its
entities (`sensor`, `text_sensor`, `binary_sensor`, `switch`, `button`,
`number`, `select`, `light`, `cover`, `fan`, `lock`, `event`, `climate`, `media_player`), receives pushed state updates, forwards service
calls back to the device, marks entities `unavailable` (and status binary
sensors `off`) on unexpected disconnect, and keeps the entry working across restarts until
the user deletes it.

## Sub-features

- `esphome-add-ui` adds a plaintext ESPHome node through **Settings > Devices & services > Add integration > ESPHome** and shows its created device.
- `esphome-add-noise` adds a Noise-encrypted node (`Noise_NNpsk0_25519_ChaChaPoly_SHA256`), rejecting a wrong key with `invalid_psk` and succeeding with the right key.
- `esphome-entities` populates sensor, text sensor, binary sensor, switch, button, number, select, light, cover, fan, lock, event, climate and media player states and registry rows from `ListEntities` and `SubscribeStates`.
- `esphome-services` sends protobuf commands to the node on `switch.turn_on`, `button.press`, `number.set_value`, `select.select_option`, `light.turn_on`/`turn_off`, `cover.*`, `fan.*`, `lock.*`, `climate.*` and `media_player.*`, updating entity states from echoed responses.
- `esphome-disconnect` marks non-status entities `unavailable` and `is_status_binary_sensor` as `off` when the TCP connection drops, then recovers on reconnect.
- `esphome-actions` registers the node's own actions as `esphome.<node>_<action>`, sends their arguments and returns the node's answer.
- `esphome-device-calls` runs actions a node asks for only with `options.allow_service_calls` on, fires its `esphome.*` events either way, and sends the states it follows.
- `esphome-options` changes the entry's options from its gear; the node reconnects with them, and with `subscribe_logs` its log lines are in that of hars.
- `esphome-reauth` asks for attention for an entry whose node refuses its key, takes the right key and connects.
- `esphome-reconfigure` moves the entry to another port of the same node, and refuses another node.
- `esphome-persist` reconnects and restores live states after `$V stop && $V start`.
- `esphome-delete` removes the config entry and cleans up its entities without a restart.

## How to get to it (user POV)

- Settings > Devices & services (`/config/integrations/dashboard`) > `Add integration` > `ESPHome`, then fill `Host` and `Port` (and `Encryption key` or `Password` when prompted).
- Settings > Devices & services > `ESPHome` > open an entry to view devices/entities or delete the entry.
- Developer tools / REST `/api/services/{switch,button,number,select,light}/*` or entity controls on the dashboard.
- Config flow HTTP endpoints `/api/config/config_entries/flow` and `/api/config/config_entries/entry/<entry_id>`.

## Driving it with hars-verify

Preconditions:

- A fresh release run started with `$V up` and `$V doctor` OK. Then `eval "$($V env | grep -E '^(CONFIG|EVIDENCE)=')"`.
- A local fake ESPHome TCP server on `127.0.0.1:<port>` (for example, a small Python asyncio server using `scripts/vectors/esphome.py`'s framing or a standalone TCP responder) serving a plaintext node and/or a Noise-encrypted node; never touch a real LAN device.

- **Add via UI.** Open `/config/integrations/dashboard` in `$V browser`, click `Add integration`, search/select `ESPHome`, enter `127.0.0.1` and `<port>`, and submit. Capture before/after screenshots and ARIA snapshots; the created device appears in the confirmation dialog and under **ESPHome** on `/config/integrations/dashboard`.
- **Verify entities & states.** Run `$V api GET /api/states --save esphome-states` and `$V ws '{"type":"config/device_registry/list"}' --save esphome-devices`. All expected entities exist with live states and expected attributes; `core.config_entries` holds the `esphome` entry with `version: 1`, `minor_version: 1`, and `options.allow_service_calls: false`.
- **Expected sleep.** Set `has_deep_sleep=True` in the stand-in’s device
  info, report temperature and send `DisconnectRequest`. Check the temperature
  stays available while the status sensor reports `off`. A dropped TCP
  connection without that request should mark the temperature unavailable.
  Run `cargo test -p ha-integrations sleep_and_repeated_reports_match_ha`
  to check the live reporting timestamps (REST caches them).
- **Events.** Use the keypad from `sample_device_fixture` in `scripts/vectors/esphome.py`.
  Push an `EventResponse` for key 13001 on sub-device 101 with type `hold`.
  Run `$V api GET /api/states/event.study_desk_sub_keypad --until hold`.
  Reconnect and verify that the same timestamp returns.
- **Call services.** Run `$V api POST /api/services/switch/turn_on '{"entity_id":"<switch_entity>"}'`, `light/turn_on` (with `brightness` and `rgb_color`), `number/set_value`, `select/select_option`, and `button/press`. Verify the fake node received each command and `$V api GET /api/states/<entity> --until <expected>` reflects each echoed state.
- **Media player.** `media_player_fixture` in the same script has a node with three.
  `media_player.play_media` with a URL reaches the node as it is (no `ffmpeg`), and
  `media-source://` is refused. The device page shows its volume and play button.
- **Climate.** `climate_fixture` in the same script is a node with four thermostats.
  Serve it with `FakeESPHomeDevice(..., api_minor=14)`; the default 1.10 predates
  `feature_flags`, so hars then reads the legacy fields, as Home Assistant does.
  The `/climate` page has a card per thermostat; click one for mode, preset, fan and swing.
- **Noise encryption.** Start a Noise-encrypted fake node on `127.0.0.1:<enc_port>`, add it via `/config/integrations/dashboard` (or `POST /api/config/config_entries/flow`), verify a wrong PSK shows the invalid encryption key error and stays on `encryption_key`, and the valid 32-byte base64 PSK creates the entry and connects.
- **Disconnect & reconnect.** Drop the fake node's active TCP connection while rejecting reconnects briefly; verify `$V api GET /api/states/<sensor_entity> --until '"state":"unavailable"'` and the status binary sensor goes `"off"`. Re-enable connections and verify live states return.
- **Actions.** List a `ListEntitiesServicesResponse` among the fake node's `entities` (`run_user_actions` in the same script has one of each kind) and set its answer in `action_replies`. Its form is at Developer tools > Actions, but **Perform action** there fails for every action (hars has no `execute_script` command yet), so call it with `$V api POST '/api/services/esphome/<node>_<action>?return_response'` or an automation; the node gets an `ExecuteServiceRequest` (id 42).
- **Device calls.** Have the node send a `HomeassistantActionRequest` (id 35) for a real entity. An entry added in hars has the option off: the entity must not change, and the log says the call was rejected. Then turn it on under the entry's **Configure** (gear) and send it again.
- **Changed key.** Restart the encrypted fake node with another `noise_psk` and drop the connection. The entry is under *Attention required*; answer its form with a wrong key, then the right one.
- **Reconfigure.** Serve the same node (name and MAC) on a second port and use the entry's menu > **Reconfigure**.
- **Restart persistence.** Run `$V stop && $V start`, then `$V api GET /api/states/<sensor_entity> --until <expected_value> --save esphome-after-restart`. The entry reconnects automatically and states return.
- **Delete entry.** Delete the entry via the UI or `DELETE /api/config/config_entries/entry/<entry_id>`; verify the entry disappears from `config_entries/get` and its entities are removed without a restart.

## Gotchas

- `esphome` connects over plain TCP to whatever `host:port` you submit, so a real release binary works directly against `127.0.0.1:<port>` with no debug build or `HARS_DEV_*` flags needed.
- On disconnect, `is_status_binary_sensor` entities intentionally report `"off"` (available), NOT `"unavailable"`, matching Home Assistant 2026.6.1.
- The Add integration dialog lists `ESPHome` via `integration/descriptions` and `config_entries/flow_handlers`; verify `browser-errors.txt` has no unexpected console/page errors after completing the flow.
