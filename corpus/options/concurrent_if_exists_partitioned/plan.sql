CREATE INDEX IF NOT EXISTS ix38 ON ONLY public.t15 USING btree (id8) WHERE (id8 IS NOT NULL);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE INDEX CONCURRENTLY IF NOT EXISTS p14_id8_idx ON public.p14 USING btree (id8) WHERE (id8 IS NOT NULL);
ALTER INDEX public.ix38 ATTACH PARTITION public.p14_id8_idx;
