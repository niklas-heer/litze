# Working on Litze

Use stable Rust. Keep the library free of filesystem, network and process I/O.
Keep examples reproducible. Test changes to composition with different edit
orders and preserve the original inputs on failure.

Run `mise run check` before committing. See README.md for the individual checks.

Record lasting design choices in decisions/. Install vrdx with
`brew install niklas-heer/tap/vrdx`, then run `vrdx guide` and
`vrdx context "your question"`. Create records with
`vrdx new "Title" --body-file <file>` and run `vrdx validate`.
