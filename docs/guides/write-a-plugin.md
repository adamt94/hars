# Writing a hars plugin

`hars` plugins are standalone executables (or sidecar services) that talk to `hars` over newline-delimited JSON-RPC 2.0 (`stdin`/`stdout` or a Unix socket). They work in any language—static Rust/Go/Zig binaries install with one click inside `hars`'s `FROM scratch` Docker image, and Python/Node plugins can run natively or as a sidecar container.

## Directory layout

Place a plugin under `<config>/plugins/<domain>/`:

```text
<config>/plugins/my_plug/
  plugin.json            # required manifest (schema_version: 1)
  icon.png               # optional local brand icon
  translations/en.json   # optional HA-format strings (config flow & entity labels)
  icons.json             # optional HA-format entity/service icons
  bin/my_plug            # executable referenced by transport.command
```

## `plugin.json`

```json
{
  "schema_version": 1,
  "domain": "my_plug",
  "name": "My Smart Plug",
  "version": "0.1.0",
  "iot_class": "local_push",
  "config_flow": true,
  "transport": {
    "type": "stdio",
    "command": "bin/my_plug",
    "args": []
  },
  "capabilities": {
    "entity_domains": ["switch", "light", "button", "scene", "climate", "vacuum", "select", "number", "cover", "lock", "siren", "fan", "media_player", "remote", "notify", "sensor", "binary_sensor", "event", "image"],
    "config_entry_version": 1
  }
}
```

For a sidecar container (e.g. Python/Node), set `transport` to:

```json
{ "type": "unix_socket" }
```

Your sidecar listens on `<config>/plugins/run/<domain>.sock` and speaks the exact same NDJSON JSON-RPC 2.0 protocol.

## Wire protocol (NDJSON JSON-RPC 2.0)

Every message is one JSON object followed by `\n` (max 256 KiB per line).

### Requests from `hars` → plugin

1. **`initialize`** — handshake sent immediately on connect:
   - params: `{"protocol_version": 1, "hars_version": "...", "domain": "my_plug", "data_dir": "..."}`
   - result: `{"protocol_version": 1, "plugin_version": "0.1.0"}`
2. **`flow.step`** — runs one step of the **Add integration** dialog:
   - params: `{"flow_id": "...", "step_id": "user", "input": null | {...}}`
   - result: one of:
     - `{"type": "form", "step_id": "user", "schema": [{"name": "host", "required": true, "kind": {"type": "string"}}], "errors": {}}`
     - `{"type": "create_entry", "title": "Desk Plug", "unique_id": "plug-1", "data": {"host": "192.168.1.50"}}`
     - `{"type": "abort", "reason": "cannot_connect"}`
3. **`flow.cancel`** — user closed the dialog (`{"flow_id": "..."}`).
4. **`entry.setup`** — start running one config entry. The optional `unique_id` is the saved HA entry identifier, which can differ from the ID advertised today. Example request parameters (`{"entry_id": "...", "unique_id": "...", "title": "...", "data": {...}, "options": {...}}`).
5. **`entry.unload`** — stop managing an entry (`{"entry_id": "..."}`).
6. **`entity.call`** — user or automation called a service (`{"entry_id": "...", "unique_id": "...", "domain": "switch", "service": "turn_on", "data": {...}}`).
7. **`shutdown`** — graceful exit before `hars` stops.

### Notifications / requests from plugin → `hars`

Send without `"id"` for fire-and-forget, or include `"id"` to receive `{"result": ...}` / `{"error": ...}`:

- **`device.upsert`**: `{"entry_id", "identifier", "name", "manufacturer", "model", "sw_version", "suggested_area"}` (devices are matched by `(domain, identifier)`. For HA imports, `dlna_dmr` can reuse a live UPnP row with the same UDN already linked to this entry. Plugins cannot claim another entry’s device by supplying connections)
- Sensor registrations can include `state_class`, `options` for enum sensors,
  and `disabled_by_default: true` for opt-in sensors. Existing registry
  choices take precedence over the default.
