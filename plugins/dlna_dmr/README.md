# DLNA Digital Media Renderer

This optional plugin uses async-upnp-client 0.46.2, the client in Home
Assistant 2026.6.1. It controls one media player per renderer using SOAP
and receives UPnP events. It accepts MediaRenderer versions 1 to 3 with
AVTransport, ConnectionManager and RenderingControl services.

## Install or migrate

Stop hars and set `HARS_CONFIG` to the destination configuration directory.
For migration run `hars import` first. Import preserves v1 entries and
entity IDs even though it reports external plugins as unsupported by
built-in integrations. From the repository root with Python 3.11 or newer,
run

```sh
hars plugin install ./plugins/dlna_dmr
python3 -m venv "$HARS_CONFIG/plugins/.data/dlna_dmr/.venv"
"$HARS_CONFIG/plugins/.data/dlna_dmr/.venv/bin/python3" -m pip install -r plugins/dlna_dmr/requirements.txt
```

Alternatively set `HARS_DLNA_DMR_PYTHON` to an interpreter with those
dependencies. Start hars. Imported entries connect automatically. For
a new entry select **Add integration → DLNA Digital Media Renderer**.
Supply the renderer's XML device description URL, such as
`http://192.168.1.42:1400/description.xml`. Find it in the renderer's
UPnP LOCATION advertisement or an existing entry's `url`.

Use a trusted LAN and a reserved private IPv4 address. The service
URLs must use that same IP. Redirects, hostnames, IPv6 and credentials
in the URL are unsupported. HTTPS device certificates are not verified.
The plugin checks the advertised UDN against the entry before controlling
the device. Neither the UDN nor UPnP notifications authenticate a device.

## Events and controls

Allow inbound TCP from the renderer to the host. Each entry uses its own
event listener on the local interface facing the renderer. The default
port is dynamic. Imported `listen_port` values must be distinct per
interface. A `callback_url_override` must reach this listener directly
from the renderer IP. The plugin refreshes position and availability
at HA's ten-second interval and respects `poll_availability`. Rejected
subscriptions and leases shorter than 70 seconds use polling. It retries
a disconnected device after ten seconds.

Check playback state, pause, stop, next, previous, seek, volume and
mute on your renderer. Available actions depend on the device and
transport state. Try `play_media` with an absolute HTTP(S) URL the
renderer can reach. Supply a MIME type or a media type such as `music`
with a file extension. The plugin builds DIDL metadata without fetching
the media. Avoid URLs with secrets as the renderer may return the URL
in player state. Check physical controls, network recovery and the
entity ID after import and restart.

This plugin omits SSDP discovery, media browsing, relative and media-source
URLs, artwork, repeat, shuffle, sound modes and an options editor. Run
the client tests offline with `python3 -m unittest discover -s plugins/dlna_dmr`
after installing the dependencies.
