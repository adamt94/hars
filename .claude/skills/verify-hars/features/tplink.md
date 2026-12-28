# TP-Link Smart Home

Build with `cargo build --release --locked -p ha-server --features tplink`.
Use a fresh `$V up` and `$V doctor`. Only use an authorised test plug.
Keep credentials, addresses, identifiers and device names out of evidence.

1. Check `$V api GET /api/config/config_entries/flow_handlers` includes
   `tplink`. A default build omits it and rejects starting that flow.
2. Open Settings > Devices & services > Add integration > TP-Link Smart
   Home. Leave Host empty and submit to discover a P110M. Selecting it
   should show the TP-Link ID and password fields. A private IPv4 host
   skips the picker. Cancel here if no credentials are available.
3. Authenticate through the local form. Verify one switch, a W reading
   and two kWh readings in the device view and with GET /api/states.
   Avoid switching any connected load without explicit permission.
4. Stop and start the test instance. Verify the same four entities and
   no duplicate entry. Remove the entry and confirm the entities and
   its private credential file disappear. Finish with `$V down`.

## Without a device

A debug build with the feature finds stand-ins on 127.0.0.1 and broadcasts
nothing. `tplink-device.py CONTROL` starts one device per port from
CONTROL + 1 up (`GET /devices` on CONTROL lists them); the account is
`user@example.com` / `correct horse`.

```sh
python3 .claude/skills/verify-hars/scripts/tplink-device.py 19900 &
export HARS_DEV_TPLINK=19900 HARS_BIN=target/debug/hars   # before $V up
curl -s 127.0.0.1:19900/log                               # commands received
curl -s 127.0.0.1:19900/away -d '{"device": "strip"}'     # and /back, /set
```

Add a device by its address (`127.0.0.1:PORT`) or with an empty host, switch
it, and check the command in `/log`, the state, `unavailable` after `/away`,
and the same entities after a restart.
