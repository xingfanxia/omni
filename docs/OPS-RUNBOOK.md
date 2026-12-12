# Omni Ops Runbook (cl-onyx production)

_Last verified: 2026-12-12 (search fix `7cc065ee`: searcher, indexer and the checkout; the Google connector `0979ae2c`; every other custom image `50935fd4`; Postgres `shared_buffers` 4GB)._

## Layout

- Checkout: `~/omni/repo`, detached at `7cc065ee` since 2026-12-12 08:18Z
  (`origin/fix/semantic-search-halfvec`: `origin/feat/drive-owner-metadata`
  plus the search fix, see "Semantic search" below). The release base is still
  `origin/rebase/upstream-20261212` (fork patches rebased onto upstream
  v0.1.31, `ab290288`, deployed 2026-12-11): every custom image is `:50935fd4`
  except the searcher and indexer (`:7cc065ee`) and the Google connector
  (`:0979ae2c`). Carry both branches' commits into the next rebase. The
  previous release, images `:ba8c3daf` from `44fd9e83` on
  `origin/rebase/upstream-20261108` (v0.1.28), stays for rollback
  (`~/omni/rollback-20261212.sh`), as do the older
  `16cb24c4`/`0db16eb7`/`9b9bc74a` images (`origin/rebase/upstream-20260908`).
  Each rebase gets a new branch; never force-push the deployed one.
- Exception since 2026-12-11 19:26Z: the Google connector runs
  `:0979ae2c` from `origin/feat/drive-owner-metadata` (one commit on
  `1ee73678`). Drive documents carry
  `metadata.extra.google_drive.owners` (Drive owners' emails, empty in shared
  drives) and `.domain_shared`. Only that container was recreated
  (`~/omni/deploy-drive-owners.sh final`). Its `window` and `final` modes are
  retired since 2026-12-13 (both ran on 2026-12-11); `rollback` (the connector
  back to `:50935fd4`) remains and now only checks that the override changes in
  the connector's pin, so later releases do not break it. Existing
  documents get the keys only when re-emitted: a full sync of the Drive source
  with `GOOGLE_MAX_AGE_DAYS` lowered for that one run (what `window` then
  `final` did) limits the re-emit to
  recently modified files. Until the search fix every re-emitted document was
  re-embedded (the model lookup read NULL); since then only documents without
  an embedding of the current model are, so a full sync no longer re-embeds
  unchanged text.
- Compose: run from `~/omni/repo/docker/` with `--env-file ../.env` (root `.env` is untracked; holds secrets + `OMNI_VERSION` + `ENABLED_CONNECTORS` profiles)
- `docker/docker-compose.override.yml` (untracked) pins locally-built custom images.
  The root `.env`, override, and their backups are runtime state and stay
  untracked. Use immutable per-component commit tags for new builds so rollback
  does not depend on a mutable `latest` tag.
- `OMNI_VERSION=latest` since 2026-07-11. Upstream semver resumed (v0.1.28 on
  2026-11-04), but only `docling` still runs an upstream ghcr image; everything
  else is a custom build listed in the override. Pull deliberately, never
  blind-restart onto a fresh pull.

## Build custom images (from repo root)

```bash
docker build -f services/<svc>/Dockerfile -t omni-<svc>-custom:latest .   # searcher/indexer/connector-manager/migrations(migrator)
docker build -f connectors/google/Dockerfile -t omni-google-connector-custom:latest .
docker build -f connectors/telegram/Dockerfile -t omni-telegram-connector:latest .
docker build -t omni-web-custom:latest web/                               # web builds with web/ context
```

For the bounded indexer and Slack-sync patches, build each immutable image from
its own exact commit. Do not build both from whichever commit happens to be
checked out:

```bash
git fetch origin

git worktree add --detach /tmp/omni-indexer-build d4cdb5ac
docker build -f /tmp/omni-indexer-build/services/indexer/Dockerfile \
  -t omni-indexer-custom:d4cdb5ac /tmp/omni-indexer-build
git worktree remove /tmp/omni-indexer-build

git worktree add --detach /tmp/omni-slack-build 0a44cd68
docker build -f /tmp/omni-slack-build/connectors/slack/Dockerfile \
  -t omni-slack-connector-custom:0a44cd68 /tmp/omni-slack-build
git worktree remove /tmp/omni-slack-build
```

