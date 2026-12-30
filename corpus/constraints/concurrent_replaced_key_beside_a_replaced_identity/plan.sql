ALTER TABLE public.t ALTER COLUMN id DROP IDENTITY;
CREATE FUNCTION public.next_id()
 RETURNS integer
 LANGUAGE sql
AS $function$SELECT (random() * 1000000000)::int$function$;
ALTER TABLE public.t ALTER COLUMN id SET DEFAULT public.next_id();
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_pkey_pgmig_new ON public.t USING btree (id, k);
ALTER TABLE public.t DROP CONSTRAINT t_pkey;
ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY USING INDEX t_pkey_pgmig_new;
