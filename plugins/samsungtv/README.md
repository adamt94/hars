# Samsung TV

The optional plugin controls Samsung Smart TVs with the local WebSocket
remote on port 8002 or 8001. It exposes a media player and a remote.
It matches the v2 entries used by Home Assistant 2026.6.1 for this
protocol. Legacy port 55000 and encrypted PIN models on 8000 are unsupported.

## Install and pair

Stop hars and set `HARS_CONFIG` to the destination configuration directory.
For migration, run `hars import` first. It preserves entries and registry IDs
even though the built-in import report lists external plugins as unsupported.
Protect backups as they can contain the TV token. From the repository root
with Python 3.11 or newer, run

```sh
hars plugin install ./plugins/samsungtv
python3 -m venv "$HARS_CONFIG/plugins/.data/samsungtv/.venv"
"$HARS_CONFIG/plugins/.data/samsungtv/.venv/bin/python3" -m pip install -r plugins/samsungtv/requirements.txt
```

Alternatively point `HARS_SAMSUNGTV_PYTHON` at an interpreter with these
dependencies. Start hars. Imported entries connect automatically. For new
entries, turn on the TV, select **Add integration → Samsung TV**, enter
its IPv4 address, submit the pairing step and approve HomeAssistant on
screen. Supply the network MAC if the TV reports no address or the wrong
one for its wired connection. Enable network wake on the TV for power on.

Reserve the address on a trusted LAN. The plugin checks the advertised
UDN (or saved MAC for entries without a UDN) before using a token. These
identifiers can be spoofed. Port 8002 uses the TV's unverified certificate,
and 8001 is plaintext without a token. An imported entry without a token may
prompt for approval. The plugin uses new or replacement tokens for the
current session and reconnects. It cannot write them back to existing
entries, so approval may be needed again after reload or restart. If
pairing is revoked or the address moves, remove the entry and pair again.

## Controls and hardware checks

Check both entity IDs after import and restart. Try TV, HDMI and an
installed app from the source list, a numeric channel via `play_media`,
volume steps, mute (a toggle), playback and `remote.send_command` with
`KEY_HOME`. Check power off and Wake-on-LAN (unicast and broadcast).
For TVs that report `PowerState`, the plugin checks it before opening the
socket and every ten seconds while connected, as in HA. Other TVs rely
on the connection closing to signal standby. The plugin retries ten
seconds after disconnect, allowing twenty seconds after power off. It
reports off with a MAC, otherwise unavailable.

This covers manual setup and WebSocket controls. It omits SSDP discovery,
UPnP volume level and mute feedback, art mode status, automation-based
wake, in-place reauthorization and custom key timing. Models may ignore
app enumeration or some keys. Send up to 25 keys including repeats per call,
with a one-second gap between keys. Commands for one TV run in order.
The 28-second request timeout includes time spent waiting behind earlier
commands, so let long sequences finish before sending another command.

Run the offline transport tests after installing dependencies with
`python3 -m unittest discover -s plugins/samsungtv`.
