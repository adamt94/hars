# Home Assistant import details

For a new install, follow [Move from Home Assistant](MIGRATE.md).
Use this page to preview an import, troubleshoot files or check
[version compatibility](#which-home-assistant-releases).

## Importing by hand

[Back up hars](INSTALL.md#your-data-and-backups) and stop Home Assistant.
Replace `/path/to/ha-copy` with the path to a copy of your configuration.
Preview the changes with the exact image used by the installed container.

```sh
docker stop hars
docker run --rm -v ~/hars/config:/config -v /path/to/ha-copy:/ha:ro "$(docker inspect -f '{{.Image}}' hars)" import /ha --dry-run
```

Review the output before applying the import.

```sh
docker run --rm -v ~/hars/config:/config -v /path/to/ha-copy:/ha:ro "$(docker inspect -f '{{.Image}}' hars)" import /ha
docker start hars
```

If hars already has a login, or has run once, the import refuses to replace
what's there; add `--force` to replace it. `--force` also removes a YAML
file that hars has in a folder your configuration includes whole
(`!include_dir_...`) and the import doesn't bring: left there, it would be
loaded beside the imported ones, and an old automation would run again.
The import lists each file it would remove first.

The import stops, before it changes anything, when two names are one file
to the file system `hars/config` is on (on a Mac, `Parts.yaml` and
`parts.yaml`): two files it brings, or one it brings and one that is
there. Rename one and import again. It also stops when the folder you
import from and `hars/config` are the same folder under two paths. Stop Home Assistant before
starting hars if both use port 8123.

An import that fails says so and puts back what it had changed. One that
was interrupted (the machine lost power, the process was killed) can leave
two folders in `hars/config`, and the next import stops when it finds
either, because it clears no folder it didn't make:

- `.import-staging` is the copy the import was working on. Nothing in it
  is the only copy of anything. If no other import is running, delete it.
- `.import-backup` holds the files of yours that the import had moved
  aside when it stopped: stores under `.storage`, and YAML files in the
  folders they were in, nested ones too. It is the only copy of those
  files. Keep it until you have done one of these:
  - To finish the import: move `.import-backup` somewhere else if you may
    still want the old files, then run the import again with `--force`.
  - To go back: copy everything in `.import-backup` to the same place in
    `hars/config` (`cp -a .import-backup/. .` from inside `hars/config`),
    then delete `.import-backup`. This puts your old files back. A file
    the import had added where you had none (a store or YAML file new to
    this folder) is still there, and the backup can't say which those
    are. If you have your own backup of `hars/config`, restoring that is
    the sure way.

`.import-backup` is also what is left if an import fails and can't put
everything back. The error says so and names the folder.

### Which Home Assistant releases

The file `.HA_VERSION` in the config folder says which release wrote it.

| Your Home Assistant | The import |
|---|---|
| 2026.6.x or 2026.7.x | works. hars copies the files as they are |
| 2026.8.x to 2026.11.x | works. hars first puts some files back into the 2026.6 form ([below](#coming-from-20268-to-202611)) |
| older than 2026.6 | refused. Update Home Assistant to a release from 2026.6 to 2026.11 (not later: `ha core update --version 2026.11.2`, or the `2026.11.2` image tag), let it start once, then copy the folder again |
| newer than 2026.11 | not tested. hars imports the folder if every file is in a format it reads or converts, and says the release is untested. Otherwise it refuses, names the file, and changes none of your files |

hars behaves like Home Assistant 2026.6.1 and shows the 2026.6 app,
whichever release you come from. The import says so, and
`import-report.json` records the release (`ha_version`), whether hars is
tested with it (`ha_version_tested`) and the release hars behaves like
(`behaves_like`).

The import decides file by file: it checks each file's own storage version,
not only `.HA_VERSION`. It never writes to the folder you import from,
and refuses to put hars's folder inside it. It converts and checks a copy
first, and it replaces files in your hars folder only when every file has
passed. The report is written last. If that fails, the files are already
in place, and the import prints its summary and the error.

#### Coming from 2026.7

- The UI is 2026.6's: pages and cards the frontend gained since aren't
  there, and a dashboard that uses a newer card shows an error in that
  card's place.
- An automation that uses a trigger or condition 2026.7 made generally
  available (`light.turned_on`, `climate.started_heating`, ...; a Labs
  preview in 2026.6) is `unavailable`. `import-report.json` lists each one
  with the reason, and the automation stays in your YAML untouched.
- Behaviour follows 2026.6. Two rules 2026.7 changed: which zone wins when
  zones overlap (2026.6: the nearest centre; 2026.7: the smallest zone) and
  how a person's state follows a router or Bluetooth tracker.
- The companion app's Live Activity push tokens (`mobile_app`, new in
  2026.7) are kept in the imported file until hars next changes it, then
  dropped, as Home Assistant 2026.6 would drop them. `newer_stores` in the
  report names such files.

#### Coming from 2026.8 to 2026.11

Everything above applies, and these releases store some things in a newer
format. hars reads and writes the 2026.6 formats only, so the import
converts these files. The terminal and `import-report.json` (`converted`,
`converted_entries`, `dropped`, `not_converted`, `split_devices`,
`parent_devices`) say what was converted in your folder.

| Since | What changed in Home Assistant | What the import does |
|---|---|---|
| 2026.8 | The device list (`core.device_registry`, storage version 3): every device belongs to one integration. A device that two integrations shared became two devices with new ids | Writes the list in the 2026.6 format. The two devices stay two, with the new ids, because your entities already point at them |
| 2026.8 | The entity list (`core.entity_registry` 1.23) has a setting for how new entity ids are made | Leaves the setting out. If you changed it, the report lists it under `dropped`. hars makes entity ids as 2026.6 does |
| 2026.9 | Child devices (device list 3.4): a part of a device, such as one socket of a power strip, kept in its own list without a maker or model | Lists each as an ordinary device again, in its parent's area if it has none of its own. The maker and model are not in your files to bring back. The link to its parent is kept in the file but not shown |
| 2026.10 | LIFX settings (entry version 2): the bulb's serial is written without colons, in the settings, the device and the entity ids | Writes the serial with colons again, as hars's LIFX code expects it |
| 2026.10 | Hue settings (entry 1.2): Zigbee addresses moved from one kind of device connection to another | Nothing. hars and Home Assistant 2026.6 both run a 1.2 entry, and hars does not use those connections |
| 2026.11 | Entity names (`core.entity_registry` 1.24): a name you gave is stored without the device's name, which Home Assistant adds when it shows the name | Stores each name in full again. A name you gave an entity shows as 2026.11 showed it |
| 2026.11 | Weather settings (`met`, entry version 2): the place is stored another way, and the forecast's own name is gone. 2026.11 shows the entry's title instead | Stores the place the 2026.6 way and gives the forecast the entry's title as its name |
| 2026.11 | Last states (`core.restore_state`) are kept by an entity's registry id | Keeps them by entity id again, under the id each entity has now. A last state that 2026.11 would give to no entity in your registry is left out and listed under `dropped`. That includes the last state of an entity you removed: if it comes back, it starts without it |

What you will notice:

- **A device that two integrations shared is two devices.** Home Assistant
  2026.8 did this, and hars keeps it. Home Assistant still accepts the old
  device id in an action and takes it to mean both devices. hars does not:
  the old id reaches no device. The import names each automation, YAML
  file and dashboard that still uses an old id, with the two new ids to use
  instead. The automation still loads. hars does not edit your YAML.
- **An action on a device with child devices reaches less.** From 2026.9,
  Home Assistant takes an action on a device to include its child devices.
  hars reaches only the device's own entities. The import names each
  automation, YAML file and dashboard that uses such a device by id, with
  the child devices to add. Coming from 2026.10 or later, it also names
  each such device that has a label its child devices lack, because from
  2026.10 an action on the label reached them too. The import looks for
  an id as text in your YAML and dashboards: it misses one that a
  template builds, and can name the wrong file of two.
- **A target with `exclude` (2026.11) fails.** The import marks the
  automation with a warning. hars has no `exclude` in targets.
- **A weather forecast has "Forecast" in front of its name again.** In
  2026.11 the forecast of an entry titled "Cabin" shows as "Cabin". In hars
  it shows as "Forecast Cabin", the way 2026.6 names forecasts. The name is
  the entry's title: if you had given the forecast another name in 2026.6,
  2026.11 removed it from your files. The entity id is unchanged.
- **A name can differ in one capital letter.** 2026.11 capitalises what is
  left of a name after it takes the device's name off the front. "Desk lamp
  reading light" on the device "Desk lamp" became "Desk lamp Reading
  light" in 2026.11, and stays so.
- **The `sun` trigger's `offset_type` (2026.8) and `period` (2026.9), and
  dashboard cards added since 2026.6, are not in hars.** hars has no `sun`
  trigger yet, so an automation that uses one is `unavailable` and listed
  in the report whichever release wrote it. A newer card shows an error in
  its place.
- **The LIFX entry from before one entry per bulb is gone.** 2026.10
  removed it from your settings. It ran nothing.
- **An entity you removed and then add again can come back with a shorter
  name.** 2026.11 keeps a removed entity's name without its device's name
  and no note of the device. The import leaves such a name as it is and
  lists it under `not_converted`.
- **An entity whose device is gone loses the link to it.** 2026.8 and
  later do the same when they start. The report lists each under
  `dropped`.

What stops an import from these releases, with the reason on the terminal:

- The device list, the entity list, the last states or an integration's
  settings in a format newer than 2026.11's. For example:

  ```text
  Error: core.device_registry is storage version 3.5, in a config directory of Home Assistant 2026.12.0; hars reads version 1.12, as Home Assistant 2026.6.1 does, and converts versions 3.2 and 3.4 to it (Home Assistant 2026.8 to 2026.11). ...
  ```

  The area, floor, label and category lists and the people are refused at
  a newer version too. The remaining files follow Home Assistant's own
  rule, that a newer minor version of a file can be read by an older
  release. hars imports those and lists them in the report under
  `newer_stores`.

- A child device that is disabled only because its parent device is
  disabled. 2026.6 has no such state. Enable the parent in Home Assistant
  and copy the folder again.
- Two devices that hars could not tell apart: both hold the same identifier
  of an integration hars runs, and both or neither can be found first.
  From 2026.8 Home Assistant tells such devices apart by integration entry.
  hars finds a device by its identifier alone, as 2026.6 does. The message
  names the two devices.
- A device of another integration that still holds an identifier of a
  device you removed, where that device belonged to an integration hars
  runs. When the integration finds its device again, Home Assistant brings
  the removed one back. hars would attach it to the other integration's
  device. The message names both.
- Settings of the LIFX or weather integration that don't have the shape
  2026.10 and 2026.11 write, or settings of an integration hars runs at a
  version later than 2026.11 writes.

The conversion follows Home Assistant's own code: each rule is the reverse
of a migration in the release that made the change, or what that release
answers to code written for the old format. It is tested by a round trip:
one 2026.6.1 install, updated by each release's own code, must come back
through the import as it was, apart from the differences listed above. The
install in that test is small and made up. No real 2026.8 to 2026.11
install has been imported yet, so read the report and look your devices
over after an import. If something is wrong, your Home Assistant folder is
as you left it.

#### Going back to Home Assistant

Start Home Assistant on its own folder again. The import did not change
it. Starting a newer Home Assistant on the folder hars has been running on
is not tested when the import converted files.

#### Older files

The import also refuses a folder whose device, entity or area list or
integration settings are at an *older* storage version than 2026.6 writes:
start Home Assistant 2026.6 to 2026.11 on the folder once, which brings
them up to date, and copy it again.
