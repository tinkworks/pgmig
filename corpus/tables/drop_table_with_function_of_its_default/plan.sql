ALTER TABLE public.pos ALTER COLUMN n DROP DEFAULT;
DROP FUNCTION public.next_pos(public.pos);
DROP TABLE public.pos;
