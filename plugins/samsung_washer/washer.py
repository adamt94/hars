"""Table_02 mappings adapted from LocalThings (see LICENSE-LocalThings)."""

import re
from datetime import datetime, timedelta

P = "x.com.samsung.da."
OP = "/operational/state/vs/0"
COURSE = "/course/vs/0"
TABLE = "/st/washercourse/vs/0"
SET = "/washer/vs/0"
REMOTE = "/remotectrl/0"
VS = "/remotectrl/vs/0"
POWER = "/power/0"
ALARM = "/alarms/vs/0"
CORE = (TABLE, COURSE, SET, POWER, REMOTE, VS, ALARM, OP)
EXTRA = {
    "/kidslock/0": ("child_lock", "value"),
    "/diagnosis/vs/0": ("diagnosis", P + "diagnosisStart"),
    "/wm/jobbeginingstatus/vs/0": ("job_beginning", P + "currentStatus"),
    "/otninformation/vs/0": ("firmware_update", P + "newVersionAvailable"),
    "/drlc/vs/0": ("energy_saving", P + "realSaving"),
}
ENERGY = "/energy/consumption/vs/0"
WATER = "/water/consumption/vs/0"
NAMES = dict(
    zip(
        [
            "1C",
            "2B",
            "1B",
            "1E",
            "1D",
            "96",
            "8F",
            "25",
            "26",
            "33",
            "24",
            "32",
            "20",
            "22",
            "23",
            "2F",
            "21",
            "66",
            "2E",
            "2D",
            "30",
            "29",
            "27",
            "28",
        ],
        [
            "Eco 40-60",
            "AI Wash",
            "Cotton",
            "15' Quick Wash",
            "Super Speed",
            "Less Microfiber",
            "Intense Cold",
            "Synthetics",
            "Delicates",
            "Towels",
            "Bedding",
            "Shirts",
            "Hygiene Steam",
            "Wool",
            "Outdoor",
            "Activewear",
            "Colors",
            "Denim",
            "Baby Care",
            "Silent Wash",
            "Cloudy Day",
            "Drum Clean+",
            "Rinse+Spin",
            "Drain/Spin",
        ],
        strict=True,
    )
)
DIALS = {
    "waterTemperature": ["None", "Cold", "20", "30", "40", "60", "90"],
    "rinseCycles": list("012345"),
    "spinLevel": ["RinseHold", "NoSpin", "400", "800", "1000", "1200", "1400"],
}


class Unsafe(Exception):
    pass


def require(ok, reason):
    if not ok:
        raise Unsafe(reason)


def records(raw):
    if isinstance(raw, list) and raw:
        raw = raw[0]
    if not isinstance(raw, str) or not re.fullmatch("3(?:[0-9A-F]{14}){2,64}", raw):
        return {}
    out = {}
    for i in range(1, len(raw), 14):
        code = raw[i : i + 2]
        groups = bytes.fromhex(raw[i + 2 : i + 14])
        if code in out or [x >> 4 for x in groups[::2]] != [8, 9, 10]:
            return {}
        out[code] = groups[1::2]
    return out


def minutes(raw):
    if isinstance(raw, str) and re.fullmatch(r"[0-9]{2,3}:[0-5][0-9]:00", raw):
        h, m, _ = raw.split(":")
        return int(h) * 60 + int(m)


