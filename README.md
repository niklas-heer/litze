![Litze. Three bundles of fine strands weave into a single cable.](site/litze.png)

# Litze

**Work in parallel. Test what lands together.**

Litze is an experiment in version control for people and coding agents. Give each
contributor a private view of the same files. Combine their edits temporarily
and run a check before anyone has to give up their version.

Take a client with a six-second deadline. One agent adds a third attempt.
Another increases the timeout to three seconds. Each change passes on its own.
The files merge cleanly. The client can now wait nine seconds.

Litze starts with that problem. The first prototype runs in memory and needs
no Git installation.

## Try it

[Combine the two edits in your browser](https://litze.nheer.io/#demo) or run the
Rust demo from this checkout with stable Rust and Cargo.

```sh
cargo run --locked -- demo
```

The demo rejects the nine-second combination. Then a third agent deletes
the file that sets the timeout. Litze reports both sides of that conflict
and leaves the original files alone.

## Use the library

1. Create a `Snapshot` from paths and bytes. Call `fork` once per contributor.
2. Write to each private workspace and call `change` to freeze its edits.
3. Call `compose` with the changes you want to try. Identical writes agree.
   If a path has competing edits, you get each contributor’s version.
4. Call `candidate.check(&[&rule])`. Inspect the result with `verdict()`.
   Calling `accept()` on that result produces the exact snapshot tested
   if at least one check ran and all passed.

See the [executable example](src/lib.rs) and [deadline rule](src/main.rs).
The library uses only the Rust standard library. The caller chooses the rules.
Workspaces share memory inside one process and provide no security isolation.

## Where this could go

Imagine asking three agents to work on one service. If their changes fail
together, you want to know which pair broke it and which work can still ship.
Today you can try each combination yourself. Automating that search is next.

[Read the design proposal](docs/vision.md) for shared components, on-demand
files and running the same checks locally or on a remote worker.

The [scorecard](docs/scorecard.md) records the gaps and the
[measurements](docs/performance.md) cover clean composition and memory use.
Litze compares whole files by path. It has no persistent history, mounted
filesystem, remote sync, policy language or distributed test runner yet.

## Development

```sh
cargo fmt --all -- --check
cargo check --locked --all-targets --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo run --locked --quiet -- demo
```

With [mise](https://mise.jdx.dev/), run `mise install` and `mise run check`
for those same steps. Run `mise run ci` with a container engine for the
Linux Dagger job. Use `mise run score` on Linux to repeat the measurements.

[MIT license](LICENSE)
