# Install hars

**Moving from Home Assistant?** [Start with the migration guide](MIGRATE.md)
before creating a new account.

## Choose how to run hars

- **[Docker installer](../README.md#get-started)** · One command on Linux,
  macOS or Windows. Docker restarts hars after a reboot.
- **[Without Docker](NATIVE.md)** · Build and run hars yourself on Linux or macOS.
- **[Docker Compose](INSTALL-ADVANCED.md#docker-compose)** · Manage hars alongside your other containers.

## Update a Docker install

If you used the one-command installer, run the [install command](../README.md#get-started) again. It keeps the image selected on the existing container.
Your data stays in `~/hars/config`. Check your current image with
`docker inspect -f '{{.Config.Image}}' hars`.

## Manage hars

| Task | Command |
|---|---|
| View logs | `docker logs -f hars` |
| Stop | `docker stop hars` |
| Start | `docker start hars` |
| Uninstall and keep data | `docker stop hars && docker rm hars` |

On Linux, add `sudo` before each Docker command if the installer needed it.

## Your data and backups

Stop hars, copy the entire `hars/config` folder in your home folder,
including hidden files, then start hars again. Keep the copy private.
It contains logins and device settings.

On Linux, some files belong to root. You can back them up with these commands.

```sh
docker stop hars
sudo tar czf hars-backup-$(date +%F).tar.gz -C ~/hars config
docker start hars
```

To restore, stop hars, move the current `config` folder aside, put the
backed-up `config` folder in its place and start hars.

## Troubleshooting

- **Docker isn’t running?** Start Docker, wait for it to finish opening,
  then repeat the install command.
- **Can’t connect from your phone?** Use the local network address printed
  by the installer. Connect to the same Wi-Fi as the computer running hars.
- **Missing devices after an import?** Check `~/hars/config/import-report.json`
  and [version compatibility](IMPORT.md#which-home-assistant-releases).
- **Something else?** Run `docker logs hars` to see what happened.
  [More troubleshooting tips](INSTALL-ADVANCED.md#troubleshooting).

## Install a specific version

New installs use **stable**. Rerunning the installer keeps an existing
container's channel or version, including older installs on **latest**.
Back up the config before switching, especially if the release is older.

| Tag | What you get |
| --- | --- |
| `stable` | Most recent promoted release, normally updated weekly |
| `latest` | Development builds from each push to main |
| `X.Y.Z` | A fixed version. |

To switch channels, replace `stable` in the appropriate command with the tag you want.

```sh
curl -fsSL https://raw.githubusercontent.com/adamt94/hars/main/install.sh | HARS_IMAGE=ghcr.io/adamt94/hars:stable sh
```

```powershell
$env:HARS_IMAGE = 'ghcr.io/adamt94/hars:stable'
try { irm https://raw.githubusercontent.com/adamt94/hars/main/install.ps1 | iex }
finally { Remove-Item Env:HARS_IMAGE }
```

To use a
[GitHub Release](https://github.com/adamt94/hars/releases), replace `X.Y.Z`
below with the version number, leaving off the leading `v`. Keep the version number if you remove the container.

**Linux or macOS**

```sh
version=X.Y.Z
curl -fsSL "https://raw.githubusercontent.com/adamt94/hars/v$version/install.sh" | HARS_IMAGE="ghcr.io/adamt94/hars:$version" sh
```

**Windows PowerShell**

```powershell
$version = 'X.Y.Z'
$env:HARS_IMAGE = "ghcr.io/adamt94/hars:$version"
try { irm "https://raw.githubusercontent.com/adamt94/hars/v$version/install.ps1" | iex }
finally { Remove-Item Env:HARS_IMAGE }
```

## More options

[Change the port or data folder](INSTALL-ADVANCED.md#its-settings) ·
[Importing by hand](IMPORT.md#importing-by-hand) ·
[Scripted setup](INSTALL-ADVANCED.md#without-a-browser-scripted-setup)
