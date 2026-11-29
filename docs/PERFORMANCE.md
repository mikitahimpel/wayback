# Core performance measurements

This report covers the core indexer and SQLite FTS search path for issue #8/#13. The sections below through "Earlier schema 2 macOS measurement" use **synthetic transcripts only**; no private native history, database, or user worktree is read or modified there. The "Real-corpus measurement" section at the end of this file is the first evidence run against an actual private Claude/Codex history (#13, #12); it reads real history and writes only a private, disposable, temporary database, never the shared installed index.

## Reproduce

From the repository root, run:

```sh
./scripts/setup
cargo build --release --example benchmark -p agent-history-core
/usr/bin/time -l ./target/release/examples/benchmark
```

The example creates 100 Claude and 100 Codex JSONL files, with 100 user/assistant turns per file, under a temporary directory. Each run removes that directory at process exit. It asserts 200 discovered files and sessions, nonzero chunks, complete append accounting, and successful search results before printing measurements. The 200 search calls use ten varied terms and run after indexing, so these are warm in-process FTS timings.

## Current conversation-only schema 3 measurement

The same synthetic corpus now produces 40,000 initial speaker-separated chunks (40,001 after append). A fresh Apple Silicon release run measured initial indexing at 1,487.216 ms, the 449-byte append at 55.460 ms, warm search p50/p95 at 26.191/26.828 ms, and maximum RSS at 12,140,544 bytes. SQLite plus WAL/SHM occupied 31,289,296 bytes (1.794 times raw input). This corpus contains user/assistant prose and no large tool outputs, so it measures the cost of role separation rather than storage savings from excluding tools. Native-history performance remains unmeasured for this build.

## Earlier schema 2 macOS measurement

Environment: macOS, `aarch64` (Apple Silicon). Command: `/usr/bin/time -l ./target/release/examples/benchmark`. The benchmark output was:

```text
machine_os=macos machine_arch=aarch64
dataset_files=200 files_per_agent=100 turns_per_file=100 raw_jsonl_bytes=17442249 raw_jsonl_mib=16.63
discovery_ms=0.884 initial_index_ms=839.899 records=40101 chunks=20001 sessions=200
incremental_append_bytes=449 incremental_bytes_read=449 incremental_index_ms=59.716
search_queries=200 warm_p50_us=16145 warm_p95_us=17241
sqlite_db_wal_shm_bytes=22500416 sqlite_to_raw_ratio=1.290
process_exits_after_measurement=true
```

`/usr/bin/time -l` reported `12,353,536` bytes maximum resident set size (about 11.8 MiB). Its enclosing process took 4.71 seconds wall time, including the benchmark's synthetic file creation and SQLite work. The benchmark's initial indexing and append timings are measured internally with a monotonic clock and exclude compilation.

The warm search p50 (16.145 ms) is below the RFC target of 30 ms, and p95 (17.241 ms) is below 100 ms. The 449-byte append read exactly 449 bytes and indexed in 59.716 ms, below the 100 ms normal incremental target. Discovery of 200 files took 0.884 ms in this run.

The SQLite database plus WAL and SHM sidecars occupied 22,500,416 bytes, or 1.290 times the 17,442,249-byte JSONL input. This synthetic corpus has repeated prose and a relatively high FTS5 overhead; the RFC describes storage below raw history as an aim rather than an invariant. FTS configuration, vocabulary, chunk size, and corpus composition can materially change this ratio.

The process exited after the measurements (`process_exits_after_measurement=true`). This demonstrates that this benchmark leaves no running process; it does not measure a live UI or prove idle behavior of a future daemon, which is outside the current core path.

These numbers are a reproducible baseline on one machine and one synthetic workload, not representative real-history acceptance evidence. They do not cover UI activation, cold process startup, native agent resume, Herdr integration, or real Claude/Codex transcript variation.

## Real-corpus measurement (#13, #12)

The measurements above use a 200-file, 16.63 MiB synthetic corpus. That is three orders of magnitude smaller than an actual user's history, and it contains no large tool output, so it cannot support #13's non-functional acceptance criteria on its own. This section adds a real-corpus run: the same release binary, indexing an actual private Claude/Codex history in place.

### Reproduce

```sh
./scripts/setup
./scripts/measure-real-corpus --claude-config-dir "$HOME/.claude" --codex-home "$HOME/.codex"
```

`scripts/measure-real-corpus` builds the release CLI, then runs six phases against a private SQLite database created under `mktemp` and deleted when the script exits: initial indexing, a second-pass rescan, an isolated single-file incremental append, storage decomposition, search latency, and a CLI/process-spawn overhead baseline. It never opens the shared installed index (`~/Library/Application Support/Herdr Agent History/`) and never writes into the given Claude/Codex directories — those are only read (discovery, sizes, and copying at most two existing small files elsewhere before appending to the copies). Called with no arguments, it measures a tiny generated synthetic corpus instead, which is what makes it safe to leave out of `./scripts/check` and CI. See `scripts/measure-real-corpus --help` for all options, including a custom `--queries` file.

### Corpus and host

