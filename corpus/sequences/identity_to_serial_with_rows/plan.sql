ALTER SEQUENCE public.t_id_seq RENAME TO t_id_seq_pgmig_old;
CREATE SEQUENCE public.t_id_seq AS integer;
SELECT setval('public.t_id_seq', last_value, is_called) FROM public.t_id_seq_pgmig_old WHERE last_value >= 1;
ALTER TABLE public.t ALTER COLUMN id DROP IDENTITY;
ALTER TABLE public.t ALTER COLUMN id SET DEFAULT nextval('public.t_id_seq'::regclass);
ALTER SEQUENCE public.t_id_seq OWNED BY public.t.id;
