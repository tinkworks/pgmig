ALTER TABLE public.by_index REPLICA IDENTITY FULL;
DROP INDEX public.by_index_g;
ALTER TABLE public.by_index_with_key REPLICA IDENTITY DEFAULT;
DROP INDEX public.by_index_with_key_g;
DROP INDEX public.p_g_n;
ALTER TABLE public.p1 REPLICA IDENTITY FULL;
ALTER TABLE public.by_key DROP CONSTRAINT by_key_pkey;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.by_index SET n = n;
CREATE UNIQUE INDEX by_index_g ON public.by_index USING btree (g);
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.by_index_with_key SET n = n;
CREATE UNIQUE INDEX by_index_with_key_g ON public.by_index_with_key USING btree (g);
SET CONSTRAINTS ALL IMMEDIATE;
ALTER TABLE public.by_key REPLICA IDENTITY FULL;
UPDATE public.by_key SET n = n;
ALTER TABLE public.by_key REPLICA IDENTITY DEFAULT;
ALTER TABLE public.by_key ADD CONSTRAINT by_key_pkey PRIMARY KEY (g);
SET CONSTRAINTS ALL IMMEDIATE;
ALTER TABLE public.by_nothing REPLICA IDENTITY FULL;
UPDATE public.by_nothing SET n = n;
ALTER TABLE public.by_nothing REPLICA IDENTITY NOTHING;
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.p SET n = n;
CREATE UNIQUE INDEX p_g_n ON public.p USING btree (g, n);
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.q SET n = n;
ALTER TABLE public.by_index REPLICA IDENTITY USING INDEX by_index_g;
ALTER TABLE public.by_index_with_key REPLICA IDENTITY USING INDEX by_index_with_key_g;
ALTER TABLE public.p1 REPLICA IDENTITY USING INDEX p1_g_n_idx;
