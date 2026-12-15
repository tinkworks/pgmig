CREATE INDEX t_v_idx ON ONLY public.t USING btree (v);
CREATE INDEX t_1_v_idx ON ONLY public.t_1 USING btree (v);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE INDEX CONCURRENTLY t_2_v_idx ON public.t_2 USING btree (v);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE INDEX CONCURRENTLY t_1_a_v_idx ON public.t_1_a USING btree (v);
ALTER INDEX public.t_1_v_idx ATTACH PARTITION public.t_1_a_v_idx;
ALTER INDEX public.t_v_idx ATTACH PARTITION public.t_1_v_idx;
ALTER INDEX public.t_v_idx ATTACH PARTITION public.t_2_v_idx;
