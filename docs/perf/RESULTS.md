# Performance results

Measured numbers, newest last, so a change can be compared with what came
before. How to measure, and the budgets, are in [../PERF.md](../PERF.md).
Process rows come from `scripts/perf.sh` (Linux, or `scripts/perf-docker.sh`
from macOS); bench rows from `cargo bench -p ha-core --bench core`. Add an
entry when a pull request changes the numbers; say what was measured, where,
and what changed.

### M0 (core), 2026-11-13

No integrations yet, so this is the floor the inventory builds on, not a gate
result. Docker on an Apple-silicon Mac (linux/aarch64, 2 vCPUs).

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 2.02 MiB | 8 ms | 13.2 MiB | 12.4 MiB | 0.000 % | 0.00 | 3 | 5s warm-up, 30s quiet |

Idle is truly idle: no CPU time and no voluntary context switches over the quiet window.

**RSS finding:** 8 MiB of the 13.2 MiB is a single mimalloc arena backed by
transparent huge pages (the container's kernel has THP set to `always`, and
`AnonHugePages` is 8192 kB). With `MIMALLOC_ALLOW_THP=0`, the same binary sits at
3.7 MiB (`AnonHugePages` 0). mimalloc's `no_thp` Cargo feature does not help,
because it only skips the `madvise` call.

### THP off by default, 2026-11-13

`hars` now sets `PR_SET_THP_DISABLE` (via `rustix`) and re-execs itself once
at start-up, so the new image allocates nothing with THP on. Setting the flag
without re-exec only got to 7.6 MiB, because mimalloc faults 4 MiB of huge
pages before `main` runs. A build-time mimalloc define was also tried and
rejected: a plain `CFLAGS` in the environment, or `cargo install --git`,
silently drops it. The pid is kept across the exec, and
`MIMALLOC_ALLOW_THP=1` keeps THP on. Same container, built with
`CFLAGS=-O2`:

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 2.02 MiB | 7 ms | 4.1 MiB | 3.1 MiB | 0.000 % | 0.00 | 3 | 5s warm-up, 30s quiet |

Idle RSS went from 13.2 to 4.1 MiB (−69 %), and start-up did not get slower.

### Auth, 2026-11-14

`/api/*` now needs a token, so `perf.sh` creates a login (`hars auth add`) and
the warm-up logs in first, as the frontend does: bcrypt at cost 12 on a
blocking thread, then a `.storage/auth` write. The warm-up must be longer
than tokio's 10 s blocking-thread keep-alive, or that thread exits during the
quiet window and the wakeup count is wrong (`perf.sh` warns).

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 2.70 MiB | 10 ms | 5.2 MiB | 4.3 MiB | 0.000 % | 0.00 | 3 | 15s warm-up, 30s quiet |

Where the extra 1.1 MiB comes from, measured on the same binary (RSS /
anonymous, 15 s after each step):

| after | RSS | anonymous |
|---|---|---|
| start, no login | 4.5 MiB | 1.0 MiB |
| 20 rejected `/api/` requests | 4.7 MiB | 1.0 MiB |
| 1 login | 5.1 MiB | 1.2 MiB |
| 6 logins | 5.2 MiB | 1.3 MiB |

The baseline gained 0.5 MiB, mostly the larger binary's mapped pages. The
first login adds 0.4 MiB: mimalloc keeps the heap the blocking thread used for
bcrypt. Each further login costs about 20 KiB (a refresh token in memory).

### WebSocket API, 2026-11-14

Same harness as above (no WebSocket client connected). An open connection
costs one timer: the 55 s heartbeat ping.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 3.08 MiB | 9 ms | 5.5 MiB | 4.6 MiB | 0.000 % | 0.00 | 3 | 15s warm-up, 30s quiet |

### Registries, dashboards, zones/people and `sun`, 2026-11-14

Fresh install (no imported data), so `sun` runs at the default location.
Its position refreshes every 2 to 20 minutes depending on the sun's phase,
as in HA, each a single timer; none fell in this 60 s window.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 3.70 MiB | 10 ms | 6.7 MiB | 5.8 MiB | 0.000 % | 0.00 | 3 | 15s warm-up, 60s quiet |

### `met`, 2026-11-14

`PERF_MET=1 scripts/perf-docker.sh 15 60`: a home in London with HA's
onboarding `met` entry, so the run includes a real fetch from api.met.no
(60 KB of JSON, 88 time steps) and holds its forecast.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 5.14 MiB | 13 ms | 8.7 MiB | 7.6 MiB | 0.000 % | 0.00 | 3 | 15s warm-up, 60s quiet, `met` running |
| 5.14 MiB | 11 ms | 7.4 MiB | 6.5 MiB | 0.000 % | 0.00 | 3 | 15s warm-up, 60s quiet, no `met` entry |

The binary grew 1.44 MiB (3,884,416 → 5,393,024 bytes), nearly all of it
the HTTPS client: rustls with ring, and Mozilla's roots compiled in. A
client that only did HTTP would not reach api.met.no. That size costs 0.7
MiB of RSS even when `met` doesn't run (6.7 → 7.4 MiB), from mapped pages.

Running `met` adds 1.3 MiB, split between 0.6 MiB of file-backed pages
(the TLS code it touches) and 0.6 MiB of anonymous memory (`PERF_DETAIL=1`).
What was tried:

- Loading the system's CA file (`rustls-native-certs`) instead: anonymous
  memory was 0.5 MiB higher (2668 vs 2184 kB), and it is blocking file
  I/O. Before that I/O moved off the async threads, it also put 31 ms onto
  start-up, because the client was built before the server bound its port.
  Compiled-in roots are what HA does too: it ships `certifi`. The Docker
  image now carries no CA bundle.
- Making the client for each fetch and dropping it afterwards: an idle
  `hars` holds no TLS state or socket between the hourly fetches.

Refreshes are one timer every 55–64 minutes, as HA, so none falls in the
window.

### Translations and icons, 2026-11-14

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 5.46 MiB | 11 ms | 7.5 MiB | 6.5 MiB | 0.000 % | 0.00 | 3 | 15s warm-up, 60s quiet |

The binary grew 320 KiB (5,393,024 → 5,720,704 bytes), mostly the 214 KB
of English strings and icons compiled in. Idle RSS barely moved (7.4 → 7.5
MiB): the strings are file-backed pages, read only while a request is
answered. Nothing is parsed or cached; an answer is the stored JSON
pieces joined.

### Entity filter, 2026-11-14

`subscribe_entities` filters (`ha_core::entityfilter`) run once per state
change per filtered subscription. The glob walk keeps byte offsets into the
entity id, so a match allocates nothing. `cargo bench -p ha-core -- entity_filter`
on an Apple M4:

| case | time |
|---|---|
| glob `sensor.phone_*_level` vs `sensor.phone_battery_level` | 76.6 ns |
| the iOS app's `include.domains [zone, person]`, rejecting a sensor | 18.2 ns |
| case 4, globs on both sides | 143 ns |

### `mobile_app` webhook, 2026-11-14

Release `hars` (aarch64-darwin), main vs the webhook branch: 6,337,120 →
6,419,920 bytes, **+80.9 KiB**. That is over the 64 KiB the feature's
design allowed for the whole webhook: `crypto_secretbox` is about 16.5 KB,
and the rest is the pipeline and commands. It is a candidate for trimming
once sensors and location land. Seal + open of a 2 KiB payload costs 12.1 µs
on an Apple M4 (a standalone bench written for the design, not in the
repository).

### Lossless recorded-event feed, 2026-11-15

Every `fire` now takes the bus's lossless-subscriber mutex (held across the
broadcast send, so the recorder's feed and the bus agree on order).
`cargo bench -p ha-core -- "state_write|fan_out"` on an Apple M4, main vs the
branch, with no lossless subscriber: every case within ±2 % (criterion: no
change for `state_write/changed/*` and `fan_out/*`; 106.3 vs 105.2 ns for
an unchanged write, which fires nothing).

| case | main | branch |
|---|---|---|
| `state_write/changed/no_attributes` | 247.4 ns | 243.7 ns |
| `state_write/changed/light_attributes` | 507.8 ns | 499.5 ns |
| `fan_out/feeds/16` | 550.4 ns | 553.2 ns |

### Docker image binary, CI gate, 2026-11-15

The binary from the Docker image (static musl, linux/aarch64, after the
recorder, history, logbook and shadow mode), run the way CI's resource step
runs it: `PERF_GATE=1 scripts/perf.sh ./hars-bin 15 30` in a `rust:1`
container on an Apple-silicon Mac. A fresh install: `sun` only.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 7.65 MiB | 21 ms | 7.2 MiB | 7.2 MiB | 0.000 % | 0.00 | 4 | 15s warm-up, 30s quiet |

The fourth thread is the recorder's writer. Earlier rows are glibc builds
from `scripts/perf-docker.sh`, so their binary sizes are not directly
comparable with this one. Within every budget.

### Onboarding in the browser, 2026-11-15

The onboarding views, `config/core/update` and `config/core/detect`,
`analytics`, `config_entries/subscribe`, the generated country, currency,
language and default-area tables, and `zone.home`, `sun` and `met` following
the home (a `watch` channel: no wakeups until the settings change). A fresh
install now saves `sun`'s config entry at its first start, as HA does.
`PERF_GATE=1 scripts/perf.sh /target/release/hars 10 30` in a `rust:1`
container on an Apple-silicon Mac (glibc builds, as `scripts/perf-docker.sh`
makes them), `main` (7b365dd) and the branch each built in its own target
volume, three runs each:

| build | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads |
|---|---|---|---|---|---|---|---|
| main | 8,279,296 B (7.90 MiB) | 10–31 ms | 9.4–9.6 MiB | 8.4–8.6 MiB | 0.000 % | 0.00 | 4 |
| branch | 8,476,032 B (8.08 MiB) | 9–29 ms | 9.8–10.0 MiB | 8.8–9.0 MiB | 0.000 % | 0.00 | 4 |

The binary grows 196,736 B (192 KiB): the onboarding and settings commands
and about 8 KiB of generated tables. Idle RSS is 0.3–0.4 MiB higher, all of
it file-backed: with `PERF_DETAIL=1`, `Pss_File` is 6,685 → 7,020 kB and
`Anonymous` 2,088 → 2,052 kB, so it is the larger binary's pages, which the
kernel can drop, not heap. Start-up time is noise between runs. Idle stays
idle. Within every budget.

### `render_template` and minijinja, 2026-11-15

The first slice of Jinja templates (`ha_core::template` on minijinja 3.1.0
with the `vendor/minijinja` fuel patch, features `builtins`, `macros`,
`loop_controls`, `adjacent_loop_items`, `fuel`, `preserve_order`) and the
WebSocket `render_template` command, merged with onboarding.
`PERF_GATE=1 PERF_DETAIL=1 scripts/perf-docker.sh 10 30` (glibc build in
`rust:1`, Docker on an Apple-silicon Mac, 2 vCPUs), two runs. A fresh
install, `sun` only; no template is rendered, so the environments are
never built. `main` is main with onboarding, from the entry above.

| build | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads |
|---|---|---|---|---|---|---|---|
| main | 8,476,032 B (8.08 MiB) | 9–29 ms | 9.8–10.0 MiB | 8.8–9.0 MiB | 0.000 % | 0.00 | 4 |
| branch | 9,197,760 B (8.77 MiB) | 11–13 ms | 9.8–10.0 MiB | 8.9–9.0 MiB | 0.000 % | 0.00–0.17 | 4 |

The binary grows 721,728 bytes. Idle RSS is within main's range; the
binary's file-backed pages are `Pss_File` 6,968–6,975 kB (main 7,020 kB),
anonymous memory 2,184–2,344 kB. The first run's 0.17 wakeups/s (5 in 30
s) didn't recur in the second (0.00); a `render_template` subscription
holds no task, timer or listener, because templates can't read states or
the clock yet, and nothing renders while idle.

