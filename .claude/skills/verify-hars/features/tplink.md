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
