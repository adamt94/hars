# 0012: Track executable size and gate runtime costs

Status: accepted (2027-01-02)

## Context

The standard x86-64 binary reached 14.99 MiB in CI. The
[HomeKit measurements](../perf/RESULTS.md#optional-homekit-bridge-2026-12-29)
show about 1 MiB of additional code. File size alone does not tell us how
many pages are resident, or how often an idle server wakes up.

## Decision

Supersede the 15 MiB cutoff mentioned in ADRs 0004 and 0011. Keep measuring
size in CI and explaining increases above 256 KiB under the
[performance rules](../PERF.md#when-numbers-get-worse). Keep the runtime gates
and release optimisations. Include HomeKit in the standard server build.

## Consequences

Users can configure Apple Home without changing images. Builds for small
devices can still omit HomeKit and set a local size limit. The frontend
continues to be served from disk.
