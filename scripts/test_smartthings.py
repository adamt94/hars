"""Offline tests for the SmartThings plugin (no external dependencies)."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
import stat
import sys
import tempfile
from types import SimpleNamespace as NS
import unittest
from unittest.mock import AsyncMock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/smartthings"))
import smartthings_plugin as plugin

sys.path.pop(0)
VECTORS = json.loads((ROOT / "scripts/vectors/smartthings.json").read_text())


def st(value, unit=None, data=None):
    return NS(value=value, unit=unit, data=data)


def dev(device_id: str, label: str, category: str, status: dict, *, room_id="r1"):
    return NS(
        device_id=device_id,
        label=label,
        location_id="loc-home",
        room_id=room_id,
        parent_device_id=None,
        presentation_id="demo",
        ocf=NS(
            manufacturer_name="Samsung",
            model_code="MODEL-X",
            model_number="MN-01|REV2",
            firmware_version="1.2.3",
        ),
        components={
            c: NS(id=c, label=c.capitalize(), manufacturer_category=category, user_category=None)
            for c in status
        },
    )


def fixture_devices() -> tuple[dict[str, Any], dict[str, dict]]:
    devices = {}
    statuses = {}

    def put(d, s):
        devices[d.device_id] = d
        statuses[d.device_id] = s

    put(
        dev(
            "dev-ac",
            "Living Room AC",
            "AirConditioner",
            ac_s := {
                "main": {
                    "switch": {"switch": st("on")},
                    "airConditionerMode": {
                        "airConditionerMode": st("coolClean"),
                        "supportedAcModes": st(["auto", "cool", "dry", "wind", "heat"]),
                    },
                    "airConditionerFanMode": {
                        "fanMode": st("medium"),
                        "supportedAcFanModes": st(["auto", "low", "medium", "high", "turbo"]),
                    },
                    "fanOscillationMode": {
                        "fanOscillationMode": st("vertical"),
                        "supportedFanOscillationModes": st(
                            ["fixed", "vertical", "horizontal", "all"]
                        ),
                    },
                    "custom.airConditionerOptionalMode": {
                        "acOptionalMode": st("windFree"),
                        "supportedAcOptionalMode": st(
                            ["off", "sleep", "speed", "windFree", "quiet"]
                        ),
                    },
                    "temperatureMeasurement": {"temperature": st(24.5, "C")},
                    "thermostatCoolingSetpoint": {"coolingSetpoint": st(22.0, "C")},
                    "demandResponseLoadControl": {
                        "drlcStatus": st({"duration": 60, "drlcLevel": 1, "override": False})
                    },
                    "samsungce.airConditionerBeep": {"beep": st("on")},
                    "samsungce.airConditionerLighting": {"lighting": st("off")},
                }
            },
        ),
        ac_s,
    )
    put(
        dev(
            "dev-therm",
            "Hall Thermostat",
            "Thermostat",
            th_s := {
                "main": {
                    "thermostatMode": {
                        "thermostatMode": st("auto"),
                        "supportedThermostatModes": st(["off", "heat", "cool", "auto", "eco"]),
                    },
                    "thermostatOperatingState": {
                        "thermostatOperatingState": st("pending heat")
                    },
                    "thermostatFanMode": {
                        "thermostatFanMode": st("auto"),
                        "supportedThermostatFanModes": st(["auto", "on"]),
                    },
                    "temperatureMeasurement": {"temperature": st(20.5, "C")},
                    "thermostatHeatingSetpoint": {"heatingSetpoint": st(19.0, "C")},
                    "thermostatCoolingSetpoint": {"coolingSetpoint": st(24.0, "C")},
                    "relativeHumidityMeasurement": {"humidity": st(48, "%")},
                }
            },
        ),
        th_s,
    )
    put(
        dev(
            "dev-washer",
            "Laundry Washer",
            "Washer",
            w_s := {
                "main": {
                    "switch": {"switch": st("on")},
                    "remoteControlStatus": {"remoteControlEnabled": st("true")},
                    "washerOperatingState": {
                        "machineState": st("run"),
                        "supportedMachineStates": st(["stop", "run", "pause"]),
                        "washerJobState": st("aIWash"),
                    },
                    "custom.washerSpinLevel": {
                        "washerSpinLevel": st("rinseHold"),
                        "supportedWasherSpinLevel": st(
                            ["noSpin", "rinseHold", "400", "800", "1200"]
                        ),
                    },
                    "custom.washerWaterTemperature": {
                        "washerWaterTemperature": st("tapCold"),
                        "supportedWasherWaterTemperature": st(["tapCold", "cold", "40", "60"]),
                    },
                    "custom.washerRinseCycles": {
                        "washerRinseCycles": st("2"),
                        "supportedWasherRinseCycles": st(["1", "2", "3", "4", "5"]),
                    },
                    "samsungce.kidsLock": {"lockState": st("locked")},
                    "powerConsumptionReport": {
                        "powerConsumption": st(
                            {
                                "energy": 1450,
                                "power": 320,
                                "start": "2026-06-01T10:00:00Z",
                                "end": "2026-06-01T10:15:00Z",
                            }
                        )
                    },
                }
            },
        ),
        w_s,
    )
    put(
        dev(
            "dev-fridge",
            "Kitchen Fridge",
            "Refrigerator",
            fr_s := {
                "main": {
                    "contactSensor": {"contact": st("closed")},
                    "samsungce.powerCool": {"activated": st("True")},
                    "custom.waterFilter": {"waterFilterStatus": st("replace")},
                },
                "cooler": {
                    "contactSensor": {"contact": st("open")},
                    "thermostatCoolingSetpoint": {
                        "coolingSetpoint": st(3, "C"),
                        "coolingSetpointRange": st({"minimum": 1, "maximum": 7, "step": 1}),
                    },
                },
                "freezer": {
                    "contactSensor": {"contact": st("closed")},
                    "thermostatCoolingSetpoint": {
                        "coolingSetpoint": st(-19, "C"),
                        "coolingSetpointRange": st({"minimum": -23, "maximum": -15, "step": 1}),
                    },
                },
                "icemaker": {"switch": {"switch": st("on")}},
            },
        ),
        fr_s,
    )
    put(
        dev(
            "dev-bulb",
            "Desk Lamp",
            "Light",
            b_s := {
                "main": {
                    "switch": {"switch": st("on")},
                    "switchLevel": {"level": st(50)},
                    "colorTemperature": {"colorTemperature": st(2700)},
                    "colorControl": {"hue": st(50), "saturation": st(80)},
                }
            },
        ),
        b_s,
    )
    put(
        dev(
            "dev-hood",
            "Range Hood",
            "Vent",
            hl_s := {
                "main": {},
                "lamp": {
                    "samsungce.lamp": {
                        "brightnessLevel": st("high"),
                        "supportedBrightnessLevel": st(["off", "low", "high"]),
                    }
                },
            },
        ),
        hl_s,
    )
    put(
        dev(
            "dev-fan",
            "Ceiling Fan",
            "Fan",
            fn_s := {"main": {"switch": {"switch": st("on")}, "fanSpeed": {"fanSpeed": st(2)}}},
        ),
        fn_s,
    )
    put(
        dev(
            "dev-shade",
            "Roller Shade",
            "Blind",
            cv_s := {
                "main": {
                    "windowShade": {"windowShade": st("partially open")},
                    "windowShadeLevel": {"shadeLevel": st(65)},
                    "battery": {"battery": st(88, "%")},
                }
            },
        ),
        cv_s,
    )
    put(
        dev(
            "dev-lock",
            "Front Lock",
            "SmartLock",
            lk_s := {
                "main": {
                    "lock": {
                        "lock": st(
                            "locked",
                            data={"codeId": "1", "codeName": "Owner", "method": "keypad"},
                        )
                    }
                }
            },
        ),
        lk_s,
    )
    put(
        dev(
            "dev-vac",
            "Jet Bot",
            "RobotCleaner",
            vc_s := {
                "main": {
                    "samsungce.robotCleanerOperatingState": {"operatingState": st("homing")},
                    "robotCleanerTurboMode": {"robotCleanerTurboMode": st("extraSilence")},
                }
            },
        ),
        vc_s,
    )
    put(
        dev(
            "dev-bar",
            "Soundbar",
            "NetworkAudio",
            mp_s := {
                "main": {
                    "switch": {"switch": st("on")},
                    "audioMute": {"mute": st("unmuted")},
                    "audioVolume": {"volume": st(35)},
                    "mediaPlayback": {
                        "playbackStatus": st("playing"),
                        "supportedPlaybackCommands": st(
                            ["play", "pause", "stop", "fastForward", "rewind"]
                        ),
                    },
                    "mediaInputSource": {
                        "inputSource": st("BT"),
                        "supportedInputSources": st(["D.IN", "BT", "HDMI1", "WIFI"]),
                    },
                    "mediaPlaybackShuffle": {"playbackShuffle": st("enabled")},
                    "mediaPlaybackRepeat": {"playbackRepeatMode": st("one")},
                    "audioTrackData": {
                        "audioTrackData": st({"title": "Dawn Chorus", "artist": "Synth"})
                    },
                }
            },
        ),
        mp_s,
    )
    put(
        dev(
            "dev-plug",
            "Smart Plug",
            "SmartPlug",
            pl_s := {"main": {"switch": {"switch": st("on")}}},
        ),
        pl_s,
    )
    put(
        dev(
            "dev-btn",
            "Wall Button",
            "RemoteController",
            bt_s := {
                "main": {
                    "button": {
                        "button": st("pushed"),
                        "supportedButtonValues": st(["pushed", "double", "held"]),
                    }
                }
            },
        ),
        bt_s,
    )
    return devices, statuses


class FakeClient:
    def __init__(self, backend: FakeBackend) -> None:
        self.backend = backend
        self.token: str | None = None
        self.refresh_token_function = None
        self.new_subscription_id_callback = None
        self.max_connections_reached_callback = None
        self.deleted_subs: list[str] = []
        self.created_subs: list[tuple[str, str]] = []
        self.commands: list[tuple] = []
        self.scenes_executed: list[str] = []
        self.sse_done = asyncio.Event()

    def authenticate(self, token: str) -> None:
        self.token = token

    async def get_locations(self):
        if self.token == "bad-token":
            raise plugin.SmartThingsAuthError("bad token")
        return self.backend.locations

    async def get_rooms(self, location_id: str):
        return [NS(room_id="r1", name="Living Room")]

    async def get_devices(self, location_ids=None):
        return list(self.backend.devices.values())

    async def get_device_status(self, device_id: str):
        return self.backend.statuses[device_id]

    async def get_device_health(self, device_id: str):
        return NS(state=self.backend.health.get(device_id, "ONLINE"))

    async def get_scenes(self, location_id: str):
        return [
            NS(
                scene_id="scene-evening",
                name="Evening",
                icon="213",
                color="FF9900",
                location_id=location_id,
            )
        ]

    async def create_subscription(self, location_id: str, installed_app_id: str):
        self.created_subs.append((location_id, installed_app_id))
        return NS(subscription_id="sub-new", registration_url="https://example.invalid/sse")

    async def delete_subscription(self, sub_id: str) -> None:
        self.deleted_subs.append(sub_id)

    async def subscribe(self, location_id: str, installed_app_id: str, sub) -> None:
        await self.sse_done.wait()

    async def execute_device_command(self, did, cap, cmd, comp, **kwargs) -> None:
        self.commands.append((did, cap, cmd, comp, kwargs.get("argument")))

    async def execute_scene(self, scene_id: str) -> None:
        self.scenes_executed.append(scene_id)


class FakeBackend:
    def __init__(self) -> None:
        self.devices, self.statuses = fixture_devices()
        self.health: dict[str, str] = {}
        self.locations = [NS(location_id="loc-home", name="Home")]
        self.client = FakeClient(self)
        self.on_event = None
        self.on_health = None
        self.on_delete = None
        self.refreshes: list[tuple[str, str, str]] = []

    def create_client(self) -> FakeClient:
        return self.client

    async def refresh_oauth_token(
        self, client_id: str, client_secret: str, refresh_token: str
    ) -> dict:
        self.refreshes.append((client_id, client_secret, refresh_token))
        return {
            "access_token": "fresh-access",
            "refresh_token": "fresh-refresh",
            "expires_in": 86400,
        }

    def attach_listeners(self, client, dids, status_by_dev, on_ev, on_hl, on_del) -> None:
        self.on_event = on_ev
        self.on_health = on_hl
        self.on_delete = on_del


class SmartThingsPluginTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self) -> None:
        self.tmpdir = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmpdir.cleanup)
        self.backend = FakeBackend()
        self.out: list[dict] = []
        self.host = plugin.Plugin(self.backend, lambda **msg: self.out.append(msg))
        self.addAsyncCleanup(self.host.close)
        await self.host.handle("initialize", {"data_dir": self.tmpdir.name})

    def find_upsert(self, wire_id: str) -> dict:
        return next(
            m["params"]
            for m in reversed(self.out)
            if m["method"] == "entity.upsert" and m["params"]["unique_id"] == wire_id
        )

    def find_state(self, wire_id: str) -> dict:
        return next(
            m["params"]
            for m in reversed(self.out)
            if m["method"] == "state.set" and m["params"]["unique_id"] == wire_id
        )

    async def start_entry(self, **extra_data) -> None:
        data = {
            "location_id": "loc-home",
            "subscription_id": "sub-old",
            "token": {
                "access_token": "tok-1",
                "installed_app_id": "app-1",
            },
            **extra_data,
        }
        await self.host.handle(
            "entry.setup",
            {"entry_id": "entry-1", "title": "Home", "data": data, "options": {}},
        )
        for _ in range(10):
            await asyncio.sleep(0)

    async def call(self, wire_id: str, service: str, **data) -> None:
        await self.host.handle(
            "entity.call",
            {
                "entry_id": "entry-1",
                "unique_id": wire_id,
                "service": service,
                "data": data,
            },
        )

    async def test_process_status_matches_ha_vectors(self) -> None:
        raw = {
            "main": {
                "custom.disabledComponents": {
                    "disabledComponents": st(["burner-6", "lamp", "cooler"])
                },
                "custom.disabledCapabilities": {
                    "disabledCapabilities": st(
                        ["washerOperatingState", "dryerOperatingState", "switchLevel"]
                    )
                },
                "washerOperatingState": {
                    "supportedMachineStates": st(["run", "pause", "stop"]),
                    "machineState": st("stop"),
                },
                "dryerOperatingState": {
                    "supportedMachineStates": st(None),
                    "machineState": st("stop"),
                },
                "switchLevel": {"level": st(50)},
            },
            "burner-06": {"switch": {"switch": st("off")}},
            "lamp": {"switch": {"switch": st("on")}},
            "cooler": {"temperatureMeasurement": {"temperature": st(4, "C")}},
        }
        filtered = plugin.process_status(raw)
        self.assertEqual(
            sorted(filtered.keys()), VECTORS["process_status"]["remaining_components"]
        )
        self.assertEqual(
            sorted(filtered["main"].keys()),
            VECTORS["process_status"]["remaining_main_capabilities"],
        )

    async def test_all_platforms_match_ha_2026_6_1_vectors(self) -> None:
        await self.start_entry()
        self.assertEqual(self.backend.client.deleted_subs, ["sub-old"])
        self.assertEqual(self.backend.client.created_subs, [("loc-home", "app-1")])

        # Air Conditioner
        v_ac = VECTORS["air_conditioner"]
        ac_up = self.find_upsert(f"climate:{v_ac['unique_id']}")
        ac_st = self.find_state(f"climate:{v_ac['unique_id']}")
        self.assertEqual(ac_up["supported_features"], v_ac["supported_features"])
        self.assertEqual(ac_up["hvac_modes"], v_ac["hvac_modes"])
        self.assertEqual(ac_up["fan_modes"], v_ac["fan_modes"])
        self.assertEqual(ac_up["swing_modes"], v_ac["swing_modes"])
        self.assertEqual(ac_up["preset_modes"], v_ac["preset_modes"])
        self.assertEqual(ac_st["state"], v_ac["hvac_mode"])
        self.assertEqual(ac_st["attributes"]["current_temperature"], v_ac["current_temperature"])
        self.assertEqual(ac_st["attributes"]["temperature"], v_ac["target_temperature"])
        self.assertEqual(ac_st["attributes"]["fan_mode"], v_ac["fan_mode"])
        self.assertEqual(ac_st["attributes"]["swing_mode"], v_ac["swing_mode"])
        self.assertEqual(ac_st["attributes"]["preset_mode"], v_ac["preset_mode"])
        for k, val in v_ac["extra_state_attributes"].items():
            self.assertEqual(ac_st["attributes"][k], val)
        self.assertEqual(
            self.find_state(f"switch:{v_ac['beep_switch_uid']}")["state"], "on"
        )
        self.assertEqual(
            self.find_state(f"switch:{v_ac['lighting_switch_uid']}")["state"], "off"
        )

        # Thermostat
        v_th = VECTORS["thermostat"]
        th_up = self.find_upsert(f"climate:{v_th['unique_id']}")
        th_st = self.find_state(f"climate:{v_th['unique_id']}")
        self.assertEqual(th_up["supported_features"], v_th["supported_features"])
        self.assertEqual(th_up["hvac_modes"], v_th["hvac_modes"])
        self.assertEqual(th_st["state"], v_th["hvac_mode"])
        self.assertEqual(th_st["attributes"]["hvac_action"], v_th["hvac_action"])
        self.assertEqual(
            th_st["attributes"]["target_temp_low"], v_th["target_temperature_low"]
        )
        self.assertEqual(
            th_st["attributes"]["target_temp_high"], v_th["target_temperature_high"]
        )
        self.assertEqual(
            th_st["attributes"]["current_humidity"], v_th["current_humidity"]
        )

        # Washer (select, number, power binary_sensor — NO switch entity for Washer!)
        v_w = VECTORS["washer"]
        self.assertFalse(
            any(
                m["method"] == "entity.upsert"
                and m["params"]["unique_id"] == "switch:dev-washer_main_switch_switch_switch"
                for m in self.out
            )
        )
        self.assertEqual(
            self.find_state(f"binary_sensor:{v_w['power_binary_sensor_uid']}")["state"],
            "on",
        )
        self.assertEqual(
            self.find_upsert(f"select:{v_w['spin_uid']}")["options"],
            v_w["spin_options"],
        )
        self.assertEqual(
            self.find_state(f"select:{v_w['spin_uid']}")["state"],
            v_w["spin_current"],
        )
        rinse_up = self.find_upsert(f"number:{v_w['rinse_uid']}")
        self.assertEqual(
            (rinse_up["min_value"], rinse_up["max_value"], rinse_up["step"], rinse_up["mode"]),
            (v_w["rinse_min"], v_w["rinse_max"], v_w["rinse_step"], v_w["rinse_mode"]),
        )
        self.assertEqual(
            self.find_state(f"sensor:{v_w['job_sensor_uid']}")["state"],
            v_w["job_sensor_value"],
        )
        self.assertEqual(
            self.find_state(f"sensor:{v_w['energy_sensor_uid']}")["state"],
            str(v_w["energy_sensor_value"]),
        )
        p_st = self.find_state(f"sensor:{v_w['power_sensor_uid']}")
        self.assertEqual(p_st["state"], str(v_w["power_sensor_value"]))
        for k, val in v_w["power_sensor_extra"].items():
            self.assertEqual(p_st["attributes"][k], val)

        # Fridge (cooler temperature number, icemaker, power cool, suppressed main contact)
        v_fr = VECTORS["fridge"]
        self.assertFalse(
            any(
                m["method"] == "entity.upsert"
                and m["params"]["unique_id"]
                == "binary_sensor:dev-fridge_main_contactSensor_contact_contact"
                for m in self.out
            )
        )
        self.assertEqual(
            self.find_state(f"number:{v_fr['cooler_uid']}")["state"],
            str(v_fr["cooler_value"]),
        )
        self.assertEqual(
            self.find_state(f"switch:{v_fr['power_cool_uid']}")["state"], "on"
        )
        self.assertEqual(
            self.find_state(f"switch:{v_fr['icemaker_uid']}")["state"], "on"
        )
        self.assertEqual(
            self.find_state(f"button:{v_fr['filter_reset_uid']}")["state"], "unknown"
        )

        # Light, Lamp, Fan, Cover, Lock, Vacuum, MediaPlayer, Plug, Button Event, Scene
        v_lt = VECTORS["light"]
        lt_up = self.find_upsert(f"light:{v_lt['unique_id']}")
        lt_st = self.find_state(f"light:{v_lt['unique_id']}")
        self.assertEqual(lt_up["supported_color_modes"], v_lt["supported_color_modes"])
        self.assertEqual(lt_up["supported_features"], v_lt["supported_features"])
        self.assertEqual(lt_st["attributes"]["brightness"], v_lt["brightness"])
        self.assertEqual(lt_st["attributes"]["hs_color"], v_lt["hs_color"])

        v_lp = VECTORS["lamp"]
        self.assertEqual(
            self.find_state(f"light:{v_lp['unique_id']}")["attributes"]["brightness"],
            v_lp["brightness"],
        )

        v_fn = VECTORS["fan"]
        self.assertEqual(
            self.find_state(f"fan:{v_fn['unique_id']}")["attributes"]["percentage"],
            v_fn["percentage"],
        )

        v_cv = VECTORS["cover"]
        cv_st = self.find_state(f"cover:{v_cv['unique_id']}")
        self.assertEqual(cv_st["state"], "open")
        self.assertEqual(
            cv_st["attributes"]["current_position"], v_cv["current_cover_position"]
        )
        self.assertEqual(
            cv_st["attributes"]["battery_level"],
            v_cv["extra_state_attributes"]["battery_level"],
        )

        v_lk = VECTORS["lock"]
        lk_st = self.find_state(f"lock:{v_lk['unique_id']}")
        self.assertEqual(lk_st["state"], "locked")
        self.assertEqual(lk_st["attributes"], v_lk["extra_state_attributes"])

        v_vc = VECTORS["vacuum"]
        vc_st = self.find_state(f"vacuum:{v_vc['unique_id']}")
        self.assertEqual(vc_st["state"], v_vc["activity"])
        self.assertEqual(vc_st["attributes"]["fan_speed"], v_vc["fan_speed"])

        v_mp = VECTORS["media_player"]
        mp_up = self.find_upsert(f"media_player:{v_mp['unique_id']}")
        mp_st = self.find_state(f"media_player:{v_mp['unique_id']}")
        self.assertEqual(mp_up["supported_features"], v_mp["supported_features"])
        self.assertEqual(mp_up["source_list"], v_mp["source_list"])
        self.assertEqual(mp_st["state"], v_mp["state"])
        self.assertEqual(mp_st["attributes"]["volume_level"], v_mp["volume_level"])
        self.assertEqual(mp_st["attributes"]["source"], v_mp["source"])

        self.assertEqual(
            self.find_state(f"switch:{VECTORS['plug_switch']['unique_id']}")["state"],
            "on",
        )
        self.assertEqual(
            self.find_state(f"event:{VECTORS['button_event']['unique_id']}")["state"],
            "unknown",
        )
        self.assertEqual(
            self.find_state(f"scene:{VECTORS['scene']['unique_id']}")["attributes"],
            VECTORS["scene"]["extra_state_attributes"],
        )

    async def test_service_calls_events_health_and_unload(self) -> None:
        await self.start_entry()
        cmds = self.backend.client.commands

        # AC fan_only selects device's "wind" mode
        await self.call("climate:dev-ac_main", "set_hvac_mode", hvac_mode="fan_only")
        self.assertEqual(cmds[-1], ("dev-ac", "airConditionerMode", "setAirConditionerMode", "main", "wind"))

        # Thermostat dual setpoint in heat_cool
        await self.call(
            "climate:dev-therm_main",
            "set_temperature",
            target_temp_low=18.5,
            target_temp_high=23.5,
        )
        self.assertIn(
            ("dev-therm", "thermostatHeatingSetpoint", "setHeatingSetpoint", "main", 18.5),
            cmds[-2:],
        )
        self.assertIn(
            ("dev-therm", "thermostatCoolingSetpoint", "setCoolingSetpoint", "main", 23.5),
            cmds[-2:],
        )

        # Light low brightness clamps to level=1 so it doesn't turn off
        await self.call("light:dev-bulb_main", "turn_on", brightness=1, transition=2)
        self.assertEqual(cmds[-1], ("dev-bulb", "switchLevel", "setLevel", "main", [1, 2]))

        # Washer spin select & remote control enforcement
        await self.call(
            "select:dev-washer_main_custom.washerSpinLevel_washerSpinLevel_washerSpinLevel",
            "select_option",
            option="no_spin",
        )
        self.assertEqual(
            cmds[-1],
            ("dev-washer", "custom.washerSpinLevel", "setWasherSpinLevel", "main", "noSpin"),
        )
        self.backend.on_event(
            NS(
                device_id="dev-washer",
                component_id="main",
                capability="remoteControlStatus",
                attribute="remoteControlEnabled",
                value="false",
                data=None,
            )
        )
        with self.assertRaises(ValueError):
            await self.call(
                "select:dev-washer_main_washerOperatingState_machineState_machineState",
                "select_option",
                option="pause",
            )

        # Media player source map & vacuum fan speed & scene
        await self.call("media_player:dev-bar_main", "select_source", source="digital_input")
        self.assertEqual(cmds[-1], ("dev-bar", "mediaInputSource", "setInputSource", "main", "D.IN"))
        await self.call("vacuum:dev-vac_main", "set_fan_speed", fan_speed="maximum")
        self.assertEqual(
            cmds[-1],
            ("dev-vac", "robotCleanerTurboMode", "setRobotCleanerTurboMode", "main", "on"),
        )
        await self.call("scene:scene-evening", "turn_on")
        self.assertEqual(self.backend.client.scenes_executed, ["scene-evening"])

        # Live SSE button event triggers occurrence, health offline marks unavailable
        self.backend.on_event(
            NS(
                device_id="dev-btn",
                component_id="main",
                capability="button",
                attribute="button",
                value="double",
                data={},
            )
        )
        self.assertEqual(self.find_state("event:dev-btn_main_button")["state"], "double")

        self.backend.on_health(NS(device_id="dev-plug", status="OFFLINE"))
        self.assertEqual(
            self.find_state("switch:dev-plug_main_switch_switch_switch")["state"],
            "unavailable",
        )

        # Unload cleans up active SSE subscription
        await self.host.handle("entry.unload", {"entry_id": "entry-1"})
        self.assertIn("sub-new", self.backend.client.deleted_subs)

    async def test_config_flow_single_and_multi_location_and_oauth_refresh(self) -> None:
        # Single location
        form = await self.host.handle("flow.step", {"flow_id": "f1", "step_id": "user"})
        self.assertEqual(form["type"], "form")
        bad = await self.host.handle(
            "flow.step",
            {"flow_id": "f1", "step_id": "user", "input": {"access_token": "bad-token"}},
        )
        self.assertEqual(bad["errors"]["base"], "invalid_auth")

        created = await self.host.handle(
            "flow.step",
            {"flow_id": "f1", "step_id": "user", "input": {"access_token": "good-pat"}},
        )
        self.assertEqual(created["type"], "create_entry")
        self.assertEqual(created["unique_id"], "loc-home")

        # Multi-location picker
        self.backend.locations = [
            NS(location_id="loc-1", name="Main House"),
            NS(location_id="loc-2", name="Cabin"),
        ]
        step2 = await self.host.handle(
            "flow.step",
            {"flow_id": "f2", "step_id": "user", "input": {"access_token": "good-pat"}},
        )
        self.assertEqual(step2["step_id"], "location")
        picked = await self.host.handle(
            "flow.step",
            {"flow_id": "f2", "step_id": "location", "input": {"location_id": "loc-2"}},
        )
        self.assertEqual(picked["unique_id"], "loc-2")
        self.assertEqual(picked["title"], "Cabin")

        # Expired OAuth token refreshes and persists 0600 file
        await self.start_entry(
            client_id="cid",
            client_secret="csec",
            token={
                "access_token": "expired",
                "refresh_token": "ref-1",
                "expires_at": 100.0,
                "installed_app_id": "app-1",
            },
        )
        self.assertEqual(self.backend.refreshes, [("cid", "csec", "ref-1")])
        saved_file = Path(self.tmpdir.name) / "entries" / "entry-1.json"
        self.assertTrue(saved_file.is_file())
        self.assertEqual(stat.S_IMODE(saved_file.stat().st_mode), 0o600)
        saved_json = json.loads(saved_file.read_text())
        self.assertEqual(saved_json["access_token"], "fresh-access")
        self.assertEqual(saved_json["refresh_token"], "fresh-refresh")

        # Duplicate publish emits zero extra frames
        before = len(self.out)
        self.host.entries["entry-1"].publish_device("dev-ac")
        self.assertEqual(len(self.out), before)

    async def test_ui_oauth_entry_refreshes_on_clock_expiry_restart_and_401(self) -> None:
        clock = [1_000_000.0]
        self.host.time_fn = lambda: clock[0]

        # UI form allows empty access_token or provided access_token alongside OAuth refresh creds
        form = await self.host.handle("flow.step", {"flow_id": "f-oauth", "step_id": "user"})
        access_field = next(f for f in form["schema"] if f["name"] == "access_token")
        self.assertFalse(access_field["required"])

        created = await self.host.handle(
            "flow.step",
            {
                "flow_id": "f-oauth",
                "step_id": "user",
                "input": {
                    "access_token": "initial-access-from-ui",
                    "refresh_token": "ref-ui-1",
                    "client_id": "cid-ui",
                    "client_secret": "csec-ui",
                    "installed_app_id": "app-1",
                },
            },
        )
        self.assertEqual(created["type"], "create_entry")
        self.assertIn("expires_at", created["data"]["token"])
        self.assertEqual(len(self.backend.refreshes), 1)

        # Start UI-created entry; token is still fresh so setup does not re-refresh
        await self.host.handle(
            "entry.setup",
            {
                "entry_id": "entry-ui",
                "title": created["title"],
                "data": created["data"],
                "options": {},
            },
        )
        for _ in range(10):
            await asyncio.sleep(0)
        self.assertEqual(len(self.backend.refreshes), 1)

        # Advance simulated clock past expires_at and issue a command -> automatic refresh
        self.backend.refresh_oauth_token = AsyncMock(
            return_value={
                "access_token": "rotated-access-2",
                "refresh_token": "rotated-refresh-2",
                "expires_in": 3600,
            }
        )
        clock[0] += 90_000.0
        await self.host.handle(
            "entity.call",
            {
                "entry_id": "entry-ui",
                "unique_id": "switch:dev-plug_main_switch_switch_switch",
                "service": "turn_on",
                "data": {},
            },
        )
        self.backend.refresh_oauth_token.assert_awaited_once_with(
            "cid-ui", "csec-ui", "fresh-refresh"
        )
        self.assertEqual(self.backend.client.token, "rotated-access-2")

        # Restart entry (unload + setup with original created["data"]): persisted rotated token reloads,
        # and advancing clock again refreshes rotated-refresh-2
        await self.host.handle("entry.unload", {"entry_id": "entry-ui"})
        self.backend.refresh_oauth_token = AsyncMock(
            return_value={
                "access_token": "rotated-access-3",
                "refresh_token": "rotated-refresh-3",
                "expires_in": 3600,
            }
        )
        clock[0] += 4000.0
        await self.host.handle(
            "entry.setup",
            {
                "entry_id": "entry-ui",
                "title": created["title"],
                "data": created["data"],
                "options": {},
            },
        )
        for _ in range(10):
            await asyncio.sleep(0)
        self.backend.refresh_oauth_token.assert_awaited_once_with(
            "cid-ui", "csec-ui", "rotated-refresh-2"
        )

        # Runtime 401 before clock expiry triggers single auth-failure refresh and retries command
        SmartThingsAuthenticationFailedError = type(
            "SmartThingsAuthenticationFailedError", (Exception,), {}
        )
        orig_exec = self.backend.client.execute_device_command
        failed_once = False

        async def flaky_exec(did, cap, cmd, comp, **kwargs):
            nonlocal failed_once
            if not failed_once:
                failed_once = True
                raise SmartThingsAuthenticationFailedError("token revoked early")
            await orig_exec(did, cap, cmd, comp, **kwargs)

        self.backend.client.execute_device_command = flaky_exec
        self.backend.refresh_oauth_token = AsyncMock(
            return_value={
                "access_token": "rotated-access-4",
                "refresh_token": "rotated-refresh-4",
                "expires_in": 3600,
            }
        )
        await self.host.handle(
            "entity.call",
            {
                "entry_id": "entry-ui",
                "unique_id": "switch:dev-plug_main_switch_switch_switch",
                "service": "turn_off",
                "data": {},
            },
        )
        self.backend.refresh_oauth_token.assert_awaited_once_with(
            "cid-ui", "csec-ui", "rotated-refresh-3"
        )
        self.assertEqual(
            self.backend.client.commands[-1],
            ("dev-plug", "switch", "off", "main", None),
        )

    async def test_climate_temperature_units_ecobee_and_us_customary(self) -> None:
        v_eco = VECTORS["ecobee_thermostat"]
        eco_id = "028469cb-6e89-4f14-8d9a-bfbca5e0fbfc"
        self.backend.devices[eco_id] = dev(
            eco_id,
            "Main Floor",
            "Thermostat",
            eco_s := {
                "main": {
                    "relativeHumidityMeasurement": {"humidity": st(32, "%")},
                    "thermostatOperatingState": {
                        "thermostatOperatingState": st("heating")
                    },
                    "temperatureMeasurement": {"temperature": st(71, "F")},
                    "thermostatHeatingSetpoint": {"heatingSetpoint": st(71, "F")},
                    "thermostatFanMode": {
                        "thermostatFanMode": st("auto"),
                        "supportedThermostatFanModes": st(["on", "auto"]),
                    },
                    "thermostatMode": {
                        "thermostatMode": st("heat"),
                        "supportedThermostatModes": st(
                            ["off", "cool", "auxheatonly", "auto"]
                        ),
                    },
                    "thermostatCoolingSetpoint": {"coolingSetpoint": st(73, "F")},
                }
            },
        )
        self.backend.statuses[eco_id] = eco_s

        # 1. Metric home (.storage/core.config unit_system_v2 = metric): 71°F -> 21.7°C
        cfg_dir = Path(self.tmpdir.name) / ".storage"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        (cfg_dir / "core.config").write_text(
            json.dumps({"data": {"unit_system_v2": "metric"}})
        )
        await self.start_entry()
        cl_st = self.find_state(f"climate:{v_eco['unique_id']}")
        self.assertEqual(cl_st["state"], v_eco["hvac_mode"])
        self.assertEqual(
            cl_st["attributes"]["current_temperature"],
            v_eco["metric_current_temperature"],
        )
        self.assertEqual(
            cl_st["attributes"]["temperature"], v_eco["metric_target_temperature"]
        )
        temp_s = self.find_state(f"sensor:{v_eco['temp_sensor_uid']}")
        self.assertEqual(temp_s["state"], v_eco["temp_sensor_metric_state"])
        self.assertEqual(
            self.find_upsert(f"sensor:{v_eco['temp_sensor_uid']}")["unit_of_measurement"],
            "°C",
        )

        # Metric commands convert °C -> °F for Fahrenheit Ecobee
        cmds = self.backend.client.commands
        await self.call(f"climate:{v_eco['unique_id']}", "set_temperature", temperature=21.5)
        self.assertEqual(
            cmds[-1],
            (
                eco_id,
                "thermostatHeatingSetpoint",
                "setHeatingSetpoint",
                "main",
                v_eco["cmd_21_5c_in_f"],
            ),
        )
        await self.call(
            f"climate:{v_eco['unique_id']}",
            "set_temperature",
            hvac_mode="heat_cool",
            target_temp_low=15,
            target_temp_high=23,
        )
        self.assertEqual(
            cmds[-3:],
            [
                (eco_id, "thermostatMode", "setThermostatMode", "main", "auto"),
                (
                    eco_id,
                    "thermostatHeatingSetpoint",
                    "setHeatingSetpoint",
                    "main",
                    v_eco["cmd_15c_in_f"],
                ),
                (
                    eco_id,
                    "thermostatCoolingSetpoint",
                    "setCoolingSetpoint",
                    "main",
                    v_eco["cmd_23c_in_f"],
                ),
            ],
        )

        # 2. US customary home (.storage/core.config unit_system_v2 = us_customary):
        #    Ecobee stays 71°F; Celsius AC (24.5°C) publishes 76°F and converts 72°F -> 22.222°C
        await self.host.handle("entry.unload", {"entry_id": "entry-1"})
        self.out.clear()
        (cfg_dir / "core.config").write_text(
            json.dumps({"data": {"unit_system_v2": "us_customary"}})
        )
        await self.start_entry()
        self.assertEqual(
            self.find_state(f"climate:{v_eco['unique_id']}")["attributes"][
                "current_temperature"
            ],
            v_eco["us_current_temperature"],
        )
        self.assertEqual(
            self.find_state("climate:dev-ac_main")["attributes"]["current_temperature"],
            76,
        )
        await self.call("climate:dev-ac_main", "set_temperature", temperature=72)
        self.assertEqual(
            cmds[-1],
            ("dev-ac", "thermostatCoolingSetpoint", "setCoolingSetpoint", "main", 22.222),
        )

    async def test_catalog_parity_and_extended_entities(self) -> None:
        cov = VECTORS["catalog_coverage"]
        self.assertEqual(
            sorted(f"{s.cap}:{s.attr}:{s.key}" for s in plugin.SENSOR_SPECS),
            cov["sensor_specs"],
        )
        self.assertEqual(
            sorted(f"{b[0]}:{b[1]}" for b in plugin.BINARY_SPECS),
            cov["binary_sensor_specs"],
        )
        self.assertEqual(
            sorted(f"{s[0]}:{s[4]}" for s in plugin.SELECT_SPECS),
            cov["select_specs"],
        )

        self.backend.devices["dev-oven"] = dev(
            "dev-oven",
            "Kitchen Range",
            "Oven",
            ov_s := {
                "main": {
                    "temperatureMeasurement": {"temperature": st(180, "C")},
                    "ovenMode": {"ovenMode": st("ConvectionBake")},
                    "ovenSetpoint": {"ovenSetpoint": st(200)},
                    "ovenOperatingState": {
                        "machineState": st("running"),
                        "ovenJobState": st("fastPreheat"),
                        "completionTime": st("2025-02-08T21:13:36Z"),
                    },
                    "custom.cooktopOperatingState": {
                        "cooktopOperatingState": st("run"),
                        "supportedCooktopOperatingState": st(["ready", "run"]),
                    },
                    "custom.waterFilter": {
                        "waterFilterUsage": st(42, "%"),
                        "waterFilterStatus": st("normal"),
                    },
                    "airQualitySensor": {"airQuality": st(18)},
                    "fineDustHealthConcern": {
                        "fineDustHealthConcern": st("slightlyUnhealthy")
                    },
                    "threeAxis": {"threeAxis": st([12, -34, 980], "mG")},
                    "samsungce.waterConsumptionReport": {
                        "waterConsumption": st({"cumulativeAmount": 12500})
                    },
                    "samsungce.soundDetectionSensitivity": {
                        "level": st("medium"),
                        "supportedLevels": st(["low", "medium", "high"]),
                    },
                    "samsungce.robotCleanerSystemSoundMode": {
                        "soundMode": st("beep"),
                        "supportedSoundModes": st(["voice", "beep", "mute"]),
                    },
                    "samsungce.stickCleanerStatus": {"operatingState": st("ready")},
                    "samsungce.stickCleanerDustbinStatus": {
                        "operatingState": st("done"),
                        "lastEmptiedTime": st("2025-02-08T20:00:00Z"),
                    },
                },
                "cavity-01": {
                    "temperatureMeasurement": {"temperature": st(90, "C")},
                    "ovenMode": {"ovenMode": st("Broil")},
                    "ovenSetpoint": {"ovenSetpoint": st(0)},
                    "custom.ovenCavityStatus": {"ovenCavityStatus": st("on")},
                },
                "burner-01": {
                    "samsungce.cooktopHeatingPower": {
                        "manualLevel": st(7),
                        "heatingMode": st("quickPreheat"),
                        "supportedHeatingModes": st(
                            ["off", "manual", "quickPreheat", "simmer"]
                        ),
                    }
                },
                "station": {
                    "samsungce.robotCleanerDustBag": {
                        "status": st("full"),
                        "supportedStatus": st(["normal", "full"]),
                    },
                    "samsungce.cleanStationStickStatus": {"status": st("attached")},
                    "samsungce.stickCleanerDustBag": {
                        "status": st("normal"),
                        "usage": st(14),
                    },
                },
                "button1": {
                    "button": {
                        "button": st(None),
                        "supportedButtonValues": st(None),
                    }
                },
            },
        )
        self.backend.statuses["dev-oven"] = ov_s

        await self.start_entry()
        ext = VECTORS["extended_entities"]
        self.assertEqual(
            self.find_state(f"sensor:{ext['air_quality_uid']}")["state"],
            str(ext["air_quality_value"]),
        )
        self.assertEqual(
            self.find_state(f"sensor:{ext['oven_setpoint_main_uid']}")["state"],
            str(ext["oven_setpoint_main_value"]),
        )
        self.assertEqual(
            self.find_upsert(f"sensor:{ext['oven_setpoint_main_uid']}")[
                "unit_of_measurement"
            ],
            ext["oven_setpoint_main_unit"],
        )
        self.assertEqual(
            self.find_state(f"sensor:{ext['oven_setpoint_cavity_uid']}")["state"],
            "unknown",
        )
        self.assertEqual(
            self.find_state(f"sensor:{ext['water_filter_usage_uid']}")["state"],
            str(ext["water_filter_usage_value"]),
        )
        bm_st = self.find_state(f"sensor:{ext['burner_mode_uid']}")
        self.assertEqual(bm_st["state"], ext["burner_mode_value"])
        self.assertEqual(bm_st["attributes"]["options"], ext["burner_mode_options"])
        self.assertNotIn(
            "unit_of_measurement",
            self.find_upsert(f"sensor:{ext['three_axis_x_uid']}"),
        )
        self.assertEqual(
            self.find_state(f"binary_sensor:{ext['dust_bag_bs_uid']}")["state"],
            "on",
        )
        self.assertEqual(
            self.find_state(f"select:{ext['sound_mode_select_uid']}")["state"],
            ext["sound_mode_select_current"],
        )
        self.assertEqual(
            self.find_upsert("event:dev-oven_button1_button")["event_types"],
            plugin.DEFAULT_BUTTON_EVENTS,
        )

    async def test_climate_toggle_turn_on_modes_and_combined_ac_set_temperature(
        self,
    ) -> None:
        self.backend.devices["dev-cool-only"] = dev(
            "dev-cool-only",
            "Cool Only Stat",
            "Thermostat",
            co_s := {
                "main": {
                    "thermostatMode": {
                        "thermostatMode": st("off"),
                        "supportedThermostatModes": st(["off", "cool"]),
                    },
                    "temperatureMeasurement": {"temperature": st(23.0, "C")},
                    "thermostatHeatingSetpoint": {"heatingSetpoint": st(18.0, "C")},
                    "thermostatCoolingSetpoint": {"coolingSetpoint": st(22.0, "C")},
                }
            },
        )
        self.backend.statuses["dev-cool-only"] = co_s
        self.backend.statuses["dev-ac"]["main"]["switch"]["switch"] = st("off")

        await self.start_entry()
        cmds = self.backend.client.commands

        # Combined AC set_temperature + hvac_mode must not deadlock
        await asyncio.wait_for(
            self.call(
                "climate:dev-ac_main",
                "set_temperature",
                temperature=21,
                hvac_mode="cool",
            ),
            timeout=1.0,
        )
        self.assertEqual(
            cmds[-3:],
            [
                ("dev-ac", "switch", "on", "main", None),
                ("dev-ac", "airConditionerMode", "setAirConditionerMode", "main", "cool"),
                ("dev-ac", "thermostatCoolingSetpoint", "setCoolingSetpoint", "main", 21.0),
            ],
        )
        # Subsequent command runs immediately without stalling
        await asyncio.wait_for(
            self.call("climate:dev-ac_main", "toggle"),
            timeout=1.0,
        )
        self.assertEqual(cmds[-1], ("dev-ac", "switch", "on", "main", None))

        # Heat/cool thermostat toggle: heat_cool -> off, then off -> heat_cool ("auto")
        await self.call("climate:dev-therm_main", "toggle")
        self.assertEqual(
            cmds[-1], ("dev-therm", "thermostatMode", "setThermostatMode", "main", "off")
        )
        self.backend.on_event(
            NS(
                device_id="dev-therm",
                component_id="main",
                capability="thermostatMode",
                attribute="thermostatMode",
                value="off",
                data=None,
            )
        )
        await self.call("climate:dev-therm_main", "toggle")
        self.assertEqual(
            cmds[-1], ("dev-therm", "thermostatMode", "setThermostatMode", "main", "auto")
        )

        # Cooling-only thermostat turn_on / toggle from off picks "cool" (not hardcoded "heat")
        await self.call("climate:dev-cool-only_main", "toggle")
        self.assertEqual(
            cmds[-1],
            ("dev-cool-only", "thermostatMode", "setThermostatMode", "main", "cool"),
        )

    def test_water_meter_volume(self) -> None:
        cap = "mirrorhappy40050.copperWaterMeter"
        readings = {"energyUsageDay": 49.75, "energyUsageMonth": 1276.75}
        status = {"main": {cap: {k: st(v, "gal") for k, v in readings.items()}}}
        meter = dev("meter", "Meter", "WaterMeter", status)
        for system, unit in (("C", "L"), ("F", "gal")):
            _, entities = plugin.build_device_entities(meter, status, True, home_temp_unit=system)
            actual = {
                up["unique_id"].split("_")[-1]: (state["state"], up["unit_of_measurement"])
                for up, state, _ in entities if up.get("device_class") == "water"
            }
            expected = VECTORS["water_litres"] if system == "C" else readings
            self.assertEqual(actual, {k: (str(v), unit) for k, v in expected.items()})

    async def test_unload_during_rotation_replies_and_preserves_token(self) -> None:
        self.host.time_fn = lambda: 1000
        creds = dict(client_id="cid", client_secret="secret", token={
            "access_token": "old", "refresh_token": "single-use",
            "expires_at": 5000, "installed_app_id": "app-1",
        })
        await self.start_entry(**creds)
        consumed, release = asyncio.Event(), asyncio.Event()

        async def rotate(cid, secret, token):
            consumed.set()
            await release.wait()
            return {"access_token": "new", "refresh_token": "next", "expires_in": 3600}

        self.backend.refresh_oauth_token = AsyncMock(side_effect=rotate)
        self.host.time_fn = lambda: 6000
        deadline = asyncio.timeout(None)
        with patch.object(plugin.asyncio, "timeout", return_value=deadline):
            request = asyncio.create_task(plugin.respond(self.host, {
                "id": 42, "method": "entity.call", "params": {
                    "entry_id": "entry-1", "service": "turn_on",
                    "unique_id": "switch:dev-plug_main_switch_switch_switch", "data": {},
                },
            }))
            await consumed.wait()
            unload = asyncio.create_task(self.host.handle("entry.unload", {"entry_id": "entry-1"}))
            await asyncio.sleep(0)
            self.assertTrue(request.cancelling())
            # The RPC deadline can expire while unload is draining rotation.
            deadline.reschedule(asyncio.get_running_loop().time())
            await asyncio.sleep(0)
            self.assertEqual(request.cancelling(), 2)
        release.set()
        await asyncio.gather(request, unload)
        self.assertIn({"id": 42, "error": {
            "code": -32000, "message": "SmartThings request failed",
        }}, self.out)
        await self.start_entry(**creds)
        self.backend.refresh_oauth_token.assert_awaited_once_with("cid", "secret", "single-use")
        self.assertEqual(self.host.entries["entry-1"].refresh_token, "next")

    async def test_shutdown_stops_other_polls_before_draining_refresh(self) -> None:
        self.host.time_fn = lambda: 1000
        await self.start_entry(client_id="cid", client_secret="secret", token={
            "access_token": "old", "refresh_token": "single-use",
            "expires_at": 5000, "installed_app_id": "app-1",
        })
        # Hold the second entry at the real poll loop's timer until
        # shutdown is draining the first entry's single-use refresh.
        polling, poll_due = asyncio.Event(), asyncio.Event()

        async def wait_for_poll(interval):
            polling.set()
            await poll_due.wait()

        with patch.object(asyncio, "sleep", wait_for_poll):
            await self.host.handle("entry.setup", {
                "entry_id": "entry-2",
                "data": {
                    "location_id": "loc-home", "client_id": "cid", "client_secret": "secret",
                    "token": {"access_token": "other", "refresh_token": "second",
                              "expires_at": 6067},
                },
            })
            await polling.wait()
        second = self.host.entries["entry-2"]
        self.host.time_fn = lambda: 6000
        consumed, release = asyncio.Event(), asyncio.Event()
        rotations = []

        async def rotate(client_id, secret, token):
            rotations.append(token)
            consumed.set()
            await release.wait()
            return {"access_token": "new", "refresh_token": "next", "expires_in": 3600}

        self.backend.refresh_oauth_token = rotate
        reader = asyncio.StreamReader()
        reader.feed_data(json.dumps({
            "id": 1, "method": "entity.call", "params": {
                "entry_id": "entry-1", "service": "turn_on",
                "unique_id": "switch:dev-plug_main_switch_switch_switch", "data": {},
            },
        }).encode() + b"\n")
        loop = asyncio.get_running_loop()
        with patch.object(loop, "connect_read_pipe", new=AsyncMock()), patch.object(
            asyncio, "StreamReader", return_value=reader
        ):
            server = asyncio.create_task(plugin.serve(self.host))
            await consumed.wait()
            reader.feed_data(b'{"id":2,"method":"shutdown"}\n')
            await asyncio.sleep(0)
            self.host.time_fn = lambda: 6007.1
            poll_due.set()
            await asyncio.sleep(0)
            await asyncio.sleep(0)
            self.assertFalse(any(m.get("id") == 2 for m in self.out))
            release.set()
            await server
        # A late authentication failure must not bypass the poll guard.
        with self.assertRaises(asyncio.CancelledError):
            await second._refresh_after_auth_failure("other")
        self.assertEqual(rotations, ["single-use"])
        self.assertEqual(self.out[-1], {"id": 2, "result": {}})
        saved = self.host.store.load("entry-1", "loc-home", "single-use")
        self.assertEqual(saved["refresh_token"], "next")

    async def test_concurrent_single_use_refresh_and_unload_cancels_inflight_calls(
        self,
    ) -> None:
        clock = [1_000.0]
        self.host.time_fn = lambda: clock[0]
        valid_refresh = ["ref-rot-1"]
        refresh_calls = 0

        async def rotating_refresh(cid: str, csec: str, rtok: str) -> dict:
            nonlocal refresh_calls
            refresh_calls += 1
            await asyncio.sleep(0.01)
            if rtok != valid_refresh[0]:
                raise plugin.SmartThingsAuthError("single-use refresh token reused")
            valid_refresh[0] = f"ref-rot-{refresh_calls + 1}"
            return {
                "access_token": f"tok-rot-{refresh_calls}",
                "refresh_token": valid_refresh[0],
                "expires_in": 3600,
            }

        self.backend.refresh_oauth_token = rotating_refresh
        await self.start_entry(
            client_id="cid",
            client_secret="csec",
            token={
                "access_token": "tok-initial",
                "refresh_token": "ref-rot-1",
                "expires_at": 5000.0,
                "installed_app_id": "app-1",
            },
        )
        # Start a second entry so the plugin stays active when entry-1 unloads
        await self.host.handle(
            "entry.setup",
            {
                "entry_id": "entry-2",
                "title": "Second",
                "data": {
                    "location_id": "loc-home",
                    "token": {"access_token": "pat-2"},
                },
                "options": {},
            },
        )
        for _ in range(10):
            await asyncio.sleep(0)

        # Expire entry-1's token and fire concurrent SSE refresh + two service calls
        clock[0] = 6000.0
        await asyncio.gather(
            self.backend.client.refresh_token_function(),
            self.call("switch:dev-plug_main_switch_switch_switch", "turn_on"),
            self.call("scene:scene-evening", "turn_on"),
        )
        self.assertEqual(refresh_calls, 1)

        # Suspend multi-command thermostat set_temperature during command 1, then unload entry-1
        first_started = asyncio.Event()
        release_first = asyncio.Event()
        executed: list[tuple] = []

        async def blocking_exec(did, cap, cmd, comp, **kwargs):
            executed.append((did, cap, cmd))
            if did == "dev-therm" and cmd == "setHeatingSetpoint":
                first_started.set()
                await release_first.wait()

        self.backend.client.execute_device_command = blocking_exec
        inflight = asyncio.create_task(
            self.call(
                "climate:dev-therm_main",
                "set_temperature",
                target_temp_low=18.0,
                target_temp_high=24.0,
            )
        )
        await first_started.wait()
        await self.host.handle("entry.unload", {"entry_id": "entry-1"})
        release_first.set()
        with self.assertRaises(asyncio.CancelledError):
            await inflight
        self.assertEqual(executed, [("dev-therm", "thermostatHeatingSetpoint", "setHeatingSetpoint")])

        # Entry 2 remains active and functional
        await self.host.handle(
            "entity.call",
            {
                "entry_id": "entry-2",
                "unique_id": "switch:dev-plug_main_switch_switch_switch",
                "service": "turn_off",
                "data": {},
            },
        )
        self.assertEqual(executed[-1], ("dev-plug", "switch", "off"))

    async def test_max_connections_callback_schedules_setup_retry(self) -> None:
        await self.start_entry()
        self.assertIsNotNone(self.backend.client.max_connections_reached_callback)
        self.backend.client.max_connections_reached_callback()
        for _ in range(10):
            await asyncio.sleep(0)
        statuses = [
            m["params"] for m in self.out if m["method"] == "entry.status"
        ]
        self.assertEqual(statuses[-1]["state"], "setup_retry")
        self.assertEqual(
            self.find_state("switch:dev-plug_main_switch_switch_switch")["state"],
            "unavailable",
        )


if __name__ == "__main__":
    unittest.main()
