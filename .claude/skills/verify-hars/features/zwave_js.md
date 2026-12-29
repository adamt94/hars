# Z-Wave JS Server

Add a controller by URL to see paired binary switches and control them.
Their states follow reports from the server.

## Sub-features

- `manual` Add a server by WebSocket URL.
- `control` Turn a switch on or off.
- `reconnect` Recover after server loss.

## How to get to it (user POV)

In Settings > Devices & services > Add integration, choose Z-Wave. Submit
`ws://127.0.0.1:18596`. Imported entries use their saved URL. Open the
Test plug device from the integration page to find the switch.

## Driving it with hars-verify

Preconditions: Start a fresh verify-hars instance. With aiohttp installed,
run `python3 .claude/skills/verify-hars/scripts/zwave-js-server.py` on loopback.

- **manual** After setup, check that the server prints `start_listening` and
  `$V api GET /api/states/switch.test_plug` shows off.
- **control** Run `$V api POST /api/services/switch/turn_on '{"entity_id":"switch.test_plug"}'`.
  The server prints `node.set_value`. Repeat the GET and expect on.
- **reconnect** Stop the server. Run `$V api GET /api/states/switch.test_plug`
  and expect unavailable. Restart it and expect off under the same ID after
  reconnection. Run `$V stop` then `$V start` and repeat the GET.

## Gotchas

The stand-in starts off on each connection. Stop it and run `$V down`
when finished.
