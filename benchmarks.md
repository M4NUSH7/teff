# Benchmarks

**Reference only.** These runs date from 4 November 2026, on a pre-release build (0.1.0). The architecture has changed massively since, including removal of the local judge used for the headline arm. No newer live benchmark is published.

## Setup

- 12 tasks, one run per task and arm.
- Same model for every role and arm: DeepSeek v4.1 Flash on TokenRouter.
- Windows x86_64, 16 threads.
- Tokens are main-model input, output, cache reads and cache writes.

## Output compression and local judge

| Arm | Tasks passed | Main-model tokens | Token difference |
|---|---:|---:|---:|
| Default (compression and local judge on) | 11/12 | 548,886 | |
| Compression off | 11/12 | 865,271 | +57.6% |
| Local judge off | 11/12 | 668,707 | +21.8% |

## Against an external harness

| Agent | Tasks passed | Main-model tokens | Token difference |
|---|---:|---:|---:|
| External harness | 12/12 | 1,120,925 | |
| teff, local judge | 11/12 | 548,886 | 51.0% fewer |
| teff, remote judge | 10/12 | 674,636 (11 tasks) | 34.9% fewer on the same 11 |
