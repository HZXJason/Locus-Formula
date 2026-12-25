# Starter tasks

Pick a task and [open an issue](https://github.com/HZXJason/Locus-Formula/issues) to coordinate with other contributors. The existing suite should stay green. Use synthetic data and [the review guide](../CONTRIBUTING.md).

| Title and difficulty | Background and scope | Acceptance and suggested test |
|---|---|---|
| Stream a CSV without pandas · easy | Some hosts read one row at a time. Add an example using `csv.DictReader` and the installed Python SDK | Feed the four example candles, preserve UTC integers and compare each close with batch output, including two initial gaps. Run with no NumPy installed |
| Display a fixed-offset timestamp · easy | Charts often label an instant in local time. Add a short Python documentation example using `datetime.timezone` | Show a date change at midnight in two offsets. Assert that converting back preserves the original millisecond value |
| Explain an equality at a crossover · easy | A tie on the previous candle can matter. Extend the function guide with a hand-worked table | Show equal, above, equal and below states, with exact expected CROSS and CROSSDOWN rows. Verify with `run` and a tiny original CSV |
| Plot gaps in a third-party host · easy | Missing averages should interrupt a plotted line. Add a dependency-free Rust example that splits finite segments | A missing intermediate value must produce two segments without turning a gap into zero. Test an all-missing input and an empty slice |
| Compare two replay reports · intermediate | Maintainers need to distinguish source changes from sample changes. Add a standard-library Python comparison example | Report source, sample and version mismatches before comparing first differences. Test additive JSON fields, a new schema and unequal sample digests |
| Demonstrate a late publication across a break · intermediate | Independent feeds can resume at different times. Extend the synthetic peer example with a session break | Show absence before publication, visibility at publication and expiration after max age. Assert the original decision remains unchanged |
| Walk through a UTC bucket by hand · easy | A reader may confuse a parent open with its close. Add a second, three-minute trace in the clock guide | Use six gapless minutes and independently derive the two confirmed values. Check the table with the CLI's minute clock and test a missing minute |
