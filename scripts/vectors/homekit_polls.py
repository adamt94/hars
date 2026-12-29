"""When Home Assistant polls a HomeKit accessory: runs its own `Debouncer`, as
`HKDevice` sets it up, on a loop with a simulated clock.

    python scripts/vectors/homekit_polls.py

Needs Home Assistant 2026.6.1. Writes `vectors/polls.json` of
`homekit_controller`: the seconds at which a poll is asked for besides every
minute, how long each takes, and the seconds at which they start.
"""

import asyncio
import json
import logging
from pathlib import Path

from homeassistant.components.homekit_controller.connection import DEBOUNCE_COOLDOWN
from homeassistant.helpers.debounce import Debouncer

OUT = Path(__file__).parents[2] / "crates/ha-integrations/src/homekit_controller/vectors/polls.json"
END = 200


class Loop(asyncio.SelectorEventLoop):
    now = 0.0

    def time(self):
        return self.now

    def _run_once(self):
        if not self._ready and self._scheduled:
            self.now = max(self.now, self._scheduled[0]._when)
        super()._run_once()


class Hass:
    def __init__(self, loop):
        self.loop = loop

    def async_run_hass_job(self, job, *args, **_):
        return self.loop.create_task(job.target(*args))

    def async_create_task(self, coro, *_, **__):
        return self.loop.create_task(coro)

    async_create_background_task = async_create_task


def polls(asks, takes):
    loop, started = Loop(), []

    async def poll():
        started.append(round(loop.time()))
        await asyncio.sleep(takes)

    async def main():
        debouncer = Debouncer(
            Hass(loop), logging.getLogger(), cooldown=DEBOUNCE_COOLDOWN, immediate=False, function=poll
        )
        for at in sorted([*range(60, END, 60), *asks]):
            loop.call_at(at, lambda: loop.create_task(debouncer.async_call()))
        await asyncio.sleep(END)
        debouncer.async_shutdown()
        left = asyncio.all_tasks() - {asyncio.current_task()}
        for task in left:
            task.cancel()
        await asyncio.gather(*left, return_exceptions=True)

    loop.run_until_complete(main())
    loop.close()
    return started


# None is due at the very second of another: which comes first is up to asyncio.
CASES = [
    ([], 1),
    ([30], 1),
    ([55], 1),
    ([78], 1),
    ([45], 30),
    ([45, 80], 30),
    ([100], 45),
    ([5, 20, 21, 90, 95, 172], 12),
]

if __name__ == "__main__":
    rows = [json.dumps({"asks": a, "takes": t, "polls": polls(a, t)}) for a, t in CASES]
    OUT.write_text("[\n" + ",\n".join(rows) + "\n]\n")