Pin the component-specific tags in `docker/docker-compose.override.yml`. Keep
the Slack connector at `mem_limit: 512m`; the connector rejects downloads above
`SLACK_MAX_DOWNLOAD_BYTES` (50 MiB by default) before buffering them.

The GC reconciliation queries are bounded and have transaction-local statement
and lock timeouts. The storage deletion path still has a small interval between
the database candidate transaction and object-store deletion, so a first deploy
must set `GC_DRY_RUN: "true"` on the indexer. Dry-run mode still marks and
unmarks references but does not delete objects. Keep that override in place
until the deletion path gains an atomic claim/lease or outbox and passes a
separate data-safety review; operator acknowledgement alone does not close the
known race.

After recreating the indexer, verify the effective container environment before
triggering GC. Each reconciliation/fetch statement has its own 30-second
timeout, so the complete three-phase run can legitimately take longer than 30
seconds:

```bash
docker inspect omni-indexer --format '{{range .Config.Env}}{{println .}}{{end}}' \
  | grep -x 'GC_DRY_RUN=true'
indexer_port="$(docker inspect omni-indexer --format '{{range .Config.Env}}{{println .}}{{end}}' \
  | sed -n 's/^PORT=//p')"
test -n "$indexer_port"
docker run --rm --network docker_omni-network curlimages/curl -fsS \
  -X POST "http://indexer:${indexer_port}/admin/gc/run"
docker logs omni-indexer --since 10m | grep -E "garbage collection|GC completed|DRY RUN"
```

## Slack heartbeat rollout and verification

Full/incremental and realtime Slack work heartbeat every 30 seconds. Scheduled
source health must inspect only full/incremental runs: the long-lived realtime
Socket Mode watcher is a separate slot and must not hide a stale or failed
document sync. The heartbeat ticker stops when its sync future finishes, and a
post-cancel heartbeat cannot revive a non-running database row.

After pinning `omni-slack-connector-custom:0a44cd68`, recreate only the Slack
connector; do not bounce the rest of Omni:

```bash
cd ~/omni/repo/docker
docker compose --env-file ../.env up -d --no-deps slack-connector
docker inspect omni-slack-connector \
  --format '{{.Config.Image}}|{{.State.Status}}|{{.RestartCount}}'
docker logs --since 2m omni-slack-connector | grep -E \
  'HTTP server listening|Registered with connector manager|Socket Mode.*connected'
```

The image must be the exact immutable tag, state `running`, with an unchanged
restart count after stabilization. Trigger an incremental manual acceptance run
through the connector manager's JSON endpoint; the `/sync/<source_id>` shorthand
starts a full sync and is not the default check for a large Slack workspace:

```bash
docker run --rm --network docker_omni-network curlimages/curl -fsS \
  -X POST -H 'Content-Type: application/json' \
  --data '{"source_id":"<source_id>","sync_mode":"incremental"}' \
  http://connector-manager:3004/sync

docker exec omni-postgres psql -U omni -d omni -P pager=off -c \
  "SELECT id,status,last_activity_at,documents_scanned,documents_processed,
          documents_updated,completed_at,error_message
     FROM sync_runs WHERE id='<sync_run_id>';"
```

Accept either a completed successful run or an active run whose
`last_activity_at` advances across at least two 30-second intervals. For a long
first crawl, also verify the run-local checkpoint grows after completed
channels; that is the restart/resume boundary. `fleet host cl-onyx` should show
the scheduled slot as fresh/running and `fleet problems` should have no Omni
problem. A realtime watcher being healthy is not sufficient evidence.

## Rebase and upgrade (2026-12-11 procedure)

Build and deploy scripts from the last upgrade are on cl-onyx:
`scripts/ops/build-custom-images.sh <commit>` (copy on cl-onyx: `~/omni/build-20261108.sh`) (all 13 custom images from a release
worktree in `~/omni/releases/<commit>`), `~/omni/deploy-20261212.sh` (stop,
pin, checkout, migrator, `up -d`, with assertions) and
`~/omni/rollback-20261212.sh A|B1` (A: before the migrator ran; B1: after it,
old images on the new schema with `model_usage` recreated from the dump; B2,
a database restore, is printed). Backups and evidence of that run:
`~/omni/backups/20261212-upgrade/` (0700).