def snapshot(resources, now):
    def get(path, key):
        return resources.get(path, {}).get(P + key)

    opts = get(COURSE, "options")
    tokens = {}
    if isinstance(opts, list):
        for token in opts:
            if isinstance(token, str) and "_" in token:
                k, v = token.split("_", 1)
                tokens[k] = None if k in tokens else v
    code = tokens.get("Course")
    table = get(TABLE, "st.courseTable")
    masks = records(get(COURSE, "supportedOptions")) if table == "Table_02" else {}
    s = dict(
        course=code,
        program=NAMES.get(code) if masks else None,
        table=table,
        state=get(OP, "state"),
        stage=get(OP, "progress"),
        remaining=minutes(get(OP, "remainingTime")),
        delay=minutes(get(OP, "delayEndTime")),
    )
    for name, path in (("power", POWER), ("remote", REMOTE)):
        val = resources.get(path, {}).get("value")
        if type(val) == bool:
            s[name] = val
    remote = get(VS, "remoteControlEnabled")
    if remote != str(s.get("remote")).lower() or remote not in ("true", "false"):
        s.pop("remote", None)
    if ALARM in resources:
        items = resources[ALARM].get(P + "items", [] if not resources[ALARM] else None)
        if items == []:
            s["alarm"] = "clear"
        elif isinstance(items, list) and items and isinstance(items[0], dict):
            s["alarm"] = "alarm " + str(items[0].get(P + "code", "unknown"))[:32]
    if s["state"] in ("Ready", "Run", "Pause"):
        s.update(active=s["state"] == "Run", paused=s["state"] == "Pause")
        if s["active"] and s["remaining"] is not None:
            s["estimated_finish"] = (
                now + timedelta(minutes=s["delay"] or s["remaining"])
            ).isoformat(timespec="minutes")
    pct = get(OP, "progressPercentage")
    if str(pct).isdigit() and 0 <= int(pct) <= 100:
        s["percentage"] = int(pct)
    allowed = {}
    for i, (key, values) in enumerate(DIALS.items()):
        live = get(SET, key)
        if live in values:
            s[key] = live
        supported = get(SET, "supported" + key[0].upper() + key[1:])
        if code in masks and supported == values:
            allowed[key] = [
                v for j, v in enumerate(values) if masks[code][i] & (1 << j)
            ]
            if key == "waterTemperature" and code in ("1C", "2B"):
                allowed[key] = [live] if live in allowed[key] else []
    for path, (name, key) in EXTRA.items():
        v = resources.get(path, {}).get(key)
        if name in ("firmware_update", "energy_saving", "child_lock"):
            v = {"true": True, "false": False, "On": True, "Off": False}.get(v, v)
            if type(v) != bool:
                continue
        if v is not None:
            s[name] = v
    if all(str(tokens.get(k)).isdigit() for k in ("DrumCleanProposal", "WashingTimes")):
        s["clean_remaining"] = max(
            0, int(tokens["DrumCleanProposal"]) - int(tokens["WashingTimes"])
        )
    try:
        s["last_clean"] = datetime.fromisoformat(
            tokens.get("DrumCleanLog", "").split("|")[-1]
        ).isoformat()
    except (AttributeError, ValueError):
        pass
    for key, name in (
        ("DetergentAlarm", "detergent_low"),
        ("SoftenerAlarm", "softener_low"),
    ):
        if tokens.get(key) in ("On", "Off"):
            s[name] = tokens[key] == "On"
    for key, name in (
        ("cumulativePower", "energy_kwh"),
        ("cumulativeSavedPower", "saved_kwh"),
        ("cumulativeWater", "water_litres"),
    ):
        path = WATER if key == "cumulativeWater" else ENERGY
        v = get(path, key)
        if str(v).isdigit() and (path == WATER or get(path, "cumulativeUnit") == "Wh"):
            s[name] = int(v) / 1000
    return (
        {k: v for k, v in s.items() if type(v) in (bool, str, int, float) and v != ""},
        masks,
        allowed,
    )


def guard(reading, allow_delay=False, *, settling=False):
    s, masks, allowed = reading
    require(
        s.get("power") is True and s.get("remote") is True,
        "Power or Smart Control lost",
    )
    require(
        s.get("alarm") == "clear"
        and (s.get("delay") == 0 or (allow_delay and s.get("delay") is not None)),
        "Alarm, delay or missing status",
    )
    require(
        s.get("course") in NAMES and {"1C", "28", s.get("course")} <= masks.keys(),
        "Unsupported course or table",
    )
    require(
        s.get("state") in ("Ready", "Run", "Pause")
        and s.get("stage")
        in ("None", "Weightsensing", "Wash", "Rinse", "Spin", "Finish"),
        "Unknown operation",
    )
    valid = all(
        k in s
        and k in allowed
        and (
            s[k] in allowed[k]
            or (not allowed[k] and s["course"] == "28" and k != "spinLevel")
        )
        for k in DIALS
    )
    if settling:
        Sequence.ready(s)
        if not valid:
            return None
    require(valid, "Unverified settings")
    return s


