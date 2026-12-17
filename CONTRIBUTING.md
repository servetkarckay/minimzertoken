# Contributing

Thanks for improving MinimizerToken.

## Proposing changes

- Open an issue before larger work.
- Keep one concern per pull request.
- Learned-fact and gate changes must stay deterministic and fail-open in the
  hook path.

## Development setup

```bash
cargo build --release --offline
cargo test --offline
./tests/smoke.sh
```

## Coding style

- Idiomatic Rust, no new dependencies without a stated reason.
- Lifecycle changes need tests for promotion *and* retirement.
- Never log secrets; redaction is part of every log path.
- Hook code must fail open: a hook error may never break the host.

## Commit conventions

Short imperative subject, then a body explaining why:

```text
microskills: keep quoted mode examples out of fact folding
```

## Pull requests

- Describe the motivation and the behavior change.
- Paste `cargo test` and `./tests/smoke.sh` output.

## Issues

Use the issue templates for bug reports and feature requests.
