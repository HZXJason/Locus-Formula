# Security and resource limits

Use [GitHub private vulnerability reporting](https://github.com/HZXJason/Locus-Formula/security/advisories/new) to contact the maintainers. Include the revision, environment, smallest synthetic input and impact. Avoid public issue templates for sensitive material.

## Boundaries

The formula language evaluates data and produces numbers, drawings and in-memory events. It has no operation for arbitrary file access, sockets, subprocesses, dynamic loading, reading credentials or placing orders. A host can introduce those capabilities. Keep feed lookup, library selection, persistence and alert delivery outside the evaluator. Never treat a script string, link, label, diagnostic or JSON field as trusted HTML, code, a URL to fetch or a command.

The CLI opens explicit input paths, can create an explicitly requested new output and reads the current executable to identify a build. It bounds reads and checks regular files. Unix checks include final-component no-follow and device/inode checks. The Hub path adds membership, link and mode checks. Parent path substitution, writes during a read, unusual filesystems and platform-dependent link semantics still need host controls. Use an immutable snapshot in a trusted directory. Avoid user-supplied executables and shared writable path components.

## Admission settings

| Layer | Defaults or ceilings |
|---|---|
| Front end | 256 KiB UTF-8 source, 4,096 statements, 48 expression levels, 16 block levels, 131,072 formula operations, 256 inputs, 255 declared output columns |
| Iteration and history | Up to 4,096 static expansions or explicit loop limit, depending on construct. Window period up to 2,000, AVEDEV up to 500, history lag up to 10,000 |
| Runtime loops | 1,000,000 ordinary steps. An explicit [last-bar allowance](docs/language.md#last-bar-loops) can raise the total to 32,000,000 for eligible loops. A live revision can incur that cost again |
| Collections and drawings | Up to 262,144 retained identities within the memory budget, list capacity 100,000, matrix 1,024 cells, 32 object pools, 500 per ordinary object kind, 100 polylines, 9 tables. Per-plan budgets can reject smaller combinations |
| Dependencies | Up to 16 libraries per pinned closure, 16 inputs for the multi-series adapter, 64 event feeds. Resolve against an explicit host allowlist |
| Memory | 240 MiB of accounted reservations shared across instances in a linked engine image. Host arrays, parser allocations, copies, response buffers and process overhead can exceed this amount |
| Numeric adapter | 1,000,000 candles per history, 8,000,000 output cells, 131,072 optimized root instructions per step, 500,000,000 root credits per replay or between resets. Each live attempt after validation charges work even when stale |
| CLI | 32 MiB OHLCV input, 100,000 bars, 32 KiB parameter JSON. Local Hub formula source has a separate 32 KiB ceiling and [stricter policy](docs/hub.md) |
| Replay experiment | At most 4,096 bars, 1,000,000 output cells per matrix and 100,000,000 estimated root credits. The latter two limits also apply to CLI `run` |
| Playground | Dedicated worker, cancellation and a five-second timer with restart. Browser scheduling can delay termination |

Read `capabilities` and the [source](src/verification.rs) for the exact build. Admission estimates omit work such as compilation, nested clocks, loop body multiplicity, collection operations and serialization. The count of loop expansions cannot bound total run time. Low-level host APIs can bypass numeric-adapter ceilings. The worker and these checks do not provide a security sandbox.

## Handling submissions

1. Validate a bounded, already unpacked read-only input snapshot. Do not run a submission's build scripts, tests, hooks or dependency installers. Choose a trusted executable by a separately verified digest.
2. Use a disposable unprivileged process or container per untrusted job. Remove network access, ambient credentials and unrelated mounts. Set externally enforced CPU, wall-clock, file, process, memory, stdout and stderr limits before compilation. Limit concurrent jobs and total queue size.
3. Select a declared clock and allowlisted synthetic data. Reject unresolved dependencies. Disable external side effects. Treat linked source as part of the untrusted payload.
4. Require one complete JSON report, the expected schema, sample, policy, identity and status. Never promote an incomplete, killed or inconclusive run. A digest identifies bytes. It does not establish authorship or approval.
5. Discard the process on timeout or fault. Rebuild live state from known data. Do not reuse arbitrary serialized runtime memory across revisions.

[Host tests](tests/host.rs) exercise input limits, cancellation, recovery and concurrent state isolation. [CLI tests](tests/cli.rs) and [Hub tests](tests/hub.rs) exercise input handling and replay. Browser tests cover cancellation and timeout recovery. Hard RSS enforcement, hostile multi-tenant deployment and OS-specific sandbox strength require independent validation in the deployment environment.

Two locked calendar dependencies have informational maintenance advisories, [chrono](https://rustsec.org/advisories/RUSTSEC-2026-0543.html) and [chrono-tz](https://rustsec.org/advisories/RUSTSEC-2026-0555.html). Maintainers track both advisories, review timezone database changes and assess replacement options before each release. Test session, DST and holiday behavior on any replacement.
