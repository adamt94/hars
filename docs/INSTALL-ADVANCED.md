# Advanced installation options

## What the install command does

[install.sh](../install.sh) (Linux, macOS) and [install.ps1](../install.ps1)
(Windows) do the same steps:

1. Check for Docker. If it's missing, ask, then install it: Docker's
   official script on Linux, Docker Desktop through Homebrew (macOS) or
   winget (Windows). On macOS, if Docker Desktop or OrbStack is installed and
   selected but stopped, start it; for another stopped runtime (such as
   colima), tell you to start it instead of installing Docker Desktop. On
   Linux, if your user can't use Docker directly, use `sudo`.
2. Download `ghcr.io/adamt94/hars:stable` on a new install. Upgrades keep
   the container's image unless you [select another](INSTALL.md#install-a-specific-version).
   The release workflow publishes images for x86-64 and ARM64.
3. Make the `hars` folder (`hars/config` holds the data) and `hars/hars.env`
   (settings). If a container named `hars` already runs from that folder,
   stop it (giving hars its minute to save) and remove it; the data stays.
   It checks the port first, and refuses to touch a `hars` container that
   keeps its data anywhere else.
4. With `HARS_IMPORT`, run `hars import` on the Home Assistant copy.
5. Start the container: named `hars`, restarted by Docker after a crash or a
   reboot, given a minute to save when stopped. On Linux it shares the
   host's network (`--network host`), so hars can find devices on your LAN.
   Docker on macOS and Windows runs in a Linux VM, so the port is published
   instead (`-p 8123:8123`). hars still reaches devices at the addresses
   they were set up with, but network broadcasts don't get out, so it can't
   find a LIFX bulb that moved to a new IP address, or Google Cast devices.
6. Wait until hars answers, print the address, and open it in your browser.

Running it again does the same: that is the upgrade.

### Its settings

Set these before the command: `curl -fsSL … | HARS_PORT=8124 sh` on Linux and
macOS, `$env:HARS_PORT = '8124'; irm … | iex` in PowerShell.

