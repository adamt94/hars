# Samsung Series 6 local washer

Unofficial, experimental, one WW90DG6U85LBU1 per plugin. The
[exact-model report](https://github.com/mbillow/localthings/issues/1022)
shows Table_02 reads. Authentication, writes and post-Finish restarts on
your firmware remain unverified. Start in monitor mode. Never leave a trial
unattended. Follow the appliance manual and use the panel if in doubt.

## Native setup

Reserve a private IPv4 address. From the repo root, with hars stopped, set
HARS_CONFIG to the absolute config directory and HOST to that address.
Use Python 3.11+ with system timezone data. Run as the hars user.

```sh
umask 077
data="$HARS_CONFIG/plugins/.data/samsung_washer"
unit="$data/$HOST"
mkdir -p "$unit"
cp -R plugins/samsung_washer "$HARS_CONFIG/plugins/"
python3 -m venv "$data/venv"
"$data/venv/bin/pip" install -r plugins/samsung_washer/requirements.txt
```

Install your authorized X.509 client chain and key as cert.pem and key.pem
in $unit, both mode 0600. See the upstream
[certificate profiles](https://github.com/QuiteYellow/SmartThings-Local/blob/main/docs/certificates.md).
No keys ship here. Do not share the directory or raw diagnostics.
If you lack authorized credentials, stop here. PSK and new OCF PKI
provisioning are unsupported. Keep peer verification enabled.

Start hars and add **Samsung washer** under Devices & services. Enter HOST.
Allow unicast UDP 5683, 49153 and 49152–49160 on the trusted LAN.
The plugin pins device, platform, model and firmware on first authenticated
access. Check the physical panel to verify the binding before allowing writes.
Timeout gets one settled fragment retry during connection. Rejection needs a
compatible profile. Check the entry reason and capabilities sensor. Missing
confirmed Observe registrations for operation, power, remote, course or alarms, unsupported records or missing courses keep controls
hidden. The host retries failed setups. Never retry an uncertain start without
checking the panel. After replacement or firmware changes stop hars, remove
owner approval, archive the identity file privately and repeat verification.

## Scratch Docker

Copy the plugin directory into the config as above and replace its plugin.json
with plugin.sidecar.json. Build with `docker build -t hars-washer plugins/samsung_washer`.
Create $HARS_CONFIG/plugins/run and run the container as the same numeric
UID/GID as hars, with the host's private data directory and socket directory
mounted read-write. Start it before hars. On Linux for example

```sh
docker run --rm --network host --user "$(id -u):$(id -g)" \
  -v "$data:/data" -v "$HARS_CONFIG/plugins/run:/run/hars" hars-washer
```

Use a separate data directory from other services. Keep the socket private.
The sidecar needs the same LAN access. Do not run both transports together.

## Supervised commissioning

1. Compare power, child lock, both Smart Control positions, stage, alarm,
   remaining minutes, settings and course against the panel. Check Eco 40-60
   is 1C and Drain/Spin is 28. 27 is Rinse+Spin. Check the allowed spin list,
   Eco temperature lock and any disabled dials. The extra vsvs remote path is
   ignored. No door sensor, remote enable, power-on or lock bypass is assumed.
2. With hars stopped, create $unit/owner.json privately. Replace the placeholder
   with the exact contents of $unit/identity after verification. Restart after
   each change. Omitted switches default to false.

   ```json
   {"identity":"REPLACE_LOCALLY","timezone":"Europe/London","manual":true,
    "settings":false,"delay":false,"chain":false}
   ```

3. With a suitable load, close the door, enable Stay Connect in SmartThings
   and physically enable Smart Control. Test Eco and Drain Spin buttons first.
   Verify the selected course and settings before pressing Run. Supervise
   Pause, Run to resume, Stop and readback. Enable settings only after
   checking masks for both courses. Check spin and rinse choices against the
   panel. Delay enables a separate 0–24 hour Delay End number with settings.
   Verify the finish estimate and clear delay before starting. Never use it
   to schedule the overnight start. Other optional writes, including dosing,
   DRLC and diagnosis, lack sufficient evidence. Placeholder values do not
   establish installed dispensers. Negative watts are ignored.
4. Supervise all three cycles manually. Confirm fresh Run with an active
   stage, then Finish, then Ready with stage None and unchanged authorization
   for **each** cycle, including the second 28. Do not enable chaining if
   these transitions are absent. Check Smart Control loss while ready.
5. Only after those checks set chain true. Copy the two entries in
   [automations.yaml](automations.yaml) into your automation list, replacing
   the entity IDs with the registered ones and the notify target with your
   phone. Match the hars timezone. Reload automations. Arm then Cancel while
   idle and confirm the attention message and reason. Acknowledge clears it.
   Test Smart Control loss while armed and verify notification again.
6. Load, close, enable Smart Control and Arm once within 12 hours before
   03:00. Supervise the first scheduled run. Check exactly three starts and
   completions, 1C → 28 → 28, and final complete. The five-minute window
   expires without catch-up. Cancel prevents remaining writes, including
   later cycles. It cannot recall a sent command or stop a running appliance.
   Use panel Stop if needed. No auto-resume after failure or restart.
   Inspect the panel before acknowledging attention.

Optional owner.json deadlines in seconds can shorten the defaults
`select=30, start=120, eco=21600, spin=3600, ready=300, total=30600`.
Reads must settle within the bounds. Any uncertainty requires manual
continuation. Observe updates invalidate the snapshot and trigger a fresh
read. No partial notification can authorize a start. Subscriptions renew
every 15 minutes. During a sequence the worker also reconciles on silence.

## Development

Install requirements.txt plus PyYAML==6.0.3 and run
`python -m unittest discover -s plugins/samsung_washer`. Tests use synthetic
representations and injected time. No HA parity vectors are introduced.
Mappings and test cases adapted from [LocalThings](https://github.com/mbillow/localthings)
under LICENSE-LocalThings. See LICENSE-smartthings-local and NOTICE for
the transport. Dependencies are installed separately. Retain their packaged
licenses when distributing images. No credential redistribution rights are implied.
