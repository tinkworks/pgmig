ALTER TABLE public.u ALTER COLUMN id SET NOT NULL;
ALTER SEQUENCE public.u_id_seq RENAME TO u_id_seq_pgmig_old;
CREATE SEQUENCE public.u_id_seq AS integer;
SELECT setval('public.u_id_seq', last_value, is_called) FROM public.u_id_seq_pgmig_old;
ALTER SEQUENCE public.u_id_seq OWNED BY public.u.id;
CREATE OR REPLACE VIEW public.kept AS SELECT u_id_seq.last_value
   FROM public.u_id_seq,
    public.one;
ALTER TABLE public.u ALTER COLUMN id DROP IDENTITY;
ALTER TABLE public.u ALTER COLUMN id SET DEFAULT nextval('public.u_id_seq'::regclass);
