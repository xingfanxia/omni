-- no-transaction
-- The HNSW index semantic search uses for 1536-dimension embeddings
-- (text-embedding-3-small): the searcher orders by
-- `(embedding::halfvec(1536)) <=> $1::halfvec(1536)` (search_repository.rs).
-- Production built it by hand on 2026-12-12 (docs/OPS-RUNBOOK.md); this gives a
-- database built from migrations the same index.
--
-- One statement, outside a transaction: sqlx runs a file whose first line is
-- `-- no-transaction` without BEGIN, CREATE INDEX CONCURRENTLY refuses to run in a
-- transaction block, and a second statement would put both in one implicit
-- transaction.
--
-- Where an index of this name exists, the statement takes a brief SHARE UPDATE
-- EXCLUSIVE lock on embeddings (it waits for a running VACUUM or DDL on the table),
-- skips with a notice and builds nothing. It skips an INVALID index of this name
-- too (an interrupted build): drop that by hand and rerun.
--
-- On an empty or small table the build is quick. With many 1536-dimension
-- embeddings it runs at the server's maintenance_work_mem and takes hours; build
-- the index by hand first as the runbook says (production: 1.64 M rows, 18.6 min
-- with maintenance_work_mem 7GB, 5.4 GB) and this migration then skips.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_embeddings_halfvec_1536
    ON embeddings USING hnsw ((embedding::halfvec(1536)) halfvec_cosine_ops)
    WITH (m = 16, ef_construction = 64)
    WHERE dimensions = 1536;