Before main moved, the same command against 7b365dd (8,279,296 B, 9.6 MiB)
measured the first version at 8,869,888 B (+590,592) and, after the review
fixes below, 9,001,024 B (+721,728), both at 9.9 MiB idle RSS.

How the size was trimmed (macOS release builds against 7b365dd, same
toolchain and profile):

| build | bytes | vs 7b365dd |
|---|---|---|
| 7b365dd | 7,363,584 | |
| minijinja at the profile's `opt-level = 3` | 8,142,112 | +778,528 |
| minijinja at `opt-level = "z"` (kept) | 7,813,776 | +450,192 |
| the same with minijinja's default features | 7,863,664 | +500,080 |

`[profile.release.package.minijinja] opt-level = "z"` saves 328,336 bytes;
leaving out `debug`, `multi_template` and `std_collections` saves 49,888.
Rendering stays cheap at `"z"`: the default dashboard's
`## Welcome {{ user }}` takes 5.8 µs to compile and render and 1.1 µs to
render again (4.3 µs and 1.1 µs at `opt-level = 3`; Apple M4, release,
20,000 runs). Templates render once per subscription, never per state
write, so size wins. The growth is over the 256 KiB note threshold: it
buys Jinja itself, which the frontend uses for markdown cards and the
default dashboard's heading, and which automations and template entities
will need. Within every budget.

#### Review round: fuel, Python-semantics filters, render threads

The same command and container after the review fixes: minijinja's `fuel`
and `preserve_order` features, the deep-size fuel patch
(`vendor/minijinja`), Jinja's filters and tests with Python's rules
(`template/jinja.rs`), and renders on blocking threads behind two permits.

| build | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| branch, first version | 8.46 MiB (8,869,888 B) | 10 ms | 9.9 MiB | 9.0 MiB | 0.000 % | 0.00 | 4 | 10s warm-up, 30s quiet |
| branch, after review | 8.58 MiB (9,001,024 B) | 11 ms | 9.9 MiB | 9.0 MiB | 0.000 % | 0.00 | 4 | 10s warm-up, 30s quiet |

+131,136 bytes for the fixes (macOS: 7,813,776 → 7,929,824, +116,048);
721,728 bytes over 7b365dd in all, the same as over main with onboarding. Idle RSS is unchanged: file-backed PSS
6,973 kB, anonymous 2,272 kB. A render now costs 1.2 µs cached and 6.2 µs
with compiling (was 1.1 and 5.8), and a template that runs to its whole
budget stops after 27 ms (Apple M4, release).

### Push notifications to the companion app, 2026-11-15

`mobile_app`'s notify services, the local push channel and cloud push
(`ha_integrations::mobile_app::notify`). Nothing new runs while nothing is
sent: a pending confirmation is one sleeping task (aborted when the app
confirms, 10 s at most), and the HTTPS client is made per push. Measured
with `PERF_GATE=1 PERF_CONFIG=<dir> scripts/perf-docker.sh 15 60`, the dir
holding one push-capable `mobile_app` registration (the services, the notify
entity's restore and the notifier are set up), Docker on an Apple-silicon Mac
(linux/aarch64):

| build | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| branch, one push registration | 8.90 MiB | 10 ms | 9.9 MiB | 8.9 MiB | 0.000 % | 0.00 | 4 | 15s warm-up, 60s quiet |

No new dependency. Release binary on macOS arm64: 8,145,072 → 8,227,968
bytes (+82,896) over `main` at 1306935.

### Template functions: states, type casts, maths, time, 2026-11-15

HA's state, type cast, maths and time functions in `ha_core::template`
(Python's `datetime` model, number rules, `RenderInfo`) and two hooks in
`vendor/minijinja` (operators on objects, missing-attribute messages). No
dependency added. macOS release builds (Apple M4, same toolchain and
profile), `cargo build --release -p ha-server`:

| build | bytes |
|---|---|
| main (1306935) | 8,145,072 |
| branch | 8,410,064 (+264,992) |

The growth is just over the 256 KiB note threshold: it is the functions
dashboards use most (`states()`, `is_state`, `now()`, `float`, `round`,
`as_timestamp`, `relative_time`). Nothing runs while idle: a render reads
the state machine only while it runs (one `Arc` per state it iterates,
dropped at the end), and `render_template` still holds no task, timer or
listener after its reply, so idle RSS, CPU and wakeups are unaffected.
Hot paths (state writes, fan-out) are untouched.

### Templates in automations, 2026-11-16

Templates in YAML automations (`ha-automation`'s `tpl`, `cond`, `track`,
`listen`; `ha_core::template::{run, vars}` and the limited environment). A
`template` trigger is one task that listens only to the entities, domains
or states its last render read and sleeps otherwise; reading the clock
adds HA's minute tick. Renders run on the shared render threads, started
from tokio's blocking pool (so one pool thread lingers 10 s after a
render). Measured with `PERF_GATE=1 PERF_CONFIG=<dir> scripts/perf-docker.sh
15 60`, Docker on an Apple-silicon Mac (linux/aarch64), the dir holding a
`configuration.yaml` with the automations named:

| build | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| branch, a template trigger on a sensor (template condition, templated notify) | 9.58 MiB | 10 ms | 11.4 MiB | 10.5 MiB | 0.000 % | 0.00 | 4 | 15s warm-up, 60s quiet |
| branch, that and a template trigger reading `now()` | 9.58 MiB | 16 ms | 11.1 MiB | 10.2 MiB | 0.000 % | 0.07 | 4 | 15s warm-up, 60s quiet |

The second row's wakeups are the `now()` template re-rendering once a
minute at second 0, as HA's `async_track_template_result` does: each tick
starts a render thread from the blocking pool, whose thread then exits
after its 10 s keep-alive. A trigger that reads only states wakes only when
one of them changes (the test `a_template_trigger_sleeps_until_what_it_reads_changes`
counts deliveries).

No dependency added (`smol_str`, already in the tree, is now a direct
dependency of `ha-automation`). macOS release builds (Apple M4, same
toolchain and profile), `cargo build --release -p ha-server`:

| build | bytes |
|---|---|
| main (4c78179) | 8,542,560 |
| branch | 8,857,216 (+314,656) |

The growth is over the 256 KiB note threshold. It is the automation engine
for templates: the template trigger's tracker (rate limits, listeners by
domain and for every state, the minute tick), HA's condition errors,
`render_complex`, script variables and the limited environment. It is only
paid in pages that run when an automation uses templates; an automation
without templates takes the same path as before and makes no variables.

### Reference install, hars and HA, 2026-11-16

