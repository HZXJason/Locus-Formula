# Contributing to Locus Formula

[简体中文](CONTRIBUTING.zh-CN.md) · [Starter tasks](docs/starter-tasks.md) · [Build and test](AGENTS.md)

Use [issues](https://github.com/HZXJason/Locus-Formula/issues) for reproducible bugs and proposals. Pull requests are welcome. By submitting a contribution, you confirm that you have the right to offer it under the [Mozilla Public License 2.0](LICENSE). Keep third-party notices intact.

## Pick an observable change

Open a design discussion first for public API changes, new grammar, a new data source, resource policy changes or a broad rewrite. Include one use case and the smallest expected input and output. Keep a fix focused. For sensitive problems follow [SECURITY.md](SECURITY.md).

| Change | Evidence to submit |
|---|---|
| Bug | Minimal synthetic reproduction that fails before the fix and passes after it. Include revision and commands |
| Math | Exact definition, seed, missing-value behavior, independent reference, warmup and edge cases |
| Replay or clock | Ordered opening times, publish times, previews, closes and the first differing row. Run prefix, revision and reset tests |
| Pine support | Version, native or translated form, supported subset, rejection case and changes to previous behavior |
| Performance | Same workload, inputs and outputs before and after. Give build profile, versions, raw timings, median, tail and peak memory |
| Documentation or translation | Run affected snippets and check links. Preserve terminology, warnings and limits. No unrelated benchmark is required |

## Review checklist

- Follow [the conduct policy](CODE_OF_CONDUCT.md). Explain what a caller can now do and what remains unsupported.
- Add focused regression tests and run [public verification](docs/verification.md). Record skipped environments. Keep agent output machine-readable and avoid changing the meaning of deployed fields.
- Describe the origin and terms of any reused code or data. Include permission for redistribution and modification if needed. Unknown provenance, copied proprietary scripts and unresolved terms block inclusion.
- AI-assisted work must have a responsible human reviewer. Disclose substantial generated parts and explain the implementation, tests and failure modes. Unexplained generated patches are unsuitable for review.
- Review the final diff, including untracked files and dependency changes. Never include credentials, personal paths, customer data or local build products. A maintainer reviews correctness and licensing separately.
