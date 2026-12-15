DROP INDEX public.mv_id_idx;
CREATE UNIQUE INDEX mv_id_idx ON public.mv USING btree (id);
