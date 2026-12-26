ALTER TABLE public.b DROP CONSTRAINT b_pkey;
ALTER TABLE public.b ALTER COLUMN id TYPE bigint;
ALTER TABLE public.b ADD CONSTRAINT b_pkey PRIMARY KEY (id, k);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY aa_id_key ON public.aa USING btree (id);
ALTER TABLE public.aa ADD CONSTRAINT aa_id_key UNIQUE USING INDEX aa_id_key;
