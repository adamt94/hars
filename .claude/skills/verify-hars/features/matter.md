# Matter Server

Use a synthetic server and a fresh verify-hars run. Start
`python3 .claude/skills/verify-hars/scripts/matter-server.py` with aiohttp
installed. It listens on loopback port 18595. Do not use a real fabric.

1. Open Settings > Devices & services > Add integration. Search for Matter,
   select it and capture the URL form. Replace the default with
   `ws://127.0.0.1:18595/ws` and submit. Expect Test plug. Skip and finish.
2. Run `$V api GET /api/states/switch.test_plug` and expect off.
   Run `$V api POST /api/services/switch/turn_on '{"entity_id":"switch.test_plug"}'`.
   Check the server printed On and repeat the GET with `--until '"on"'`.
   Check `sensor.test_plug_temperature` reads 21.5. The device page also
   asks for `matter/node_diagnostics`, which currently returns `unknown_command`.
3. Stop the stand-in and wait for unavailable. Restart it and wait for
   off. Run `$V stop` and `$V start` and verify the same IDs return.
4. For import, copy the stopped run's three core stores (config entries,
   entity and device registries) to a synthetic HA source under `.storage`
   and write 2026.6.1 to `.HA_VERSION`. Follow [import](import.md) in
   another fresh run. Check the Matter entry is supported and repeat step 2.
5. Remove the entry in Settings. Confirm the plug state disappears. Stop
   the stand-in and run `$V down` for each instance.