The reference install, on the host it runs on: Docker Desktop on an
Apple-silicon Mac (linux/aarch64), bridge network, `TZ` set, the full
inventory (Hue over its event stream, LIFX and SwitchBot Cloud polled, met,
sun, the iPhone's registration, 4 automations). HA is
`ghcr.io/home-assistant/home-assistant:stable` (2026.6.1); `hars` is the
static musl image built from fd9ba06 under `--memory 150m`.

| | start-up | RSS | CPU | wakeups/s | threads |
|---|---|---|---|---|---|
| HA | 5.85 s | 203 MiB (427 MiB peak) | 0.199 % | 3.4 | 38 |
| `hars`, shadow mode | | 12.1 MiB | 0.017 % | 0.64 | 4 |
| `hars`, in charge | 0.39 s | 10.7 MiB | 0.023 % | 0.75 | 4 |

- **Start-up**: container start (`docker inspect` `StartedAt`) to HA's
  `homeassistant_started` event in its database, and to `hars`'s
  `listening` log line, by which point its automations are set up; the
  devices connect after.
- **RSS, CPU, wakeups**: five quiet minutes each, from `/proc` of the main
  process (CPU from `utime`+`stime`, wakeups as voluntary and involuntary
  context switches summed over its threads). HA and `hars` in shadow mode were
  measured side by side on 2026-11-15, 15 minutes after `hars` started; `hars`
  in charge on 2026-11-16, 5 minutes after the cutover. HA's peak is
  `VmHWM`, reached during its start-up.

Against HA on the same host and devices: about 1/19th of the memory, 1/9th of
the CPU, a fifth of the wakeups and 1/15th of the start-up time. The wakeups
are the device traffic: the Hue event stream and the LIFX and SwitchBot
polls, which HA does too. Within the [budgets](../PERF.md#budgets).

### Reference install again, 2026-11-20

The same install, now on `hars` alone: the image built from fc6592a
(static musl, linux/aarch64) under `--memory 150m` on the same host, with
the same devices and automations plus what has merged since 2026-11-16
(templates in automations, push notifications, the automation editor and
the Settings panel). HA's row is the 2026-11-15 measurement above: HA has
been stopped since the cutover, so it was not run again.

| | start-up | RSS | CPU | wakeups/s | threads |
|---|---|---|---|---|---|
| HA (2026-11-15) | 5.85 s | 203 MiB (427 MiB peak) | 0.199 % | 3.4 | 38 |
| `hars`, fc6592a | 0.59 s | 11.1 MiB (12.5 MiB peak) | 0.015 % | 0.65 | 12 |

- **RSS, CPU, wakeups**: `/proc` of the live process, read from a second
  container in its pid namespace, 11.5 hours after it started. RSS is the
  higher of two `smaps_rollup` readings five minutes apart (11.1 and 10.4
  MiB); the peak is `VmHWM`. CPU and wakeups are the averages over the
  whole 11.5 hours (`utime`+`stime` 6.02 s; 26,814 voluntary and
  involuntary context switches over all threads), which include its
  start-up and a day of normal use. The five quiet minutes alone measured
  0.010 % and 0.54 wakeups/s, but 3 clock ticks is too few to quote.
- **Start-up**: container start (`docker inspect` `StartedAt`) to the
  `listening` log line, on a copy of the live data in shadow mode with the
  network up, three runs: 0.53, 0.59 and 0.63 s. It was 0.39 s on
  2026-11-16. `hars` waits for each integration's first answer before it
  listens, as HA waits for set-up: when the host started before its
  network on 2026-11-19, the same build took 15.3 s, because the Hue
  bridge and the LIFX bulb did not answer until their time-outs.
- **Threads**: 12, up from 4. They are not yet explained; idle CPU and
  wakeups did not rise with them.

Against HA on the same host and devices: about 1/18th of the memory, 1/13th
of the CPU, a fifth of the wakeups and a tenth of the start-up time. Within
the [budgets](../PERF.md#budgets).

### LIFX from the UI, 2026-11-21

LIFX's config flow, its broadcast, the registry rows its set-up makes, and
a stop hook and reload for its entries. Nothing of it runs on an install
with no flow open and no LIFX entry: no timer, no task, no socket. The
broadcast's socket and a flow's socket to a bulb live only within the step
that uses them (8.5 s for a search, at most 15 s for a bulb that doesn't
answer) and are closed when it answers. An install with a LIFX entry runs
what it ran before (the 10 s poll, the 15-minute search), now ended with
its entry; a state write takes one lock per bulb more. At each start the
set-up goes over the bulb's five rows; a row that matches costs no copy of
the registries (the change measured for Hue, 2026-11-21).

Release binary (macOS arm64, stripped, `cargo build --release -p
ha-server`): main (44c84a9) 9,684,288 bytes, branch 9,750,592 (+66,304):
the flow, the broadcast, the product table, the row registration and the
stop hook. A bulb's connection holds two descriptors for its one UDP
endpoint (a std socket to send, which a stop closes at once, and tokio's to
read), where HA's transport holds one; not measured with a LIFX entry.

Idle, a fresh install with no LIFX entry. The Linux gate
(`scripts/perf-docker.sh`) was not run: Docker was not running on the
machine and was left that way. Measured on macOS as for Hue (both binaries
at once, 15 s warm-up, then 60 s):

| | idle wake-ups in 60 s | CPU time in 60 s | RSS | threads |
|---|---|---|---|---|
| main (44c84a9) | 0 | 0.00 s | 8,448 KiB | 12 |
| branch | 0 | 0.00 s | 8,640 KiB | 12 |

RSS moves by a couple of hundred KiB between runs of the same binary
(Hue's two runs of one main build read 8,592 and 8,448 KiB).

### Philips Hue from the UI, 2026-11-21

Hue's config flow, its discovery, the registry rows its set-up makes and a
stop hook for its entries. Nothing of it runs on an install with no flow
open and no Hue entry: no timer, no task, no socket (`hars` does not
listen for bridges that announce themselves; the user starts the dialog,
and discovery is one request then). An install with a Hue entry runs what
it ran before (the bridge's event stream), plus one lock per bridge that
a state write takes. Every install holds one more short string from start
(the discovery service's address).

At each start a Hue entry's set-up now goes over the bridge's registry
rows, one registry call per device and entity under the set-up lock. Each
call used to copy the registry snapshot and swap the copy in even when
the row was there and matched; a write that changes nothing now copies
and swaps nothing, for every caller of the registry.
`crates/ha-integrations/benches/hue_register.rs`, a bridge with 97
devices and 344 entities in a registry that also holds 300 devices and
3,000 entities of other integrations (criterion, an Apple-silicon Mac):

| | before | after |
|---|---|---|
| `hue_register/rows_that_match` (any start but the first) | 32.26 ms | 19.02 ms (−40 %) |
| `hue_register/rows_made` (the first start) | 34.55 ms | 32.84 ms (−5 %) |

What is left is the look-up of each row among the others (a scan, where
HA has an index): about 40 µs a row here, once per start.

Release binary (macOS arm64, stripped, `cargo build --release -p
ha-server`): main (176d942) 9,535,472 bytes, branch 9,684,288
(+148,816): the flow, the discovery and key requests, the row
registration and the sensors' units.

Idle, a fresh install with no Hue entry. The Linux gate
(`scripts/perf-docker.sh`) was not run for this change: Docker was not
running on the machine and was left that way. Measured on macOS instead
(an Apple-silicon Mac, both binaries at once on their own ports and
throwaway configs, 15 s warm-up, then 60 s; `top`'s idle wake-ups and CPU
time read at both ends, `ps` for RSS):

| | idle wake-ups in 60 s | CPU time in 60 s | RSS | threads |
|---|---|---|---|---|
| main (176d942) | 0 | 0.00 s | 8,592 KiB | 12 |
| branch | 0 | 0.00 s | 8,448 KiB | 12 |

CI's resource step runs the Linux gate on the pull request.

### Device and area edits, 2026-11-20

The Add integration dialog's last step: a device's name, area and labels,
a new area, the entity ids that follow from a name, and SwitchBot Cloud's
running entities taking a new name or id. All of it runs when a user
saves a change and at no other time: no timer and no task of its own,
nothing that wakes (the changed registry file is saved by the registries'
existing delayed save). What stays in memory is one reference per
SwitchBot entry, from its set-up until it is removed (an empty,
unallocated list on an install with none), and per SwitchBot entity the
names its id is made from (two short strings) behind a lock that a state
write and a rename take.

A state write of such an entity now reads its id and friendly name under
that lock. It allocates what it allocated on main: the state's text is
borrowed where the entity has a literal (a switch's `on`, `off` or
`unknown`) and an owned string where main had one too (a sensor's
reading, a button's last press, a climate's mode), and the friendly
name's JSON value is built per write as before. An earlier revision of
this change (8277405) made the switch's literal an owned string on every
report; the final review caught it. The remotes' refresh, which reports
a climate and a switch unchanged every 600 s, has a bench now
(`cargo bench -p ha-integrations`, `switchbot_report/remote_unchanged`;
an Apple-silicon Mac, criterion 0.7, the same bench file run on main):

| | time per report (climate and switch) |
|---|---|
| main (49c08fc) | 2.038 µs [2.031, 2.044] |
| branch, `--baseline main` | 2.005 µs [2.002, 2.009], change −0.43 %: "within noise threshold" |

The bench does not resolve one small allocation: the switch's state as an
owned string again, run the same way, measured 1.947 µs [1.945, 1.948],
so runs on this machine differ by a few percent whatever the code. What
the numbers show is that the lock and the closure cost nothing that can
be measured here; the borrowed literal is back because rule 2 says so,
not because a run was faster. A polled sensor's and a Bot's writes are
not in the bench (each needs an API answer first); by reading, they make
the same allocations as on main.

Release binary (macOS arm64, stripped, `cargo build --release -p
ha-server`): main (49c08fc) 9,469,328 bytes, branch 9,535,472
(+66,144).

The same change stops the registry from parsing every deleted entity row
for each entity it removes (the row for the same unique id is now looked
for in the rows' text first, and the list is changed in place instead of
copied per removal). Removing an entry's 1,000 entities from a registry of
8,000 (`Registry::clear_config_entry`, in memory, an Apple-silicon Mac,
one run each):

| | debug build | release build |
|---|---|---|
| before | 8.10 s | 634 ms |
| after | 0.74 s | 30 ms |

Then 200 single removals (`Registry::remove_entity`, 1,000 deleted rows
kept): 3.65 s to 0.34 s in a debug build, 280 ms to 28 ms in a release
build.

### Config flows, 2026-11-20

Adding an integration from the UI: the flow engine and SwitchBot Cloud's
flow, HA's flow views and four WebSocket commands, the registry rows a
set-up makes, removing an entry. Nothing in it runs or wakes while no flow
is open: no timer and no task. No memory is held either once every flow
was answered or its dialog closed (the list of flows in progress is then
empty and unallocated; a subscriber's listener exists only while its
WebSocket subscription does). A flow whose client vanished without
deleting it stays in memory (its id, step and form schema, a few hundred
bytes) until the next flow starts an hour or more later; at most 16 are
kept. A fresh install, as CI's gate
measures it (`scripts/perf-docker.sh 15 60`, Docker on an Apple-silicon
Mac, linux/aarch64), each row one run:

| | binary | start→/api/ | idle RSS | anonymous | idle CPU | wakeups/s | threads |
|---|---|---|---|---|---|---|---|
| main (064778f) | 9.84 MiB | 10 ms | 8.6 MiB | 2.80 MiB | 0.000 % | 0.00 | 12 |
| main (064778f) | 9.84 MiB | 8 ms | 9.8 MiB | 2.81 MiB | 0.000 % | 0.00 | 12 |
| branch | 9.96 MiB | 16 ms | 9.3 MiB | 2.82 MiB | 0.000 % | 0.00 | 12 |
| branch | 9.96 MiB | 7 ms | 11.6 MiB | 2.94 MiB | 0.000 % | 0.00 | 12 |

Idle CPU and wakeups are unchanged. The RSS of a run is the anonymous
memory plus however much of the binary the kernel happens to keep mapped
(`Pss_File` moved between 5.6 and 8.1 MiB from run to run of one binary),
so compare the anonymous column: within 0.14 MiB, and three runs of main
one commit earlier (385d917) spanned 2.88 to 3.00 MiB by themselves.

Release binary (macOS arm64, stripped, `cargo build --release -p
ha-server`):

| | bytes |
|---|---|
| main (064778f) | 9,122,224 |
| branch | 9,238,176 (+115,952) |

The growth is the six views, the flow manager, the set-up's registry rows
and stopping an entry. A first version grew 297,840 bytes:
`ha_integrations::start` had become generic over its registry argument, so
it was compiled into the binary crate and took a third copy of the HTTPS
client's futures with it (hyper's `send_request` alone went from 36,568 to
54,068 bytes). Found by comparing symbol sizes of two `--profile profiling`
builds; `start` now takes a plain `ha_registry::Lookup`. Two checkouts must
not share one `CARGO_TARGET_DIR` for such a comparison: cargo names a
workspace member's artifacts the same in both and can reuse the other
tree's.

### MQTT: sensors and binary sensors from discovery, 2026-11-28

The `mqtt` integration (part of #92): a hand-rolled MQTT 3.1/3.1.1/5
client over TCP, discovery of `sensor` and `binary_sensor`, and
`mqtt.publish`. No new crate in the dependency tree (`smol_str`, already
in it, is now also a dependency of `ha-integrations`). An install without
an `mqtt` entry runs none of it: no task, socket or timer.

Release binary (macOS arm64, stripped, `cargo build --release -p
ha-server`):

| | bytes |
|---|---|
| main (9c9116c) | 10,960,832 |
| branch, without `mqtt`'s translations | 11,276,400 (+315,568) |
| branch | 11,458,192 (+497,360) |

Under the 512 KiB of [rule 10](../PERF.md#rules), so it stays a module of
`ha-integrations`. Of the growth, 165,120 bytes are `mqtt`'s translations
and icons, generated from HA's wheel as every integration's are; 118,213
bytes of their source are the strings of HA's MQTT device subentry flow
(`config_subentries`), which `hars` doesn't have. The code is the rest
(325 KiB): the client, discovery, the entities, and the compiled-in
abbreviation, device-class and unit tables (`mqtt/tables.rs`).

While connected and idle the entry's task sleeps until its keepalive
(a `PINGREQ` after 60 s with nothing sent or received; paho sends one
every 60 s and ticks every second to check). The Linux harness could not
be run: this machine's Docker VM has 972 MiB, and the release build in it
was killed (out of memory) compiling `ha-integrations`. Indicative numbers
from macOS instead, measured by hand (15 s warm-up, then a quiet minute,
`ps` and `top`; a mosquitto 2.0.20 container holding six retained
Zigbee2MQTT sensor configs and their state):

| | RSS | CPU time over the minute | context switches over the minute |
|---|---|---|---|
| main (the entry isn't run) | 8.3 MiB | 0 (10 ms resolution) | 0 |
| branch (connected, 6 entities) | 7.5 MiB | 0 (10 ms resolution) | 8 |

A message is dispatched to its entities with their value templates
rendered together on one render thread (HA renders on its event loop):
2,000 Zigbee2MQTT messages, each for six templated sensors, took 61.6 µs a
message end to end (release build, in-memory broker, two worker threads).

### The `humidifier` component, 2026-12-07

One entity component: it holds the `humidifier.*` services and the
(de)humidifiers platforms add, and is made by the first platform that asks
for it. Nothing of it runs on an install with no humidifier: no timer, no
task, no socket. (This was PR #87's four components; main gained its own
`fan`, `number` and `select` in #118, so only `humidifier` is new.)

Release binary (macOS aarch64, `cargo build --release --locked -p
ha-server`, each tree with its own target directory; the Docker VM here
has too little memory for a Linux release build): main (4d2ad2b)
11,458,192 bytes, branch (ac5783c) 11,491,232 (+33,040): the component and
its translation, icon and manifest rows.

### `tuya`, 2026-11-22

Nothing of it runs on an install with no Tuya entry: no timer, no task,
no socket. A Tuya entry runs one task: its set-up
(the cloud's device list, each device's specification, push format and
report types), then one MQTT connection to Tuya's broker, renewed with
fresh credentials a minute before they run out (two hours), and a ping
once per 60 s keepalive, as paho does. The TLS settings for that
connection are built once per process (`ha_http::stream`). State comes
pushed; nothing is polled.

Release binary (macOS aarch64, `cargo build --release --locked -p
ha-server`, each tree with its own target directory, re-measured on
2026-12-07 after merging main): main (4d2ad2b) 11,458,192 bytes; with the
`humidifier` component (the entry above) 11,491,232; with `tuya` too
(1f3ff39) 11,723,008 (+231,776 for `tuya`): the integration, its MQTT
client, the TLS stream helper (`ha_http::stream`), `md-5` (Tuya's request
key is an MD5 hash; AES-GCM and HMAC use `ring` and `hmac`, already
linked) and `tuya`'s translation and manifest rows.

The idle runs below are from 2026-11-22, on the branch before main was
merged in (Linux aarch64); the Docker VM here now has too little memory
for a Linux release build. Since then a push writes only the entities
whose datapoints it reported, as HA does, so a push does less work.

`scripts/perf-docker.sh` (Linux, `PERF_GATE=1`), on a throwaway config
whose one entry is a Tuya entry pointed at `scripts/vectors/tuya.py
--serve host.docker.internal 18080 18883` (a fake cloud and a broker
that never publishes, on the host):

| | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| main, the same config (the entry is not run) | 10.52 MiB | 3 ms | 10.1 MiB | 9.1 MiB | 0.000 % | 0.00 | 20 | 15 s warm-up, 60 s quiet |
| branch, a fresh install | 10.84 MiB | 10 ms | 11.9 MiB | 10.9 MiB | 0.000 % | 0.00 | 20 | 15 s warm-up, 60 s quiet |
| branch, the Tuya entry running | 10.84 MiB | 3 ms | 7.8 MiB | 6.8 MiB | 0.000 % | 0.07 | 20 | 15 s warm-up, 120 s quiet |

The wake-ups are the keepalive: a ping and its answer each minute. RSS
moved by several MiB between runs of the same binary here (an earlier run
of the branch with the entry, pinging every 30 s, read 13.2 MiB), so these
three runs don't show what the entry costs in memory to better than that.

### ESPHome native API, 2026-12-07

The `esphome` integration (part of #94): a hand-rolled ESPHome Native API
client over TCP (plaintext and `Noise_NNpsk0_25519_ChaChaPoly_SHA256`),
user config flow (host/port, Noise PSK, API password), sub-devices and
areas, and seven entity platforms (`sensor` + `text_sensor`,
`binary_sensor`, `switch`, `button`, `number`, `select`, `light`). Zero new
crates in `Cargo.lock` (reuses `ring` already in `ha-integrations`). An
install without an `esphome` entry runs none of it: no task, socket, or
timer.

Release binary (macOS arm64, stripped, `cargo build --release -p
ha-server`):

| | bytes |
|---|---|
| main (`5976998`) | 11,723,008 |
| branch | 11,971,184 (+248,176) |

Well under the 512 KiB of [rule 10](../PERF.md#rules), so it stays a module
of `ha-integrations`.

While connected and idle, each entry's task sleeps until the next socket
frame, service command, or 20 s keepalive ping deadline (90 s pong timeout,
matching `aioesphomeapi`). Indicative numbers on macOS (the Docker VM here
has 972 MiB and cannot complete a Linux release build, same constraint as
above; 15 s warm-up, then a 60 s quiet window, `ps` and `top`; a local fake
ESPHome node with 14 entities across all 7 platforms and a sub-device):

| | RSS | CPU time over the minute | context switches over the minute |
|---|---|---|---|
| branch (no `esphome` entry) | 4.52 MiB | 0 (10 ms resolution) | 0 |
| branch (connected, 14 entities) | 8.70 MiB | 0 (10 ms resolution) | 29 |

### Optional TP-Link P110M, 2026-12-12

Apple silicon, macOS, release builds from the same checkout. The baseline
at `7856b1f` was 11,956,064 bytes. The P110M build at `c5a408d` with
`cargo build --release --locked -p ha-server --features tplink` was
15,187,904 bytes (+3,231,840). The Tapo client and its dependencies are
therefore opt-in. Default builds omit the client.

An isolated `hars-verify` instance with the frontend disabled and one
physical P110M read the relay, watts and two energy totals before and
after a 60 s quiet window. After 15 s warm-up, macOS `ps -o rss,time`
reported 16,784 KiB RSS and 0.28 s cumulative CPU. At the end it reported
12,048 KiB and 0.28 s. CPU changes below 0.01 s are unresolved. These
are macOS observations only. The Linux Docker gate covers the default
build and does not measure a physical plug.

### Fixed automation delay, 2026-12-17

Linux arm64 on OrbStack with 4 GiB of VM memory, Rust 1.100.0, release
build. Ran `PERF_GATE=1 PERF_CONFIG=/perf-config scripts/perf.sh /target/release/hars 15 60`.
The warm-up writes `20` to `sensor.perf_0`, starting a 300-second delay
before a log action. The automation reported `current: 1` during warm-up.
The timer stayed pending throughout the quiet window. All budgets passed.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 12.84 MiB | 23 ms | 13.4 MiB | 12.4 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |

Measured before the final change to fractional input rounding. That change
affects configuration parsing. The integer delay and runtime timer are unchanged.

### Matter Server, 2026-12-17

On macOS arm64, `cargo build --release --locked` produced 11,989,520 bytes
on `839f378` and 12,188,032 bytes with Matter on `a3b99f1` (+198,512).
The integration reuses the WebSocket dependencies already in the server.

Linux arm64 musl release cross-compiled on the same Mac and run in Docker.
`PERF_GATE=1` and `PERF_CONFIG` enabled sun and one Matter entry. A loopback
server sent the initial snapshot of a plug and temperature sensor, then
kept the socket open without sending events.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 12.54 MiB | 60 ms | 8.9 MiB | 8.9 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |

Measured before spelling out the command reply's result type for builds
with the optional TP-Link feature.

The Docker CI build at `2085810` measured 15.21 MiB, above the 15 MiB
limit. Building `ha-integrations` with `opt-level = "s"` reduced the Linux
arm64 musl release from 13,149,416 to 12,407,208 bytes (−742,208) and
the macOS arm64 release from 12,188,032 to 11,413,296 bytes (−774,736).
This changes code generation for all integrations. The idle test below
does not measure throughput under load.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 11.83 MiB | 38 ms | 8.6 MiB | 8.6 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |

### MQTT locks, covers and fans, 2026-12-19

On macOS arm64, `cargo build --release --locked` produced 11,429,872 bytes
on `223813d` and 11,446,480 bytes with the three discovery platforms
(+16,608 bytes). They use the existing MQTT connection and client task.

`cargo bench --locked -p ha-integrations --bench mqtt` measured 1,000
unchanged reports and one changed report per batch. The estimates for
the new platforms were 1.814 ms for lock, 1.426 ms for cover and 1.582 ms
for fan. The allocation test counted 10, 11 and 10 allocations respectively
for 10,000 unchanged reports and one changed report on a paused clock.

Existing MQTT benchmarks with `--baseline main`, in ms per batch. The first
run overlapped a TP-Link build. The second ran the saved main benchmark
binary and the branch back to back after compilation.

| Platform | First main | First branch | Second main | Second branch |
|---|---:|---:|---:|---:|
| Sensor | 1.341 | 1.694 | 2.415 | 1.350 |
| Select | 1.369 | 1.410 | 1.895 | 1.373 |
| Number | 1.377 | 1.361 | 1.363 | 1.387 |

Criterion flagged sensor (+15.4%) on the first run and number (+3.2%)
on the second. Neither regression repeated. The extra dispatch cases
support three device types on the same client. The number result on the
second run adds about 24 µs per batch, within the variation between runs.

### MQTT cover position and tilt, 2026-12-20

On macOS arm64, `cargo build --release --locked` produced 11,446,480 bytes
on `b636ab2` and 11,479,600 bytes with cover position and tilt support
(+33,120 bytes). No new dependency, task, timer, socket or cache is added.

`cargo bench --locked -p ha-integrations --bench mqtt` measured 1,000
unchanged reports and one changed report per batch:

| Platform | Estimate (ms/batch) | Allocations (10,000 unchanged + 1 changed) |
|---|---:|---:|
| Sensor | 1.309 | 10 |
| Select | 1.355 | 14 |
| Number | 1.345 | 15 |
| Lock | 1.349 | 10 |
| Cover | 1.364 | 11 |
| Cover position | 1.353 | 12 |
| Fan | 1.342 | 10 |

### MQTT fan speed, preset modes, oscillation and direction, 2026-12-20

On macOS arm64, `cargo build --release --locked` produced 11,479,600 bytes
on `bb1b45b` and 11,496,176 bytes with the fan controls (+16,576 bytes).
No new dependency, task, timer, socket or cache is added.

`cargo bench --locked -p ha-integrations --bench mqtt` measured 1,000
unchanged reports and one changed report per batch (run immediately after
the release LTO build):

| Platform | Estimate (ms/batch) | Allocations (10,000 unchanged + 1 changed) |
|---|---:|---:|
| Sensor | 1.414 | 10 |
| Select | 1.463 | 14 |
| Number | 1.395 | 15 |
| Lock | 1.424 | 10 |
| Cover | 1.401 | 11 |
| Cover position | 1.389 | 12 |
| Fan | 1.359 | 10 |
| Fan percentage | 1.409 | 17 |

`fan` showed no significant change against `bb1b45b` (`p = 0.08`). The
other existing benches showed +3.1% to +7.2% (~40–105 µs per 1,001-message
batch) in this post-build run; the allocation test confirms zero
allocations per unchanged report across all eight benchmarks.

### ESPHome `cover`, `fan` and `lock`, 2026-12-20

On macOS arm64, `cargo build --release --locked -p ha-server` produced
11,496,176 bytes on `aaa5eed` and 11,512,800 bytes with ESPHome `cover`,
`fan` and `lock` entity platforms (+16,624 bytes). All three platforms share
the existing per-device ESPHome session, command channel and keepalive loop:
no new dependency, task, timer, socket or polling loop is added.

### MQTT, ESPHome and plugin event entities, 2026-12-21

On macOS arm64, `cargo build --release --locked` produced 11,512,800 bytes
on `7ed3b64` and 11,529,376 bytes with event entities (+16,576 bytes).
Each source uses its existing connection. The last occurrence uses the
existing restore writer. No new dependencies, tasks, sockets or timers.

`cargo test --locked -p ha-integrations --test mqtt_allocations -- --nocapture`
reported 10, 14, 15, 10, 11, 12, 10 and 17 allocations respectively for
sensor, select, number, lock, cover, cover position, fan and fan percentage
(10,000 unchanged reports and one changed report each). These are the
existing stateful platforms. Repeated live events update the timestamp.

### MQTT vacuums, notifications, sensor recovery and reset times, 2026-12-21

On macOS arm64, `cargo build --release --locked` produced 11,529,376 bytes
on `dacd07e` and 11,545,968 bytes on this branch (+16,592 bytes). The
existing MQTT client and restore writer handle all five changes. A fresh
restored reading uses the existing expiry queue until its original deadline.
There is no new background task, socket or polling.

`cargo test --locked -p ha-integrations --test mqtt_allocations -- --nocapture`
counted 9 allocations for 10,000 unchanged sensor reports plus one changed
report. The other seven cases counted 14, 15, 10, 11, 12, 10 and 17 in the
order below.

Criterion MQTT reports, 30 samples, 1 s warm-up, 2 s measurement, with
`--save-baseline main` on `dacd07e` and `--baseline main` on the branch.
Each batch contains 1,000 unchanged reports and one changed report.

| Report | Main (ms) | Branch (ms) |
|---|---:|---:|
| Sensor | 1.3611 | 1.3176 |
| Select | 1.3294 | 1.3520 |
| Number | 1.3405 | 1.4010 |
| Lock | 1.3686 | 1.3669 |
| Cover | 1.3338 | 1.3537 |
| Cover position | 1.3861 | 1.3522 |
| Fan | 1.3570 | 1.2959 |
| Fan percentage | 1.3551 | 1.3552 |

Criterion flagged select (+2.91%), number (+3.45%) and cover (+3.52%)
as regressions in its change estimates. Sensor and fan improved. The largest
difference between slower batch times was 61 µs per 1,001 reports. The
shared dispatch now checks for a second template. Both templates use the
same decoded JSON, variables and render job. The additional processing
allows a meter to report a reset even if its reading stays the same, without
a second subscription or a second state write.

The Linux Docker check measured 13.8 MiB idle RSS on
[1451961](https://github.com/adamt94/hars/actions/runs/50878599115/job/157043976419),
up 2.2 MiB from 11.6 MiB on [the preceding PR](https://github.com/adamt94/hars/actions/runs/50871088450/job/157017804868).
Both runs had six threads, 0.000% idle CPU and 0.00 wakeups/s after a 15 s
warm-up and 30 s quiet period. The binary grew from 14.33 to 14.35 MiB.
The CI configuration has no MQTT entry, so it creates no discovered
entities. These single runs cannot separate file-backed pages from
anonymous memory. The reading leaves 6.2 MiB under the 20 MiB budget.
The measured headroom and unchanged idle CPU and wakeups leave room for
the new device controls and restart recovery within the current budgets.

### Default-schema MQTT lights, 2026-12-21

On macOS arm64 the release binary grew from 11,545,968 bytes on
`eaffbaa` to 11,579,104 bytes (+33,136). The existing MQTT client
subscribes to the configured attribute topics. It shares the light
configuration with the service handler and uses the existing connection,
acknowledgement handling and restore writer. There is no new background
task, timer or polling.

`cargo test --locked -p ha-integrations --test mqtt_allocations -- --nocapture`
counted 18 allocations for 10,000 unchanged brightness reports and one
changed report. The eight existing cases counted 9, 14, 15, 10, 11, 12,
10 and 17 in table order.

Criterion MQTT reports on the same machine, 40 samples, 1 s warm-up and
3 s measurement, with `--save-baseline main` on `eaffbaa` and
`--baseline main` on the branch. Each batch contains 1,000 unchanged
reports and one changed report. Basic lights had no baseline on main.

| Report | Main (ms) | Branch (ms) |
|---|---:|---:|
| Sensor | 1.3311 | 1.3439 |
| Select | 1.3771 | 1.3768 |
| Number | 1.3898 | 1.3800 |
| Lock | 1.3708 | 1.3921 |
| Cover | 1.3237 | 1.3439 |
| Cover position | 1.3462 | 1.3824 |
| Fan | 1.3286 | 1.3534 |
| Fan percentage | 1.3539 | 1.3990 |
| Light brightness | — | 1.3973 |

Criterion flagged cover (+3.98%) and fan percentage (+3.03%) in its
change estimates. A repeat of just those two cases measured 1.3438 ms
for cover (+3.84%) and 1.3646 ms for fan percentage (no significant
change). The repeatable difference in cover batch times was about 20 µs
per 1,001 reports. The shared MQTT dispatch now recognises light attribute
topics. These measurements do not isolate the cost of that check. Reusing
the dispatch supports separate light channels without another client or
task, and the existing allocation counts are unchanged.

### MQTT template lights, 2026-12-22

These measurements cover the initial implementation before the review
fix for reports that raise an exception partway through a callback.

On macOS arm64, `cargo build --release --locked` produced 11,579,104 bytes
on `1bc6ec3` and 11,595,680 bytes with template lights (+16,576). The
existing MQTT connection and template render threads handle the new
schema. No additional task, connection or timer stays active.

`mqtt_allocations` counted 15 allocations for 10,000 unchanged raw power
reports and one changed report on a template light. The existing nine
cases counted 9, 14, 15, 10, 11, 12, 10, 17 and 18 in table order.
The allocation limit applies to messages that require no rendering.

Criterion `mqtt_reports` on the same Mac, in milliseconds per batch of
1,000 unchanged reports and one change. Both builds used bench LTO off
and 16 codegen units, with 30 samples, 1 s warm-up and 2 s requested
measurement time. The last row renders two templates per report in one
job. The two new cases have no baseline on main.

| Report | Main (ms) | Branch (ms) |
|---|---:|---:|
| Sensor | 1.3813 | 1.4076 |
| Select | 1.4079 | 1.4031 |
| Number | 1.4073 | 1.4147 |
| Lock | 1.3884 | 1.4170 |
| Cover | 1.4154 | 1.4163 |
| Cover position | 1.4715 | 1.4471 |
| Fan | 1.4635 | 1.4036 |
| Fan percentage | 1.4036 | 1.4899 |
| Basic brightness | 1.4109 | 1.4652 |
| Template power, raw | — | 1.4485 |
| Template power and brightness, rendered | — | 38.669 |

Criterion flagged lock (+3.66%), fan percentage (+5.55%) and basic
brightness (+5.61%). Repeating those cases against the saved baseline
gave +5.73%, +7.26% and +6.96%. Running each main and branch pair back
to back gave −5.12%, −4.89% and no significant change, respectively.
The direction depends on the timing of the baseline. The shared dispatch
now checks state topics for light templates, which lets a light render
all its fields together without an extra subscription or state write.
The runs do not isolate the cost of that check. Existing allocation
counts stayed the same.

The Linux arm64 musl release was cross-compiled on macOS (12,579,136
bytes) and measured in Docker on OrbStack with `PERF_GATE=1` and
`scripts/perf.sh`. The second configuration adds MQTT to sun. A loopback
broker retained discovery for the desk, strip and panel lights and a
panel report. During warm-up, the REST API returned the panel on at
4,000 K. The longer warm-up lets the extra login's blocking thread exit
before counting wakeups.

| Configuration | Start to API | RSS | PSS | Idle CPU | Wakeups/s | Threads | Warm-up / quiet |
|---|---:|---:|---:|---:|---:|---:|---:|
| Fresh | 18 ms | 10.4 MiB | 10.4 MiB | 0.000% | 0.00 | 12 | 15 s / 30 s |
| Sun and three MQTT lights | 16 ms | 9.3 MiB | 9.2 MiB | 0.000% | 0.07 | 12 | 25 s / 60 s |

Both runs passed the short resource gate. The MQTT connection keeps
its normal keepalive. The two single RSS readings do not establish a
memory saving. A first MQTT run with a 15 s warm-up had a thread exit
during measurement, so its wakeup count was unusable.

### MQTT climate, 2026-12-22

On macOS arm64 the release binary grew from 11,595,728 bytes on
`3e7f8ac` to 11,612,400 bytes (+16,672). The thermostat uses the existing
MQTT connection, task and subscriptions. It adds no timer or poll.

The `mqtt_allocations` test counted 22 allocations for 10,000 unchanged
HVAC mode reports followed by one change. All existing cases stayed at
their previous counts.

Criterion `mqtt_reports`, 1,000 unchanged reports and one change per batch.
The first baseline overlapped compilation, so the table uses separate
main and branch runs back to back for each case with 20 samples, a 1 s
warm-up and a 2 s measurement target. Main had no climate entity.

| Report | Main (ms) | Branch (ms) |
|---|---:|---:|
| sensor | 1.3362 | 1.3245 |
| select | 1.3604 | 1.3504 |
| number | 1.3443 | 1.3428 |
| lock | 1.3329 | 1.3631 |
| cover | 1.3880 | 1.3563 |
| cover_position | 1.3707 | 1.3741 |
| fan | 1.3118 | 1.3285 |
| fan_percentage | 1.4379 | 1.3294 |
| light_brightness | 1.4905 | 1.3355 |
| light_template_raw | 1.3428 | 1.3279 |
| light_template | 41.127 | 39.466 |
| climate | — | 1.3508 |

Criterion found no regressions in the final pairs. A first, busy run
before review flagged a sensor regression (+68.11%). That did not
reproduce on an immediate repeat (1.3213 → 1.3030 ms) or in this table.
The shared dispatcher now checks for climate topic roles. These timings
do not isolate that cost.

### MQTT topic triggers and optional build, 2026-12-22

The macOS arm64 release binary grew from 11,612,400 bytes on `d2e3b8a`
to 11,678,640 (+66,240). The server built with
`-p ha-server --no-default-features` was 10,948,656 bytes (729,984 fewer
than the default build). Topic triggers share the broker task, connection
and subscription table. A watch channel carries subscription changes.
No extra persistent task, timer, socket or polling loop is needed.

The `mqtt_allocations` test counted 9 allocations for a batch of 10,000
unchanged sensor readings and one change with an automation rejecting
every payload. All cases stayed under 100. In the first run the other
cases counted 14–28 per batch, up from 9–22 in the previous results.

Criterion `mqtt_reports`, main then branch per row, 20 samples, 1 s
warm-up and a 2 s measurement target. Each batch contains 1,000 unchanged
reports and one change. Only the new trigger case has a topic trigger.

| Report | Main (ms) | Branch (ms) |
|---|---:|---:|
| climate | 1.3664 | 1.2847 |
| sensor | 1.3480 | 1.4254 |
| select | 1.5095 | 1.3730 |
| number | 1.3346 | 1.3150 |
| lock | 1.3714 | 1.3178 |
| cover | 1.7486 | 1.3687 |
| cover_position | 1.3778 | 1.3063 |
| fan | 1.5351 | 1.4875 |
| fan_percentage | 1.7896 | 1.3659 |
| light_brightness | 1.4730 | 1.4609 |
| light_template_raw | 1.4104 | 1.3121 |
| light_template | 69.150 | 144.72 |
| trigger_filter | — | 3.6696 |

The template light comparison was sensitive to other work on the host.
Criterion flagged +109.29% in the table above. Subsequent pairs measured
178.00 → 250.42 ms, 279.08 → 160.20 ms and 38.732 → 77.123 ms.
Even the same main binary drifted from 44.531 to 187.39 ms in one run.
Running the two binaries simultaneously gave 64.293 → 74.864 ms and
59.879 → 63.850 ms. A separate sensor and filter run measured 1.3364
and 1.4705 ms respectively.

For the final template light check, run main, branch, branch, main
in order with 30 samples, 2 s warm-up and 5 s measurement target.
The results were 47.138, 42.414, 44.818 and 41.494 ms. Both branch
runs fell within the spread of the two main runs. No consistent
doubling reproduced. The measurements do not rule out a smaller cost.

### Plugin image entities, 2026-12-22

macOS arm64 release grew from 11,678,640 bytes on `6034201` to
11,711,760 (+33,120). The cross-compiled Linux arm64 musl release
(12,706,816 bytes) ran in Docker on OrbStack with `PERF_GATE=1` and
`scripts/perf.sh`. A synthetic stdio plugin registered one image and
published a 1×1 PNG on setup. A separate login and proxy GET verified
the bytes. The row measures hars alone, excluding the plugin process.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 12.12 MiB | 44 ms | 10.8 MiB | 10.8 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |

The window ends before the first five-minute token rotation. Images
share one rotation timer and each retains its latest decoded frame.

### Shelly Gen2/Gen3/Gen4 local RPC, 2026-12-23

The `shelly` integration (part of #96): short-lived HTTP `GET /shelly`
probe, persistent WebSocket JSON-RPC (`/rpc`, optional SHA-256 Digest auth),
user/credentials config flow, `hars import` compatibility (`version: 1,
minor_version: 3`), main and sub-devices, and seven entity platforms
(`switch`, `light`, `cover`, `button`, `event`, `binary_sensor`, `sensor`).
Zero new crates in `Cargo.lock` (reuses `tokio-tungstenite`, `ha-http`, and
`sha2` already in `ha-integrations`). An install without a `shelly` entry
runs none of it: no task, socket, or timer.

The cross-compiled Linux arm64 musl release binary grew from 12,706,816 bytes
(previous entry above) to 13,047,528 bytes (+340,712 bytes, 12.44 MiB), well
under the 512 KiB per-integration threshold of [rule 10](../PERF.md#rules)
and the 15 MiB binary budget, so `shelly` stays a module of `ha-integrations`.

While connected and idle, each entry's task sleeps until the next WebSocket
frame, service command, or 55 s keepalive ping deadline (zero polling while
idle with default-enabled entities; optional disabled-by-default diagnostic
sensors poll `Shelly.GetStatus` every 60 s when enabled unless
`pref_disable_polling` is set, and 1 s cover position polling runs only while
a cover is actively moving).

Measured in Linux Docker on OrbStack with `PERF_GATE=1` and `scripts/perf.sh`
using the cross-compiled Linux arm64 musl release binary (`13,047,528` bytes).
The second configuration connects to a loopback fake Shelly Plus 1PM over
HTTP `/shelly` + WebSocket `/rpc` (`PERF_CONFIG`); during warm-up,
`GET /api/states` verified all 9 default-enabled entities (`switch.lab_plug`,
power/energy sensors, restart button, input/fault binary sensors; 16 total
registered including disabled-by-default diagnostics), and one 55 s
keepalive ping/pong occurred during the 60 s quiet window. The 25 s warm-up
lets the extra verification login's blocking thread exit before counting
wakeups (thread set unchanged across the quiet window; both runs passed
`PERF_GATE=1`, excluding the external fake Shelly process).

| Configuration | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| Fresh (no `shelly` entry) | 12.44 MiB | 35 ms | 10.4 MiB | 10.4 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |
| Connected Shelly Plus 1PM | 12.44 MiB | 9 ms | 11.1 MiB | 11.0 MiB | 0.000 % | 0.07 | 12 | 25s warm-up, 60s quiet |

### ESPHome climate, 2026-12-23

The Linux arm64 musl release binary, cross-compiled on macOS (Zig as the C
compiler), grew from 12,707,616 bytes on `3542a5f9` to 12,729,632 (+22,016).

`scripts/perf.sh` with `PERF_GATE=1` in `rust:1` on OrbStack (VM limited to
1 GiB). "Connected" is one ESPHome entry on a fake node with four thermostats
that sends no updates while idle; the base binary connects but has no
`climate` entities. Every run was within budget.

| binary | entry | start→/api/ | idle RSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| base | none | 6–7 ms | 7.6, 9.3 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |
| this change | none | 7 ms | 7.8, 10.2 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |
| base | connected | 7 ms | 6.3 MiB | 0.000 % | 0.17 | 12 | 60s warm-up, 60s quiet |
| this change | connected | 8 ms | 4.4 MiB | 0.017 % | 0.17 | 12 | 60s warm-up, 60s quiet |

Idle RSS moved by several MiB between runs of the same binary (file-backed
pages in a small VM), so these runs show no RSS difference either way. The
platform adds no timer or task.

### Google Cast, 2026-12-23

The `cast` integration (#97): mDNS discovery and one CastV2 connection (TLS,
protobuf frames) per device or group. One dependency is now direct
(`socket2`, already in the tree through `tokio`). An install without a `cast`
entry runs none of it: no task, socket or timer.

The cross-compiled Linux arm64 musl release binary is 13,254,048 bytes, at
most 206,520 more than Shelly's entry above (which also covers ESPHome
climate). That is under the 512 KiB threshold of [rule 10](../PERF.md#rules)
and the 15 MiB budget, so `cast` stays a module of `ha-integrations`.

While idle, a connection wakes for Cast's heartbeat: a device drops a client
that stops sending `PING`, and hars asks every 10 s or later, as PyChromecast
does. The mDNS socket also wakes hars for every mDNS packet on the network,
which this quiet test network doesn't show.

`PERF_GATE=1 scripts/perf.sh` in `rust:1` on OrbStack, on a Docker network
with no way out. "Connected" is one entry that found a TV and a group by
multicast mDNS (`cast-device.py --multicast`, not counted); `/api/states` had
both players before the quiet window.

| Configuration | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| Fresh (no `cast` entry) | 12.64 MiB | 16 ms | 8.1 MiB | 8.1 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |
| Connected, 2 devices | 12.64 MiB | 7 ms | 10.3 MiB | 10.3 MiB | 0.017 % | 0.47 | 12 | 30s warm-up, 60s quiet |

The x86-64 binary, which CI checks, is larger: with `cast` it was 15.18 MiB
in CI, over the 15 MiB budget (`main` was at 14.95). Building the code for
logins, registry edits and YAML files for size makes room. Cross-compiled
x86-64 musl release:

| build | bytes |
|---|---|
| `ha-auth`, `ha-registry` and `libyaml-safer` at `opt-level = 3` | 15,841,320 |
| `ha-auth` and `ha-registry` at `"s"`, `libyaml-safer` at `"z"` (kept) | 15,593,192 |
| the same with `axum` at `"s"` | 15,582,824 |

`cargo bench -p ha-integrations --bench hue_register` (Apple silicon), with
`ha-registry` at 3 and at `"s"`: a start whose 344 rows all match takes 18.3
and 18.3 ms; making the rows, once when a bridge is added, 33.7 and 34.6 ms.

### Tuya reauthentication, 2026-12-27

Docker CI measured 15,762,016 bytes on `a12453d`, 33,376 over the
15 MiB limit. Compiling the whole server crate at `s` reduced a local
cross-build but grew the Docker binary to 18,219,872 bytes on `2ec237d`.
The server stays at 3. Instead, build logging (`tracing-subscriber`) and
TLS protocol handling (`rustls`) at `z`, and outbound HTTP (`ha-http`)
and certificate verification (`rustls-webpki`) at `s`. The cryptographic
primitives in `ring` keep their existing settings.

Locked release builds of the same reauthentication code with Rust 1.101.0,
in bytes. The x86-64 musl cross-build used Zig 0.14.1 for C and rust-lld
on macOS. Only the Docker job determines compliance with the limit.

| Release settings | Linux x86-64 musl cross-build | macOS arm64 |
|---|---:|---:|
| Original | 15,555,808 | 12,095,952 |
| Server at `s` (rejected) | 14,607,904 | 11,253,504 |
| Logging, HTTP and TLS | 15,465,696 | 11,981,360 |

On macOS, median time to a 401 on `/api/` was 8.82 ms originally and
13.33 ms after tuning in separate five-run batches. Alternating build
order for 20 trials per build after two warmups gave 12.64 and 12.86 ms
(fresh config directories, 2 ms retry interval, clean SIGTERM exits).
Sequential keep-alive requests averaged 60.33 and 60.50 µs respectively
(median of six batches of 2,000 after 100 warmups, Python loopback client).
These requests do not measure outbound TLS throughput.

Criterion against `main` at `93ede51` on macOS arm64, 20 samples,
1 s warmup and 2 s measurement target, using the `ha-integrations`
`hue_register`, `mqtt` and `switchbot` benches with `--baseline main`.
Hue registration for 97 devices and 344 entities regressed 23.3% for
matching rows and 12.6% for new rows. A 30-sample repeat measured
15.24 vs 12.60 ms and 25.45 vs 22.56 ms respectively. MQTT fan,
climate and light_template_raw regressed 1.27%, 1.17% and 1.39%.
Criterion flagged no other regressions. This comparison includes the
reauthentication changes and does not isolate individual compiler flags.

The tradeoff for saving 90,112 bytes in the musl cross-build is about
3 ms at Hue setup and under 1.4% on the affected MQTT workloads.
Building all integrations at `z` instead slowed MQTT sensor reports by
28%. The narrower settings leave integration and registry code at `s`.

### Samsung washer plugin, 2026-12-28

macOS, CPython 3.14.4, initialized without a device. Sampled each process
with `ps -o rss,time,%cpu,state` after 15 s and again after 60 s idle.
Stdio RSS went from 27,280 to 14,720 KiB, Unix socket from 20,304 to
14,752 KiB. CPU time stayed at 0.08 s and 0.07 s respectively (0.0%
at both samples). Installed runtime packages took 15,780 KiB by du -sk.
A separate 10 s sample using macOS proc_pid_rusage v2 recorded zero
package idle and interrupt wakeups for each initialized process.
These samples exclude a DTLS session, Docker layers and hars. Connected
wakeups and the Linux perf.sh row remain unmeasured.

### Packed relocations, 2026-12-28

The image's binary is a static PIE, so it carries an entry for every pointer
in its data. `-z pack-relative-relocs` stores those as RELR bitmaps instead
of 24 bytes each; musl's start-up code has applied them since 1.2.4 (Rust's
musl target ships 1.2.5).

Cross-compiled x86-64 musl release of one source tree (`main` at `29482249`
with the ESPHome actions change), linked with rust-lld, in bytes:

| link | binary | relocations |
|---|---:|---:|
| as before | 15,610,344 | 709,872 (`.rela.dyn`) |
| `-z pack-relative-relocs` (kept, x86-64 image) | 14,909,928 | 8,320 (`.relr.dyn`) |

The image links with GNU ld, and CI's `docker` job runs that binary: its
smoke test and resource row are the check that it starts. That binary went
from 14.95 to 14.28 MiB. `-C
force-unwind-tables=no` was tried too and saved nothing.

### ESPHome actions and device calls, 2026-12-28

The actions a node defines, and the actions, events and states it asks for
(#94). Without an `esphome` entry nothing new runs. A node that follows states
has one event feed, woken only by changes of those states and capped at 4096
waiting changes.

Cross-compiled x86-64 musl release, without packed relocations: 15,591,016
bytes on `29482249`, 15,610,344 with this change (+19,328).

`PERF_GATE=1 scripts/perf.sh` in `rust:1` on OrbStack (arm64, no network),
measured on 2026-12-25 on an earlier version of this change, which also kept
sleeping nodes available. "Connected" is one entry on a loopback node with ten
sensors, which with the change also has five actions and follows five states.
Every run was within budget.

| binary | entry | start→/api/ | idle RSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| base | none | 10 ms | 9.2 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 30s quiet |
| with actions | none | 10 ms | 10.8 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 30s quiet |
| base | connected | 7–9 ms | 8.6, 10.2 MiB | 0.000 % | 0.18 | 12 | 25s warm-up, 60s quiet |
| with actions | connected | 7 ms | 11.2, 6.7 MiB | 0.000 % | 0.17–0.18 | 12 | 25s warm-up, 60s quiet |

Idle RSS moves by several MiB between runs of one binary in that small VM, so
these runs show no RSS difference either way.

### Shelly Gen1 relay import, 2026-12-28

Ubuntu 24.04 aarch64 in a three-vCPU Linux VM, rustc 1.101.0,
`cargo build --release --locked`. Both the `da9f3ffb` baseline and the rebuilt
Gen1 relay binary measured 13,726,256 bytes on disk.
No new dependency. Online Gen1 entries share one UDP socket, receive task
and 64 KiB datagram buffer. Dropping the last subscription stops the task.

`PERF_CONFIG` contained one synthetic Shelly 1PM entry. A separate loopback
mock served the HTTP and CoIoT data in `shelly/vectors/gen1.json`, replying
to one status request and pushing the same report every 15 seconds. The
`scripts/perf.sh` run checked that `switch.test_relay` was on after warm-up.
No further requests arrived during the measurement. `PERF_GATE=1` passed.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 13.09 MiB | 16 ms | 12.8 MiB | 11.2 MiB | 0.000 % | 0.07 | 5 | 15s warm-up, 60s quiet |

### Shelly Gen1 manual setup, 2026-12-28

Same Linux VM, toolchain and connected 1PM mock as above. The release
binary grew from 13,726,256 bytes at `6abce350` to 13,791,792 (+65,536).
Manual setup borrows the shared CoIoT listener for validation. It adds no
background discovery or timer. Both authenticated and open setup were
also tested through the config flow API in separate temporary configs.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 13.15 MiB | 25 ms | 12.9 MiB | 11.3 MiB | 0.017 % | 0.07 | 5 | 15s warm-up, 60s quiet |

### Optional TP-Link Kasa and Tapo devices, 2026-12-28

Ubuntu 24.04 aarch64, three vCPUs, Rust 1.101.0. With
`cargo build --release --locked -p ha-server --features tplink`, the P110M
build at `57feb2fb` measured 17,003,256 bytes and the expanded build
17,266,040 (+262,784). The feature remains opt-in. The default build
passed the fresh-install gate.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, fresh | 13.15 MiB | 7 ms | 12.9 MiB | 11.3 MiB | 0.000 % | 0.00 | 5 | 15s warm-up, 60s quiet |
| tplink, fresh before pagination bounds | 16.47 MiB | 8 ms | 13.8 MiB | 12.1 MiB | 0.000 % | 0.00 | 5 | 15s warm-up, 60s quiet |
| tplink, two connected plugs | 16.47 MiB | 15 ms | 14.9 MiB | 13.4 MiB | 0.017 % | 2.02 | 5 | 15s warm-up, 60s quiet |

For the connected run, `PERF_CONFIG` held the entries from `plug.json`
and `tapo_plug.json`, with ports from the loopback `tplink-device.py`
stand-in. Both switches reported on after warm-up. The optional binary
exceeds the 15 MiB default limit both before and after this change.
With both devices polling every five seconds as in HA, the connected
run also exceeded the fresh-install limit of one wakeup per second.
The same two plugs switched off through the service API, reported off
across a server restart and switched back on.

### Every Tuya category, 2026-12-28

HA's 902 entity descriptions are one 35 KB text in the binary, read only while
a Tuya entry is set up. After set-up a running device keeps its last values and
what its entities read; its specifications are dropped. Still one task and one
MQTT connection for an entry, and no polling. A push wakes only its device's
entities.

Cross-compiled x86-64 musl release with packed relocations: 15,028,584 bytes on
`57feb2fb`, 15,174,312 with this change (+145,728).

macOS aarch64 release build, 25 s after start and again after 60 s idle, with
`tuya.py --serve` and the 61 devices of `devices.json` (253 enabled entities).
`ps` counts CPU in hundredths of a second. This isn't the `scripts/perf.sh`
gate, which CI runs.

| entry | RSS | CPU used in the 60 s |
|---|---|---|
| none | 5.8, then 4.9 MiB | 0.00 s |
| Tuya, 61 devices | 7.0, then 6.5 MiB | 0.00 s |

### Optional TP-Link SMART AES, 2026-12-28

On the same Linux aarch64 guest and release profile as the Kasa run,
adding SMART AES took the optional binary from 17,266,040 bytes at
`43e14298` to 17,528,184 (+262,144). The default feature set is unchanged.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| tplink, XOR and AES plugs | 16.72 MiB | 15 ms | 15.1 MiB | 13.6 MiB | 0.033 % | 1.97 | 5 | 15s warm-up, 60s quiet |

The same loopback plugs used XOR and AES login v2 this time. The
Python stand-in used cryptography to wrap the session key and checked
the login against `crypto.json`. Both switches reported on after warm-up
and passed the off, restart and on service check. The optional build
remains over 15 MiB and the two polling devices exceeded the fresh-install
limit of one wakeup per second.

### Optional TP-Link KS240 fan, 2026-12-28

On the Linux aarch64 guest, the release binary with `--features tplink`
measured 17,724,792 bytes both at `b44867ea` and with fan support. The
fan uses the switch's existing five-second refresh.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| tplink, KS240 | 16.90 MiB | 21 ms | 14.8 MiB | 13.3 MiB | 0.050 % | 1.13 | 5 | 15s warm-up, 60s quiet |

The optional binary and connected run exceeded the default fresh-install
limits of 15 MiB and one wakeup per second. A loopback KLAP stand-in
served the replies in `ks240.json`. Both entities reported on after
warm-up. Through the API the fan went from 50% to off, stayed off across
a restart and reported 75% after a 51% request. The light stayed on.

### Sonos queue services, 2026-12-28

The default Linux aarch64 release binary measured 13,988,592 bytes both at
`26982aaa` and with queue services. An imported v1 entry ran the installed
0.2.0 plugin with two mock rooms. After 15 seconds the REST API returned
all 130 tracks across three pages. We allowed another 15 seconds for the
request worker to exit before measuring 60 quiet seconds.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Sonos | 13.34 MiB | 10 ms | 13.5 MiB | 11.9 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

The host passed the resource gate. Its figures exclude the Python child,
which used 25,164 KiB RSS after the request with a mocked SoCo library.
This run does not measure the real library or physical speaker traffic.

### Optional HomeKit Device, 2026-12-28

Cross-compiled x86-64 musl release with packed relocations on `eed10e3f`
plus this change: 15,182,632 bytes with the default features and 15,431,016
with `--features homekit` (+248,384), both under the 15 MiB limit.

An entry is one task and one connection. The accessory is asked once a minute,
as Home Assistant does, and pushes the rest.

macOS aarch64 release build with `--features homekit`, 25 s after start and
again after 60 s idle, with `homekit-accessory.py` (a bridge of 4 accessories,
9 entities). `ps` counts CPU in hundredths of a second. This isn't the
`scripts/perf.sh` gate, which CI runs on the default build.

| entry | RSS | CPU used in the 60 s |
|---|---|---|
| none | 10.3, then 10.3 MiB | 0.00 s |
| HomeKit, 4 accessories | 11.2, then 11.2 MiB | 0.00 s |

With climate, cover, lock, fan, humidifier, number, select, event and media
player entities (2026-12-29, on `039b2d2e`), the same x86-64 build is
15,204,200 bytes with the default features and 15,603,496 with `homekit`
(+399,296). The same macOS measurement, with the stand-in's bridge of 7
accessories: 10.3 MiB without an entry, 12.1 MiB with it (11.8 before its
first service call), and 0.00 s of CPU in 60 s.

With pairing and the mDNS listener that an entry has
(2026-12-29, on `37e2adcb`), the same x86-64 build is 15,228,328 bytes with
the default features and 15,721,448 with `homekit` (+493,120): 7,192 bytes
under the limit. The same macOS measurement, with debug assertions so that the
listener asks a loopback port instead of the network: 10.8 MiB without an
entry, 13.0 MiB with it, and 0.00 s of CPU in 60 s. On a real network each
mDNS packet wakes the listener, as Google Cast's does.

With an accessory's parts that come and go (2026-12-29, on `e6f5b658`), the
same x86-64 build is 15,229,352 bytes with the default features and 15,737,896
with `homekit` (+508,544). That is 9,256 bytes over 15 MiB. The limit is for
the default image, which doesn't have `homekit`. There is no new task: a
change is heard by the listener an entry already has. A timer runs only after
a refresh failed, once a minute until one succeeds.

### Android TV Remote, 2026-12-29

The Linux aarch64 default release measured 13,988,592 bytes in the
previous Sonos queue run and again with domain-scoped plugin IDs and PEM
import. The installed Android TV Remote plugin loaded a v1 entry using a
stand-in client. After 15 seconds we checked both entity states via REST,
then allowed another 15 seconds before measuring 60 quiet seconds.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Android TV Remote | 13.34 MiB | 13 ms | 13.0 MiB | 11.4 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

The host passed the resource gate. The separate Python child used
24,316 KiB RSS after the requests. This excludes the actual library,
TLS connection and TV traffic.

### Apple TV, 2026-12-29

The Linux aarch64 default release measured 13,988,592 bytes before and
after adding the optional entry ID to plugin setup. An installed Apple TV
plugin received a v1 entry and mock playback updates. After 15 seconds we
verified the volume and remote state via REST and waited 15 more seconds
before the quiet interval.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Apple TV | 13.34 MiB | 17 ms | 13.0 MiB | 11.4 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

The host passed the resource gate. The Python child used another 24,796 KiB
RSS with a mock client. This excludes real pyatv and device traffic.

### LG webOS TV, 2026-12-29

The optional plugin runs separately from the unchanged Linux aarch64
default release (13,988,592 bytes). With a v1 entry and mock WebSocket
client, we checked the player's volume via REST after 15 seconds and
allowed another 15 seconds before measuring.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, LG webOS | 13.34 MiB | 15 ms | 12.7 MiB | 11.1 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

The host passed the resource gate. The Python child used another 23,716 KiB
RSS. This excludes aiowebostv itself, real traffic and disconnected retries.

### Samsung TV, 2026-12-29

We installed the optional plugin on the same Linux aarch64 release host
used for the LG run (13,988,592 bytes, before the HomeKit merge). This
measures plugin overhead with that host, not a rebuild of main. A v2 entry
connected to a mock transport. We verified the player via REST after 15
seconds and waited another 15 seconds before the quiet interval.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Samsung TV | 13.34 MiB | 28 ms | 12.6 MiB | 11.0 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

The host passed the gate. The Python child used another 20,652 KiB RSS
without the actual aiohttp library, heartbeat traffic or reconnects.

After adding standby detection we repeated the run with the mock TV
reporting `PowerState`. The child recorded six voluntary context switches
in 59.9 seconds (6 to 12 in Linux procfs), consistent with one check
every ten seconds. It used 20,760 KiB RSS. Real HTTP traffic is excluded.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Samsung TV with power checks | 13.34 MiB | 27 ms | 12.6 MiB | 11.0 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

### DLNA Digital Media Renderer, 2026-12-29

We installed the plugin on the same Linux aarch64 default release host as
the Samsung run (13,988,592 bytes, before the HomeKit merge). A v1 entry
used a mock renderer with a constant track and volume. We checked the
player via REST after 15 seconds, then allowed another 15 seconds before
the quiet interval.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, DLNA before suppressing duplicate states | 13.34 MiB | 15 ms | 12.6 MiB | 11.0 MiB | 0.000 % | 0.10 | 5 | 30s warm-up, 60s quiet |
| default, DLNA after suppressing duplicate states | 13.34 MiB | 16 ms | 12.8 MiB | 11.2 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

The host passed both runs. The separate Python child still refreshes the
profile every ten seconds and used 23,336 KiB RSS in the second run.
This excludes the actual UPnP library, event listener and network traffic.

After adding host support for preserving imported device links and repairing
description URLs, we rebuilt the default release on the Samsung merge
(`327ee74c`) with the DLNA changes. The same mock setup passed the gate.
The binary measured 13,988,592 bytes and the mock child used 23,368 KiB RSS.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, DLNA with import repairs | 13.34 MiB | 18 ms | 13.2 MiB | 11.6 MiB | 0.000 % | 0.00 | 5 | 30s warm-up, 60s quiet |

### Persistent notifications, 2026-12-29

The x86-64 musl build with the default features (relocations packed, as the
image's) went from 15,229,352 to 15,263,336 bytes: 33,984 more, under the
15,728,640 limit. There is no new task or timer: a notification is stored and
sent to open panels when an action makes it.

### Optional HomeKit Bridge, 2026-12-29

The x86-64 musl build (relocations packed, as the image's) on `9b20b826`
plus this change is 15,262,824 bytes with the default features (512 fewer)
and 16,133,096 with `--features homekit`: 404,456 over the 15,728,640 limit,
which is for the default image and doesn't cover this feature.
Covers, fans, air purifiers, humidifiers and alarms add 30,528 to that
(16,163,624) and nothing to the default build.
Thermostats, water heaters, media players, remotes and doorbells add another
41,408 (16,205,032).
Adding a bridge in Settings, its options, texts and QR code add 66,624
(16,271,656), and nothing to the default build. The QR code is kept, about
5 KB, only while a bridge isn't paired.

Its three actions add 50,688 bytes to that build (16,381,224 to 16,431,912,
both with #198), and nothing to the default one (15,369,064). They have no
task or timer until one is called.

macOS aarch64 release build with debug assertions, so that the bridge keeps
to 127.0.0.1. The stand-in accessory's entry is there in both runs; the
bridge serves five of its entities to one paired controller that stays
connected. The first run was idle for 60 s, the second for 5 s. An earlier run
with a browser opened first also used 0.00 s of CPU in 60 s.

| entries | RSS | CPU used while idle |
|---|---|---|
| HomeKit Device | 12.5 MiB | 0.00 s |
| HomeKit Device and Bridge | 14.2 MiB | 0.00 s |

A bridge has a TCP listener, an mDNS socket and a task for each connection.
On a real network each mDNS packet wakes it, as with Google Cast. It has no
timer while nothing is due.

### Z-Wave JS Server with a Binary Switch

The macOS arm64 release went from 12,295,888 bytes on `bfdb76f8` to
12,378,592 bytes (+82,704), including the English translations and manifest.
The default Linux arm64 musl release was cross-compiled with Zig 0.14.1
for C and rust-lld for linking. It ran in OrbStack with networking disabled
except for loopback. A synthetic server negotiated schema 48, sent one
paired plug and answered the WebSocket heartbeat. The client sends a ping
after 55 seconds without an incoming frame.

`PERF_GATE=1` with a saved server URL in `PERF_CONFIG` passed.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 12.85 MiB | 30 ms | 8.8 MiB | 8.8 MiB | 0.000 % | 0.07 | 12 | 15s warm-up, 60s quiet |

### SmartThings plugin, 2026-12-29

The Linux aarch64 musl release built on `a1baba31` with the SmartThings
shutdown changes measured 13,477,216 bytes. With the plugin installed and
a v3 entry using the offline test backend's mock SSE session,
`PERF_GATE=1 scripts/perf.sh` in `rust:1` passed every budget gate.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, SmartThings | 12.85 MiB | 42 ms | 9.6 MiB | 9.6 MiB | 0.000 % | 0.00 | 12 | 30s warm-up, 60s quiet |

The separate Python child used 34,416 KiB RSS including the test harness
and excluding live TLS and cloud traffic.

### Home Connect monitoring, 2026-12-30

The aarch64 musl host measured 13,477,408 bytes, up 192 bytes from
`124b3b46`. The plugin shares the longer SmartThings shutdown deadline for
OAuth refresh. In a network-isolated Linux container, an imported washer
received a status event through aiohomeconnect 0.36.0 with an in-memory
HTTP transport. The REST API confirmed the new state before measurement.
`PERF_GATE=1 scripts/perf.sh` passed.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Home Connect | 12.85 MiB | 67 ms | 9.6 MiB | 9.6 MiB | 0.000 % | 0.00 | 12 | 30s warm-up, 60s quiet |

The separate Python child used 34,824 KiB RSS including the mock transport
and excluding live TLS traffic.

### Octopus Energy UK, 2026-12-30

The default aarch64 Linux musl release grew from 13,593,920 bytes on
`c7f03b46` to 13,641,216 bytes (+47,296). Both builds used Zig 0.14.1
for C and rust-lld. For the run only, the fixed API URL in a copy of
the binary was replaced with an equal-length loopback URL. A synthetic
account with one import meter served 144 readings, rates and Home Mini
telemetry in a network-isolated container. The mock received a second
telemetry request during the quiet window. The figures exclude the
mock server and external TLS. `PERF_GATE=1 scripts/perf.sh` passed.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 13.01 MiB | 11 ms | 8.2 MiB | 8.2 MiB | 0.000 % | 0.07 | 12 | 15s warm-up, 60s quiet |

### Home Connect sensors, 2026-12-30

The aarch64 musl release on base `837f7c20` measured 13,609,376 bytes.
In a network-isolated Linux container limited to two CPUs, aiohomeconnect
0.36.0 read a simulated washer through an in-memory HTTP transport.
The host REST API reported a running program at 37% and omitted disabled
alerts. The separate Python process used 35,376 KiB RSS including the
transport. The host passed `PERF_GATE=1 scripts/perf.sh`.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Home Connect sensors | 12.98 MiB | 9 ms | 10.6 MiB | 10.5 MiB | 0.000 % | 0.00 | 4 | 30s warm-up, 60s quiet |

### Home Connect command buttons, 2026-12-30

The aarch64 musl host at `e3e2a543` measured 13,732,000 bytes. This change
runs entirely in the optional plugin. A network-isolated Linux container
with two CPUs ran a simulated washer through aiohomeconnect 0.36.0 and a
mock HTTP transport. REST calls to `button.press` delivered Pause and Stop
once each. The idle run used the same fixture with the stream open and
the Python process at 35,592 KiB RSS. The host passed `PERF_GATE=1 scripts/perf.sh`.

| build and config | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| default, Home Connect buttons | 13.10 MiB | 8 ms | 11.0 MiB | 10.9 MiB | 0.000 % | 0.00 | 4 | 30s warm-up, 60s quiet |

### Bluetooth proxy and BTHome, 2026-12-30

Adds the `bluetooth` advertisement manager, ESPHome Bluetooth proxy support,
and the `bthome` passive BLE integration (v1/v2, plain and AES-128-CCM
encrypted). No new crates were added to `Cargo.lock` (`aes` 0.9.2, already in
the tree for `tplink`, is now linked in the default build for CCM).

The default Linux arm64 musl release (cross-compiled with Zig and `rust-lld`
with packed relative relocations) measured 13,642,528 bytes (+165,312 bytes
over `124b3b46` at 13,477,216 bytes; macOS arm64 release: 12,527,696 bytes,
+149,104 bytes over Z-Wave JS). After rebasing onto WLED (`e3e2a543`), the
CI x86-64 musl binary reached 15.05 MiB (15,779,176 B, 49 KiB over the 15 MiB
budget). Switching `[profile.release.package.ha-integrations]` from
`opt-level = "s"` to `"z"` (leaving `ha-core` and hot paths at `opt-level = 3`)
reduced the stripped x86-64 musl binary to 15,183,272 bytes (14.48 MiB,
−595,904 B) and the arm64 musl binary to 12,893,600 bytes (12.30 MiB,
−748,928 B).

Ran `PERF_GATE=1 PERF_CONFIG=... scripts/perf.sh` in OrbStack (`--network=none`)
with an active ESPHome Bluetooth proxy entry connected to `bluetooth-proxy.py`
and a BTHome sensor entry (advertising during warm-up, silenced for the 60 s
quiet window):

| build | binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|---|
| `ha-integrations` `opt-level = "s"` (`124b3b46` base) | 13.01 MiB | 36 ms | 9.7 MiB | 9.7 MiB | 0.000 % | 0.13 | 12 | 15s warm-up, 60s quiet |
| `ha-integrations` `opt-level = "z"` (`e3e2a543` base) | 12.30 MiB | 54 ms | 11.2 MiB | 11.2 MiB | 0.000 % | 0.15 | 12 | 15s warm-up, 60s quiet |

The 0.13–0.15 wakeups/s is the ESPHome proxy's 20 s TCP keepalive; no Bluetooth
timer wakes during the quiet window. When no BTHome entry is active and no
config flow is scanning, proxies stay unsubscribed and no Bluetooth task or
timer runs.

### ESPHome state reports, 2027-01-01

Criterion on macOS arm64, `cargo bench -p ha-integrations --bench esphome`,
main `22903cf1` with the bench added versus #158. One numeric sensor after
discovery, excluding transport and decoding. Point estimates in ns/report.

| Input | Main | First run | Repeat | Revision 1 | Revision 2 |
|---|---:|---:|---:|---:|---:|
| Identical | 1,118 | 148 | 68 | 66 | 69 |
| Alternating | 960 | 1,173 | 990 | 950 | 914 |

Criterion flagged a regression on alternating reports in the first two
runs. The two revisions showed no significant change and then a small
improvement. Concurrent builds varied across runs. The benchmark
uses a single device with no shared keys and no retained readings.

### Cast mDNS traffic, 2027-01-01

Criterion on macOS arm64, `cargo bench -p ha-integrations --bench mdns`,
main `22903cf1` with the benchmark added versus #161. The replay populates
32 named instances from the pinned Cast discovery packet. Each iteration
handles one packet and runs the browser's timer checks. No live traffic.

| Packet | Main | #161 |
|---|---:|---:|
| Unrelated printer query | 15.82 µs | 0.58 µs |
| One TV announcing again | 24.11 µs | 8.24 µs |

The browser checks expiry on every pass. It only looks up service data for
affected instances and prunes addresses on removals and target changes.

### Energy dashboard and long-term statistics, 2027-01-02

The first x86-64 Docker build in CI was 15.17 MiB, over the 15 MiB
budget. Building only `ha-api` at `opt-level = "s"` instead of 3 leaves
the core and recorder profiles unchanged. Local x86-64 Linux musl builds
with packed relative relocations measured 15,980,064 bytes at `4225b138`
and 15,052,000 bytes after review fixes and the profile change. The arm64
build measured 13,420,480 bytes on `32761651`, 13,592,384 with the review
fixes at level 3 and 12,881,920 with the final profile. Cross-builds used
Zig 0.14.1 for C and rust-lld.

There is a small cost per WebSocket message. A temporary Criterion harness
on Apple silicon compiled the unchanged `ws/entities.rs` at 3 and then
`"s"` with the same release settings and `--baseline main`. Serializing a
light with five attributes to JSON took 1.120 µs and 1.207 µs respectively
for a compressed snapshot, and 1.378 µs and 1.567 µs for a brightness
change. Criterion flagged both regressions. The extra time per message
is below 0.2 µs for these inputs, in exchange for keeping the full panel
and recorder within the binary budget.

In a network-isolated Linux container on macOS, the final arm64 build ran
`PERF_GATE=1 scripts/perf.sh <binary> 15 60` with `PERF_CONFIG` containing
a grid connection and synthetic consumption and cost statistics. The
dashboard was closed during the idle measurement.

| binary | start→/api/ | idle RSS | idle PSS | idle CPU | wakeups/s | threads | run |
|---|---|---|---|---|---|---|---|
| 12.29 MiB | 54 ms | 10.5 MiB | 10.4 MiB | 0.000 % | 0.00 | 12 | 15s warm-up, 60s quiet |

### HomeKit in the standard build, 2027-01-02

Before the Energy rebase, the published ARM64 build from `32761651`
was 13,464,464 bytes. The same base with the standard HomeKit features
and skipped-key check, cross-compiled for aarch64 Linux musl with rust-lld,
was 14,204,352 bytes (+739,888). This makes Apple Home available without a
separate image. See [ADR 0012](../adr/0012-binary-size.md).

Both ran in network-isolated Linux containers with fresh configs under
`PERF_GATE=1 scripts/perf.sh <binary> 15 30`. The build environments
differed. The single samples show budget compliance, not a memory improvement.

| Build | Start | Idle RSS | Idle PSS | Idle CPU | Wakeups/s |
|---|---|---|---|---|---|
| Published | 12 ms | 11.0 MiB | 11.0 MiB | 0.000 % | 0.00 |
| With HomeKit | 20 ms | 3.2 MiB | 3.1 MiB | 0.000 % | 0.00 |

### VeSync, 2027-01-02

Static x86-64 musl builds of `6e1b064` and of it with `vesync`, made with the
Dockerfile's flags in `rust:1-alpine`: 15,907,752 and 15,989,864 bytes
(+82,112). Both ran at the same time in network-isolated containers with
fresh configs under `PERF_GATE=1 scripts/perf.sh <binary> 15 30`, without a
VeSync account.

| Build | Start | Idle RSS | Idle PSS | Idle CPU | Wakeups/s |
|---|---|---|---|---|---|
| Before | 12 ms | 11.6 MiB | 11.6 MiB | 0.000 % | 0.00 |
| With VeSync | 12 ms | 11.6 MiB | 11.6 MiB | 0.000 % | 0.00 |