1. Rebase the deployed branch onto an upstream **release tag** (2026-12-11:
   `git rebase --onto v0.1.31 d3ee3423`, i.e. onto v0.1.31 from the v0.1.28
   fork point) in a new worktree and branch. Telegram source-type conflicts are
   unions; keep Telegram's port off upstream's (Telegram runs on 8000 in
   production). On 2026-12-11 the fork patch `055b3e0d` (AI `/health` probing
   the LLM through the provider cache) was dropped: upstream #524 rewrote
   `services/ai/routers/health.py` (liveness from in-memory state only, no
   `llm_*` fields) and nothing reads `llm_health`.
2. Migrations: production's applied versions are the baseline. Upstream files
   numbered at or below the fork's last applied version move up as one ordered
   suffix (Nov 7: upstream 113–118 became 114–119; Dec 11: upstream 119–123
   became 120–124, applied as 120–124). **Next time:** upstream master already
   has 124 and 125 (agent sub-runs and model tiers, unreleased on 2026-12-11);
   they collide with the fork's 124 and 125 (125 is the fork's halfvec index,
   `fix/semantic-search-permission`) and must move to 126 and 127, with
   any later upstream files shifted by two as well. Add `'telegram'` to every
   `sources_source_type_check` / `service_credentials_provider_check` rewrite
   (none of 120–124 rewrites them).
3. Gate: export `SELECT version, success, encode(checksum,'hex') FROM
   _sqlx_migrations ORDER BY version` (psql `-At`) and a `--schema-only
   --no-owner --no-acl` dump, then run
   `scripts/ops/verify-upstream-migration-compat.py --applied-checksums …
   --schema-dump … --migrator-image omni-migrator-custom:<commit>
   --postgres-image paradedb/paradedb:0.24.2-pg17`.
4. Full `pg_dump -Fc` to `~/omni/backups/` and check it with
   `pg_restore --list` (Dec 11: 13.3 GB, 35 minutes while serving), then
   restore it into a disposable `--network none` ParadeDB container and compare
   counts with production (Dec 11: 13 minutes with `-j 2`). Expect exactly one
   restore error, `COPY pg_catalog.pg_ivm_immv … does not exist`: production's
   `pg_ivm` catalog is 1.9 while a fresh `CREATE EXTENSION` in the same image
   installs 1.13, which keeps that table elsewhere. The table has 0 rows in
   production, so nothing is lost.
5. Deploy: stop app services (postgres, redis, caddy, docling stay up), pin
   the override, check out the commit, run the migrator, `up -d`. Dec 11:
   73 seconds from stop to a healthy public `/api/v1/health`. Migration 122
   (upstream 121) drops `model_usage`, so after the migrator a plain image
   re-pin is no longer a clean rollback (see `rollback-20261212.sh B1`).

Since upstream #448 (in v0.1.28), embedding work lives in `tasks`
(`task_type='document_embedding'`; statuses pending, running, completed,
dead_letter). Migration 116 moved `embedding_queue` there and dropped it.
Query `tasks` for queue health; the indexer prunes completed and dead-letter
tasks older than seven days. The fork's empty-document filter now sits in
`EmbeddingQueue::enqueue_batch`, which both enqueue paths use.

Since upstream #496, search fails closed without a user identity: anonymous
`/api/v1/search` returns 401, and API-key searches carry the key owner's
identity, or admin access for admin-scope keys.

## Semantic search (search fix, 2026-12-12)

Deployed 2026-12-12 08:17-08:19Z with `~/omni/deploy-search-fix.sh` (log
`~/omni/deploy-search-fix.log`; 73 s from app stop to a healthy public
`/api/v1/health`, Postgres down 2.3 s). Rollback:
`~/omni/rollback-search-fix.sh code` (searcher and indexer back to
`:50935fd4`, no Postgres restart) or `all` (also the 1GB compose, with a
Postgres recreate). Neither touches data. Evidence, the read-only checks
(`reembed-since.sql`, `reembed-ratio.sql`, `search_check.py`) and the
disposable end-to-end kit are in `~/omni/backups/search-fix/`.

- **Model.** The web app stores each embedding provider's whole config
  encrypted, so SQL's `config->>'model'` is NULL. From 2026-11-08 to this fix
  that made semantic search match nothing and made the indexer re-embed every
  re-emitted document. Now the searcher compares with the model name the AI
  service returns with the query vector, and the indexer decrypts the config
  (it needs `ENCRYPTION_KEY`/`ENCRYPTION_SALT`; the searcher holds neither).
  Do not bring back a SQL lookup of `config->>'model'`. If the indexer cannot
  decrypt, it logs "Could not read the current embedding model" once per batch
  and re-embeds as before rather than failing the batch.
