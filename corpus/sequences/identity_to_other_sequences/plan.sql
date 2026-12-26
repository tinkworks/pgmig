CREATE SEQUENCE public.shared;
ALTER TABLE public.a ALTER COLUMN id DROP IDENTITY;
ALTER TABLE public.b ALTER COLUMN id DROP IDENTITY;
ALTER TABLE public.c ALTER COLUMN id DROP IDENTITY;
ALTER TABLE public.a ALTER COLUMN id SET DEFAULT nextval('public.kept'::regclass);
ALTER TABLE public.b ALTER COLUMN id SET DEFAULT nextval('public.shared'::regclass);
ALTER TABLE public.c ALTER COLUMN id SET DEFAULT nextval('public.shared'::regclass);
