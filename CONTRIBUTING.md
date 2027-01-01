# Contributing

Thanks for your interest. Patchbay is early and moves fast, so please open an issue before writing anything larger than a small fix.

## Setup

Install [rustup](https://rustup.rs), then:

```sh
cargo install --locked just cargo-nextest cargo-deny cargo-machete
just vt    # the prebuilt terminal library; plain cargo can't build pb-term or pb-ui without it
just test
just lint
```

## Before you open a pull request

- One behaviour per pull request, about 400–1000 lines including tests.
- Tests come first: CI fails a change to `src/` whose tests were not committed before it.
- `just lint` passes and CI is green. `just test` runs the whole suite locally.
- Use the words in [VOCABULARY.md](VOCABULARY.md).
- Read the parts of [ARCHITECTURE.md](ARCHITECTURE.md) your change touches. To change a decision, edit its row in the same pull request.
- Don't edit generated files (`crates/pb-theme/src/generated/`, `schema/`, `docs/protocol.md`); run `just gen`.

[CLAUDE.md](CLAUDE.md) holds the full conventions, for people and agents alike.

## License

Contributions are dual licensed under Apache-2.0 and MIT, as in [README.md](README.md#license).