LIMITS = dict(select=30, start=120, eco=21600, spin=3600, ready=300, total=30600)


class Sequence:
    phase = "idle"
    reason = ""
    last = ""
    step = 0
    deadline = overall = float("inf")

    @property
    def busy(self):
        return self.phase not in ("idle", "attention", "complete")

    def finish(self, reason=""):
        self.phase = "attention" if reason else "complete"
        self.reason = reason
        self.deadline = self.overall = float("inf")

    def arm(self, reading, wall, t):
        require(
            self.phase in ("idle", "complete"),
            "Already armed or awaiting acknowledgment",
        )
        s = guard(reading)
        self.ready(s)
        day = wall.date() + timedelta(days=int(wall.hour >= 3))
        require(str(day) > self.last, "Already consumed")
        target = wall.replace(
            year=day.year,
            month=day.month,
            day=day.day,
            hour=3,
            minute=0,
            second=0,
            microsecond=0,
            fold=0,
        )
        delta = target.timestamp() - wall.timestamp()
        require(0 < delta <= 43200, "Arm within twelve hours")
        self.target = target.timestamp()
        self.deadline = t + delta + 300
        self.phase = "armed"
        self.step = 0
        self.expected = self.signature(s)

    @staticmethod
    def ready(s):
        require((s["state"], s["stage"]) == ("Ready", "None"), "Washer not ready")

    def signature(self, s):
        return tuple(s[k] for k in ("course", *DIALS))

    def check(self, t):
        require(t < min(self.overall, self.deadline), self.phase + " deadline")

    def advance(self, reading, wall, t, limits, trigger=False):
        self.check(t)
        s = guard(reading)
        phase = self.phase
        code = ("1C", "28", "28")[self.step]
        if phase == "armed":
            self.ready(s)
            require(self.signature(s) == self.expected, "Panel changed")
            if not trigger:
                return
            require(
                0 <= wall.timestamp() - self.target < 300 and not wall.fold,
                "Outside start window",
            )
            self.last = str(wall.date())
            self.overall = t + limits["total"]
        elif phase == "select":
            self.ready(s)
            require(s["course"] == code, "Course selection refused")
            require(
                code != "28" or s["spinLevel"] not in ("NoSpin", "RinseHold"),
                "No active spin selected",
            )
            self.expected = self.signature(s)
            self.phase = "start"
            self.deadline = t + limits["start"]
            return OP, {P + "state": "Run"}
        else:
            require(self.signature(s) == self.expected, "Course or settings changed")
            if (
                phase == "start"
                and s["state"] in ("Ready", "Run")
                and s["stage"] == "None"
            ):
                return
            if (
                phase == "running"
                and s["stage"] == "Finish"
                and s["state"] in ("Run", "Ready")
            ):
                self.phase = "returning"
                self.deadline = t + limits["ready"]
                return
            if phase == "returning":
                if s["stage"] == "Finish" and s["state"] in ("Run", "Ready"):
                    return
                self.ready(s)
                if self.step == 2:
                    self.finish()
                    return
                self.step += 1
                code = "28"
            else:
                require(
                    s["state"] == "Run"
                    and s["stage"]
                    in (
                        ("Weightsensing", "Wash", "Rinse", "Spin")
                        if code == "1C"
                        else ("Spin",)
                    ),
                    "Unconfirmed run or interrupted cycle",
                )
                if phase == "start":
                    self.phase = "running"
                    self.deadline = t + limits["eco" if code == "1C" else "spin"]
                return
        self.phase = "select"
        self.deadline = t + limits["select"]
        return COURSE, {P + "options": ["Course_" + code]}