| | |
| --- | --- |
| Machine | Apple M1, macOS 26.6.2 (build 25G83), `arm64` |
| Toolchain | rustc/cargo 1.93.1, default release profile (no `[profile.release]` override) |
| Build | `agent-history` release binary at commit `2c4aabf` (`main`, unmodified `crates/**`) for the "Results" and "pre-fix storage defect" measurements below; the "Post-compaction re-measure" further down was run after rebasing onto `claude/herdr-acceptance` (which includes `claude/git-provenance`'s fix), so it uses a different, newer binary — noted again at that measurement |
| Corpus | 2,347 real JSONL files, 10,071,982,736 bytes (9.38 GiB) raw, from `~/.claude` and `~/.codex` (`sessions` + `archived_sessions`) |
| Composition | Codex dominates: 2,326 Codex files (1.5 GiB active sessions + 7.9 GiB archived) vs. 21 Claude files (~43 MiB, growing — this session's own transcript is part of it) |

The corpus was indexed live: a Claude Code session (this one) was actively appending to its own transcript file while the benchmark ran, so later phases observe a handful of genuinely new bytes rather than a perfectly static corpus. That is reported as data, not filtered out — see Limitations.

### Results

| Measurement | Result |
| --- | --- |
| Initial indexing (2,347 files, 9.38 GiB, cold) | 84,180 ms wall; peak RSS 76,906,496 bytes (73.3 MiB) |
| Initial indexing output | 1,437,530 records read (10,072,720,205 bytes), 20,222 chunks, 273 malformed records skipped, 0 failed files |
| Second-pass rescan (same 2,347 files, discovery cost at full file count) | 1,510 ms wall; peak RSS 12.3 MiB; found 105 new records / 233,507 bytes from the concurrently-running session above, 0 elsewhere |
| Isolated incremental append (1 real Claude file + 1 real Codex file, copied; append 376 bytes) | initial pass over the 2 copies (39,860 bytes, 25 records): 160 ms; re-index after a 376-byte append (2 records): 140 ms; appended sentinel text was searchable immediately after |
| CLI/process-spawn overhead baseline (`status` against the resulting ~115 MB db, no query) | median 8.8 ms (20 samples, 8.6–9.2 ms range) |
| Search latency, cold CLI invocation (8-term generic query set, 5 reps = 40 samples) | p50 15.0 ms, p95 23.8 ms, min 9.0 ms, max 29.7 ms |
| Resulting private database (fresh `index_all`, this run) | 2,319 sessions, 20,228 chunks; 114,970,624 bytes total (109.65 MiB), 33 freelist pages of 28,069 (0.1% free); chunk text 47,865,063 bytes |
| Storage ratio (this run's fresh db vs. 10,071,982,736-byte raw corpus) | file/raw 1.14%, live-pages/raw 1.14% (free pages are negligible here), chunk-text/raw 0.48% |
| Idle process | every phase above exits after its own CLI invocation; no `agent-history` process remains between phases (checked with `pgrep`) |

The search figure is not directly comparable to the "Current conversation-only schema 3 measurement" section above: that number is a **warm in-process** FTS timing (no process spawn, no database open, from the existing `benchmark` example this task does not modify). The 15.0/23.8 ms figures here are **cold, per-invocation CLI** timings — a fresh `agent-history search` process, SQLite open, and query, repeated per sample. The phase F baseline (8.8 ms median for `status`, which does no FTS work) shows that most of that time is the CLI/database-open path itself, not the query; the marginal FTS cost on this real corpus is on the order of a few milliseconds, consistent with the synthetic benchmark's warm figures.

### The pre-fix storage defect, as a measured baseline

Before this task, the user's actual production index at `~/Library/Application Support/Herdr Agent History/index.sqlite` (read only, never modified by this work) held:

```
sessions=2291 chunks=20073 chunk_text_bytes=47650600
page_count=233422 freelist_count=205221 page_size=4096
file_bytes=956096512  ->  live_bytes=115511296 (12.1%), free_bytes=840585216 (87.9%)
```

That database was produced by the schema 2 → 3 rebuild described in `docs/INDEXING.md` ("Database file size may remain unchanged because SQLite retains free pages for reuse"). Its live content — 20,073 chunks, 47.65 MB of chunk text, ~115.5 MB of live pages — is essentially the same content this task's fresh run just measured (20,228 chunks, 47.86 MB of chunk text, ~114.8 MB of live pages; the small difference is corpus growth between when that index was built and this run, including the live-session effect above). But the production file is **956,096,512 bytes: 8.31 times larger** than this run's freshly-built, equivalent-content database (115,003,392 bytes including WAL/SHM). The difference is almost entirely unreclaimed freelist pages (87.9% of the file), not live data.

This isolates the defect to the migration/rebuild path specifically: a plain cold-start `index_all` on unmodified current `main` does **not** reproduce meaningful free-page bloat (0.1% here, vs. 87.9% in the migrated index). That is consistent with a missing compaction step after the schema 3 chunk rebuild removes the old mixed-speaker/tool rows, rather than a general defect in ordinary incremental indexing.

### Post-compaction re-measure

This branch now sits on top of `claude/git-provenance`'s free-space-reclamation fix (schema 4: a one-time `VACUUM` after a schema upgrade when free pages dominate, plus incremental auto-vacuum going forward; see `docs/INDEXING.md`'s "Free space reclamation" section). To measure its effect on the exact pre-fix database above without ever touching the shared installed index, the file (plus its `-wal`/`-shm` sidecars) was `cp`'d to a private, disposable path, and the new `agent-history status --db <copy>` was run once against the copy — opening a database is enough to trigger the schema upgrade and its one-time `VACUUM`, no reindex required. The original file was left untouched (verified after: still `956096512` bytes, still schema 3) and the copy was deleted immediately after this measurement:

```sh
copy="$(mktemp -d)/index.sqlite"; chmod 700 "$(dirname "$copy")"
cp "$HOME/Library/Application Support/Herdr Agent History/index.sqlite" "$copy"
./target/release/agent-history status --db "$copy"
sqlite3 "$copy" 'PRAGMA page_count; PRAGMA freelist_count; PRAGMA page_size; PRAGMA user_version;'
rm -rf "$(dirname "$copy")"
```

```
before: page_count=233422 freelist_count=205221 (87.9% free) file_bytes=956096512 schema=3
after:  page_count=27912  freelist_count=0      (0.0% free) file_bytes=114327552 schema=4
sessions=2291 chunks=20073 chunk_text_bytes=47650600   (unchanged before -> after: no data loss)
```

The compaction fix took this exact database from 956,096,512 to 114,327,552 bytes: **8.36x smaller, an 88.0% size reduction**, with live content (2,291 sessions, 20,073 chunks, 47,650,600 bytes of chunk text) byte-for-byte unchanged. Freelist pages went from 205,221 (87.9%) to 0. Against this task's measured raw corpus size (10,071,982,736 bytes), the compacted file is 1.135% — matching, to three significant figures, the 1.14% this task's independent fresh-build measurement found above. That agreement is itself evidence the fix works as intended: a migrated-and-compacted database and a fresh cold-start database now converge on the same storage profile, where before the migrated one was 8.31x larger than the fresh one for equivalent content.

This is the before/after pair for #13's "SQLite size relative to raw history" criterion: the pre-fix baseline (88% free, unevidenced ratio) and the post-fix result (0% free, 1.14% of raw, measured on the identical real corpus and identical live content) are now both recorded on the same real data.

### #13 non-functional criteria: evidenced vs. not

Evidenced by this run:
- **Initial indexing time** on a real, private, multi-gigabyte corpus: 84.18 s for 9.38 GiB / 2,347 files.
- **Peak memory during initial indexing**: 76.9 MB max RSS, well bounded relative to the 9.38 GiB corpus (consistent with the per-record streaming design in `docs/INDEXING.md`).
- **SQLite size relative to raw history**, decomposed into live vs. freelist bytes, with a full before/after pair on the same real data: the pre-fix production index (956,096,512 bytes, 87.9% free), that identical database after the compaction fix (114,327,552 bytes, 0.0% free, same 2,291 sessions/20,073 chunks/47,650,600 bytes of live text), and a freshly-built index for comparison (0.1% free, 1.14% of raw). The storage criterion is no longer unevidenced, and the fix's effect is quantified rather than asserted.
- **Discovery cost as file count grows**: a full rescan of 2,347 unchanged (plus a few genuinely-changed) files completed in 1.51 s, versus 84.18 s for the initial parse of all 9.38 GiB — discovery is characterized separately from full-corpus parse cost.
- **Incremental byte reads**: the isolated append test read exactly the 376 appended bytes (2 records) and made them searchable; `bytes_read` accounting matches the synthetic benchmark's methodology.
- **Idle resource use** in the sense this CLI supports: every phase's process exits after its own invocation; there is no daemon to hold memory or CPU between commands.

Not evidenced, or only partially evidenced, by this run:
- **Search p50 < 30 ms / p95 < 100 ms**: met numerically (15.0 / 23.8 ms) but only under a **cold-CLI-invocation** methodology (process spawn + DB open + query), which is stricter than the synthetic benchmark's warm in-process timing. There is no in-process, long-lived search harness for the real corpus in this task (that would require changes under `crates/**`, out of scope here), so this is the closest available evidence, not a like-for-like comparison with the RFC's number.
- **Normal small incremental update < 100 ms**: the isolated real-corpus append measured 140 ms end-to-end via a fresh CLI invocation against the resulting ~115 MB database — over the RFC's target as a raw wall-clock number. The phase F baseline (8.8 ms for a read-only `status` call against the same database) shows CLI/process overhead alone does not explain the gap; the remainder is plausibly SQLite write-transaction and FTS trigger cost against an existing ~115 MB index, which the existing synthetic benchmark's 55.460 ms in-process figure (smaller database, no process spawn) does not exercise. This is a methodology gap, not a demonstrated regression, and it is left unresolved: producing an in-process incremental-append harness against a real-scale database would need a change under `crates/**`, which is out of scope for this task.
- **Idle CPU/RAM with Agent History not running**: shown at the CLI-process level (no process remains between commands), but this task does not exercise the Herdr overlay's activation/idle lifecycle, which is a different code path (`agent-history-herdr`, out of scope here).
- **Apple Silicon release artifact on a clean macOS user environment**: unaffected by this task; still open per `docs/RELEASE_STATUS.md`.

### Limitations

- **The Claude sample is not representative.** The real corpus is almost entirely Codex (2,326 of 2,347 files, 9.34 of 9.38 GiB). Claude contributed 21 files (~43 MiB) at the time of this run — small enough, and growing quickly enough during the course of this task's own work, that any Claude-specific number here (for example, which file `scripts/measure-real-corpus` chose to copy for the isolated append test) reflects one small, idiosyncratic, moving-target history, not general Claude-side behavior. This is reported plainly rather than implied to be balanced coverage.
- **The corpus changed while it was being measured.** This benchmark was run from inside an active Claude Code session, which kept appending to its own transcript during the ~84 s initial index. The second-pass rescan therefore shows a small nonzero delta (105 records / 233,507 bytes) rather than a clean zero-byte no-op; that delta is itself evidence that discovery cost is dominated by file count, not by the presence of a single small real change, but it means "zero new bytes" was not achieved and is not claimed.
- **One machine, one real corpus, one run.** No repeated trials, no other hardware, no cold-vs-warm filesystem cache comparison beyond what the OS did on its own.
- **Search timing methodology differs between the synthetic and real-corpus sections of this document** (warm in-process vs. cold CLI invocation), as noted above; they are not directly comparable numbers.
- **This does not cover Herdr overlay activation, native resume, or worktree recovery** against the real corpus — those require a Herdr-managed session and are out of scope for this task (see `docs/RELEASE_STATUS.md`'s own noted external blocker).
- **This task does not author the storage fix.** The compaction logic (`crates/**`) is `claude/git-provenance`'s work, merged into this branch's base; this task only measured its effect before and after, on the real corpus and the real pre-fix database, and did not modify `crates/**` itself.

## Near-match fallback (#28)

Search retries leniently only when the exact query returns nothing (shape B in #28). The retry reads FTS5's existing term dictionary through a temporary `fts5vocab` table and compares spelling by edit distance. It adds no table, column, trigger or schema version, so the exact path runs the same SQL as before. See the README's "Near matches" paragraph for the behaviour.

### Reproduce

```sh
# Synthetic, in process: exact p50/p95 as before, plus a misspelled-query set.
cargo build --release --locked --example benchmark -p agent-history-core
./target/release/examples/benchmark

# Real index, in process. Opening can upgrade a schema, so pass a private copy.
copy="$(mktemp -d)/index.sqlite"; chmod 700 "$(dirname "$copy")"
cp "$HOME/Library/Application Support/Herdr Agent History/index.sqlite" "$copy"
cargo run --release --locked -p agent-history-core --example search_latency -- "$copy"
rm -rf "$(dirname "$copy")"

# Storage against the real corpus, as in the section above.
./scripts/measure-real-corpus --claude-config-dir "$HOME/.claude" --codex-home "$HOME/.codex"
```

"Before" is `main` at `7f8a3fd` and "after" is this change. Both were built with the same toolchain on the same Apple M1 (macOS 26.6.2) and run on 2026-09-29.

### Exact-path latency: unchanged

| Measurement | Before | After |
| --- | --- | --- |
| Synthetic benchmark, warm in process, 200 queries, three alternating runs: p50 | 27.72 / 28.06 / 27.62 ms | 27.98 / 27.59 / 27.49 ms |
| Same runs: p95 | 29.77 / 33.38 / 29.72 ms | 33.29 / 30.18 / 31.23 ms |
| Real index (21,146 chunks), warm in process, 8 queries × 20, three runs: p50 via `search_with_role` | — | 10.82 / 10.86 / 10.80 ms |
| Same queries via `search_with_fallback` (they match, so no retry): p50 | — | 10.80 / 10.92 / 10.82 ms |
| Real index, cold CLI (spawn + open + query), 8 queries × 10, before and after alternated per sample: p50 / p95 | 17.8 / 31.7 ms | 17.8 / 27.1 ms |

On a hit, the only added work is a check that the result list is non-empty. The before and after figures agree within run-to-run noise, and exact ranking is untouched because the same expression and `ORDER BY bm25(...)` run.

### Fallback latency: the new cost, paid only on a miss

| Measurement | Result |
| --- | --- |
| Synthetic benchmark, warm in process, 10 misspellings × 20, three runs: p50 / p95 | 31.19 / 35.68, 30.89 / 36.04, 30.65 / 36.99 ms |
| Real index, warm in process, 8 misspellings × 20, three runs: p50 / p95 / max | 37.4 / 52.2 / 116 ms; 37.4 / 50.7 / 121 ms; 37.2 / 51.0 / 190 ms |
| Real index, cold CLI, 8 misspellings × 10: p50 / p95 | before (empty result) 6.4 / 6.9 ms; after (near matches) 44.1 / 57.5 ms |

A miss therefore costs about 26–38 ms more than it did, which stays inside the RFC's 100 ms p95 search target. The cost is dominated by the vocabulary scan: `fts5vocab` counts documents for every term it returns, which means reading doclists. Scanning the whole dictionary (50,471 terms) took about 1.2 s. That is why the retry only reads terms that share the typed word's first letter, or that start with its first two letters swapped (about 1,700–2,600 terms per letter here). Seven of the eight real-corpus misspellings (`fucntion`, `tset`, `indx`, `serach`, `reveiw`, `confgi`, `instal`) returned near matches. The eighth, `eror`, occurs verbatim once in the corpus, so the exact query matched and no retry ran.

### Index size: no growth

| Measurement | Before | After |
| --- | --- | --- |
| Synthetic benchmark database + WAL/SHM | 30,930,664 bytes | 30,930,664 bytes (identical) |
| Real corpus, fresh private index (`scripts/measure-real-corpus`) | 123,432,960 bytes for 21,231 chunks from 10,756,080,592 raw bytes (1.15%) | 123,531,264 bytes for 21,238 chunks from 10,761,604,391 raw bytes (1.15%) |

The 98,304-byte real-corpus difference is corpus growth between the two runs (5.5 MB more raw history and 7 more chunks from sessions active during the measurement), not the fallback. The fixed synthetic corpus shows the same file byte for byte. The temporary `fts5vocab` table lives in SQLite's per-connection `temp` schema and is never written to the index file; a unit test checks the page count, schema version and file size.

For comparison, shape A (a trigram FTS5 index over the same chunk text) was measured on a vacuumed private copy of the real index. It adds 139,866,112 bytes of index pages, 2.87 times the existing 48,783,360-byte `unicode61` index, and grew that database from 153,759,744 to 293,797,888 bytes (+91%). That, plus a schema migration and changed ranking for every query, is why shape B was chosen.

### Limitations

- A misspelled first letter is not corrected, except when the first two letters are swapped. The vocabulary is read one first-letter range at a time to keep the retry fast.
- Words shorter than four characters are never widened, and at most eight distinct words per query are.
- A typo that happens to occur verbatim somewhere in the history matches exactly, so no retry runs.
- The browser searches on every keystroke, so an unfinished word that matches nothing now costs the fallback's ~40 ms on that keystroke, and shows prefix near matches rather than an empty list.
- One machine and one real corpus; the fallback timings depend on how many terms share the typed word's first letter.

## Background activation scan (#34)

The browser (standalone and the Herdr overlay) used to run the whole activation scan before its first frame, so a query typed at launch waited for discovery and indexing. It now opens the existing index, draws at once, and runs the same scan (`index_all_until`, unchanged in what it commits) on a thread with its own SQLite connection. See `docs/INDEXING.md` for the concurrency and cancellation guarantees.

"Before" is `main` at `1033fcb` and "after" is this change. Both are release builds with rustc 1.98.1 on the same Apple M1 (macOS 26.6.2), run on 2026-09-30. Another workload (a `cargo` build and tests in a different checkout) shared the machine during some runs, which widens the ranges below. Treat them as ranges, not a benchmark.

### Method

Every trial starts from its own copy of one snapshot of the real installed index (150,036,480 bytes, schema 4), placed in a fresh private directory. The shared installed index is only read to take that snapshot and is never opened. History comes from the real `~/.claude` and `~/.codex`, which are only read. The snapshot was taken while sessions were writing, so each trial found about 4,600–6,500 new records (37–54 MB) across 2,518–2,519 files. That delta grew during the measurement because live sessions kept appending. This is more work per activation than the 125 records in #34's 3.3 s example, so "before" here is slower than that example.

- **Real binary.** A PTY harness (Python `pty`, 140×40) launches `agent-history browse --db <copy>` and types `error` at t=0. It records when the browser first appears (the role tabs are drawn) and when the first frame shows a nonzero result count. Then it sends Ctrl-C and records the exit time and code. After exit it runs `PRAGMA integrity_check` on the copy and a follow-up `agent-history index --db <copy>`, and checks with `pgrep` that no process remains. "Cold" copies are fresh APFS clones, whose pages are not in the OS cache, like an index not used since boot. "Warm" copies are read once first, like an index used recently.
- **In process.** The following runs the three variants on separate copies per trial: `idle` (open and search, no scan), `sync` (open, full scan, search, which is what activation did before) and `background` (open, spawn the scan, search). After both scans settle, it compares the ranked top 50 of eight queries between the `sync` and `background` copies and times settled search on each:

  ```sh
  cargo build --release --locked -p agent-history-core --example cold_start
  copy="$(mktemp -d)/index.sqlite"; chmod 700 "$(dirname "$copy")"
  cp "$HOME/Library/Application Support/Herdr Agent History/index.sqlite" "$copy"
  ./target/release/examples/cold_start "$copy" 3        # cold copies
  ./target/release/examples/cold_start "$copy" 3 warm   # warm copies
  rm -rf "$(dirname "$copy")"
  ```

### Perceived cold start: real binary, five trials each

| Page cache | Before: browser visible = first result | After: browser visible | After: first result for `error` |
| --- | --- | --- | --- |
| Cold copy | 4,828 / 4,892 / 5,022 / 6,704 / 10,669 ms (median 5,022) | 7 / 7 / 12 / 13 / 21 ms (median 12) | 22 / 25 / 38 / 44 / 61 ms (median 38) |
| Warm copy | 3,776 / 5,363 / 7,967 / 9,202 / 13,001 ms (median 7,967) | 7 / 7 / 10 / 11 / 25 ms (median 10) | 21 / 23 / 27 / 44 / 88 ms (median 27) |

In every "after" trial, the frame with the first result also showed `Indexing … results may be incomplete` in the header, because the scan was still running. Before, the browser did not exist until the scan ended, and keys typed meanwhile were replayed afterwards, so "visible" and "first result" coincide.

The in-process harness agrees. Warm: `sync` first result 2,282 / 2,732 / 5,370 ms, `background` 17 / 18 / 30 ms, `idle` baseline 23 / 25 / 29 ms. Cold: `sync` 6,954 / 8,167 / 12,522 ms, `background` 507 / 544 / 587 ms, `idle` baseline 405 / 526 / 2,305 ms. In a cold copy, the first FTS query reads its pages from disk whether or not a scan runs. That is the few hundred milliseconds in both `idle` and `background`, and it is not contention. The PTY harness's cold first results are lower than the in-process ones. Its first nonzero count can come from a prefix of `error`, and its Python copy may not leave the file fully uncached; I did not isolate which.

### Search while the scan runs, and after it settles

| Measurement | Result |
| --- | --- |
| Settled ranked top 50, eight queries, `sync` vs `background` copy | identical in all 14 trials run (the example exits with an error otherwise) |
| Settled search p50, `sync` / `background` copy, warm (20 reps × 8 queries) | 17.7 / 19.1, 27.9 / 26.5, 20.8 / 12.9 ms |
| Settled search p50, cold copies | 33.4 / 21.9, 36.5 / 29.7, 34.0 / 33.5 ms |
| Search p50 while the scan runs, warm | 16.0, 20.1, 31.1 ms (max 74, 91, 289 ms) |

The search code, SQL and schema are unchanged (`storage.rs` and `query.rs` are untouched), so settled ranking cannot differ. The identical result lists confirm that a scan settled in the background leaves the same index as one run up front. The settled latency pairs differ in both directions by run-to-run noise on the shared machine. While a scan is writing, search is only somewhat slower. A search is one FTS statement, which reads one committed WAL snapshot and does not wait for the writer. The in-scan maxima (74–289 ms) were not investigated further; in WAL mode they can only come from sharing CPU and I/O with the scan, not from locking.

### Ctrl-C during the scan

| Moment of Ctrl-C (warm copies, five trials) | Before | After |
| --- | --- | --- |
| Key, 150 ms after launch, no query typed | 1 / 1 / 5 / 22 / 32 ms, exit 130 (process aborted) | 23 / 38 / 41 / 94 / 213 ms, exit 0 (scan stopped and joined) |
| `SIGINT`, 150 ms after launch, `error` typed | 82–100 ms, exit 130 | 3 / 4 / 4 / 9 / 171 ms, exit 0 |
| Key, 150 ms after launch, `error` typed | 1–6 ms (keys were only buffered) | 177–518 ms |
| Key, right after the first result (cold / warm) | — | 117–344 / 95–194 ms |

Every run, before and after, left a database that passed `PRAGMA integrity_check`. The follow-up `index` run completed with 0 failed files, and no process remained. The stop flag is checked while directories are walked, between records, before Git is consulted and before commit. A commit already under way finishes first, which accounts for the tail. The "`error` typed" key row is not the scan: each typed character runs a search on the UI thread, a one-letter prefix misses and takes the near-match fallback (#28), and the Ctrl-C key waits behind them. `SIGINT` bypasses the key queue, and there the stop usually took 3–9 ms. Before discovery was made cancellable, an early Ctrl-C waited for the whole file walk (up to 1,936 ms measured), so this change includes that.

### Synthetic benchmark: indexing guarantees unchanged

The existing `benchmark` example was run three times per build, alternating old and new, on the same shared machine:

| | Before | After |
| --- | --- | --- |
| Initial indexing (200 files) | 3,058 / 1,759 / 2,788 ms | 2,820 / 4,055 / 1,779 ms |
| 449-byte append: bytes read | 449 / 449 / 449 | 449 / 449 / 449 |
| 449-byte append: time | 61.5 / 85.2 / 67.4 ms | 67.9 / 241.6 / 57.6 ms |
| Chunks after append | 40,001 each run | 40,001 each run |

Append accounting is identical: an append still reads exactly the appended bytes. The timings overlap and scatter in both directions. The slow "after" run (4,055 ms, 241.6 ms) overlapped a `cargo test` build of this change, so these timings show no measurable cost from the per-record stop check, not a precise comparison.

### Idle cost

No thread or process outlives the browser. Closing it stops and joins the scan thread, and `pgrep` found no leftover process after any trial. There is still no daemon, so resource use between invocations remains zero.

### Directory pruning: not built

#34 suggested skipping directories whose mtime has not advanced. It was not built. After this change the scan is off the interactive path: the browser is usable in about 10 ms, and the scan's only visible effect is the header's `Indexing N/M files` line. The directory walk it would shorten is also small: the PTY header shows the file total 39–119 ms after launch (up to 359 ms in process under load). Most scan time goes to per-file checks and to indexing the new records themselves, which pruning would not remove. It would save a fraction of a scan nobody waits for, at the risk of silently missing sessions, which is worse than a slow scan.

### Limitations

- One machine, one real corpus, five PTY trials and three in-process trials per variant, on a machine that was sometimes shared with other work.
- The live corpus grew during measurement, so "before" and "after" trials had slightly different amounts of new history (about 4,600–6,500 records). Before/after PTY runs of the same kind were run back to back to keep this small. The difference is far smaller than the effect.
- The header shows only checked/total files during the scan. The byte, record and chunk counts of the old full-screen progress box are no longer displayed, although the core still reports them.
- A file whose source changes while it is read (an active session appending) fails that attempt with `source changed during indexing; retry` and is retried next launch. This existing behaviour occurred in both modes during these runs and is reported in the status line. Since #41 such a file is counted as *deferred*, not failed: it commits nothing, is not listed as an error, does not make `agent-history index` exit non-zero, and is read again by the next scan from its last committed offset.

## Result priority (#44)

`SqliteStore::search_prioritized` lifts the best match of each prioritized session (in Herdr, each running session) ahead of the ordinary results. Those matches come from a second query restricted to the prioritized sessions, so a session ranked past the `LIMIT` still appears. With no priorities, which is every standalone search, the code runs the same single query as before and builds nothing extra. See [MODULES.md](MODULES.md#result-priority-44) for the boundary.

### Reproduce

```sh
copy="$(mktemp -d)/index.sqlite"; chmod 700 "$(dirname "$copy")"
sqlite3 "$HOME/Library/Application Support/Herdr Agent History/index.sqlite" ".backup '$copy'"
cargo run --release --locked -p agent-history-core --example search_latency -- "$copy"
rm -rf "$(dirname "$copy")"
```

`search_latency` now also prints `exact_prioritized` and `misspelled_prioritized`. These repeat the fallback sets with the `PRIORITIZED` (default 3) sessions that have the most chunks prioritized. That is the worst case, because the extra query's cost follows the prioritized sessions' matches. `lifted` counts the rows placed first. For the comparison, "before" is `main` at `ed64086`, built from a separate worktree, and "after" is this change. Both were built with rustc 1.98.1 and run alternately on an Apple M1 (macOS 26.6.2) on 2026-10-12.

**The machine was heavily shared during these runs: the load average was 430–480 throughout.** Absolute timings are therefore inflated and noisy, and only the alternating before/after comparison is meaningful. The ~15 ms p50 of earlier sections could not be reproduced under that load by either build.

### Real index: 2,355 sessions, 21,823 chunks, five alternating rounds of 160 queries per set

| Set | Before, p50 per round (ms) | After, p50 per round (ms) | Median p50 before → after | Median p95 before → after |
| --- | --- | --- | --- | --- |
| `exact` (`search_with_role`) | 12.0 / 23.1 / 44.8 / 24.0 / 28.6 | 29.9 / 22.2 / 28.1 / 22.1 / 22.4 | 24.0 → 22.4 | 102.1 → 99.7 |
| `exact_via_fallback`, no priorities | 12.7 / 23.1 / 41.0 / 23.5 / 20.0 | 37.9 / 22.3 / 18.5 / 22.5 / 30.8 | 23.1 → 22.5 | 63.8 → 93.5 |
| `misspelled_via_fallback`, no priorities | 104.6 / 109.5 / 116.4 / 105.0 / 109.8 | 120.6 / 102.6 / 88.2 / 105.4 / 211.4 | 109.5 → 105.4 | 376.9 → 440.7 |
| `exact_prioritized`, 3 largest sessions | — | 38.8 / 34.0 / 37.0 / 34.0 / 37.1 | — → 37.0 | — → 173.3 |
| `misspelled_prioritized`, 3 largest sessions | — | 105.1 / 169.2 / 107.7 / 108.6 / 123.8 | — → 108.6 | — → 301.7 |

### Synthetic corpus: `benchmark` example, 200 warm queries, three alternating runs, no priorities

| Measurement | Before | After |
| --- | --- | --- |
| p50 | 31.9 / 62.3 / 49.2 ms | 30.0 / 41.4 / 30.7 ms |
| p95 | 58.0 / 133.7 / 121.1 ms | 107.1 / 77.1 / 58.0 ms |

The after build was no slower in any round. The spread between rounds of the *same* build (31.9 to 62.3 ms) shows how much the load moved. Part of the gain may be real, because the shared row query is now prepared once through rusqlite's statement cache instead of on every search. Treat it as "unchanged or better", not as a speed-up.

### Reading the numbers

- **Without priorities, latency is unchanged.** Before and after overlap round by round on both corpora, and the medians differ by less than the spread between rounds. The p95 differences go both ways and follow the load.
- **With priorities, an exact search costs one more full-text scan:** about +14 ms at the median here, with the three largest sessions prioritized. Every exact query lifted all three (`lifted=480` over 160 searches). A near-match search costs about the same with or without priorities, because reading the vocabulary dominates it.
- **The first implementation was rejected by measurement.** It picked each session's best chunk with a window function over a materialized CTE (`bm25` cannot be used inside a window function directly). SQLite then planned the join from the prioritized sessions and ran a full-text lookup for each of their chunks: **p50 615 ms, p95 4.2 s**. The current query keeps the full-text scan outermost with `CROSS JOIN` and picks each session's best row in Rust. In the same session, that brought the extra query from 0.1–2 s to 5–15 ms.
- Over-fetching (re-ranking a larger page) was not chosen. Any factor is a guess that still misses a session ranked past it, and it costs every search, prioritized or not. Pushing the priorities into the main query's `ORDER BY` would let one busy running session fill the whole page. Lifting one row per session keeps the group's size bounded by the number of prioritized sessions.

### Limitations

- One machine and one real corpus, under heavy unrelated load. Repeat on a quiet machine before quoting absolute numbers.
- The worst case measured is three prioritized sessions. The extra query reads every match in the prioritized sessions, so its cost grows with how much those sessions say about the query, not with the size of the corpus.

## Rescanning an unchanged history (#47)

Every launch rescans the whole history, and almost every file in it is a finished
transcript nobody will touch again. The cost of establishing that was the whole cost of
a rescan. For each already-indexed file the scan used to query `indexed_files` for that
one path — pulling `open_turn_state`, the checkpoint blob — parse that JSON, then open
the file, read 4 KiB from each end, and SHA-256 both halves. The blobs alone are
**37,821,819 bytes of JSON read and parsed per scan** on the corpus below (2,655 rows,
mean 14,245 B), to conclude what `size`, `mtime`, and `ctime` had already said.

The `stat` that was true when a file's last byte was committed is now recorded beside
those byte offsets: `dev`, `ino`, `ctime`, `ctime_nsec`, and the checkpoint format, as
columns on `indexed_files` (schema 5). A scan reads them all in one query and skips any
file whose current `stat` matches and whose `committed_offset` equals its length. Such a
file is never opened.

### Why metadata is enough, and where it is not

`ctime` carries the weight. The kernel sets it on every change to the inode, including a
`utimes` call that puts `mtime` back, and no userspace interface can set it directly —
so neither a rewrite, nor a restore from an archive that preserves `mtime`, nor a
replacement inode can present the fingerprint of the file that was indexed. `dev`/`ino`
catch the atomic-write shape, where a fresh file is renamed over the old name.
`committed_offset` is what separates an untouched file from one indexed only as far as
an incomplete trailing record, which is how a live transcript looks mid-write.

What remains is resolution. Two versions of a file collide if they share a length and
both timestamps land in the same tick. APFS stores both to the nanosecond —
consecutive writes in a directory measured roughly 100 µs apart — so this needs two
writes of equal length within the same nanosecond. A filesystem with one-second
timestamps would make it reachable, which matters only for a history kept somewhere
other than a Mac's own disk.

The content hash is kept for the case it is actually load-bearing: resuming an appended
file, where the prefix must be proven unchanged before reading from the old offset.

### Measurement

Corpus: 2,646 real JSONL files, 12,140,622,551 bytes (11.31 GiB) from `~/.claude` and
`~/.codex`, on an Apple M1. The before/after pair below runs both binaries against
their own copy of the same populated index, alternating, so neither gets a warmer cache
than the other.

| Measurement | Before | After |
| --- | --- | --- |
| Rescan, nothing changed (6 alternating runs each) | **0.22 s** median (0.22 in 7 of 8; 0.32 once) | **0.03 s** median (0.03 in 6 of 8; 0.14 once) |
| Initial index, cold, 2,646 files / 11.31 GiB | 81,100 ms, peak RSS 110.5 MiB | 80,140 ms, peak RSS 107.6 MiB |
| Checkpoint JSON read per settled rescan | 37,821,819 B | 0 B |
| Transcript bytes read per settled rescan | 21.7 MB (8 KiB × 2,646) | 0 B |
| Sessions / chunks / files in the result | 2,363 / 23,202 / 2,655 | identical, and the same top results for the same query |

`scripts/measure-real-corpus` gained a phase B2 that reports this directly: phase B
absorbs whatever changed since phase A, and phase B2 repeats the scan immediately, so
it measures only the decision. On the run above it was **30 ms**, with all 2,646 files reported unchanged and 0 bytes read.

### Reading the numbers

- **The initial index is unchanged**, as it must be: nothing here changes how a file is
  parsed, only how a scan decides whether to parse it. The difference between the two
  runs is load, not code.
- **The result is equivalent, not merely similar.** Both indexes hold the same sessions,
  the same chunks, and return identical top results for the same query.
- **An existing index is not reparsed.** The migration adds five nullable columns; a row
  without them takes the old comparison once, and the scan records its fingerprint when
  it finds the file unchanged. One slower scan after the upgrade, then the cheap path
  forever. On this corpus that scan backfilled all 2,646 rows.
- **What is left is mostly not the scan.** A cold `status` against this database — spawn
  the process, open SQLite, no query — was measured at a median of 10.5 ms. The settled
  rescan is roughly that plus the walk, one `stat` per file, and one query.

### Limitations

- One machine, one real corpus, and a corpus with live sessions appending to it: the
  "unchanged" count moves between runs, and phase B's record count shows how much.
  Compare it against phase B2's before reading either timing.
- Timestamp resolution is a filesystem property, measured here on APFS only.
- The first index of a large history still dominates everything else at over a minute.
  Parsing is single-threaded and CPU-bound; parallelising it across cores is the obvious
  next step and is not attempted here.

## Bootstrap was waiting, not working

The note above — "parsing is single-threaded and CPU-bound" — was only half right, and the
half that was wrong cost more. Re-measured on a corpus that has since grown to **2,761 files
and 15.05 GB** (the Codex `archived_sessions` tree is now 8.3 GB of it), a cold bootstrap on
`188ce14` took:

```
indexed 2761 files (0 failed), 1847079 records (15042695430 bytes, 24717 chunks; 273 malformed)
      467.86 real        80.45 user        64.17 sys
```

**144 s of CPU inside 468 s of wall clock.** The process was idle 69% of the time, so
parallelising the parser would have left most of the time untouched. A 10 s `sample(1)` of the
running indexer attributed the main thread as: `git::git_value` 39%, `adapters::common`
(serde_json) 29%, `index::record` 17%.

### Where the waiting was

`GitContextResolver::context` ran **seven `git` invocations per cwd**, one after another, and a
scan resolves one cwd per distinct session directory — on the order of 470 here. On this host
an exec of `git` costs about 55 ms of latency for about 1% of a core:

```
50x git rev-parse --git-dir   2.987 s total   0.02s user 0.03s system 1% cpu
50x /usr/bin/true             0.485 s total
```

So a cwd cost ~385 ms of waiting and the seven-invocation pattern cost ~182 s of the 468 s.
Four of the seven values are options of a single `rev-parse`, and the other three depend on
nothing, so the resolver now starts one combined `rev-parse` and the three independent commands
together and collects them afterwards: one exec latency per cwd instead of seven.

`rev-parse` prints one line per option in the order given and stops at the first it cannot
answer — `--show-toplevel` fails in a bare repository — so the lines are read by position and a
partly answered invocation still yields the options that printed. That is pinned by
`git::tests::a_partly_answered_rev_parse_still_yields_the_options_it_printed`.

Separately, transcripts were read through `BufReader`'s default 8 KiB buffer, which is smaller
than one Claude record carrying a tool result; 15 GB came in through roughly 1.8 M `read` calls.
The buffer is now 256 KiB.

### Result

Both binaries were run against the same corpus back to back so that neither saw a colder page
cache than the other (the host has 17 GB of RAM against a 15.05 GB corpus, so cache state moves
this number by a third and a cold-vs-warm comparison would overstate the gain):

| Binary | Page cache | Wall | User | Sys |
| --- | --- | --- | --- | --- |
| `188ce14` | cold | 467.86 s | 80.45 s | 64.17 s |
| `188ce14` | warm | 352.98 s | 67.04 s | 54.30 s |
| this change | warm | **108.34 s** | 62.67 s | 48.24 s |

**Warm against warm: 352.98 s → 108.34 s, a 3.3x reduction.** Records, bytes and chunks match
across all three runs (±0.03%, from this session appending to its own transcript while the runs
were in flight; one run reported `1 deferred` for exactly that reason).

The remaining 108 s is now ~111 s of CPU on one of eight cores, so the process is finally
CPU-bound and the earlier note applies: parsing records into typed structs instead of a
`serde_json::Value` per record, and then parsing files on more than one core behind a single
SQLite writer, are what is left.

### Method and limitations

- Phase A only (initial indexing), measured as `/usr/bin/time -l agent-history index --db <tmp>`
  against a private database under the session scratch directory. The shared installed index was
  never opened and the history directories were only read.
- One run per cell. The cold figure is a single observation and the page-cache effect above is
  larger than any difference between repeats would be, which is why the warm pair is the claim.
- Measured on one host (Apple M1, 8 cores, 17 GB, macOS 26.6.2). The exec latency that dominated
  the old timing is a property of this machine's exec path; a host with cheap `fork`/`exec` would
  have seen a smaller share of time in `git` and will see a smaller gain.

## Opening the Herdr panel was waiting on the host (#61)

Opening the panel ran the Herdr integration's priority query before the browser could read a
key: `herdr --version`, `herdr workspace list`, one `herdr pane list` per workspace,
`herdr agent list`, and a `ps -xww` over the whole process table. Eight process spawns and a
process-table scan, in sequence, on the thread that draws the frame and reads the keyboard.

Nothing on the first screen depends on that answer. A blank query matches nothing, so the
results pane is empty until something is typed, and the query's only output is the `running`
marker beside result rows and the group that lifts them. The browser was waiting for an answer
it had nowhere to put. The query now runs on a worker thread, as the availability check already
does, and its answer is shown when it arrives.

### Reproduce

With `AGENT_HISTORY_TRACE` set to a file, the browser appends one line per mark: the cost of
each startup phase, and the elapsed total at `usable` (the run loop is entered; the first
keystroke can be read), `markers` (the first priority answer is shown) and `settled` (the
background scan has finished).

```sh
# Inside a Herdr pane, or from the plugin's pane command:
AGENT_HISTORY_TRACE=/tmp/startup.txt agent-history-herdr
```

```
startup: screen=0.2 first-frame=0.6 open-db=0.9 spawn-scan=0.0 sessions=5.8 priorities=0.0 spawn-availability=0.1 usable=7.7
startup: markers=129.8
startup: settled=373.1
```

The host query's own commands can be timed on their own, against a running Herdr:

```sh
cargo run --release -p agent-history-herdr --example host_latency
```

The panel needs a terminal, so the A/B below drives the real binary on a pty: open one with
`pty.openpty`, set a window size, start the binary with `HERDR_ENV=1` and
`AGENT_HISTORY_TRACE`, drain the master side on a thread so the child never blocks on a full
buffer, and send `SIGTERM` once the trace file grows. Wall time is measured from `Popen` to
that growth, polled every millisecond. The two binaries differ by one line — whether the
integration is given a second connection to Herdr for the worker — and runs alternate between
them, so both see the same machine.

### Interleaved A/B, 15 runs each

Apple M1, 8 cores, 17 GB, macOS 26.6.2, load average 23–26 (an ordinary working state on this
machine), against the installed index: 2,387 sessions, 2,764 transcript files, 5 Herdr
workspaces, 8 live agents.

| Measured | Before | After | Change |
| --- | --- | --- | --- |
| In process, to the first readable keystroke | **71.1 ms** | **7.9 ms** | 9.0x |
| Wall, `exec` to the first readable keystroke | **76.1 ms** | **13.0 ms** | 5.9x |

Minimum and maximum, same runs: 54.4–289.0 ms before and 5.6–17.8 ms after in process;
58.8–368.0 ms and 10.2–556.7 ms wall. The wall outlier after the change sits with a 17.8 ms
in-process maximum for the same set, so it is exec and scheduling, not the browser.

A second interleaved run, 15 each, on a quieter machine (load average 7) gives 52.4 ms → 5.8 ms
in process and 57.0 ms → 10.2 ms wall: the same ratios from a lower base, because what was
removed from the startup path scales with load and what is left does not.

The host query did not get cheaper, it got moved: it still costs 90–180 ms warm, and the
`running` markers now appear at `markers=130 ms` or so rather than before the first frame.
Typing during that window searches without them, and the markers arrive while the results are
on screen.

### Where the old cost was, and why load matters

`host_latency` against the same Herdr, one command after another:

```
version + workspace list    10.9 ms
pane list per workspace      32.1 ms  (5 workspaces)
agent list                    6.7 ms  (8 agents)
process scan                 54.3 ms  (5 sessions served)
asked one after another     104.4 ms
```

Every item is a process spawn or a scan of the process table, so the query degrades with
machine load rather than with history size: the same panel measured 465–805 ms to `usable`
at load average 87. That is why the fix is to move the query rather than to tune it, and why
the scan now runs beside the Herdr commands instead of after them.

### Limitations

- One host. The gain is bounded by what the host query costs there, which is a function of
  workspace count and load, not of history size.
- `usable` is when the run loop can read a key, not when the pane appears: Herdr's own cost to
  open the pane is outside this measurement.
- The index scan is unchanged and still settles at 130–370 ms; it was already concurrent.
- Medians of 15, one host, one Herdr state. The maxima show the spread.

## Ranking had no sense of time (#63)

Results were ordered by `bm25(chunks_fts)` alone, with ties breaking toward the lower rowid —
the older chunk. BM25 does not know when anything was said, so a phrase a reader has used
across months matches in every one of those conversations and the order among them is decided
by chunk length and term density, never by age.

The score is now scaled by `1 + WEIGHT * FADE / (FADE + age in days)`, with `WEIGHT` 0.25 and
`FADE` 7 days: at most a quarter better than the same text from long ago, half that advantage
left after a week, a few percent after a month. A chunk with no timestamp is ranked as the
oldest there is, so a set of undated chunks keeps exactly the order it had before. The same
score picks the one chunk a prioritized session contributes.

### Effect on a real index

2,387 sessions, 25,414 chunks. A two-word query matching 36 chunks across three weeks:

| | Before | After |
| --- | --- | --- |
| Rank of the match from the previous day | 8th | **3rd** |

The two still above it are two days old with materially better BM25, so relevance still leads.
A query whose strongest match is an old conversation — a distinctive phrase used once, months
ago — returns that conversation first both before and after.

Single common words move most, because nearly every match scores the same and a bounded scale
then decides the order. For `worktree`, the top five went from five mentions four to five
months old to five from the last four days.

### Cost: none measurable

`timestamp` is in the covering index `chunks_meta`, so the ordering reads nothing the ranking
did not already read, and the covering plan is asserted by
`ranking_a_match_reads_the_index_and_not_the_chunk` for both the ranked and the prioritized
query.

Wall-clock percentiles were unusable on this host: load average moved between 200 and 460
during the runs, and one interleaved pass had `exact` twice as fast and `exact_prioritized`
14% slower in the same pass. CPU time for the same fixed workload is not distorted by
contention, so that is the claim — `search_latency` against a private copy of the real index,
four alternating runs each:

| | Before | After |
| --- | --- | --- |
| CPU seconds, user + sys, median of 4 | 22.20 s | 22.31 s |

Individual runs spanned 21.11–24.40 s before and 20.48–25.66 s after, so the 0.1 s difference
is well inside the spread.

### Limitations

- `WEIGHT` and `FADE` are one choice, tuned against one corpus to move a known case from 8th to
  3rd without displacing strong old matches. They are not derived from anything.
- No relevance judgements exist for this corpus, so "better" above means a handful of inspected
  queries, not a measured quality score.
- Near-duplicate chunks are untouched: a sentence repeated in a conversation still occupies two
  rows near the top.
- One host, one corpus, and the CPU-time comparison assumes the two binaries do the same work
  apart from the ordering, which they do.

## Active conversations first, recency with a floor

Two changes to ordering. An empty query now lists conversations, one row each: those an agent
is running right now first, then the rest, each newest first. With a query, active matches come
first and then the rest. Within each group, recency-weighted BM25 orders the rows, and the
recency weight now has a floor. A score keeps `FLOOR + (1 - FLOOR) * FADE / (FADE + age in days)`
of its BM25, with `RECENCY_FLOOR` 0.25 and `RECENCY_FADE_DAYS` 7. The earlier
`1 + 0.25 * FADE / (FADE + age)` is the same curve with a floor of 0.8, so a strong old match
always outranked today's decent one. Now a match one day old needs about 10% more relevance than
today's to rank above it, one a week old 60% more, and one three months old more than three
times as much.

### Cost

Ranking more by age made the ordinary search slower at first: `exact` p50 went from 14.2 ms to
17.5 ms on the same index, consistently across eight alternating runs. A build with the old
expression and nothing else changed measured 14.2 ms, so the cause was the expression. SQLite
builds a row's whole result, including `snippet()` and the chunk text it reads, whenever the row
enters the `LIMIT`'s running best set. Chunks are stored roughly oldest first. With a stronger
recency weight, more of the later matches enter that set, and each one read text for a snippet
that was then thrown away.

The search now ranks chunk IDs from the covering index alone. Snippets are made only for the
rows kept, the way the prioritized query already worked. The same index as above, 2,673
sessions and 40,581 chunks, measured with `search_latency` on a private copy, load average under
6, four alternating runs each (the run-to-run spread was under 0.2 ms at p50):

| Set (160 samples each) | `main` p50 / p95 | This change p50 / p95 |
| --- | --- | --- |
| `exact` | 14.2 / 21.4 ms | **8.6 / 18.2 ms** |
| `exact_prioritized` | 17.7 / 29.7 ms | **11.8 / 26.4 ms** |
| `misspelled_via_fallback` | 60.4 / 77.6 ms | **55.6 / 70.8 ms** |
| `recent` (empty query) | nothing listed | 19.5 / 22.7 ms |
| `recent_prioritized` | nothing listed | 19.8 / 22.7 ms |

The empty query groups every chunk by conversation from `chunks_meta`. The covering plan is
asserted by `ranking_a_match_reads_the_index_and_not_the_chunk`. It then reads text for the rows
shown, up to 400 characters each. Its cost grows with the chunk count, not the result count. At
40,581 chunks it is inside the RFC's 30 ms p50 target.

Which conversations are active comes from one `ps` listing and the small
`~/.claude/sessions/<pid>.json` records. Both are read on the browser's worker thread when it
opens and after a scan, never per keystroke. On this machine, with 11 live Claude processes, that
took 67 ms. Rex's own answer for the same agents took 750 ms.

### Limitations

- `FLOOR` and `FADE` are a choice, not a fit. They encode the owner's stated preference
  (active first, then recent, then better matches) and were checked on a handful of real queries.
  No relevance judgements exist.
- A Codex session started without `codex resume <id>` names its session nowhere this can read,
  so it is not marked active unless a host reports it.
- Active detection is per machine. An agent running on another host is not seen.
- One host, one corpus.
