CREATE UNIQUE INDEX t_id_v_idx ON ONLY public.t USING btree (id, v);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_1_id_v_idx ON public.t_1 USING btree (id, v);
ALTER INDEX public.t_id_v_idx ATTACH PARTITION public.t_1_id_v_idx;
