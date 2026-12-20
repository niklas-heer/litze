![Litze. Three bundles of fine strands weave into a single cable.](site/litze.png)

# Litze

**See which changes work together before you merge.**

Litze is an experimental Rust library for version control. You and your coding
agents can try different combinations of edits without changing anyone’s
working files. The prototype runs in memory and needs no Git installation.

## Why did the warehouse ship the same order twice?

A customer orders one book. The warehouse packs it, but the reply never
reaches the shop. The shop can safely resend the order because the
warehouse ignores shipment IDs it’s already seen.

Two agents start from the same snapshot and edit different files.

- **Delivery** tells the shop to retry once if the reply gets lost.
- **Logging** gives every request a fresh ID so you can trace it in the logs.

Each change passes the “one box per order” test. The files merge cleanly.
**Together, the changes ship two boxes.** The shop uses the same ID for
logs and shipments, so the retry looks like a new order.

Keep the delivery change and ask the logging agent to try a separate
trace ID. With Litze you can test both versions against the same delivery
change. Neither agent has to stop working or undo an edit.

[Try the fix in your browser](https://litze.nheer.io/#demo) or run the
[warehouse example](examples/warehouse.rs) from this checkout.

```sh
cargo run --locked --example warehouse
```

```text
Retry alone              PASS  1 box for order 42
Tracing alone            PASS  1 box for order 42
Retry + tracing          FAIL  2 boxes for order 42
Retry + revised tracing  PASS  1 box for order 42
```

You choose which edits to combine and supply the test. Litze ties the
result to the exact combination it checked. You can accept the last
combination and still inspect the one that failed.

## Why “Litze”?

In German, a [*Litze*](https://www.duden.de/rechtschreibung/Litze)
(pronounced **LIT-suh**) is a flexible wire made of many fine strands.
Follow any color through the braid in the header and you can see where
it came from. Each contributor’s edits stay separate in the same way.
You choose which strands to bring together for a test.

## Use the library

1. Create a `Snapshot` from paths and bytes. Call `fork` once per contributor.
2. Write to each private workspace and call `change` to freeze its edits.
3. Call `compose` with the changes you want to try. Identical writes agree.
   If a path has competing edits, you get each contributor’s version.
4. Call `candidate.check(&[&rule])`. Inspect the result with `verdict()`.
   Calling `accept()` on that result produces the exact snapshot tested
   if at least one check ran and all passed.

Run `cargo run -- demo` to see a [second example](src/main.rs) with a file conflict.
The library uses only the Rust standard library. The caller chooses the rules.
Workspaces share memory inside one process and provide no security isolation.

## Where this could go

With ten edits there are 1,024 possible combinations. We want Litze to
find the smallest set that breaks a test. It should show which combinations
passed and which it didn’t have time to check.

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
cargo run --locked --quiet --example warehouse
```

With [mise](https://mise.jdx.dev/), run `mise install` and `mise run check`
for those same steps. Run `mise run ci` with a container engine for the
Linux Dagger job. Use `mise run score` on Linux to repeat the measurements.

[MIT license](LICENSE)
