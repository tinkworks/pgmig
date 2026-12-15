DROP INDEX public.mv_id_idx;
DROP MATERIALIZED VIEW public.mv;
CREATE MATERIALIZED VIEW public.mv AS SELECT 2 AS id WITH DATA;
CREATE INDEX mv_id_idx ON public.mv USING btree (id);
