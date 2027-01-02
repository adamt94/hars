"""Run under HA 2026.6.1 to generate Energy and recorder reference responses."""
import json
from unittest.mock import patch

from homeassistant import const
from homeassistant.components.energy.data import ENERGY_SOURCE_SCHEMA, EnergyManager
from homeassistant.components.recorder import statistics as stats

assert const.__version__ == "2026.6.1"
prefs = EnergyManager.default_preferences()
stat = "octopus_energy_uk:example_consumption"
prefs["energy_sources"] = ENERGY_SOURCE_SCHEMA(
    [{"type": "grid", "cost_adjustment_day": 0.45, "stat_energy_from": stat}]
)
meta = dict(
    statistic_id=stat, source="octopus_energy_uk", unit_class="energy",
    unit_of_measurement="kWh", display_unit_of_measurement="kWh",
    mean_type=stats.StatisticMeanType.NONE, has_sum=True, name="Example Consumption",
)
rows = {stat: [{"sum": 1.25}, {"sum": 2.0}]}
with patch.object(stats, "get_instance"), patch.object(
    stats, "_statistics_at_time", return_value=[]
):
    stats._augment_result_with_change(
        None, None, None, None, {"change"}, None, {stat: (1, meta)}, rows
    )
speed = stats.UNIT_CLASS_TO_UNIT_CONVERTER["speed"]
print(json.dumps(dict(
    speed=[speed.convert(10, "m/s", u) for u in ("km/h", "Beaufort")],
    battery=ENERGY_SOURCE_SCHEMA([{
        "type": "battery", "stat_energy_from": "sensor.out",
        "stat_energy_to": "sensor.in", "stat_soc": "sensor.charge",
    }]),
    prefs=prefs, metadata=stats._flatten_list_statistic_ids_metadata_result({stat: meta}),
    changes=rows[stat],
), indent=2, sort_keys=True))
