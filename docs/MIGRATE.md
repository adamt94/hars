# Move from Home Assistant to hars

Use this guide for a **new Docker install**. For a native build,
[follow the native import steps](NATIVE.md#moving-from-home-assistant).
Already set up hars in Docker?
[Preview an import first](IMPORT.md#importing-by-hand).

hars can bring over logins, dashboards, areas, supported devices and YAML
automations from Home Assistant **2026.6 through 2026.11**. History starts
fresh. Check [your devices](INTEGRATIONS.md) first. Newer dashboard cards
and automations may need changes because hars uses the 2026.6.1 interface.

## 1. Make a copy

Stop Home Assistant. Copy its entire configuration folder to a folder named
`ha-copy` in your home folder on the computer that will run hars. Include
hidden files. You should see `configuration.yaml` and the hidden `.storage`
folder directly inside `ha-copy`. If you’re using a backup, unpack it first.

**Keep Home Assistant stopped** so both systems don’t run the same
automations. To compare them while Home Assistant is running, use
[shadow mode](SHADOW.md) instead.

## 2. Install and import

Run the command for your computer. It installs hars in Docker and imports
the copy. Your original Home Assistant folder stays untouched.

**Linux or macOS** · Terminal

```sh
curl -fsSL https://raw.githubusercontent.com/adamt94/hars/main/install.sh | HARS_IMPORT="$HOME/ha-copy" sh
```

**Windows** · PowerShell

```powershell
$env:HARS_IMPORT = "$HOME\ha-copy"
try { irm https://raw.githubusercontent.com/adamt94/hars/main/install.ps1 | iex }
finally { Remove-Item Env:HARS_IMPORT }
```

## 3. Check your home

Open the address the installer prints and sign in with your Home Assistant
login. Check your devices, dashboards and automations. If something is
missing, open `hars/config/import-report.json` in your home folder.
[See what changes by Home Assistant version](IMPORT.md#which-home-assistant-releases).

**To switch back**, run `docker stop hars` and restart Home Assistant with
its original folder.
