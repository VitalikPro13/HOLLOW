# Review records

Our reviews (see [How we review](../../../../SECURITY.md#how-we-review)) sometimes find a security flaw in code that no release has carried yet. It is fixed before the release and gets a line in that release's review record, under an id such as `R-0.15.1-03`, which names the release it would have shipped in and then counts up.

These are not advisories. No released version had these flaws, so nobody was exposed and nobody needs to update for them. Advisories cover flaws in a version someone could install. They have HOL-SEC numbers and are listed in the [Internal Security Review](../INTERNAL_SECURITY_REVIEW.pdf), and [SECURITY.md](../../../../SECURITY.md) explains how the two lists differ.

| Release | Released | Caught before release |
|---------|----------|-----------------------|
| [0.17.0](0.17.0.md) | not yet | 0 |
| [0.16.0](0.16.0.md) | January 1, 2027 | 4 |
| [0.15.3](0.15.3.md) | December 25, 2026 | 5 |
| [0.15.2](0.15.2.md) | December 17, 2026 | 1 |
| [0.15.1](0.15.1.md) | December 13, 2026 | 0 |
| [0.15.0](0.15.0.md) | December 10, 2026 | 2 |
| [0.12.1](0.12.1.md) | October 16, 2026 | 5 |
| [0.12.0](0.12.0.md) | October 5, 2026 | 19 |

Before December 2026 a catch was recorded only when it was given a HOL-SEC number, which is why 0.12.2 to 0.14.4 have no record. Those 26 catches keep their numbers, because commits and finding files name them, and each row links its finding file. From 0.15.1 on, every release has a record.

## Adding a row

The id comes from `bash scripts/hol_sec.sh review <session> <version> "<title>"`, which refuses a version that is already released. A flaw in a released version is an advisory and takes a number with `take <session> --in <version>`. The row names what the review caught in one line, the severity it would have had as an advisory, the review that found it, and in Details the fix commit and the test that now keeps it out. A catch needs no finding file. When the release ships, its record's first line gets the release date and tag, and the table above gets its count.
