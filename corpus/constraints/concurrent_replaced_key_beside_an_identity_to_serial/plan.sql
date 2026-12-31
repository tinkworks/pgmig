-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_pkey_pgmig_new ON public.t USING btree (y);
ALTER TABLE public.t ALTER COLUMN id SET NOT NULL;
ALTER SEQUENCE public.t_id_seq RENAME TO t_id_seq_pgmig_old;
CREATE SEQUENCE public.t_id_seq;
SELECT setval('public.t_id_seq', last_value, is_called) FROM public.t_id_seq_pgmig_old;
ALTER TABLE public.t ALTER COLUMN id DROP IDENTITY;
ALTER TABLE public.t DROP CONSTRAINT t_pkey;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
ALTER TABLE public.t ALTER COLUMN id SET DEFAULT nextval('public.t_id_seq'::regclass);
ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY USING INDEX t_pkey_pgmig_new;
ALTER SEQUENCE public.t_id_seq OWNED BY public.t.id;