- **Index.** All embeddings are `text-embedding-3-small`, 1536 dimensions.
  - Definition: `idx_embeddings_halfvec_1536`, HNSW on
    `(embedding::halfvec(1536)) halfvec_cosine_ops`, `m=16`,
    `ef_construction=64`, partial on `dimensions = 1536`.
  - How it was built: by hand on 2026-12-12 between 07:06 and 07:25Z, with
    `CREATE INDEX CONCURRENTLY` (`~/omni/index-halfvec-20261212.sql`:
    `maintenance_work_mem` 7GB, no parallel workers, 5.4 GB on disk).
  - Migration 125 (`services/migrations/125_create_embeddings_halfvec_1536_index.sql`)
    creates it on a database built from migrations: one
    `CREATE INDEX CONCURRENTLY IF NOT EXISTS`, outside a transaction (first
    line `-- no-transaction`, which sqlx honours). Where an index of that name
    exists it builds nothing: a brief SHARE UPDATE EXCLUSIVE lock on
    `embeddings` (it waits for a running VACUUM or DDL there), a notice, and
    the migration is recorded. It skips an INVALID index of that name too
    (an interrupted build): drop it and rerun. On a database that already
    holds many 1536-d embeddings, build the index by hand first as above
    (the migration would build it at the default `maintenance_work_mem`,
    for hours); the migration then skips.
  - Production records 125 when `~/omni/deploy-search-permission.sh` runs the
    migrator; the script checks the index keeps its OID and filenode. From
    then on a migrator image older than 125 refuses to run ("previously
    applied but is missing"), and every service waits for the migrator, so
    keep the migrator pinned at a commit that holds 125
    (`~/omni/rollback-search-fix.sh` refuses unless told how).
  - The searcher orders by `(e.embedding::halfvec(N)) <=> $1::halfvec(N)`
    with `e.dimensions = N` written as a literal, which is the index's
    expression and predicate.
  - Some query vectors land in a small cut-off part of the HNSW graph: for one
    test query the index scan ends after 107 tuples whatever `ef_search` is
    (85 of them one repeated vector). Such a query gets at most those rows,
    admin or not. Many identical embeddings (boilerplate chunks) cause this.
- **Per-statement settings.** The semantic statement runs in its own
  transaction with `SET LOCAL` (via `set_config`):
  - `statement_timeout` = `SEMANTIC_SEARCH_TIMEOUT_MS` + 500 ms (1.5 s in
    production);
  - `hnsw.ef_search` = 2 x LIMIT, kept between 100 and 1000;
  - `hnsw.iterative_scan = relaxed_order`, because source, permission and
    deletion filters apply after the index scan; `hnsw.max_scan_tuples =
    20000` (pgvector's default, explicit);
  - `plan_cache_mode = force_custom_plan`, because a generic plan cannot see
    the LIMIT and sorts all of `embeddings`;
  - `jit = off`: pg_search's cost estimates push a permission-filtered
    statement over `jit_above_cost`, and compiling took 150-250 ms, longer
    than running it. Other statements that touch pg_search (full-text,
    facets) are likely affected too; not measured;
  - `max_parallel_workers_per_gather = 0`: each worker repeats the pg_search
    scan's fixed startup (70-300 ms depending on the BM25 index's segments);
  - `work_mem = 256MB`, so the planner hashes the caller's readable document
    ids (it estimates every permission query at the index's whole document
    count, live and deleted); the memory used is the real set.
- **Permission-filtered semantic search** (branch
  `fix/semantic-search-permission`, deployed with
  `~/omni/deploy-search-permission.sh`): web UI and in-app sessions, and
  non-admin API keys. One statement (`permission_filtered_semantic_sql` in
  `search_repository.rs`):
  - `readable`: the documents the caller may read, by the same
    `generate_permission_filter` text as every other search, used once, with
    the deletion, source and content-type filters.
  - `reach`: the caller's chunks, counted up to
    `SEMANTIC_EXACT_SCAN_MAX_CHUNKS` + 1 (default 100,000, about 6% of all
    chunks; to change it, set it in the override's searcher `environment`).
  - Up to that many: every readable chunk, ordered by exact distance, the
    same work as before (warm on 2026-12-12: about 0.15 s for the users who
    read about 120 documents, nearly all of it the pg_search permission
    scan's startup; 0.55-0.75 s for test callers with 67k-79k chunks).
  - Beyond it: the HNSW index in distance order, keeping chunks of readable
    documents, refilled by the iterative scan until 60 pass or 20,000 tuples
    are read (the user who reads about 24k documents, 178k chunks: 0.11-0.14 s
    warm; approximate like the admin search). Not lower: a test caller with
    67k chunks clustered away from the query ran into the 20,000-tuple bound
    on cold index pages and took over 10 s, where the exact scan takes 0.55 s.
  - Fewer than asked for on that path, or the statement timeout, sets
    `"semantic_cut": true` in the response (otherwise absent); such a
    response is not cached. Semantic-only mode then returns what was found
    with HTTP 200, no longer HTTP 500. Hybrid sets it when its semantic part
    timed out.
  - Measurements, plans and recall: team-context-service
    `scratch/reports/omni-upgrade/SEARCH-PERMISSION.md`.
  - **Deploying it** (`~/omni/deploy-search-permission.sh`):
    - Run it with `PREFLIGHT_ONLY=1` first.
    - It then starts the new searcher as a temporary candidate beside the live
      one (same environment, no network alias). The candidate must pass the
      admin check and a permission check: the widest and the narrowest user,
      every returned document verified against the stored permissions by
      separate SQL. Then it migrates and swaps.
    - It repeats the permission check on the live searcher and rolls the
      searcher back itself if that fails.
- **Response and AI-answer caches** (`services/searcher/src/cache_key.rs`).
  - **Key.** The SHA-256 of a canonical JSON of who asks and everything that
    changes the result. Who asks is `admin`, or the caller's address and
    current groups, which are what the permission filter is built from.
    Everything else is the parsed query, original query, mode, page, facets,
    source and content types, person, attribute and date filters, and the
    user's configuration.
  - **Prefixes and lifetimes.** `search:v2:` (5 minutes) and `ai_answer:v2:`
    (10 minutes). Branch `fix/semantic-search-permission` changed both keys.
  - **Why.** The old keys hashed fields with no markers: an admin search with
    a person filter `by:alice@x` hashed like alice's own search, and AI answers
    were keyed by the question alone, so one caller's cached results or answer
    could be served to another.
  - **Staleness that remains.** A group change takes effect at once. A change
    to a document's own permissions can still be served from a cache entry
    until it expires. Suggested questions are cached 24 hours per address.
  - **Never flush `search:*`.** `search:operators` (the operator registry)
    shares that prefix.
- **Postgres memory.**
  - Limits: 4 CPUs and 12 GiB, from `OMNI_POSTGRES_CPUS=4.0` and
    `OMNI_POSTGRES_MEMORY=12g` in `.env`.
  - `shared_buffers=4GB` is in the compose `command:`. It is anonymous shared
    memory (`shared_memory_type=mmap`), so `shm_size`/`/dev/shm` (2 GiB, used
    only for parallel query) does not limit it.
  - Page cache counts against the same 12 GiB. Size a future
    `maintenance_work_mem` with the 4 GB of buffers in mind.

### After any Postgres restart: warm the HNSW index

A restart empties `shared_buffers`. A recreated container's page cache does
not hold the 5.4 GB index either. One HNSW search reads hundreds of random
index pages, and cold that takes longer than the 1.5 s statement timeout. So
until the index is cached, semantic-only searches return no results with
`"semantic_cut": true` (HTTP 500 before `fix/semantic-search-permission`) and
hybrid searches lose their semantic half. On 2026-12-12 the deploy's
post-check failed this way four times in a row. Reading the index files once
(27 s) fixed it.

Look the file path up each time: a REINDEX, `VACUUM FULL` or rebuild changes
the filenode. Big indexes are split into 1 GB segment files `<path>.1`,
`<path>.2`, and so on.

```bash
f=$(docker exec omni-postgres psql -XAt -U omni -d omni \
  -c "SELECT pg_relation_filepath('idx_embeddings_halfvec_1536')")
test -n "$f"
docker exec omni-postgres sh -c \
  "cd \"\$PGDATA\" && for p in $f $f.[0-9]*; do [ -f \"\$p\" ] && cat \"\$p\"; done > /dev/null"
```

This only loads the OS page cache, so heavy activity can evict the pages
again. `pg_prewarm` (1.2) is available in the image but not installed; it
would load `shared_buffers` instead, but installing it is a schema change
(`CREATE EXTENSION`).

To check semantic search from the host: `docker exec -i omni-ai python - http://searcher:<searcher PORT> <
~/omni/backups/search-fix/search_check.py`. It prints counts and timings only, and exits 1 if a semantic query
returns nothing.

To check that unchanged documents are no longer re-embedded after a sync
cycle: `docker exec -i omni-postgres psql -X -U omni -d omni -v
since=<deploy time> < ~/omni/backups/search-fix/reembed-since.sql`. Expect
`unchanged_text_requeued` near 0.

## Fork maintenance rules (learned the hard way)

1. **Migration checksums are sacred** — `_sqlx_migrations` checksums must match file bytes. Never renumber/edit an applied migration without a matching DB row fix.
2. **Constraint-rewrite migrations must be telegram-aware** — any upstream migration that rewrites `sources_source_type_check` / `service_credentials_provider_check` will fail on our data (telegram rows exist) unless patched to include `'telegram'`. Our newest telegram migration must stay the last rewrite and be a superset of upstream's latest list (see 105).
3. **pg_search 0.24.x query-shape limit** — `pdb.score()` + `JOIN sources` + `source_id = ANY($n)` + `LIMIT >= ~50` in one scan → `Unsupported query shape`. Searcher uses `ANY(ARRAY(SELECT id FROM sources WHERE NOT is_deleted))` instead of joins in bm25 CTEs, and MATERIALIZED fences. Re-test after any paradedb bump (repro: see commit 60719cf4).
4. **After a paradedb image bump**: check `datcollversion` vs OS glibc (`docker logs omni-postgres | grep collation`); if mismatched → `ALTER DATABASE ... REFRESH COLLATION VERSION` + `REINDEX DATABASE CONCURRENTLY omni`.

## Health checks

### Content hash lookup I/O amplification (2026-09-08)

`content_blobs.sha256_hash` is `CHAR(64)`, but SQLx binds Rust strings as
PostgreSQL `TEXT`. A plain `sha256_hash = $1` consequently casts the column to
text and bypasses the existing character hash index. In production this caused
30-second full-table scans over roughly 4.9 million blobs, disk contention, and
intermittent Fleet probe timeouts. The Fleet runner kills its command after eight
seconds, explaining `sources query failed: exit 137`; this incident had no
Postgres cgroup OOM kills.

All six storage lookups now cast the parameter to `bpchar` so the existing index
is usable. They retain the original text equality as a filter to preserve exact
input semantics. Unlike `char(64)`, `bpchar` does not truncate oversized inputs.
The focused regression uses the actual source queries, TEXT prepared parameters,
and session-local temporary fixtures:

```bash
python3 scripts/ops/verify-content-hash-index.py \
  docker exec -i omni-postgres psql -U omni -d omni
```

An online compatibility index allows existing immutable images to recover before
they are rebuilt. It changes no stored rows and does not require a restart:

```sql
SET lock_timeout = '5s';
SET statement_timeout = '15min';
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_content_blobs_sha256_hash_text
  ON content_blobs ((sha256_hash::text));
```

After creation, require `pg_index.indisvalid` and `indisready`, and run
`EXPLAIN (ANALYZE, BUFFERS)` with a prepared `TEXT` parameter for the original
uncast query. Verify the new index is used and monitor Fleet across subsequent
polls and connector sync activity. If a concurrent build is interrupted, inspect
the index flags before retrying: `IF NOT EXISTS` alone does not repair an invalid
index. Keep both indexes through any image rollout; do not remove the
compatibility index until all deployed callers and rollback images are accounted
for. Production source images remain unchanged by this database mitigation.

```bash
docker compose --env-file ../.env ps
docker exec omni-postgres psql -U omni -d omni -c \
  "SELECT status, count(*) FROM tasks WHERE task_type='document_embedding' GROUP BY 1"
docker logs omni-indexer --since 10m | grep "Queue stats"      # Pending/Failed/Dead Letter
docker logs omni-connector-manager --since 10m | grep -i "circuit breaker"  # stuck sources
# Manual incremental sync (also resets the breaker on success): use the JSON
# /sync request in "Slack heartbeat rollout and verification" above.
```

Backups: `~/omni/backups/` (`docker exec omni-postgres pg_dump -U omni -Fc omni > file.fc`).
