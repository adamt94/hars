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
from unittest.mock import AsyncMock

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


if __name__ == "__main__":
    unittest.main()