| Setting | Does |
|---|---|
| `HARS_DIR` | where hars keeps its folder (default: `hars` in your home folder) |
| `HARS_PORT` | the web port (default: 8123, or the next free one up to 8133) |
| `HARS_IMPORT` | a copy of a Home Assistant 2026.6 to 2026.11 config folder ([which releases](IMPORT.md#which-home-assistant-releases)) to bring over before hars first starts (a new install only; otherwise [import by hand](IMPORT.md#importing-by-hand)) |
| `HARS_YES=1` | answer yes to the questions (installing Docker), for unattended installs |
| `HARS_IMAGE` | another image, such as one you built (`docker build -t hars .`) |

`hars/hars.env` is passed to the container. It holds `HARS_BIND` (the port;
the installer keeps it across upgrades) and can hold `RUST_LOG=debug` for
more detail in the log. Edit it, then run the install command again.

## Docker Compose

If you'd rather manage hars with Compose, on a Linux machine with Docker and
Docker Compose:

```sh
mkdir hars && cd hars
curl -fsSLO https://raw.githubusercontent.com/adamt94/hars/main/compose.yaml
docker compose up -d
```

Then open `http://<your-machine>:8123` and follow the onboarding screens.
The data is in `./config` next to `compose.yaml`. The container is also
named `hars`, so `docker logs -f hars` works; run the other commands in the
folder with `compose.yaml`:

| To | Run |
|---|---|
| stop / start | `docker compose stop` / `docker compose start` |
| upgrade | `docker compose pull && docker compose up -d` |
| remove (data stays) | `docker compose down` |

Compose defaults to `stable`. To choose another image, set
`HARS_IMAGE=ghcr.io/adamt94/hars:latest` (or a version tag) in
`.env` next to `compose.yaml` before running Compose. Older Compose files
that specify `latest` keep using it until replaced. If you run Compose from
a clone, set the override before `git pull` to stay on `latest`.
To change the port, add
`environment: [HARS_BIND=0.0.0.0:8124]` under the service. With Docker
Desktop (macOS, Windows) host networking is off by default: turn it on in
Docker Desktop's settings, or replace `network_mode: host` with
`ports: ["8123:8123"]` (then hars can't find a LIFX bulb that changes IP
address).

To move from Home Assistant with Compose, before the first
`docker compose up`:

```sh
docker compose run --rm -v /path/to/ha-copy:/ha:ro hars import /ha --dry-run
docker compose run --rm -v /path/to/ha-copy:/ha:ro hars import /ha
```

## Without a browser (scripted setup)

To set hars up from a script, create the owner before the first start. This
completes onboarding, so the browser goes straight to the login page. With
the installer, set `HARS_YES=1`, run it, then:

```sh
docker stop hars
docker run --rm -v ~/hars/config:/config "$(docker inspect -f '{{.Image}}' hars)" auth add YOUR_NAME YOUR_PASSWORD
docker start hars
```

(With Compose: `docker compose run --rm hars auth add YOUR_NAME
YOUR_PASSWORD` before `docker compose up -d`.) It prints `created owner
"YOUR_NAME"; onboarding is complete`. To keep the password out of your
shell history, run `read -rs PW`, type it, and write `"$PW"` in its place.
The same command adds more logins later.

The location then stays at Home Assistant's defaults (0,0, time zone UTC,
metric units, named "Home"), which sunrise and sunset, time triggers and the
days in history follow. Write your own to `config/.storage/core.config`
(Home Assistant's own file) and restart:

```sh
sudo tee ~/hars/config/.storage/core.config >/dev/null <<'END'
{"version": 1, "minor_version": 4, "key": "core.config", "data": {
  "latitude": 0.0, "longitude": 0.0, "elevation": 11,
  "unit_system_v2": "metric", "location_name": "Home",
  "time_zone": "Europe/London", "currency": "GBP", "country": "GB",
  "language": "en", "radius": 100, "external_url": null, "internal_url": null}}
END
docker restart hars
```

Put in your own values. `unit_system_v2` is `metric` or `us_customary`.
`time_zone` is a name like `America/New_York`; hars reads it only from this
file, not from `TZ`, and an unknown name means UTC. `elevation` and `radius`
(the size of the home zone) are in meters. Keep every key: if the file
doesn't load, hars won't start and `docker logs hars` says why.

## Just the binary, or from source

- **The Linux binary:** the image's `/hars` is a static Linux binary:

  ```sh
  id=$(docker create ghcr.io/adamt94/hars:stable)
  docker cp "$id":/hars ./hars
  docker cp "$id":/frontend ./frontend
  docker rm "$id"
  HARS_CONFIG=./config HARS_FRONTEND=./frontend ./hars
  ```

  It reads `HARS_CONFIG` (default `./config`), `HARS_BIND` (default
  `0.0.0.0:8123`), and `HARS_FRONTEND` (an unpacked `hass_frontend` folder;
  without it only the API is served).

[Build from source on Linux or macOS](NATIVE.md).

## Troubleshooting

- **The command says Docker isn't running.** Open your Docker app (Docker
  Desktop, OrbStack, or colima on a Mac; Docker Desktop on Windows) and wait
  until it says that it is running. Paste the command again. On a Mac you
  can also [skip Docker](NATIVE.md).
- **The page doesn't load from another device.** Use the address with
  numbers that the installer printed, not `localhost`. Check that both
  devices are on the same network. On Windows, allow Docker Desktop through
  the firewall if it asks.
- **Something else went wrong.** `docker logs hars` shows why. For more
  detail, uncomment `RUST_LOG=debug` in `hars/hars.env` and run the install
  command again.
- **An integration or automation is missing after an import.**
  `hars/config/import-report.json` says why.
- **"Integrations can't be added or removed here"** when you pick an
  integration in **Add integration**, **"This can't be changed here"** when
  you save a device or an area, or nothing happens when you delete an
  integration. Your config folder has a file from an older Home Assistant release,
  which hars reads but won't overwrite, so it couldn't save the change. The
  message and the log name the file. Start Home Assistant 2026.6 or 2026.7
  once on the folder, then
  [import it again](IMPORT.md#which-home-assistant-releases).
- **The browser shows Home Assistant's onboarding screen** and the log says
  `not set up yet`: there is no login yet. Follow the screens, or set up
  [without a browser](#without-a-browser-scripted-setup).
- **`Error: Address already in use (os error 98)` in the log:** something
  else, often Home Assistant, already uses the port. Stop it, or pick
  another port (`HARS_PORT`, or `HARS_BIND` in `hars.env`).
