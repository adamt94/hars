# Run hars without Docker

On Linux and macOS you can run hars directly on your home network.
This also lets your Mac discover devices such as LIFX bulbs. You’ll need
to start hars again after a reboot.

## 1. Install the tools

Install [Rust](https://rustup.rs), Git, Python 3, curl and unzip.
On a Mac, run `xcode-select --install` for the command line tools.
On Linux, install your distribution’s C build tools too.

## 2. Build hars

Open Terminal and run these commands. The first build takes a few minutes.
The script downloads and verifies the Home Assistant dashboard for you.

```sh
git clone https://github.com/adamt94/hars hars-native
cd hars-native
sh scripts/build-native.sh
```

The standard build includes MQTT and HomeKit. To omit MQTT and keep HomeKit,
rebuild after the script installs the dashboard. Using `--no-default-features`
alone disables both integrations.

```sh
cargo build --release --locked -p ha-server --no-default-features --features homekit
```

## 3. Start hars

Already use Home Assistant? [Import your setup](#moving-from-home-assistant) before the first start.

From the `hars-native` folder, run this each time you want to start hars.

```sh
HARS_FRONTEND=./target/hars-frontend ./target/release/hars
```

Open [localhost:8123](http://localhost:8123) and create your account.
Leave Terminal open while hars runs. Press **Ctrl+C** to stop it.
Your settings are in `hars-native/config`.

**To update**, stop hars, run `git pull --ff-only && sh scripts/build-native.sh`
in the same folder, then repeat step 3.

## Moving from Home Assistant?

Before step 3, stop Home Assistant and [make a copy of your configuration](MIGRATE.md#1-make-a-copy).
Preview the import, then run it again without `--dry-run` if you’re happy
with the report.

```sh
./target/release/hars import "$HOME/ha-copy" --dry-run
```

After the import, start hars and sign in with your existing login.
