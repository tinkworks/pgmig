ALTER DOMAIN public.d DROP CONSTRAINT d_ck;
ALTER TABLE public.a DROP CONSTRAINT z_ck;
ALTER TABLE public.b DROP CONSTRAINT b_ck;
ALTER DOMAIN public.d ADD CONSTRAINT d_ck CHECK ((VALUE >= 0));
ALTER TABLE public.a ADD CONSTRAINT z_ck CHECK ((y >= 0));
ALTER TABLE public.b ADD CONSTRAINT b_ck CHECK ((y >= 0));
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY a_key_pgmig_new ON public.a USING btree (y);
ALTER TABLE public.a DROP CONSTRAINT a_key;
ALTER TABLE public.a ADD CONSTRAINT a_key UNIQUE USING INDEX a_key_pgmig_new;
