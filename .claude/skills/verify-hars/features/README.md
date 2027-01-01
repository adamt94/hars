# hars verification map

This directory is the maintained source for verifying what a hars user can
do. Read this index, then use the matching feature file as the recipe. Paths
below are relative to the repo root; `$V` is
`.claude/skills/verify-hars/scripts/hars-verify` (see `../SKILL.md` for the
environment every shell needs).

## Baseline preconditions

- A release binary no older than the sources: `$V build`.
- `$V setup` has been run once (frontend + Playwright).
- A run started by you: `out=$($V up) && eval "$out"`, with the flags the
  feature file asks for, then `export HARS_RUN=<run>` in every later Bash
  call. Its login is `verify` / `verify-pass`.
- `$V doctor` ends with `doctor: OK`.
- Never drive port 8123 or any instance `$V runs` doesn't list.

## Driving conventions

- Start each recipe from a fresh `up` unless it says otherwise.
- An automation runs after the state change that triggers it, not before
  the POST returns, and its actions after `last_triggered` is set: check
  each effect with `$V api GET … --until TEXT` or `$V ws --until TEXT …`,
  never a bare read or a fixed sleep.
- Browser steps use Playwright role locators (`getByRole(role, { name, exact: true })`)
  through `$V shot`, `$V browser`, or a shipped journey in `scripts/journeys/`.
- API steps use `$V api` (REST) and `$V ws` (WebSocket), the same endpoints
  the frontend and the iOS app call.
- Change state the way a user's device would: `POST /api/states/<entity>`
  stands in for a sensor reporting, as the companion app's sensors do.
- No real network, devices or accounts. A journey that needs one reports a
  failure with the reason; it is never swapped for an easier path.

## Proof and skip reporting

- Capture the action and the resulting state: screenshots and ARIA
  snapshots of before and after, plus `--save` transcripts.
- Check every side effect a second way: the file on disk, the state over
  REST, the log line, the logbook, and persistence across `$V stop` / `$V start`.
- Read `browser-errors.txt`; anything beyond the known noise listed in
  `../SKILL.md` is a finding.
- Record the feature file, sub-feature IDs and entry points used in
  `$EVIDENCE/PROOF.md`, one line per sub-feature with its evidence files
  and verdict.
- Report an entry point you couldn't drive with the command tried and the
  unmet precondition. Never report it as verified through another path.

## Feature entry contract

Each feature file starts with an H1 and one paragraph on the user-visible
behaviour, then exactly four H2 sections in this order: `Sub-features`
(short IDs, one line each), `How to get to it (user POV)` (every entry
point), `Driving it with hars-verify` (starts with `Preconditions:`, then
labelled bullets pairing an action with an exact command and the observable
result), `Gotchas`. Keep implementation details out; name only user paths,
stable handles, required state, commands and observable proof.

## Features

- [Onboarding and login](./onboarding-and-login.md): the first-run screens, the login page, tokens, REST and WebSocket access.
- [Automations](./automations.md): YAML automations, creating one in Settings, triggering, enabling/disabling, reload, persistence.
- [Activity and history](./activity-and-history.md): the logbook (Activity) and History pages, and their WebSocket feeds.
- [States and services](./states-and-services.md): entity states, service calls and live events, as dashboards and the phone app use them.
- [Import from Home Assistant](./import.md): `hars import` of an HA 2026.6–2026.11 config folder, dry run first.
- [ESPHome](./esphome.md): adding plaintext and Noise-encrypted ESPHome nodes from Settings, live entity states, service calls, disconnect/reconnect, restart persistence, and entry removal.
- Tuya QR login runs offline with `cargo test --locked -p ha-integrations login_matches_ha_and_starts_the_entry`. It checks the user code form, rejected code, replacement QR, saved credentials and entry setup against `scripts/vectors/tuya_flow.py`. Use `cargo test --locked -p ha-api the_dialog_lists_what_can_be_added` for the Settings picker. Run `cargo test --locked -p ha-integrations refused_login_reauthenticates_only_the_failed_entry` for reauthentication, entry removal and reload. Never scan a real account's QR. For the devices, `cargo test --locked -p ha-integrations devices_match_ha` compares 61 of them with HA; to see them in the UI, run `scripts/vectors/tuya.py --serve 127.0.0.1 HTTP_PORT MQTT_PORT crates/ha-integrations/src/tuya/vectors/devices.json` (it prints the commands it gets) and seed a `tuya` entry whose `endpoint` is `http://127.0.0.1:HTTP_PORT`.
- [Bluetooth and BTHome](./bluetooth.md): a BTHome sensor and button heard by an ESPHome Bluetooth proxy, against a stand-in on loopback.
- [TP-Link](./tplink.md) for local discovery, P110M authentication and meter readings, and Kasa and Tapo stand-ins.
- [HomeKit Device and Bridge](./homekit.md): a paired accessory's switch, lamp and sensors, pushes, reconnecting and unpairing, against a HAP-python bridge on loopback. And the bridge: pairing with it, writes, pushes, a restart and unpairing, against aiohomekit on loopback.
- [Matter](./matter.md) covers setup, push updates, control and reconnect.
- [Z-Wave JS](./zwave_js.md) covers manual setup and Binary Switch control.
- [Google Cast](./cast.md): adding it from Settings, what a TV plays, controls, `play_media`, reconnect and deletion, against stand-ins in a debug build.
- [MQTT](./mqtt.md): adding a broker from Settings (connection test, credentials, advanced options, one broker only) and discovered entities from it.

Not mapped yet:

- **SwitchBot IR climate** can be checked offline with
  `cargo test --locked -p ha-integrations climate_in_fahrenheit_matches_ha`.
  For a debug run set `HARS_DEV_SWITCHBOT_HOST` to a loopback stand-in that
  lists the DIY remote, select US customary units and add SwitchBot Cloud.
  Check the target starts at 70°F with limits 45–95°F. Set 72°F via
  `climate.set_temperature` and check the stand-in receives `22,4,1,on`.
  Restart and compare the restored target with HA's behavior in
  [the integration guide](../../../../docs/INTEGRATIONS.md#switchbot-cloud).
- **Devices & services** (adding Philips Hue, LIFX and SwitchBot Cloud from
  Settings). It needs a debug build and a 127.0.0.1 stand-in for each
  service (CONTRIBUTING.md, `HARS_DEV_*`); no stand-in ships in the repo yet.
- **Companion app** registration and push notifications (`/api/mobile_app/…`).
- **Plugins** (`hars plugin install|list|remove`).
