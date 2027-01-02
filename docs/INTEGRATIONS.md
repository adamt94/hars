# Supported and planned integrations

This page lists the integrations that hars runs today, the limits of each
one, and the integrations that are planned. The [roadmap](ROADMAP.md) is the
record of what is done. This page is the summary for users.

hars does not run Python. Home Assistant's own integrations, custom
components, and HACS integrations don't load in hars. Each integration is
ported to Rust and compiled into hars
([ADR 0005](adr/0005-integrations-compiled-in.md)). A port must give the same
states, attributes, and device requests as Home Assistant 2026.6.1, and its
memory and wakeup cost is measured before it merges.

## Supported today

For clients that use the REST or WebSocket API, open **Profile > Security**
to create, list or delete long-lived access tokens. Copy the token when it
is shown. The list only shows metadata. Deleting a token disconnects clients
using it.

| Integration | Domain | Connection | Add it by |
|---|---|---|---|
| [ESPHome](#esphome) | `esphome` | Local, pushed over TCP (plaintext or Noise) | The UI, or import |
| [Bluetooth](#bluetooth) | `bluetooth` | Local, heard by ESPHome Bluetooth proxies | Add the proxy as an ESPHome device |
| [BTHome](#bthome) | `bthome` | Local, pushed over Bluetooth | The UI, or import |
| [Android TV Remote](#android-tv-remote) | `androidtv_remote` | Local TLS with protobuf | Install the plugin after import or before PIN setup |
| [Apple TV](#apple-tv) | `apple_tv` | Local AirPlay, Companion and MRP | Install the plugin after import or before PIN setup |
| [DLNA Digital Media Renderer](#dlna-digital-media-renderer) | `dlna_dmr` | Local UPnP events and SOAP | Install the plugin after import or before URL setup |
| [Samsung TV](#samsung-tv) | `samsungtv` | Local WebSocket and Wake-on-LAN | Install the plugin after import or before pairing |
| [LG webOS TV](#lg-webos-tv) | `webostv` | Local WebSocket, optional Wake-on-LAN | Install the plugin after import or before pairing |
| [Sonos](#sonos) | `sonos` | Local UPnP events and SOAP | Install the plugin after import or before UI setup |
| [Home Connect](#home-connect) | `home_connect` | Cloud SSE push | Install the plugin after importing an account |
| [SmartThings](#smartthings) | `smartthings` | Cloud SSE push or PAT polling | Install the plugin after import or before token setup |
| [Google Cast](#google-cast) | `cast` | Local, found by mDNS, pushed over TLS | The UI, or import |
| [Philips Hue](#philips-hue) | `hue` | Local, pushed by the bridge | The UI, or import |
| [TP-Link Smart Home](#tp-link-smart-home) | `tplink` | Local, polled every 5 s | The UI, or import, with the `tplink` build feature |
| [HomeKit Device](#homekit-device) | `homekit_controller` | Local, pushed, and polled every 60 s | The UI, or import |
| [HomeKit Bridge](#homekit-bridge) | `homekit` | Local, pushed to Apple Home | The UI, or import |
| [LIFX](#lifx) | `lifx` | Local, polled every 10 s | The UI, or import |
| [SwitchBot Cloud](#switchbot-cloud) | `switchbot_cloud` | Cloud, polled every 600 s | The UI, or import |
| [Z-Wave](#z-wave) | `zwave_js` | Local push from Z-Wave JS Server | The UI, or import |
| [Matter](#matter) | `matter` | Local push from Matter Server | The UI, or import |
| [MQTT](#mqtt) | `mqtt` | Local, pushed by your broker | The UI, or import |
| [Octopus Energy UK](#octopus-energy-uk) | `octopus_energy_uk` | Kraken REST and GraphQL | The UI |
| [Shelly](#shelly) | `shelly` | Local CoIoT (selected Gen1 models) and WebSocket JSON-RPC (Gen2/3/4) | The UI, or import |
| [Tuya](#tuya) | `tuya` | Cloud, pushed over MQTT | UI or import |
| [VeSync](#vesync) | `vesync` | Cloud, polled every 60 s | UI or import |
| [Weather](#weather) | `met` | Cloud, fetched about once an hour | Onboarding |
| [Sun](#sun) | `sun` | None, calculated | On by default |
| [Companion app](#companion-app) | `mobile_app` | The app calls hars | Log in from the app |
| [Number helpers](#number-helpers) | `input_number` | None | Always on |
| [Counters](#counters) | `counter` | None | Always on |
| [Date and time helpers](#date-and-time-helpers) | `input_datetime` | None | Always on |
| [Dropdown helpers](#dropdown-helpers) | `input_select` | None | Always on |
| [Text helpers](#text-helpers) | `input_text` | None | Always on |
| [Button helpers](#button-helpers) | `input_button` | None | Always on |
| [Toggle helpers](#toggle-helpers) | `input_boolean` | None | Always on |
| [People and zones](#people-and-zones) | `person`, `zone` | None | Always on |

The domains that hars starts from config entries are the `SUPPORTED` list in
[`crates/ha-integrations/src/lib.rs`](../crates/ha-integrations/src/lib.rs).
`mobile_app`, `person`, and `zone` are built in.

### How you add an integration

An integration reaches hars in one of four ways:

- **The UI.** Open **Settings > Devices & services**, choose **Add
  integration**, and pick the integration. Today the list holds ESPHome,
  Google Cast, Philips Hue, LIFX, Matter, MQTT, Octopus Energy UK, Shelly, SwitchBot Cloud, Tuya, VeSync and Z-Wave. Builds with the `tplink` feature also offer TP-Link Smart Home. hars checks what you type before it saves
  anything, starts the integration at once, and shows the devices that it
  found. In that last step you can give each device an area, or make a new
  area there, and give it a name. A device that you
  name gets entity ids to match, as in Home Assistant: a Bot called
  "Coffee machine" in the Kitchen has `button.kitchen_coffee_machine`, and
  a Hue lamp called "Reading lamp" in the Study has
  `light.study_reading_lamp`.
  History that was recorded under the old id stays under it. To undo the
  integration, open it and delete its entry.

  A rename does not rewrite entity ids that you typed into a dashboard or
  an automation, as in Home Assistant: change those by hand.

  The same name, area and labels can be changed later on the device's page.
  Two limits apply there today. hars refuses a new name for a device that
  has an entity of another integration than SwitchBot Cloud, Philips Hue or
  LIFX, because that entity would keep the old name until the next start.
  It also refuses one for a device with an entity whose own name starts
  with the device's and that you haven't named, because Home Assistant
  would rewrite that entity's name. (A device with no entities, or with
  entities of those three only and none like that, takes a new name.) And a
  device can't be disabled or enabled. Moving a device to another area and
  labelling it work for every device.

  Adding and deleting are off when hars can't save the change, and so is
  changing a device, an entity or the areas whose file it can't save. That
  happens when the config folder came from a Home Assistant release older
  than 2026.6, so the file that lists the integrations, the devices, the
  entities or the areas is in a format that hars reads but doesn't write.
  hars then says so when you pick the integration or save the change, and
  for integrations in its log at start. To fix it,
  start Home Assistant 2026.6 or 2026.7 once on that folder, so that it
  updates its files, and
  [import the folder again](IMPORT.md#which-home-assistant-releases).
- **Import.** Set the integration up in Home Assistant 2026.6 to 2026.11
  ([which releases](IMPORT.md#which-home-assistant-releases)), then
  [move the install to hars](../README.md#move-from-home-assistant). The
  import brings the integration's settings and credentials, its devices, and
  its entity ids. `hars/config/import-report.json` says whether hars has
  each integration.
- **Onboarding.** The setup screens add the weather forecast for the
  location that you choose.
- **The app.** The companion app registers itself when you log in.

### ESPHome

hars speaks the ESPHome native API directly over TCP, both plaintext and
Noise-encrypted (`Noise_NNpsk0_25519_ChaChaPoly_SHA256`), with zero polling:
devices push state changes over the persistent connection, and hars sends a
keepalive ping only after 20 s of silence (90 s pong timeout, matching
`aioesphomeapi`).

**Adding a device.** In **Settings > Devices & services > Add integration**,
pick **ESPHome** and enter the device's host (or IP address) and port (default
`6053`). If the device requires Noise encryption, hars asks for its 32-byte
base64 encryption key; if it uses a legacy API password, hars asks for the
password. You can also import existing `esphome` entries from Home Assistant
2026.6–2026.11. To remove a device, open it and delete its entry: hars closes
the connection and removes its entities without a restart.

**Changing a device's address, key or password.** Open the entry's menu and
pick **Reconfigure** to give its new address. When a device refuses its key or
password, hars asks for the new one under **Settings > Devices & services** and
connects with it. Both keep the entry's devices, entities and options, and
both stop if another device answers at the address. A replacement board with
the old one's name counts as another device: hars has no form yet to move an
entry to it, as Home Assistant has.

**Options.** **Configure** on the entry says whether the device may perform
Home Assistant actions, and whether hars writes the device's own log to its
log (as much of it as hars's log level shows).

- **Devices and sub-devices:** the main node and any ESPHome sub-devices, with
  suggested areas, firmware/project metadata, and MAC connections matching Home
  Assistant 2026.6.1.
- **Sensors and text sensors:** numeric sensors (units, device classes, state
  classes, `accuracy_decimals` display precision, temperature unit preservation,
  missing/NaN -> `unknown`) and text sensors.
- **Binary sensors:** contact, motion, connectivity, and status binary sensors
  (`is_status_binary_sensor` stays available and reports `off` while the device
  is disconnected). A node that announces deep sleep and disconnects
  cleanly keeps its other entities available with their last readings.
  Unexpected drops still mark them `unavailable`.
- **Repeated reports** leave the reporting time unchanged. Events, sensors
  with `force_update` and the first report on each connection still count.
- **Events** show the last occurrence and its type. When a node reconnects,
  its event entities show the same timestamp until the next event arrives.
- **Switches and buttons:** `switch.turn_on`/`turn_off`/`toggle` (including
  `assumed_state`) and `button.press` (restoring last press timestamp).
- **Numbers and selects:** `number.set_value` (min, max, step, mode, unit) and
  `select.select_option` / `first` / `last` / `next` / `previous`.
- **Lights:** on/off, brightness, colour temperature (kelvin/mireds), RGB,
  RGBW, RGBWW, white, effects, transitions, and short/long flash.
- **Covers:** open, close, stop, toggle, position (`0`–`100%`), tilt open,
  close, toggle and tilt position (`0`–`100%`), `assumed_state`, and cover
  device classes (including legacy API `< 1.1` / `< 1.8` compatibility).
- **Fans:** on/off, toggle, speed percentage (`supported_speed_count` or
  legacy named speeds on API `<= 1.3`), `increase_speed`/`decrease_speed`,
  oscillation, forward/reverse direction, and preset modes.
- **Locks:** lock, unlock (with optional `code` and `code_format` validation),
  open (when `supports_open` is set), `assumed_state`, and `locked`/`unlocked`/
  `locking`/`unlocking`/`jammed`/`unknown` states.
- **Climate (thermostats and air conditioners):** HVAC modes and action, one
  target temperature or a low/high pair, current temperature, current and
  target humidity, presets, fan modes and swing modes, including a device's
  own custom fan modes and presets, and Fahrenheit homes. On a device with a
  low and a high target, setting a single temperature changes the low one in
  `heat` and the high one in `cool`, and is refused in other modes, as Home
  Assistant does.

- **Media players:** state, volume, mute, play, pause, stop, on and off, and
  `media_player.play_media` with a file's URL, also as an announcement
  (`announce: true`). The device fetches the URL itself and is given it as it
  is: Home Assistant first converts the file with `ffmpeg` when the device
  lists the formats it wants, which hars doesn't. So use a format the device
  plays (MP3, FLAC or WAV on recent ESPHome versions). Media sources (text to
  speech, `media-source://…`) and browsing media don't work yet.

- **Actions a device defines** (`api: actions:` in its YAML) are
  `esphome.<node>_<action>` in Developer tools, automations and scripts, with
  a form field per argument and the device's answer where it gives one. They
  follow the device's list each time it connects.
- **Actions and events a device asks for:** `homeassistant.action`,
  `homeassistant.event` and `homeassistant.tag_scanned`, with templates and
  answers. Events always work. Actions run only for an entry whose
  `allow_service_calls` option is on, because a device with it can control
  your whole home. It is off for a device you add, and an imported entry keeps
  its setting. A refused action is in the log; turn the option on under the
  entry's **Configure**.
- **States a device follows** (`platform: homeassistant` sensors) are sent
  when it connects and when they change.

Not yet: `valve`, `update`, `text`,
`date`/`time`/`datetime`, `alarm_control_panel`, and `camera` entities;
connections through a [Bluetooth proxy](#bluetooth) and Assist voice
satellite; zeroconf/DHCP discovery.

### Bluetooth

hars hears Bluetooth devices through ESPHome devices that are Bluetooth
proxies (`bluetooth_proxy:` in their YAML, ESPHome 2023.6 or later). Add one
under [ESPHome](#esphome) and there is nothing else to set up. With several
proxies hars uses the one nearest to each device, as Home Assistant does.

A proxy only sends what it hears while something needs it: a device you added,
or the form that looks for one. Home Assistant listens all the time.

**Scanning mode.** The proxy's ESPHome entry has it under **Configure**, for
devices that can be told: automatic (mostly passive, asking for names now and
then), active or passive. It is taken from the device the first time.

Not yet: the Bluetooth adapter of the computer hars runs on; connecting to
devices; discovering devices by itself; the Bluetooth page in Settings. An
imported entry of a local adapter says that it can't be used, and those of
proxies are loaded and need nothing.

### BTHome

Sensors, buttons and the like that use the [BTHome](https://bthome.io) format
(version 1 and 2, plain or encrypted), such as Shelly BLU, `pvvx` thermometers
and your own ESPHome builds. You need a [Bluetooth proxy](#bluetooth).

**Adding a device.** In **Settings > Devices & services > Add integration**,
pick **BTHome**. hars listens for 10 seconds and lists what it heard. Press a
button or open a door sensor meanwhile: a device that sleeps isn't heard
otherwise. An encrypted device asks for its 32-character key.

- **Readings** are the `sensor` and `binary_sensor` entities Home Assistant
  makes, with the same names, ids and units. A new kind of reading gets its
  entity when it is first heard. The last ones are kept over a restart, and
  imported ones are taken over.
- **Buttons and dimmers** are `event` entities, and fire `bthome_ble_event`
  as in Home Assistant.
- A device that hasn't been heard for a while (as long as it is usually
  silent, or 15 minutes) is unavailable, unless it says that it sleeps.
- A device that changes its key asks for the new one. What a device sends
  unencrypted once it has a key is ignored, and the log says so.

Not yet: device triggers, and lines in Activity for presses.

### Philips Hue

hars talks to the Hue bridge on your network over the bridge's v2 API. The
bridge pushes each change to hars, so hars does not poll.

**Adding a bridge.** In **Settings > Devices & services > Add integration**,
pick **Philips Hue**. hars asks Philips' discovery service
(discovery.meethue.com) which bridges are on your network, as Home
Assistant does, and lists them by address. Pick yours, or pick **Manually
add a Hue Bridge** and type its address if the list is empty or the
service can't be reached. Then press the round button on the bridge and
choose **Submit** within about 30 seconds. If you submit before pressing,
the dialog just stays open: press the button and submit again. For
everything listed above, hars then makes the same devices, areas,
entities and entity ids as a fresh Home Assistant 2026.6 would, and the
lights work at once. (Home Assistant also lists buttons, dials and
doorbells; hars has no entities for those yet.) In the dialog's last
step you can put each device in an area and give it a name. To remove the bridge, open the
integration and delete its entry: no restart is needed.

Two limits of adding from the UI:

- hars does not listen for bridges that announce themselves on the network
  (zeroconf, SSDP, HomeKit), because listening would wake it while idle.
  So a bridge never shows up as "Discovered": you start the dialog.
- A first-generation (round) bridge, which only has the old v1 API, can't
  be added. hars says so and makes nothing, where Home Assistant would set
  it up over v1.

The key that the bridge hands out when you press its button is saved in
`.storage/core.config_entries`, as in Home Assistant. hars does not write
it to the log or send it to the browser. hars does not
check the bridge's TLS certificate (bridges sign their own), again as
Home Assistant, so only add a bridge on a network you trust.

- **Lights:** each light, and each room and zone as a grouped light.
  Brightness, colour, colour temperature, and transitions work as in Home
  Assistant.
- **Scenes:** scenes and smart scenes, with `scene.turn_on` and
  `hue.activate_scene`. `hue.hue_activate_scene` works for scenes, but not
  for smart scenes.
- **Sensors:** temperature, light level, battery, and Zigbee connectivity.
  A temperature is in °C or °F to match the unit system of the install
  when the sensor is first added. As in Home Assistant, a sensor keeps its
  unit if you change the unit system later, and a unit that you chose for
  it in Home Assistant before an import is kept. You can't choose a unit
  for a sensor in hars yet.
- **Binary sensors:** motion, grouped motion, camera motion, contact,
  tamper, and entertainment.
- **Switches:** the enable switch of each motion and light sensor, and the
  bridge's automations.

Not yet:

- Button, dial, and doorbell events (`hue_event`), and the motion-aware
  sensor.
- A new search for the bridge when its IP address changes. Give the bridge a
  fixed address in your router's settings.
- Tidying up after the bridge: a light that you delete in the Hue app
  keeps its device in hars until you remove the bridge, where Home
  Assistant removes it at the next start. A light or scene that you add in
  the Hue app works at once and is listed with its device after the next
  start.
- Two entries for one bridge. If an imported install has the same bridge
  twice, hars starts the first one that is not disabled or ignored and
  marks any other as failed; delete that one. A bridge that you ignored in
  Home Assistant stays ignored: hars does not start it. When you add that bridge from the UI, the new entry
  replaces the ignored one, as in Home Assistant.
- Pairing again when the bridge rejects its key (after a factory reset,
  say). Home Assistant opens the link dialog by itself; in hars, delete the
  entry and add the bridge again.
- Options (Home Assistant's **Configure** button for a bridge).

### TP-Link Smart Home

Kasa and Tapo devices, controlled on your own network. The default binary
doesn't have it: build with
`cargo build --release --locked -p ha-server --features tplink`, and keep the
feature when you upgrade.

hars runs plugs, power strips, wall switches, fans, dimmers, bulbs and light strips,
over the old Kasa protocol (TCP port 9999), KLAP or SMART AES (HTTP). Each gives the
entities it has in Home Assistant 2026.6.1: `switch`, `light`, `sensor`
(power, energy, voltage, current, signal), `binary_sensor`, `button`,
`number`, `select` and `fan`. A power strip's sockets are devices of their own.
The KS240 has separate `fan` and `light` entities on one device. Turning
the fan on without a speed selects full speed. Positive percentages round
up to 25%, 50%, 75% or 100%. Zero turns the fan off. The device keeps
the parent name even if Home Assistant named it after the fan or light.
A device is asked every 5 seconds, a Kasa strip's sockets for their energy
every minute. If a socket meter fails, the switches keep working. Home
Assistant includes the last reading in the strip total. hars marks the
total unavailable until all sockets report again.

To add a device, open **Settings > Devices & services > Add integration**
and choose **TP-Link Smart Home**. Type the device's address, or leave the
host empty to search your network. Newer devices ask for your TP-Link ID and
password (capital letters count). hars checks them against the device, not the
cloud, and stores the same login data as Home Assistant. KLAP hashes open
your other TP-Link devices too, so protect the config directory and its
backups.

**Older AES devices.** Use a trusted LAN and reserve the device's IP
address. AES login v1 stores a recoverable password in `credentials_hash`.
Both login versions send reusable credentials before the device proves
its identity. Allow discovery on UDP 20002 during setup. Check the device
address before entering credentials. hars asks separately for each AES
device and does not follow address changes automatically. If the address
or password changes, add that device again by address.

`hars import` brings Home Assistant's `tplink` entries over with their entity
ids and credential hashes: nothing has to be added again. The import report
names the devices that hars doesn't run.

If a KLAP or XOR device doesn't answer, hars looks for it on the network at once and then
every 15 minutes, and follows it to a new address. That search is the only
broadcast; nothing listens while the devices answer. If you change your
TP-Link password, Home Assistant asks for the new one; in hars, add
a KLAP device again with the new password and every waiting KLAP entry tries it.

Not yet in hars:

- AES and KLAP over HTTPS.
- Cameras, hubs and their sensors, vacuums, chimes and thermostats.
- The built-in effects of light strips, and the `tplink.random_effect` and
  `tplink.sequence_effect` services. A bulb's own effects work.
- Firmware installation. Home Assistant 2026.6.1 has no TP-Link `update` platform.

Imported entities of these stay in the registry and have no state.

**The Tapo P110M with TPAP firmware.** python-kasa 0.10.2, which Home
Assistant 2026.6.1 uses, can't log in to that protocol; hars can. Search for
the plug or enter its private IPv4 address (UDP port 20002 must be allowed),
and log in with your TP-Link ID and password. It gets a switch, its power in
W, and today's and this month's energy in kWh. TPAP needs the account again
after a restart, so it is kept in a plaintext file under `.storage/tplink.*`
(mode 0600 on Unix), which goes with the entry. To change the credentials,
remove the plug and add it again.

### HomeKit Device

Accessories made for Apple Home that are paired with Home Assistant instead,
controlled on your own network. The standard Docker and native builds include HomeKit.
For LAN discovery and pairing with Docker, use host networking on Linux.
To build without HomeKit but keep MQTT, run
`cargo build --release --locked -p ha-server --no-default-features --features mqtt`.

To pair an accessory, open **Settings > Devices & services > Add integration**
and pick **HomeKit Device**. hars lists the accessories on your network that no
controller has paired with. Pick one and type its eight-digit code. An
accessory that is in Apple Home has to be removed there, or reset, first. If
you close the dialog while hars pairs, hars tries to end the pairing, so that
the accessory can still be paired. If its last answer was lost, reset it.

hars listens for accessories (mDNS) while you have an entry or the dialog
looks for them, and follows an accessory whose address changes. mDNS stays within one
network: with the installer's set-up for Docker Desktop on a Mac or on
Windows, or with accessories on another VLAN, hars finds nothing.

`hars import` brings Home Assistant's `homekit_controller` entries over with
the keys they hold: nothing has to be paired again. Stop Home Assistant before
you start hars. An accessory accepts both, but each would control it.

hars runs the switches, outlets, faucets, valves, lights, thermostats, covers,
locks, fans, air purifiers, humidifiers, televisions, doorbells and remotes,
sensors, buttons, numbers and selects of an accessory, or of each accessory
behind a bridge, with the entities they have in Home Assistant 2026.6.1. An accessory tells
hars of changes at once, and is also asked every minute. After three polls
without an answer its entities are `unavailable`.

When an update or a bridge gives an accessory new parts, their entities appear
by themselves: the accessory says so by mDNS. Where hars hears no mDNS,
reload the entry. The entities of a part that is gone go too. Its device stays,
as in Home Assistant, until you delete it on the device's page.

**Deleting an entry unpairs the accessory**, as in Home Assistant, so that it
can be paired again. If the accessory can't be reached at that moment, reset it
before you pair it with something else.

Not yet in hars:

- Offering new accessories by itself in **Discovered**. Start the dialog
  yourself.
- Cameras and alarms. Their imported entities stay in the registry and have no
  state.
- Device triggers. Use the event entities of doorbells and remotes instead.
- Accessories on Bluetooth or Thread. The import report names them.

### HomeKit Bridge

Your entities in Apple Home, through a bridge you add in Settings or the one you
had in Home Assistant. The standard build includes both HomeKit integrations. Read the migration warning
below before importing a bridge.

To add one, go to **Settings > Devices & services > Add integration > HomeKit
Bridge** and choose the domains to include. Then open **Notifications** and scan
the QR code there in Apple Home, or enter the code under it. Each lock,
television, receiver and remote with activities becomes an entry of its own, to
pair by itself, as in Home Assistant. **Configure** on the entry changes its
mode and what it includes.

**Upgrading a previous import.** Older builds could keep a bridge entry and
skip its pairing keys. Before upgrading, back up the config and check
`import-report.json` for a skipped `homekit.<entry_id>.state`. If that file
is still missing, the bridge stays offline to preserve its identity. If the
report itself is missing, hars cannot detect the skipped file and could start
a new bridge. To keep the pairing, [import the original Home Assistant backup](IMPORT.md#importing-by-hand)
into a fresh folder with the new build. Using `--force` on the current folder
replaces hars data. Otherwise remove the old entry and pair a new bridge.

**Before you move a bridge from Home Assistant, look at what it serves.** hars doesn't serve cameras or the
buttons of devices (`devices` in the entry's options) yet, and leaves them out.
Apple Home forgets an accessory that a bridge no longer has, with its room,
scenes and automations. The log names each camera that is left out. If you need
one of them, remove the entry in hars, or wait before you move.

The same happens to what hars itself doesn't have yet, and the log says nothing
of that: alarm panels, water heaters, valves, lawn mowers and scripts.
Look at the entities of your bridge in hars, not only
at the list below.

`hars import` brings Home Assistant's `homekit` entries over with their keys
and the numbers that Apple Home knows the accessories by, so nothing is paired
again, and rooms and automations stay. Stop Home Assistant before you start
hars: only one of them can be the bridge. hars listens on the same port, 21064
as a rule, which has to be reachable from your home hub and phones. It says
where it is by mDNS over IPv4, so with the installer's set-up for Docker
Desktop on a Mac or on Windows, Apple Home doesn't find it.

Of the entities in hars it serves switches, automations, scenes, scripts, buttons, selects, lights,
locks, valves, covers and garage doors, fans, air purifiers, humidifiers,
thermostats, water heaters, media players, televisions and receivers, remotes
with activities, alarms, vacuums, lawn mowers, people and device trackers, binary sensors, and
sensors for temperature, humidity, light, air quality, carbon monoxide and
carbon dioxide, as Home Assistant 2026.6.1 does: with the entry's filter,
names, types and linked entities, such as a battery sensor, a lock's doorbell,
a garage door's obstruction sensor or an air purifier's filter. A key on Apple's
remote that the player has no action for is the event
`homekit_tv_remote_key_pressed`. Accessory mode works for the
same entities.

A bridge that isn't paired puts its code in a notification. After five wrong codes, each further
one has to wait, up to a minute. **Deleting an entry ends the pairing**: Apple
Home then has to be set up again.

Three actions, as in Home Assistant:

- `homekit.reset_accessory` takes the accessories of the entities you name out
  of their bridge for 10 seconds and puts them back, so that Apple Home reads
  them anew. Apple Home forgets their rooms, scenes and automations.
- `homekit.unpair` ends every pairing of the bridges whose devices you name,
  and shows the setup code again.
- `homekit.reload`, for admins, starts all bridges anew. Like Home Assistant's
  it does nothing without `homekit` in `configuration.yaml`; hars doesn't read
  what is there.

Not yet in hars:

- Cameras, and the triggers of a device (`devices` in its options). The options
  in Settings don't offer them; what an imported entry has in `devices` stays.
- `homekit` in `configuration.yaml`. hars says at start that it leaves it out.
  An entry that Home Assistant made from YAML is served as it was when you
  imported it, and can't be changed in hars.

### Govee lights local

Enable LAN control in the Govee app. In **Settings > Devices & services >
Add integration > Govee lights local**, confirm the scan. A single entry
discovers lights on the IPv4 adapters selected in `.storage/core.network`.
With automatic selection it uses the interface routing mDNS, falling back
to adapters with non-loopback, non-link-local addresses. Allow outbound UDP to
`239.255.255.250:4001` and device port 4003, and inbound replies on UDP
4002. Another controller using port 4002 may prevent setup.

Each device keeps its fingerprint when its address changes. The model
determines whether the light offers brightness, RGB, 2000–9000 K white
temperature, and scenes. Selecting **none** restores the previous color
and brightness. Unknown models expose power control only. Discovery runs
every minute, with status queries every 30 seconds and a 90-second
availability timeout.

### WiZ

In **Settings > Devices & services > Add integration > WiZ**, enter the
device IP or leave the field empty to scan the local network. Enable local
communication in the WiZ app. Allow UDP 38899 for device commands and 38900
for state updates. If the push port is busy, state refreshes use UDP queries.
Setup checks the MAC against the config entry on reconnect.

Bulbs expose brightness, white temperature, RGBW or RGBWW and scenes as
supported by the model. Effect speed and dual-head ratio use number entities.
Sockets expose a switch. Power appears on metered devices and diagnostic
RSSI is disabled by default. Background discovery, motion events and fan
motor control are outside this implementation.

### WLED

In **Settings > Devices & services > Add integration > WLED**, enter the
controller hostname or IP address. Firmware 0.14.0 or newer is required.
Imported entries use the saved host and MAC address. Reconfigure the entry
if the address changes. Setup checks that the controller MAC still matches.

Each segment has a light, effect and palette controls, speed and intensity,
reverse and freeze. With multiple segments a Main light controls the whole
strip. In the integration options you can keep Main with one segment too.
The controller also provides preset, playlist and live override selectors,
nightlight and sync switches, restart and diagnostics. Current readings
require a configured power limit.

Commands use local HTTP. Updates arrive over WebSocket when available.
Without WebSocket the integration refreshes every ten seconds. Automatic
discovery and firmware installation are pending.

### LIFX

hars talks to each bulb on your network over UDP and asks for its state
every 10 seconds, as Home Assistant does. hars supports single-zone bulbs,
colour and white.

To add a bulb, open **Settings > Devices & services > Add integration** and
pick **LIFX**. Type the bulb's IP address, or leave the field empty: hars then
sends one search across your network, listens for 8.5 seconds, and lists the
bulbs that answered. Nothing searches while the dialog is closed. With
the installer's set-up for Docker Desktop on a Mac or on Windows, the search
finds nothing, as Home Assistant's does there: type the bulb's address.

Which products hars adds:

- Colour and white single-zone bulbs (the A19, BR30, Mini, GU10, Candle,
  Filament and Downlight families, and the rest that have neither zones nor
  extra features). A white bulb gets a white light, as in Home Assistant.
- Not light strips (Z, Beam, Neon, String), tiles, ceilings, the Clean
  (HEV light) and the Night Vision bulbs (infrared). Home Assistant adds
  them with entities that hars doesn't run yet, so hars says that it can't
  run that product and adds nothing. An imported one is still run, as a
  single-zone bulb.
- A LIFX Switch is refused, as in Home Assistant: the dialog says it can't
  connect.

Home Assistant also finds new bulbs by itself (through DHCP, HomeKit and a
search every 15 minutes) and offers them in **Discovered**. hars doesn't:
start the dialog yourself.

- **Lights:** power, brightness, colour, colour temperature, and
  transitions.
- **Buttons:** identify and restart.
- **Signal strength:** the sensor is listed, disabled, as in Home
  Assistant, but hars doesn't read it: enabled, it stays unavailable.

Not yet:

- The `lifx.*` services: effects, `lifx.set_state`, and themes.
- The signal-strength sensor's readings.
- Finding a bulb that moved where hars can't search. hars searches for
  each of its bulbs 5 seconds after it starts and every 15 minutes, and
  saves the new address of one that moved, as Home Assistant does. The
  installer's set-up for Docker Desktop on a Mac or on Windows publishes one
  port, so hars can't search there. Give each bulb a fixed address.

hars has been checked against one colour bulb.

### SwitchBot Cloud

hars uses SwitchBot's cloud API. Add it in **Settings > Devices & services >
Add integration** with the token and the secret key that the SwitchBot app
shows under its developer options, or import an install that has it. hars
asks for the state of the Bot and of the Hub 2 every 600 seconds, which is
Home Assistant's interval.

- **Bot:** a button that presses the Bot, and a battery sensor.
- **Hub 2:** temperature and humidity. The temperature follows the same
  rule for its unit as [Hue's](#philips-hue).
- **Infrared air conditioner:** a `climate` entity and a power switch. An
  infrared device can't report its state, so hars shows the last command.
  Targets and limits follow the home's temperature unit. The remote takes
  whole degrees Celsius. On restart, HA 2026.6.1 treats the saved display
  value as Celsius, so a saved 70°F appears as 158°F. Set the temperature
  again before using other controls to send the intended target.

Not yet:

- An air conditioner with °F: its temperatures are °C numbers whatever your
  unit, here and in Apple Home. Use it with °C only
  ([#197](https://github.com/adamt94/hars/issues/197)).
- A Bot in switch mode.
- Every other SwitchBot device type.
- SwitchBot webhooks. They need a public URL, and hars has no remote access
  yet. Home Assistant stops its polls of a Bot once a webhook is set. hars
  keeps the polls.

### Octopus Energy UK

In **Settings → Devices & services → Add integration**, choose **Octopus
Energy UK**. Enter your account number (starts with A-) and a key from
[Developer settings in your Octopus dashboard](https://octopus.energy/help-and-faqs/articles/how-do-i-access-the-octopus-api/).
Enable live demand only if you have a Home Mini. Protect the config directory
and backups. The key is stored in `.storage/core.config_entries`. Remove and
add the entry again to replace it. This native integration is separate from
[the HACS component](https://github.com/BottlecapDave/HomeAssistant-OctopusEnergy).

Each active electricity import meter gets sensors for the latest reported
half hour and the most recent complete UK calendar day in the previous two
days. Check `period_start` and `period_end` for delayed data. The daily cost
includes one standing charge. Half-hour cost covers energy only. Missing
intervals, unavailable prices or a change of agreement can leave totals or
costs unavailable. Live demand in watts needs a smart import device with
recent telemetry. It refreshes every minute. Other data refreshes on the
half hour.

Prices use the [published standard unit rates and standing charges](https://docs.oegb-kraken.energy/rest/guides/endpoints/)
including VAT, in pounds, assuming direct debit where prices differ. Costs
are estimates. They use each interval's price, including negative Agile
prices. Intelligent dispatch discounts, separate day/night registers, export,
gas and billing adjustments are outside this scope.

### Energy dashboard

Open **Energy** in the sidebar, or **Settings → Dashboards → Energy** to
edit an existing setup. For each grid connection choose **Octopus … Consumption**
for electricity from the grid and **Octopus … Cost** for the total cost
statistic. Set the home currency to GBP. Enter the standing charge in
pounds per day as the daily adjustment if you want it included. The cost
statistic covers usage only. The separate daily cost sensor already includes
the standing charge. If you have a Home Mini, select its demand sensor for
grid power.

The first successful refresh imports available half hours since the start
of the day before yesterday in London. Later refreshes replace corrected
intervals. A reading appears at its original time, so check yesterday if
today looks empty. Missing prices leave gaps in cost. The recorder keeps
these statistics across restarts and raw history cleanup. It cannot recover
readings that Octopus no longer returns in that window.

The panel also accepts recorded energy, gas, water and individual device
totals, direct power sensors and existing cost statistics. Generated price
and transformed power sensors, forecast providers and carbon estimates
are outside this release.

### Shelly

hars speaks the Shelly Gen2/Gen3/Gen4 local RPC protocol directly: a short-lived
HTTP `GET /shelly` probe followed by a persistent WebSocket JSON-RPC connection
(`ws://<host>:<port>/rpc`) with optional SHA-256 Digest authentication. Devices
push state changes (`NotifyStatus`, `NotifyFullStatus`, `NotifyEvent`) with zero
polling when only default-enabled entities are active, and hars sends a keepalive
ping only after 55 s of silence (with aiohttp's 27.5 s–28.5 s rounded pong
timeout). If you explicitly
enable a polling-backed diagnostic sensor (such as Wi-Fi signal strength,
internal temperature, or uptime) and `pref_disable_polling` is not set, hars
polls `Shelly.GetStatus` every 60 s as Home Assistant does.

**Adding a device.** In **Settings > Devices & services > Add integration**,
pick **Shelly** and enter the device's host (or IP address) and port (default
`80`). If the device has authentication enabled, hars asks for its password
and, on Gen1, its username.
You can also import existing `shelly` Gen2/3/4 entries (`version: 1, minor_version: 3`)
from Home Assistant 2026.6–2026.11. To remove a device, open it and delete its
entry: hars closes the WebSocket connection and removes its entities without a
restart.

- **Devices and sub-devices:** the main device and multi-channel/phase
  sub-devices (matching Home Assistant 2026.6.1's `get_rpc_device_info` naming
  and model table).
- **Switches and lights:** relay `switch` entities, relays configured as
  `appliance_type: light`, dimmers (`light:N`), CCT (`cct:N`), RGB (`rgb:N`),
  RGBW (`rgbw:N`), and RGB+CCT (`rgbcct:N`) lights with brightness, colour,
  colour temperature, and transitions.
- **Covers:** open, close, stop, position (`0`–`100%`), and slat tilt position
  (with 1 s position polling only while the cover is actively moving).
- **Buttons and events:** the device restart `button` (restoring its last press
  timestamp) and momentary `input:N` `event` entities (also firing `shelly.click`
  events on the bus, restoring last occurrence).
- **Sensors and binary sensors:** power, energy (Wh converted to kWh with 2
  decimal places), voltage, current, frequency, temperature (following the
  install's unit system), humidity, illuminance, battery, signal strength
  (RSSI), uptime, input state, and device safety/problem binary sensors
  (`overpower`, `overtemp`, `overvoltage`, `overcurrent`, `cloud`, `restart`).

**Gen1 setup and import.** Online Shelly 1, 1L, 1PM, Plug, Plug E, Plug S and Plug US
entries in switch mode support relay control, restart and reported relay power
and energy. Enable CoIoT v2 and allow UDP 5683 from the device. The shared
listener joins 224.0.1.187 on the default IPv4 interface and also accepts
unicast reports. Gen1 requires HTTP port 80 and supports Basic authentication.
Manual setup checks the relay mode and waits for a CoIoT response before saving.
After 2.2 reporting intervals of silence, hars requests a status packet.
Enabling cloud connectivity, signal strength or uptime adds a 60-second
HTTP refresh. Disabling polling suppresses both refreshes.
The import report checks the model and entry data. An appliance configured
as a light can only be identified at setup and will not load.

Not yet: other Gen1 models and platforms, battery-powered sleeping Gen2/3/4 devices
with outbound WebSocket wakeups, `update`/`climate`/`number`/`select`/`text`/
`valve` platforms, BLU/BTHome gateways, zeroconf discovery, and reauth/options
flows.

### Android TV Remote

Install the [Android TV Remote plugin](../plugins/androidtv_remote/README.md)
for Remote Service v2. Enter the host and on-screen PIN or import an HA v1
entry with its certificate and key. The media player and remote show power
and foreground app and support navigation, volume, playback and app launch.
The TV does not supply track metadata through this protocol.

### Apple TV

Install the [Apple TV plugin](../plugins/apple_tv/README.md) and enter the
device IPv4 address and each PIN, or import a paired v1 entry. The remote
controls the connection and navigation. The media player shows now-playing
data and offers playback, power, app and volume controls as supported by the TV.

### DLNA Digital Media Renderer

Install the [DLNA renderer plugin](../plugins/dlna_dmr/README.md) and
enter the device description URL or import a v1 entry. The player reports
transport state and track metadata and controls playback and volume.

### Samsung TV

The [Samsung TV plugin](../plugins/samsungtv/README.md) pairs by IPv4
address or reuses imported v2 WebSocket entries. The media player and
remote share one connection. Power on requires a MAC address.

### LG webOS TV

Install the [LG webOS plugin](../plugins/webostv/README.md) and approve
pairing on the TV or import a paired v1 entry. The media player controls
apps, inputs, channels, playback and volume. Supply a MAC address during
setup for Wake-on-LAN.

### Sonos

Install the [Sonos plugin and its Python environment](../plugins/sonos/README.md)
to discover one household or activate an imported Sonos entry. Use media
player controls for playback, grouping, favorites and URLs. The Sonos actions
read, play and remove queue items. Queue positions start at zero. Target one
room per group when removing tracks. Soundbar settings and battery level
depend on the model.

### Home Connect

The [Home Connect plugin](../plugins/home_connect/README.md) monitors imported
accounts. Configure OAuth application credentials for refresh. It publishes
connectivity, binary sensors, appliance status, program progress and finish
times over a single event stream per account. Event sensors start disabled.
Use the appliance buttons to open a door fully or partly, pause or resume a
program, or stop it. Available actions depend on the appliance. Other controls
and new-account setup are pending.

### SmartThings

Install the [SmartThings plugin and its Python environment](../plugins/smartthings/README.md)
to activate imported v3 SmartThings entries or add a location by OAuth2
token or Personal Access Token. SmartApp entries use SmartThings SSE push and
clean up subscriptions on unload; PAT entries poll every 60 seconds and skip
unchanged updates. Supported devices cover Samsung air conditioners,
thermostats, washers, dryers, dishwashers, refrigerators, ovens, hoods, Jet
Bot vacuums and soundbars alongside SmartThings lights, switches, fans,
covers, locks, button events, sensors and scenes.

### Google Cast

hars finds Chromecasts, Google Home and Nest speakers and displays, speaker
groups, and TVs with Google Cast on your network, and keeps one TLS connection
open to each. Devices push what they play. Only some *known hosts*
(below) are polled.

**Adding it.** In **Settings > Devices & services > Add integration**, pick
**Google Cast** and confirm. One entry covers every device: they appear within
seconds, and so does one you plug in later. Finding devices uses mDNS
(multicast to `224.0.0.251`), so hars must be on the same network segment as
the devices, and in Docker needs `--network host`, as the installer uses on
Linux. The Docker install on macOS and Windows can't find devices this way.
Import brings `cast` entries with their known hosts, allowed UUIDs and ignored
CEC settings.

If hars cannot send the initial mDNS queries it retries with a delay that
doubles from 4 seconds to a maximum of one minute. A successful query ends
the retries. Each connected receiver can have up to 32 outstanding commands.
Further commands fail while that limit is reached. A timed-out launch no
longer holds its media or sends it when a late reply arrives.

If mDNS doesn't reach a device, type its address under *Known hosts* when you
add the integration. hars asks it directly, every 30 s until it answers. A
speaker is asked on, and so is one that leads a group, because groups come and
go; a TV isn't, nor are HK and JBL speakers, which polling can upset. Changing the list later means adding the integration again, because
hars has no options form yet.

- **Media player:** what is playing (title, artist, album, series, artwork,
  position), the app that plays it, volume, mute, on and off, play, pause,
  stop, next, previous and seek. The device decides which of these it offers
  at any moment, and so do the entity's features.
- **Speaker groups:** a player for the group. A speaker in a group that is
  playing shows the group's media, and its controls act on the group.
- **`media_player.play_media`:** a sound, video or image file by URL, `.m3u`
  and `.pls` radio links, `extra` options (a title and artwork in
  `metadata`, subtitles, `enqueue`), and the
  `cast` media type (an app by id, or a named app such as `supla`,
  `bbciplayer` or `bbcsounds`).

The device fetches the file itself, so it must be able to open the link. Use an
IP address rather than a name of your own network, which most devices ignore.
hars doesn't serve your files yet (Home Assistant's `www` folder and
`/local/…`), so put a sound of your own on another web server.

Not yet:

- Changing the known hosts, allowed UUIDs and ignored CEC devices of an entry
  in the UI.
- YouTube by video id, media sources (`media-source://…`, so text-to-speech
  too) and browsing media.
- `cast.show_lovelace_view`, which shows a dashboard on a display.
- Artwork through hars: the dashboard loads it from its original address, so
  artwork that a device only offers over plain HTTP may not show on an HTTPS
  page.
- Removing one device from its page. Remove the whole entry instead.

### Tuya

In **Settings > Devices & services > Add integration**, choose **Tuya**.
Enter the user code from **Me > Settings > Account and Security** in the
Smart Life or Tuya Smart app. Scan the QR code with the app and confirm
the login there before submitting the form. If the scan expires, submit
the form to request another code. Importing a Home Assistant entry also works.

If Tuya refuses an existing login during setup, open the reauthentication
flow in **Devices & services**. Scan the new QR code or enter your user
code again if the saved one is rejected. The flow updates and reloads the
same entry. It does not create a separate Repairs issue. Shadow mode
does not request a new QR code automatically.

hars uses the Tuya / Smart Life device-sharing cloud API that Home
Assistant's integration uses (`tuya-device-sharing-sdk`): the device list
and specifications at setup, then state pushed over Tuya's MQTT channel,
renewed every two hours. Commands go to the cloud. The refreshed token is
saved to the config entry, since Tuya rotates the refresh token.

Every device category Home Assistant 2026.6.1 has entities for gets the same
ones here, with its ids, names, units and icons:

- **Lights:** power, brightness, colour temperature and colour.
- **Climate:** thermostats, air conditioners, heaters and water heaters, with
  mode, target temperature and humidity, preset, fan and swing.
- **Covers:** blinds, curtains and garage doors, with position and tilt.
- **Fans, humidifiers and dehumidifiers,** with speed, oscillation, direction
  and modes where the device has them.
- **Vacuums:** start, stop, pause, dock, locate, fan speed and `send_command`.
- **Switches, selects, numbers and buttons:** sockets, child locks, timers
  and settings.
- **Sensors and binary sensors:** climate, air quality, energy, batteries,
  contacts, motion, leaks and faults.
- **Events:** wireless buttons and doorbell messages.

A device in a category Home Assistant doesn't know is listed without entities.
A unit you pick for a sensor or number shows once the entry is reloaded.
A light that reports a saturation past 100 % keeps to a real colour, where
Home Assistant shows negative amounts of red and green.

Not yet:

- Cameras, sirens, valves, alarm panels and Tuya's tap-to-run scenes.
- The feeder services `tuya.get_feeder_meal_plan` and
  `tuya.set_feeder_meal_plan`.
- A device renamed in the Smart Life app keeps its old name until the entry
  is set up again; one paired to or removed from the account likewise only
  comes or goes then.
- Your own quirks in `tuya_quirks`. Those that come with Home Assistant are
  built in.
- Local control (the custom integrations `localtuya` and `tuya_local`).

### VeSync

hars controls Levoit's Core air purifiers through VeSync's cloud. In
**Settings > Devices & services > Add integration**, choose **VeSync** and
enter the email and password of your VeSync app, or import an install that
has it. hars asks each purifier for its state every 60 seconds, which is
Home Assistant's interval.

Supported: Core 200S, 300S, 400S and 600S, and the same purifiers sold as
LAP-C201S, C202S, C301S, C302S, C401S and C601S.

- **Fan:** on and off, the speeds, and the auto and sleep modes (the 200S
  has no auto mode).
- **Sensors:** filter lifetime on all, air quality and PM2.5 on the 300S,
  400S and 600S.
- **Switches:** the display and the child lock.

If VeSync can't be reached at start-up, hars tries again. A purifier it gets
no state for is unavailable until a later poll; the others work. After you change
your VeSync password, remove the integration and add it again. Your
entities keep their ids.

Not yet:

- Other VeSync devices: Vital and EverestAir purifiers, humidifiers, tower
  fans, plugs, bulbs, switches and air fryers. hars logs and skips them.
- The Core 200S's night light, and firmware updates.
- Signing in again from the integration's page.

### Weather

The `met` integration fetches the forecast for your home from
[api.met.no](https://api.met.no/) about once an hour. It provides one
weather entity (`weather.forecast_home` on a new install), the hourly and
daily forecasts that the weather card
shows, and the `weather.get_forecasts` service.

To include the day in a daily forecast notification, use
`{{ now().day | ordinal }}` in its message. The suffix is English.

Not yet: a change of the forecast's settings from the UI.

### Z-Wave

Run Z-Wave JS Server with a paired controller. In **Settings > Devices &
services > Add integration > Z-Wave**, enter the WebSocket URL. Imported
entries use the saved URL. The server handles the radio and network keys.
To avoid controlling a different network, hars refuses a changed home ID.
HA loads the entry and raises a repair. The server snapshot is limited to
64 MiB in hars.
Supported controls include Binary Switch, thermostat valve position (number),
local and RF protection (select), meter reset and write-only indicator buttons.
Multilevel Switch supports dimmers with optional transitions and generic fan
switches with percentage control. Color Switch supports HS, RGBW and color
temperature, including RGB lights with binary or no separate power switch.
Model-specific fan speed tables are pending. Multilevel Switch motors support percentage positioning
and stop when provided by the device. Barrier Operator provides garage door
state and open/close controls. Window Covering combines lift and slat tilt on
the same endpoint, with percentage controls where the device supports them.
Battery, Sensor Alarm, Binary Sensor, Multilevel Sensor, Meter and Energy
Production readings update from the server in native units. Legacy Binary
Sensor entities on other device classes, signal strength, additional battery
diagnostics and read-only indicators start disabled. Changes to sensor
metadata take effect on a new node snapshot.
Notification reports expose separate binary sensors for events such as
motion, tampering and smoke. Opening state reports drive door and tilt
sensors. Older door sensors on the same endpoint start disabled when
Opening state is present. Lock and Door Lock also expose door status.
Thermostat Mode and setpoint-only devices expose climate entities. Where
supported, these include temperature ranges, fan modes, presets, operating
state and humidity. Model-specific selection of floor or external temperature
probes is pending.
Sound Switch exposes a siren with tone selection and volume, plus default
tone and volume controls when provided. Z-Wave JS does not support a duration
on these sirens.
Door Lock provides a lock and a mode selector. The older Lock command class
provides a lock on endpoints without Door Lock. User code and credential
management, other command classes and Supervisor add-on management are pending.

### Matter

Run a Matter Server with devices already commissioned. In **Settings >
Devices & services > Add integration > Matter**, enter the server's
WebSocket URL. The default is `ws://localhost:5580/ws`. In a container,
use a hostname reachable from inside the hars container. Use a trusted
network or `wss://` with a publicly trusted certificate. The server can
control locks and other devices.

hars checks that the server supports schema 11, loads its nodes and
listens for changes. If the connection drops, devices become unavailable
until hars reconnects. To change the URL, remove the entry and add it again.
An imported Home Assistant entry keeps its URL. The same server and fabric
must still be available. Import does not move the server's fabric keys.

Supported controls include on/off and dimmable lights, plugs, identify
buttons, thermostat heating and cooling setpoints, window covering lift,
locks without a PIN, fan speed, mode selection, the on-level setting and
basic robot vacuum actions. Sensors report Celsius temperature, relative
humidity, occupancy and contact state. Support depends on the clusters
the endpoint exposes. Commissioning, Supervisor add-on management,
light colour, cover tilt, node diagnostics, ping and vendor extensions are
outside this subset. The frontend still shows its Ping device button.

### MQTT

The standard build includes MQTT. To omit the broker, its setup flow and
topic triggers, [build the server without default features](NATIVE.md#2-build-hars).

hars connects to your MQTT broker as Home Assistant does: the same client
settings, the same birth and will messages on `homeassistant/status`, and
reconnects 10 s after the broker goes away. Entities are unavailable while
the broker is gone.

- **Discovery:** `sensor`, `binary_sensor`, `event`, `button`, `scene`, `select`,
  `number`, `lock`, `cover`, `fan`, `climate`, `notify`, `vacuum`, `switch` and `light` entities
  that devices announce on the discovery topic (`homeassistant/...` by
  default), one entity per message or several in one device message.
  Zigbee2MQTT announces its plugs and bulbs this way, and Tasmota (with
  `SetOption19 1`) its sensors. Changed and removed announcements update and
  remove the entity, its registry entry and its device.
- **What a sensor does:** value templates, units, device and state classes,
  availability topics, JSON attributes, `expire_after`, `force_update`,
  `off_delay`, icons, entity categories, and entities that start disabled.
  After a restart, sensors and binary sensors with `expire_after` recover
  readings that are still fresh, counting from the last state change.
  A sensor needs the native value saved with the state. Sensors with
  `state_class: total` can read `last_reset_value_template` from the same
  message as the value. An empty or invalid timestamp leaves the last reset intact.
  For a JSON payload like `{"watts":42}`, the value template
  `{{ (value | from_json({})).watts | default(0) }}` reads the wattage
  and uses zero if the message is invalid or lacks that field.
- **Vacuums** report activity and fan speed over JSON. Depending on the
  features the device advertises, you can start, pause, stop, return to
  base, clean a spot, locate the robot, set its fan speed or send a custom
  command. Area cleaning and segment mapping are still unsupported.
- **Notifications** publish the message from `notify.send_message`, optionally
  formatted by `command_template`. The entity shows the time of the last
  successful send and restores it after restart.
- **Selects and numbers** publish `select.*` and `number.set_value` commands.
  A select offers the device's list of string options. A number shows its
  range, step, mode and unit. Temperature controls display the system unit
  and send values in the device's unit. Per-entity unit overrides aren't
  supported yet. Both controls accept value and command templates. With
  a state topic they wait for the device to report the value. With
  `optimistic: true` or no state topic they update immediately and restore
  the last value after a restart.
- **Locks** accept `lock.lock` and `lock.unlock`, plus `lock.open` when
  `payload_open` is configured. A command template can use `value` and
  `code`. The lock component checks `code_format` before publishing.
- **Covers** report open, closed, opening and closing, plus position and
  tilt position when `position_topic` or `tilt_status_topic` is configured
  (including custom `position_open`/`position_closed` and
  `tilt_min`/`tilt_max` ranges, templates and JSON position/tilt payloads).
  A command topic enables open, close and stop unless the corresponding
  payload is null; `set_position_topic` enables `cover.set_cover_position`,
  and `tilt_command_topic` enables tilt open, close, stop, toggle and
  `cover.set_cover_tilt_position`. Toggle stops a moving cover when stop is
  available.
- **Fans** support on, off, toggle, speed percentage (with custom
  `speed_range_min`/`speed_range_max`, `increase_speed`/`decrease_speed` and
  `payload_reset_percentage`), preset modes (with `preset_modes` and
  `payload_reset_preset_mode`), oscillation (`payload_oscillation_on`/
  `payload_oscillation_off`) and direction. Each feature uses its own value
  and command template and falls back to optimistic updates when its state
  topic is omitted or `optimistic` is true.

  These three platforms wait for state reports unless `optimistic` is true
  or there's no state topic. In that case they update after publishing.
  Use retained state reports to recover their state after a restart.
- **Switches:** on and off from a state topic (with `state_on`/`state_off`
  and a value template), `switch.turn_on`, `turn_off` and `toggle`
  published to the command topic (with a command template, QoS and
  retain), and optimistic switches (no state topic, or `optimistic`) that
  take the state they were sent and keep it across a restart.
- **Events** accept a JSON object such as `{"event_type":"hold","key":2}`
  on the state topic, optionally through a value template. Declare the
  allowed types in `event_types`. Each live event sets the UTC timestamp
  and replaces the previous event attributes. Retained messages replayed
  on subscription are ignored. A restart restores the last occurrence.
- **Buttons and scenes** record the time of the last `button.press` or
  `scene.turn_on` and publish to the command topic. Buttons send
  `payload_press` (default `PRESS`) through an optional command template.
  Scenes send `payload_on`. Both keep their timestamps across restarts.
  Text commands support UTF-8, ASCII and Latin-1. With no encoding
  (`encoding: ""`), only byte payloads from button templates are sent.
  Unsupported encodings log an error and skip the text command.
- **Climate** supports HVAC and fan modes, power, current temperature,
  one target temperature and HVAC activity. For example, a thermostat
  can stay in heat mode while its action changes from heating to idle.
  Use separate topics or extract fields from one report with templates.
  Modes, fan and target update immediately when their state topic is absent
  or `optimistic` is enabled. A separate power topic sends the configured
  on and off payloads. Without one, power uses the HVAC modes.
  Changing the home's units affects the next state update and service call.
  The device keeps its configured unit or the home's unit at discovery.
- **Lights with the default `basic` schema** can use separate topics for
  power, brightness, RGB, RGBW, RGBWW, white, HS, XY, colour temperature
  and effects. A shared state topic can use a different value template
  for each attribute. Command templates, brightness and white scales,
  custom power payloads and kelvin or mired temperatures are supported.
  Set `on_command_type` to `first`, `last` (the default) or `brightness`
  to control when the power command goes out. A light can report its
  own colour mode. Attributes without feedback use optimistic updates
  and can recover their last values after a restart.
- **Lights with `schema: template`** use `command_on_template` and
  `command_off_template` to send one message to `command_topic` per call.
  The templates receive a boolean `state` and any requested transition.
  The on template can also use brightness, RGB channels, hue, saturation,
  colour temperature, flash and effect. Temperatures use mireds unless
  `color_temp_kelvin` is true. Without a separate `brightness_template`,
  brightness scales the RGB values. A single `state_topic` can supply
  all the readings. Use `state_template` for lowercase `on` and `off`.
  Without that template or the topic, the light assumes commands succeed
  and restores its last state on restart. The same applies when
  `optimistic` is true.
- **Lights with `schema: json`** (what Zigbee2MQTT announces for every
  bulb): brightness and its scale, colour modes (colour temperature, hs,
  xy, rgb, rgbw, rgbww, white), effects, flash and transition, read from the
  device's JSON state and sent as the same JSON commands Home Assistant
  sends; optimistic lights as for switches.
- **The `mqtt.publish` action**, with QoS 0, 1 and 2, retain, and a
  message expiry on MQTT 5.
- **Topic triggers** in automations and `wait_for_trigger`. The trigger
  subscribes at QoS 0, 1 or 2. A topic can use `+` and `#` wildcards.
  Topic and payload templates render when the trigger attaches. A
  `value_template` can extract the text to compare with `payload` from
  each message. Actions still receive the original `trigger.payload`,
  the actual `trigger.topic`, the delivered `trigger.qos` and, for JSON,
  `trigger.payload_json`. The encoding defaults to UTF-8. ASCII, Latin-1
  and raw bytes (`encoding: ""`, read with `trigger.payload | list`) also work.
  If no broker is configured or enabled, hars keeps the subscription
  ready for a broker added later. An MQTT-only `wait_for_trigger` can
  therefore wait indefinitely where Home Assistant would skip the wait.

For example, this automation in `automations.yaml` republishes the topic
of any hall door that opens. A message of `{"door":"open"}` on
`hall/a/state` publishes `hall/a/state` on `alerts/open`.

```yaml
- alias: Hall door opened
  trigger_variables:
    room: hall
  triggers:
    - trigger: mqtt
      topic: "{{ room }}/+/state"
      qos: 1
      payload: "OPEN"
      value_template: "{{ value_json.door | upper }}"
  actions:
    - action: mqtt.publish
      data:
        topic: alerts/open
        payload: "{{ trigger.topic }}"
```

hars speaks MQTT 3.1, 3.1.1 and 5. Like Home Assistant, it moves an entry
to MQTT 5 if your broker takes it.

**MQTT over TLS** works in Settings and on import. With `certificate: auto`,
hars uses its built-in Mozilla roots. With a PEM bundle in an imported entry, it trusts
only those CAs for that broker. The broker certificate must match the
configured host. The MQTT 5 test and reconnects use the same TLS settings.
If verification fails, hars never retries over plain TCP. Entries without
a certificate setting use plain TCP regardless of port.

To add a broker, go to **Settings > Devices & services > Add
integration > MQTT** and type its address and port, and a user name and
password if it asks for them. hars tests the connection before it saves
the broker, as Home Assistant does. Open **Advanced options** to set the
client ID and keepalive or choose **Auto** under **Broker certificate
validation**. Auto verifies the broker before sending credentials and
saves `certificate: auto`. The default **Off** sends credentials and
messages unencrypted. You can add one broker. If the test fails, the form comes
back without its fields, as in Home Assistant: press **Submit** once to get
them back.

hars does not yet support custom CA uploads in the UI, WebSockets, client
certificates, `tls_insecure: true`, other discovered entity types,
climate ranges, humidity, presets or swing, discovered device triggers,
entities from `mqtt:` in
`configuration.yaml`, the `mqtt.dump` and `mqtt.reload` actions, the MQTT
pages of the UI, and Tasmota's and other integrations that are set up
through MQTT. Sensors ignore `group` and read payloads as UTF-8 regardless
of the configured `encoding`.

### Sun

`sun.sun` and the six `sensor.sun_next_*` sensors are calculated from your
home's location. The times match Home Assistant's to within a millisecond.
A new install has the sun integration. An import keeps it off if you had
turned it off in Home Assistant.

### Companion app

The Home Assistant iOS app works with hars. The app sends your phone's data
to hars, encrypted when the app's registration supports encryption.

- **Location:** a `device_tracker`, which moves the matching `person`
  between zones.
- **Sensors:** the sensors and binary sensors that the app reports, such as
  battery level.
- **Notifications:** `notify.mobile_app_<device>`, `notify.notify`, and
  `notify.send_message`. hars sends a notification over the app's local
  push connection while the app holds one open, and through the app's push
  service otherwise. An automation can choose its message with
  `{{ iif(is_state('binary_sensor.door', 'on'), 'Door open', 'Door closed') }}`.
  Both alternatives run, so use a Jinja `if` to skip an unsafe expression.

Not yet: Assist timer notifications, and templates that the app asks hars to
render.
hars is tested with version 2026.9.0 of the iOS app. The Android app is
untested.

### Notifications in the sidebar

`persistent_notification.create` (or `notify.persistent_notification`) shows a
message in the notification panel of the sidebar, and
`persistent_notification.dismiss` and `.dismiss_all` take messages away. A
message can use Markdown. A second message with the same `notification_id`
replaces the first. As in Home Assistant, a restart clears them.

Not yet: the `persistent_notification` trigger.

### Number helpers

Create a slider or number box in the UI or under `input_number:` in
`configuration.yaml`. Set `min` and `max` and optionally a `step` (default 1).
Use `input_number.set_value` for a value in range. The `increment` and
`decrement` actions stop at the limits. Administrators can reload YAML
with `input_number.reload`.

On startup, YAML `initial` takes precedence. Otherwise the helper restores
the last value if it falls within the limits and uses the minimum if it
doesn't. Import preserves `.storage/input_number` byte for byte. As in HA,
the helper ignores legacy `initial` fields when loading that file.

### Counters

Create counters in the UI or under `counter:` in YAML. A counter starts
at `initial` (default 0) and restores its last value on startup unless
`restore` is false. Import preserves `.storage/counter` byte for byte.

Use `counter.increment` or `counter.decrement` to change the value by
`step` (default 1). Both actions and `counter.reset` respect optional
`minimum` and `maximum` bounds. Without a minimum, decrementing can take
the count below zero. `counter.set_value` accepts a nonnegative multiple
of the step within the configured bounds.

### Date and time helpers

Create a helper in the UI or under `input_datetime:` in YAML. Enable
`has_date`, `has_time` or both. An `initial` value takes precedence over
the restored state. Without either, the helper starts at local midnight.

Use `input_datetime.set_datetime` with `date`, `time` or both to change
individual parts. Alternatively, pass a complete `datetime` or a Unix
`timestamp`. A timestamp converts to the configured time zone.
A time trigger can use `at: input_datetime.alarm` or an `entity_id` and
a signed `offset`. A time alone repeats daily. A date schedules one
occurrence, at midnight if it has no time. Editing the helper reschedules
the trigger.

Administrators can reload YAML with `input_datetime.reload`. Import
preserves `.storage/input_datetime`.

### Dropdown helpers

Create a dropdown in the UI or under `input_select:` in `configuration.yaml`.
Provide at least one choice in `options`. At startup the helper uses
`initial` if configured, then a valid restored choice, then the first option.

Use `input_select.select_option` to choose by name, or `select_first`,
`select_last`, `select_next` and `select_previous` to move through the list.
Set `cycle: false` to stop at either end. The `set_options` action replaces
the choices at runtime and selects the first if the current choice disappears.
Administrators can reload YAML with `input_select.reload`. Import preserves
`.storage/input_select`. Startup removes duplicate choices from legacy stores.

### Text helpers

Create a text field in the UI or under `input_text:` in configuration.yaml.
Use `input_text.set_value` with a `value` in automations. Values outside
the configured length range are ignored. The default range is 0 to 100
characters. The pattern is a frontend hint. Password mode masks the field
in the UI but leaves the value visible in state and storage.

At startup, `initial` takes precedence over a restored value. Administrators
can reload YAML with `input_text.reload`. Import preserves `.storage/input_text`.

### Button helpers

Create a button in the UI or under `input_button:` in `configuration.yaml`.
An automation can watch its state for changes. Each `input_button.press`
sets the state to the UTC time of the press. The state starts as `unknown`
and the last press survives a restart. Administrators can reload YAML with
`input_button.reload`. Import preserves `.storage/input_button`.

### Toggle helpers

Create a toggle in the UI or define it under `input_boolean:` in
`configuration.yaml`. For example, `quiet_hours:` creates
`input_boolean.quiet_hours`. Use `input_boolean.turn_on`, `turn_off` or
`toggle` from an automation. At startup, a configured `initial` value wins.
Otherwise the helper restores its last state and defaults to off.

UI helpers live in `.storage/input_boolean`, which `hars import` copies
verbatim. Only administrators can edit these helpers or run
`input_boolean.reload` to pick up YAML changes.

### People and zones

`person` entities and `zone.home` are built in. hars reads them from Home
Assistant's own storage files, so an import keeps them.

## Entity types

An integration creates entities of the types below. An integration that needs
another type, such as `camera`, `alarm_control_panel`, or `humidifier`, needs that
type added first. [Add an entity component](guides/add-an-entity-component.md)
shows how.

| Entity type | Services |
|---|---|
| `light` | `light.turn_on`, `light.turn_off`, `light.toggle` |
| `switch` | `switch.turn_on`, `switch.turn_off`, `switch.toggle` |
| `scene` | `scene.turn_on` |
| `button` | `button.press` |
| `climate` | Home Assistant's ten `climate` services |
| `vacuum` | `start`, `pause`, `stop`, `return_to_base`, `clean_spot`, `locate`, `set_fan_speed`, `send_command` |
| `select` | `select_option`, `select_first`, `select_last`, `select_next`, `select_previous` |
| `number` | `set_value` |
| `cover` | `open_cover`, `close_cover`, `stop_cover`, `set_cover_position`, `toggle`, and the five `*_tilt` services |
| `lock` | `lock`, `unlock`, `open` |
| `fan` | `turn_on`, `turn_off`, `toggle`, `set_percentage`, `increase_speed`, `decrease_speed`, `set_preset_mode`, `oscillate`, `set_direction` |
| `media_player` | `turn_on`, `turn_off`, `toggle`, `volume_up`, `volume_down`, `volume_set`, `volume_mute`, `media_play_pause`, `media_play`, `media_pause`, `media_stop`, `media_next_track`, `media_previous_track`, `media_seek`, `play_media`, `select_source`, `select_sound_mode`, `shuffle_set`, `repeat_set`, `join`, `unjoin`, `clear_playlist` |
| `remote` | `turn_on`, `turn_off`, `toggle`, `send_command`, `learn_command`, `delete_command` |
| `weather` | `weather.get_forecasts` |
| `notify` | `notify.send_message` (shared across `mobile_app` and plugins) |
| `image` | Plugin still images via `GET` and `HEAD /api/image_proxy/{entity_id}`. No snapshot-to-file service |
| `sensor`, `binary_sensor`, `event`, `device_tracker` | None. These types are states only |

## Planned

The roadmap sets no dates and no order for the items below. To show that you
need one, [open an integration request](https://github.com/adamt94/hars/issues/new?template=integration_request.yml),
or add a 👍 to a request that exists.

Work left on the integrations above:

- Hue button, dial, and doorbell events.
- The `lifx.*` services, the signal-strength sensor's readings, and LIFX
  light strips, tiles, the Clean and Night Vision bulbs.
- More SwitchBot device types.

New integrations and features:

| Planned | What it brings |
|---|---|
| MQTT, what remains | Other discovery types, remaining climate controls, vacuum area cleaning, discovered device triggers, additional trigger encodings, custom CA uploads in the UI, client certificates, changing the broker's settings from the UI |
| ESPHome, what remains | More entity types; Assist; discovery |
| Bluetooth, what remains | Xiaomi BLE and SwitchBot devices, connections through a proxy, the computer's own adapter, discovery |
| Google Cast, what remains | Options in the UI, media browsing and media sources, YouTube by video id, `cast.show_lovelace_view`, artwork through hars |
| Shelly, what remains | remaining Gen1 devices, sleeping outbound-WS devices, `update`/additional platforms, BLU gateways, zeroconf discovery, reauth/options |
| Helpers (`input_*`, `template`) | Toggles, numbers, and template entities |
| To-do lists (`todo`) | Shopping and to-do lists |
| Text-to-speech | Spoken announcements |
| SwitchBot webhooks, remote access | Features that need a public URL |

A large integration that not everyone uses, such as a Zigbee stack, goes
behind a Cargo feature. People who don't use the integration
don't carry its code in memory
([performance rule 10](PERF.md#rules)).

## Ask for an integration

[Open an integration request](https://github.com/adamt94/hars/issues/new?template=integration_request.yml).
Say which devices you have and which entities and services you use. That
detail decides how much of the integration must be ported first.

## Add an integration yourself

[Add an integration](guides/add-an-integration.md) walks through a complete
port, with `met` as the example. Agree the integration with a maintainer in
an issue before you start, because each one adds to the binary and to the
memory that every user pays for.

### Samsung washer plugin

The optional [local Samsung washer plugin](../plugins/samsung_washer/README.md)
starts in monitor mode. The owner must verify the certificate profile, panel
and cycle transitions before enabling the one-load overnight automation.
