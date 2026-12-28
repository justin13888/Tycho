# Tycho data format, version 1

Tycho writes a copy of this file into the data directory, so a backup explains
itself.

## Rules for every `.tsv` file

- UTF-8 text. One record per line, ending in a newline. Fields are separated by
  one tab. Lines starting with `#` are comments; the first one names the columns.
- Files only ever grow. A record is never edited or removed.
- A record is appended with a single write and then flushed to disk. If the last
  line has no newline, the write was interrupted: ignore that line. At startup
  Tycho moves it to `recovered.log` and collects the data again.
- In text fields, tab, newline, carriage return and backslash are written as
  `\t`, `\n`, `\r` and `\\`. `-` in a numeric field means "not available".
- Times are UTC, like `2026-12-28T09:00:04Z`.
- **Run date** is the day a collection belongs to. It changes at 09:00 UTC, not
  midnight: a collection at 08:59 UTC on the 28th has run date the 27th. There
  is at most one star and one metrics record per repository and run date.

Copying the directory at any moment, including during a collection, gives a
valid backup.

## Files

### `tracked.tsv`: what to collect

`time  action  pattern  github_id`

`action` is `add`, `remove` or `resolve`. The last `add` or `remove` for a
pattern wins. Patterns are `owner/name`, or `owner/*` for all public repositories
of that owner that are not forks. `resolve` records the numeric GitHub ID a name
belonged to when first seen, so a rename, or someone else taking the old name,
cannot mix two repositories. `github_id` is `-` for the other actions.

### `runs.tsv`: what happened

`time  run_date  kind  github_id  detail`

`kind` is `run` (one summary per collection, `github_id` is `-`) or `fail` (one
per problem).

### `repos/<github id>/stars.tsv`: star history

`run_date  time  total  changes`

GitHub reports, for each day, how many stars given on that day still exist.
When someone removes a star, the count for the day *they gave it* drops. This
file stores the full series once and then only differences:

    2026-12-28  2026-12-28T09:00:04Z  106474  20160814:3  20170118:819,649,283
    2026-12-29  2026-12-29T09:00:03Z  106490  20250114:-1 20261228:22,1

- `changes` holds zero or more items separated by single spaces. An item is a
  start day (`YYYYMMDD`), a colon, and differences for that day and the days
  directly after it, separated by commas.
- The first record is the difference from nothing, so it is the full history.
- Adding up all records to a given run date rebuilds exactly what GitHub
  reported on it.
- `total` is the sum of the rebuilt series. It is redundant on purpose: Tycho
  checks it on every read.
- A negative difference is a removed star. In the example, someone who gave a
  star on 2025-01-14 removed it between the two runs. GitHub also removes stars
  of deleted or suspended accounts, which looks the same.
- A record with no changes means that nothing changed. A missing run date means
  that nothing was collected.

GitHub decides where days begin. In practice they follow US Pacific time.

### `repos/<github id>/metrics.tsv`: daily totals

`run_date  time  stars  forks  watchers  issues_open  issues_closed  prs_open
prs_closed  prs_merged  commits  contributors  releases  size_kb  pushed_at`

`prs_closed` counts pull requests closed without merging. `commits` counts the
default branch. New columns may be added at the end in later versions.

### `repos/<github id>/meta.tsv`: descriptive fields

`run_date  field  value`

Written only when a value changes. Fields: `name`, `description`, `homepage`,
`topics` (separated by spaces), `language`, `license`, `created`, `archived`,
`visibility`.

### `repos/<github id>/releases.tsv`: releases

`run_date  tag  published_at  downloads`

Written when a release first appears, and about weekly when its download count
changed. The last record for a tag is the newest. Covers the 100 newest releases.

### `repos/<github id>/traffic.tsv`: views and clones

`run_date  day  kind  count  uniques`

`kind` is `views` or `clones`. Only for repositories where the token has
administration access. `day` is a finished UTC day. If GitHub later changes a
number, a new record is added and the last one wins. GitHub leaves out days
without traffic, and offers only the last 14 days.

### `repos/<github id>/popular.tsv`: referrers and pages

`run_date  kind  name  count  uniques`

`kind` is `referrer` or `path`. Recorded about weekly. Numbers cover the 14 days
before the run, so consecutive records overlap: do not add them up.
