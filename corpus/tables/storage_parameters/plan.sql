CREATE TABLE public.w (
    id integer
) WITH (fillfactor=60);
ALTER TABLE public.t SET (autovacuum_enabled=true, autovacuum_vacuum_threshold=50, fillfactor=90);
ALTER TABLE public.u RESET (fillfactor);
ALTER TABLE public.v SET (fillfactor=70);