- **`entity.upsert`**: `{"entry_id", "unique_id", "domain", "device_identifier", "name", "original_icon", "device_class", "unit_of_measurement", "supported_features", "supported_color_modes": [...], "source_list": [...], "sound_mode_list": [...], "volume_step": 0.1}` (domain-specific fields like `options`, `min_value`/`max_value`/`step`/`mode`, `code_format`, `preset_modes`/`speed_count`, `fan_speed_list`, `source_list`/`sound_mode_list`/`volume_step`, `hvac_modes`/`fan_modes`/`swing_modes`/`swing_horizontal_modes`/`min_temp`/`max_temp`/`target_temp_step`/`min_humidity`/`max_humidity`/`target_humidity_step` are optional)
  A media player with a native play/pause key can set `direct_play_pause`
  to `true` on upsert to receive `media_play_pause` directly. Otherwise the
  host chooses play or pause from the player's state.
  Set `capabilities.domain_scoped_ids` to `true` in the manifest when two
  domains share an HA unique ID. Prefix every wire ID with its domain and
  a colon (for example `remote:aa:bb` and `media_player:aa:bb`). Only the
  registry strips this prefix. State updates and service calls use the
  full wire ID. Leave this capability off for existing unprefixed plugins.
- **`state.set`**: `{"entry_id", "unique_id", "state", "attributes": {...}}`
- **`entry.status`**: `{"entry_id", "state": "loaded" | "setup_retry" | "setup_error", "reason": "..."}`
- **`log`**: `{"level": "info" | "warn" | "error" | "debug", "message": "..."}`

### Sirens and chimes

Declare `siren` in `entity_domains`. In `entity.upsert`, combine the feature
bits for turn on (1), turn off (2), tones (4), volume (8) and duration (16).
For tones, send `available_tones` as a list of names or integers, or a map
such as `{"1":"Chime","2":"Bell"}`. The host resolves a mapped name to its
integer ID. A `turn_on` call includes only supported parameters from `tone`,
`volume_level` (0 to 1) and `duration` (seconds). Toggle sends `turn_on` or
`turn_off` based on the last reported state. Report `on` or `off` with
`state.set`.

### Publishing still images

Declare `image` in `entity_domains` and register an entity with
`entity.upsert`. For each new frame send `state.set` with the same entry
and unique ID. Replace the placeholder with standard base64, without a
data URL prefix or line breaks.

```json
{"jsonrpc":"2.0","method":"state.set","params":{"entry_id":"entry","unique_id":"map","state":"image","attributes":{"data":"<base64>"}}}
```

The host recognizes PNG, JPEG, GIF and WebP headers. The entire JSON line
must fit in 256 KiB, so keep the raw image below 192 KiB with room for
the envelope. Send `unavailable` to discard the frame. On reconnect send
a fresh frame. The host keeps only the latest image in memory and sets
the state to its UTC receipt time. Use `entity_picture` to display it.
Treat the URL as a credential. Tokens rotate every five minutes and the
previous token remains valid for one interval.

### Reporting button, motion or doorbell events

Include `event` in `entity_domains`. Send `entity.upsert` with `domain` set
to `event`, a nonempty `event_types` list such as `["press", "hold"]` and
optionally a `device_class` of `button`, `doorbell` or `motion`. For each
occurrence, send `state.set` with the type in `state` and any details in
`attributes`. For example, a keypad can send these parameters.

```json
{"entry_id":"e1","unique_id":"keypad","state":"hold","attributes":{"key":2}}
```

hars supplies the UTC timestamp and exposes the type as `event_type`.
The reserved states `unavailable` and `unknown` take the entity offline and
bring it back with its last occurrence, respectively. Send `unknown` at
setup to show a restored event without triggering another one.

## Installing and testing

- **From a local folder:** `HARS_CONFIG=./config hars plugin install ./my_plug`
- **From a bundle URL:** `HARS_CONFIG=./config hars plugin install https://example.com/my_plug.json`
- **In the UI:** **Settings → Devices & services → Add integration → Hars Plugins** (zero restart required).

See [`plugins/roborock/`](../../plugins/roborock/README.md) for a complete
working plugin supporting both `stdio` and Docker `unix_socket` transports.

The [Sonos plugin](../../plugins/sonos/README.md) shows how to use
`entity.upsert` replies for media player groups and handle UPnP events.
