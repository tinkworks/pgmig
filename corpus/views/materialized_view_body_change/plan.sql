DROP INDEX public.mv_id_idx;
DROP MATERIALIZED VIEW public.mv;
CREATE MATERIALIZED VIEW public.mv AS SELECT id,
    id AS copy
   FROM public.t WITH DATA;
CREATE INDEX mv_id_idx ON public.mv USING btree (id);
